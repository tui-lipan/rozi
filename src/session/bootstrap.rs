use tui_lipan::CommandLink;

use crate::Msg;

use super::protocol::{self, Frame, ServerMessage};

/// Reconnect attempts run on detached worker threads, so changing attachment epochs only makes
/// their eventual messages stale; it does not stop a blocked SSH child. Keep a small cancellation
/// roster that the transport checks while waiting for its preamble.
static CANCELLED_REMOTE_ATTACHES: std::sync::Mutex<std::collections::BTreeSet<u64>> =
    std::sync::Mutex::new(std::collections::BTreeSet::new());

pub(crate) fn cancel_remote_attach(epoch: u64) {
    let Ok(mut cancelled) = CANCELLED_REMOTE_ATTACHES.lock() else {
        return;
    };
    cancelled.insert(epoch);
}

pub(crate) fn remote_attach_cancelled(epoch: u64) -> bool {
    CANCELLED_REMOTE_ATTACHES
        .lock()
        .is_ok_and(|cancelled| cancelled.contains(&epoch))
}

pub(crate) fn finish_cancelled_remote_attach(epoch: u64) {
    if let Ok(mut cancelled) = CANCELLED_REMOTE_ATTACHES.lock() {
        cancelled.remove(&epoch);
    }
}

/// How a launch begins its session: either attach straight to a session, or show the startup
/// picker and defer attaching until the user chooses.
pub(crate) enum SessionStart {
    Attach {
        epoch: u64,
        request: crate::state::AttachRequest,
    },
    Picker {
        epoch: u64,
    },
    /// `--remote <host>` with a startup policy that chose no session: land in that host's own
    /// launcher (Sessions on the host tab) rather than this machine's picker, and contact the host once
    /// the runtime is up.
    RemotePicker {
        epoch: u64,
        target: crate::session::remote::RemoteTarget,
        /// The connection the picker already shows as under way.
        connect_epoch: Option<u64>,
    },
    /// Bring back the sessions a relaunched client held, one after another.
    Resume,
}

/// Whether any *named* (non-ephemeral) session is currently discoverable. Used to gate the startup
/// picker: with no named session to reattach to, a bare launch skips the picker and attaches to an
/// ephemeral session as usual.
pub(crate) fn has_named_session() -> bool {
    super::discovery::discover_sessions()
        .map(|rows| rows.iter().any(|row| !row.ephemeral))
        .unwrap_or(false)
}

/// Whether a bare launch has anything worth picking from, which is what decides between opening the
/// startup picker and going straight to an ephemeral session. Broader than [`has_named_session`]:
/// a restorable snapshot or a remote host we have seen sessions on is just as pickable as a locally
/// running one, and the picker's remote rows come from that cache before any probe completes.
pub(crate) fn has_session_candidates() -> bool {
    has_named_session()
        || !super::server::list_snapshot_names_by_recency().is_empty()
        || super::read_host_session_cache()
            .values()
            .any(|sessions| !sessions.is_empty())
}

/// Carry out one attach attempt, reporting its outcome through `link` under `epoch`. Blocks until
/// the attempt connects or fails, so call it on a worker thread.
///
/// A local reconnect restarts a temporary session's server when it is gone, since nothing can
/// come back to that session by name; a named one stays gone.
pub(crate) fn run_attach(
    epoch: u64,
    request: crate::state::AttachRequest,
    remote_config: &crate::config::RemoteConfig,
    link: CommandLink<Msg>,
) {
    use crate::state::AttachMode;

    let read_only = request.access.is_read_only();
    let name = request.name;
    if let Some(message) = shared_target_mode_error(&name, request.mode) {
        link.send(Msg::SessionAttachFailed { epoch, message });
        return;
    }
    let proof = crate::session::protocol::AttachProof::default()
        .with_handoff_token(request.handoff_token)
        .with_window(request.window);
    if let Some(target) = request.remote {
        attach_remote(
            epoch,
            name,
            read_only,
            RemoteAttachPolicy::new(request.mode, request.prompting),
            target,
            request.prompting.remote_config(remote_config),
            proof,
            link,
        );
        return;
    }
    let (autostart, create_only, reconnect) = match request.mode {
        AttachMode::Join | AttachMode::Resume => (false, false, false),
        AttachMode::JoinOrStart => (true, false, false),
        AttachMode::Create => (true, true, false),
        AttachMode::Reconnect | AttachMode::Recreate => (
            crate::session::naming::is_ephemeral_session_name(&name),
            false,
            true,
        ),
    };
    attach_local(
        epoch,
        name,
        LocalAttachPolicy {
            autostart,
            read_only,
            create_only,
            reconnect,
        },
        proof,
        link,
    );
}

#[derive(Clone, Copy)]
struct LocalAttachPolicy {
    autostart: bool,
    read_only: bool,
    create_only: bool,
    reconnect: bool,
}

/// How long a local reconnect keeps retrying a server that is alive but did not answer the
/// handshake in time. Matches the server's heartbeat budget for a busy peer.
const LOCAL_RECONNECT_BUSY_DEADLINE: std::time::Duration = std::time::Duration::from_secs(15);

/// Server creation is independent of retry/deadline handling: an initial join requires an
/// existing server, just like recovery, but fails as an ordinary attach attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RemoteAttachPolicy {
    existing_only: bool,
    create_only: bool,
    reconnect: bool,
    /// Whether this attempt may copy rozi onto the host. Independent of the attach's lifecycle: an
    /// attempt nobody asked for must not install, and that holds for a first join as well.
    may_install: bool,
}

impl RemoteAttachPolicy {
    fn new(mode: crate::state::AttachMode, prompting: crate::state::AttachPrompting) -> Self {
        use crate::state::AttachMode;

        Self {
            existing_only: matches!(
                mode,
                AttachMode::Join | AttachMode::Reconnect | AttachMode::Resume
            ),
            create_only: matches!(mode, AttachMode::Create | AttachMode::Recreate),
            reconnect: matches!(mode, AttachMode::Reconnect | AttachMode::Recreate),
            // A resumed client finds the session where the previous process left it; installing
            // rozi on the host is a decision made before the relaunch, never during it.
            may_install: prompting == crate::state::AttachPrompting::Allowed
                && mode != AttachMode::Resume,
        }
    }
}

/// Deliver the attach reply. Whether a handoff token claimed its slot travels inside it, so the
/// attach and the claim are judged together.
fn send_attached(link: &CommandLink<Msg>, epoch: u64, attached: ServerMessage) {
    link.send(server_message_to_msg(epoch, Frame::Control(attached)));
}

/// The longest a [`crate::state::AttachMode::Resume`] attach to session on `remote` can take,
/// prompts included. Locally that is a connection and a handshake; on a host, see
/// [`crate::session::remote::join_budget`].
pub(crate) fn resume_budget(
    remote: Option<&crate::session::remote::RemoteTarget>,
    config: &crate::config::RemoteConfig,
) -> std::time::Duration {
    match remote {
        Some(_) => crate::session::remote::join_budget(config),
        None => LOCAL_RESUME_BUDGET,
    }
}

/// A local join: the endpoint is on this machine, and a busy server is not retried.
const LOCAL_RESUME_BUDGET: std::time::Duration = std::time::Duration::from_secs(15);

/// `reconnect` re-drives an established link that dropped: a busy server is retried until
/// [`LOCAL_RECONNECT_BUSY_DEADLINE`] before the reconnect is abandoned.
fn attach_local(
    epoch: u64,
    name: String,
    policy: LocalAttachPolicy,
    proof: crate::session::protocol::AttachProof,
    link: CommandLink<Msg>,
) {
    use std::time::{Duration, Instant};

    let LocalAttachPolicy {
        autostart,
        read_only,
        create_only,
        reconnect,
    } = policy;

    let shared_target = crate::session::naming::is_shared_target(&name);
    let autostart = autostart && !shared_target;
    let create_only = create_only && !shared_target;

    let endpoint = match super::server::attach_endpoint(&name) {
        Ok(endpoint) => endpoint,
        Err(err) => {
            let message = if err.kind() == std::io::ErrorKind::InvalidInput {
                format!("Invalid session name `{name}`")
            } else {
                format!("Could not attach to `{name}`: {err}")
            };
            link.send(Msg::SessionAttachFailed { epoch, message });
            return;
        }
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    let reconnect_deadline = Instant::now() + LOCAL_RECONNECT_BUSY_DEADLINE;
    let mut spawned = false;
    let mut server_child: Option<crate::platform::server_lifecycle::DetachedServer> = None;
    loop {
        let mailbox = super::client::InboundMailbox::new(epoch, name.clone(), link.clone());
        match super::client::SessionClient::connect_attached_mailbox(
            &endpoint,
            name.clone(),
            std::sync::Arc::clone(&mailbox),
            read_only,
            proof.clone(),
        ) {
            Ok((client, attached)) => {
                if create_only && !spawned {
                    client.detach();
                    link.send(Msg::SessionAttachFailed {
                        epoch,
                        message: format!("Session `{name}` is already running"),
                    });
                    return;
                }
                if create_only {
                    let expected = server_child.as_ref().map(|child| child.id());
                    if expected.is_none() || client.server_pid() != expected {
                        client.detach();
                        link.send(Msg::SessionAttachFailed {
                            epoch,
                            message: format!("Session `{name}` was created by another process"),
                        });
                        return;
                    }
                }
                link.send(Msg::SessionConnected {
                    epoch,
                    name: name.clone(),
                    client,
                });
                send_attached(&link, epoch, attached);
                mailbox.activate();
                return;
            }
            Err(err) => {
                if is_busy_attach_error(&err) {
                    let now = Instant::now();
                    if let Some(delay) = busy_attach_retry_delay(
                        reconnect && now < reconnect_deadline,
                        spawned && now < deadline,
                    ) {
                        std::thread::sleep(delay);
                        continue;
                    }
                    link.send(Msg::SessionAttachFailed {
                        epoch,
                        message: format!("Session `{name}` is busy or not accepting clients"),
                    });
                    return;
                }
                if is_handshake_rejected(&err) {
                    link.send(Msg::SessionAttachFailed {
                        epoch,
                        message: format!("Session `{name}`: {err}"),
                    });
                    return;
                }
                if !autostart && should_autostart_session(&err) {
                    link.send(Msg::SessionAttachFailed {
                        epoch,
                        message: crate::session::naming::not_running_message(&name),
                    });
                    return;
                }
                if !autostart {
                    link.send(Msg::SessionAttachFailed {
                        epoch,
                        message: format!("Could not attach to `{name}`: {err}"),
                    });
                    return;
                }
                if !spawned && should_autostart_session(&err) {
                    spawned = true;
                    if endpoint.path().exists() {
                        let _ = std::fs::remove_file(endpoint.path());
                    }
                    let exe = match crate::platform::paths::rozi_executable() {
                        Ok(exe) => exe,
                        Err(exe_err) => {
                            link.send(Msg::SessionAttachFailed {
                                epoch,
                                message: format!(
                                    "Could not start server for `{name}`: unable to locate rozi executable: {exe_err}"
                                ),
                            });
                            return;
                        }
                    };
                    // An updated/rebuilt binary unlinks the one this client runs from; on Linux
                    // `current_exe` then points at `rozi (deleted)`, which cannot be spawned.
                    // Name the real cause instead of surfacing a raw ENOENT.
                    if !exe.exists() {
                        link.send(Msg::SessionAttachFailed {
                            epoch,
                            message: "rozi was updated on disk\nRestart it to start new sessions"
                                .to_string(),
                        });
                        return;
                    }
                    match crate::platform::server_lifecycle::spawn_detached_server(
                        &exe,
                        &name,
                        crate::platform::server_lifecycle::ServerStart {
                            fresh: create_only,
                            ..Default::default()
                        },
                    ) {
                        Ok(child) => server_child = Some(child),
                        Err(spawn_err) => {
                            link.send(Msg::SessionAttachFailed {
                                epoch,
                                message: format!(
                                    "Could not start server for `{name}` ({}): {spawn_err}",
                                    exe.display()
                                ),
                            });
                            return;
                        }
                    }
                }
                let early_exit = server_child
                    .as_mut()
                    .and_then(|child| child.try_wait().ok().flatten());
                if Instant::now() >= deadline || early_exit.is_some() {
                    let unrestorable = early_exit
                        .filter(|_| !create_only)
                        .and_then(|_| crate::session::server::unrestorable_snapshot(&name));
                    if let Some(reason) = unrestorable {
                        link.send(Msg::SessionAttachFailed {
                            epoch,
                            message: crate::session::server::unrestorable_snapshot_error(
                                &name, &reason,
                            )
                            .to_string(),
                        });
                        return;
                    }
                    let detail = match early_exit {
                        Some(status) => {
                            format!("session server exited before it was ready ({status})")
                        }
                        None => err.to_string(),
                    };
                    link.send(Msg::SessionAttachFailed {
                        epoch,
                        message: format!("Could not attach to `{name}`: {detail}"),
                    });
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

/// How long the remote attach path keeps retrying transient connect failures before giving up. A
/// remote link needs to ride out suspend, Wi-Fi flap, and VPN blips rather than dying on the first
/// failed connect (the disconnect handler re-drives this whole path on an established link that
/// later drops, so this deadline governs the connect phase only). Two minutes covers a typical
/// wake-then-VPN sequence; a host that is still down after that stays offline in place. Each
/// attempt is capped by the remaining window so SSH connect and preamble waits cannot outrun it.
const REMOTE_RECONNECT_DEADLINE: std::time::Duration = std::time::Duration::from_secs(120);
const REMOTE_RECONNECT_INITIAL_BACKOFF: std::time::Duration = std::time::Duration::from_millis(250);
const REMOTE_RECONNECT_MAX_BACKOFF: std::time::Duration = std::time::Duration::from_secs(4);

#[allow(clippy::too_many_arguments)]
fn attach_remote(
    epoch: u64,
    name: String,
    read_only: bool,
    policy: RemoteAttachPolicy,
    target: super::remote::RemoteTarget,
    remote_config: crate::config::RemoteConfig,
    proof: crate::session::protocol::AttachProof,
    link: CommandLink<Msg>,
) {
    use std::time::Instant;

    // Remote autostart lives inside `--remote-serve` on the far side, so there is no local
    // spawn loop here. When re-driving a dropped link (`reconnect`), a transient connect failure is
    // retried with exponential backoff until the deadline, to ride out a suspend/Wi-Fi/VPN blip; the
    // initial attach does not loop, so an unreachable host fails fast and the caller falls back to a
    // local ephemeral. A protocol-version skew is handled separately (kill + one restart) since
    // backing off would never fix a mismatch. `try_attach_remote` sends `SessionConnected`/
    // `SessionAttached` only once it is actually connected, so a failed attempt leaves nothing to
    // undo before the next try.
    let deadline = Instant::now()
        + if policy.reconnect {
            REMOTE_RECONNECT_DEADLINE
        } else {
            std::time::Duration::ZERO
        };
    let mut backoff = REMOTE_RECONNECT_INITIAL_BACKOFF;
    let mut last_error = format!("timed out after {}s", REMOTE_RECONNECT_DEADLINE.as_secs());
    loop {
        if remote_attach_cancelled(epoch) {
            finish_cancelled_remote_attach(epoch);
            return;
        }
        // Each attempt is capped by the time still inside the advertised window, so a single
        // SSH/preamble wait cannot outrun the deadline and then decide whether to try again.
        let budget = if policy.reconnect {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                link.send(Msg::SessionAttachFailed {
                    epoch,
                    message: format!("Remote attach to `{name}` failed: {last_error}"),
                });
                return;
            }
            Some(remaining)
        } else {
            None
        };
        let outcome = try_attach_remote(
            epoch,
            &name,
            read_only,
            policy,
            &target,
            &remote_config,
            budget,
            policy.reconnect.then_some(epoch),
            proof.clone(),
            &link,
        );
        if remote_attach_cancelled(epoch) {
            finish_cancelled_remote_attach(epoch);
            return;
        }
        match outcome {
            AttachRemoteOutcome::Done => return,
            AttachRemoteOutcome::ProtocolSkew(message) => {
                // Restarting here would deliberately destroy the original processes and then seed
                // a replacement from retained client state. Only an initial attach that permits
                // creation may do this; joins and recovery must preserve the existing server.
                if !may_restart_after_protocol_skew(policy) {
                    link.send(Msg::SessionAttachFailed {
                        epoch,
                        message: format!(
                            "Remote attach to `{name}` failed: the session runs an incompatible Rozi version and cannot be restarted automatically ({message})"
                        ),
                    });
                    return;
                }
                attach_remote_after_skew(
                    epoch,
                    &name,
                    read_only,
                    policy,
                    &target,
                    &remote_config,
                    &link,
                    message,
                );
                return;
            }
            AttachRemoteOutcome::Fatal(message) => {
                link.send(Msg::SessionAttachFailed {
                    epoch,
                    message: format!("Remote attach to `{name}` failed: {message}"),
                });
                return;
            }
            AttachRemoteOutcome::Lost(message) => {
                link.send(Msg::SessionLost { epoch, message });
                return;
            }
            AttachRemoteOutcome::Failed(message) => {
                last_error = message;
                if Instant::now() >= deadline {
                    link.send(Msg::SessionAttachFailed {
                        epoch,
                        message: format!("Remote attach to `{name}` failed: {last_error}"),
                    });
                    return;
                }
                let remaining = deadline.saturating_duration_since(Instant::now());
                if !wait_for_remote_retry(epoch, backoff.min(remaining)) {
                    finish_cancelled_remote_attach(epoch);
                    return;
                }
                backoff = (backoff * 2).min(REMOTE_RECONNECT_MAX_BACKOFF);
            }
        }
    }
}

fn wait_for_remote_retry(epoch: u64, duration: std::time::Duration) -> bool {
    let deadline = std::time::Instant::now() + duration;
    loop {
        if remote_attach_cancelled(epoch) {
            return false;
        }
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            return true;
        }
        std::thread::park_timeout(remaining.min(std::time::Duration::from_millis(200)));
    }
}

fn may_restart_after_protocol_skew(policy: RemoteAttachPolicy) -> bool {
    !policy.reconnect && !policy.existing_only
}

/// Replace an incompatible remote server, keeping what is deployed to its session.
///
/// A temporary session cannot hold deployments, and a host's rozi too old to restart a session is
/// too old to have any, so both can simply be killed.
fn replace_incompatible_remote_server(
    target: &super::remote::RemoteTarget,
    name: &str,
    remote_config: &crate::config::RemoteConfig,
) -> Result<(), String> {
    if crate::session::naming::is_ephemeral_session_name(name) {
        return super::remote::kill_remote_session(target, name, remote_config);
    }
    match super::remote::restart_remote_session(target, name, true, remote_config) {
        Err(message) if remote_rozi_cannot_restart(&message) => {
            super::remote::kill_remote_session(target, name, remote_config)
        }
        result => result.map(|_| ()),
    }
}

fn remote_rozi_cannot_restart(message: &str) -> bool {
    message.contains("unknown sessions command `restart`")
}

/// The retry after replacing a server. A restart leaves the session running, so an attempt that
/// insisted on creating it must now join it.
fn policy_after_replacing_server(policy: RemoteAttachPolicy) -> RemoteAttachPolicy {
    RemoteAttachPolicy {
        create_only: false,
        ..policy
    }
}

/// Version-skew recovery: replace the incompatible remote server, then try once more. Backing off
/// and retrying the same server would never negotiate, so this path does not loop.
#[allow(clippy::too_many_arguments)]
fn attach_remote_after_skew(
    epoch: u64,
    name: &str,
    read_only: bool,
    policy: RemoteAttachPolicy,
    target: &super::remote::RemoteTarget,
    remote_config: &crate::config::RemoteConfig,
    link: &CommandLink<Msg>,
    message: String,
) {
    match replace_incompatible_remote_server(target, name, remote_config) {
        Ok(()) => {
            match try_attach_remote(
                epoch,
                name,
                read_only,
                policy_after_replacing_server(policy),
                target,
                remote_config,
                None,
                None,
                crate::session::protocol::AttachProof::default(),
                link,
            ) {
                AttachRemoteOutcome::Done => {}
                AttachRemoteOutcome::ProtocolSkew(again)
                | AttachRemoteOutcome::Failed(again)
                | AttachRemoteOutcome::Fatal(again)
                | AttachRemoteOutcome::Lost(again) => {
                    link.send(Msg::SessionAttachFailed {
                        epoch,
                        message: format!(
                            "Remote attach to `{name}` failed after restarting an incompatible server: {again}"
                        ),
                    });
                }
            }
        }
        Err(restart_err) => {
            link.send(Msg::SessionAttachFailed {
                epoch,
                message: format!(
                    "Remote attach to `{name}` failed: {message} (restart also failed: {restart_err})"
                ),
            });
        }
    }
}

enum AttachRemoteOutcome {
    Done,
    ProtocolSkew(String),
    /// A transient failure worth retrying with backoff (connect refused, timeout, dropped read).
    Failed(String),
    /// A logical rejection that retrying cannot fix (e.g. `new` against a name already running).
    Fatal(String),
    /// Existing-only recovery proved the original server is gone.
    Lost(String),
}

#[allow(clippy::too_many_arguments)]
fn try_attach_remote(
    epoch: u64,
    name: &str,
    read_only: bool,
    policy: RemoteAttachPolicy,
    target: &super::remote::RemoteTarget,
    remote_config: &crate::config::RemoteConfig,
    budget: Option<std::time::Duration>,
    cancel_epoch: Option<u64>,
    proof: crate::session::protocol::AttachProof,
    link: &CommandLink<Msg>,
) -> AttachRemoteOutcome {
    let attempt_started = std::time::Instant::now();
    let mailbox = super::client::InboundMailbox::new(epoch, name.to_string(), link.clone());
    match super::remote::connect_remote_within(
        target,
        name,
        remote_config,
        budget,
        cancel_epoch,
        policy.existing_only,
        policy.may_install,
    ) {
        Ok((stream, preamble)) => {
            if cancel_epoch.is_some_and(remote_attach_cancelled) {
                drop(stream);
                return AttachRemoteOutcome::Failed("reconnect cancelled".to_string());
            }
            if started_server_lacks_identity(
                preamble.server_started,
                preamble.server_nonce.as_deref(),
            ) {
                drop(stream);
                return AttachRemoteOutcome::Fatal(
                    "Remote proxy started a server without an identity proof".to_string(),
                );
            }
            if create_only_rejects_existing(policy.create_only, preamble.server_started) {
                drop(stream);
                return AttachRemoteOutcome::Fatal(format!(
                    "Session `{name}` is already running on the remote host"
                ));
            }
            if existing_remote_session_missing(
                policy.existing_only,
                preamble.server_started,
                preamble.session_missing,
            ) {
                drop(stream);
                return if policy.reconnect {
                    AttachRemoteOutcome::Lost(format!(
                        "the original remote session `{name}` is gone"
                    ))
                } else {
                    AttachRemoteOutcome::Fatal(format!(
                        "Session `{name}` is not running on the remote host"
                    ))
                };
            }
            let handshake_budget =
                budget.map(|budget| budget.saturating_sub(attempt_started.elapsed()));
            if handshake_budget.is_some_and(|remaining| remaining.is_zero()) {
                drop(stream);
                return AttachRemoteOutcome::Failed("reconnect deadline elapsed".to_string());
            }
            let attached = match handshake_budget {
                Some(timeout) => {
                    super::client::SessionClient::from_stream_attached_mailbox_with_timeout(
                        stream,
                        name.to_string(),
                        std::sync::Arc::clone(&mailbox),
                        read_only,
                        false,
                        timeout,
                        cancel_epoch,
                        crate::session::protocol::AttachProof::server_nonce(preamble.server_nonce)
                            .with_handoff_token(proof.handoff_token.clone())
                            .with_window(proof.window),
                    )
                }
                None => super::client::SessionClient::from_stream_attached_mailbox(
                    stream,
                    name.to_string(),
                    std::sync::Arc::clone(&mailbox),
                    read_only,
                    false,
                    crate::session::protocol::AttachProof::server_nonce(preamble.server_nonce)
                        .with_handoff_token(proof.handoff_token.clone())
                        .with_window(proof.window),
                ),
            };
            match attached {
                Ok((mut client, attached)) => {
                    client.path_family =
                        crate::platform::paths::PathFamily::from_os(&preamble.platform);
                    client.ssh_connection = preamble.ssh_connection;
                    link.send(Msg::SessionConnected {
                        epoch,
                        name: name.to_string(),
                        client,
                    });
                    send_attached(link, epoch, attached);
                    mailbox.activate();
                    AttachRemoteOutcome::Done
                }
                Err(err) => {
                    let message = err.to_string();
                    if message.contains("different server") {
                        AttachRemoteOutcome::Fatal(format!("Remote session `{name}`: {message}"))
                    } else if message.to_ascii_lowercase().contains("incompatible")
                        || message.to_ascii_lowercase().contains("protocol")
                    {
                        AttachRemoteOutcome::ProtocolSkew(message)
                    } else {
                        AttachRemoteOutcome::Failed(format!("Remote session `{name}`: {message}"))
                    }
                }
            }
        }
        Err(err) if err.is_protocol_skew() => AttachRemoteOutcome::ProtocolSkew(err.to_string()),
        Err(err) => AttachRemoteOutcome::Failed(err.to_string()),
    }
}

/// An existing-only proxy reports a missing server explicitly. Also reject a version-skewed
/// proxy that autostarted one despite the request.
fn existing_remote_session_missing(
    existing_only: bool,
    server_started: bool,
    session_missing: bool,
) -> bool {
    existing_only && (server_started || session_missing)
}

fn create_only_rejects_existing(create_only: bool, server_started: bool) -> bool {
    create_only && !server_started
}

fn started_server_lacks_identity(server_started: bool, server_nonce: Option<&str>) -> bool {
    server_started && server_nonce.is_none()
}

fn should_autostart_session(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
    )
}

/// How long to wait before retrying an attach that found the server busy, or `None` to fail now.
///
/// A server stalled by a large output burst can miss one handshake window and answer the next, so
/// a reconnect rides that out instead of abandoning a live session. A server this attach just
/// spawned may still be finishing startup, so it gets the rest of the startup deadline. A busy
/// server that was already running on a first attach fails fast.
fn busy_attach_retry_delay(
    reconnect_window_open: bool,
    spawned_startup_window_open: bool,
) -> Option<std::time::Duration> {
    if reconnect_window_open {
        Some(std::time::Duration::from_millis(250))
    } else if spawned_startup_window_open {
        Some(std::time::Duration::from_millis(50))
    } else {
        None
    }
}

fn is_busy_attach_error(err: &std::io::Error) -> bool {
    err.kind() == std::io::ErrorKind::TimedOut || crate::platform::ipc::is_busy_error(err)
}

fn is_handshake_rejected(err: &std::io::Error) -> bool {
    err.kind() == std::io::ErrorKind::InvalidData
}

pub(crate) fn server_message_to_msg(epoch: u64, frame: Frame<ServerMessage>) -> Msg {
    match frame {
        Frame::PaneBytes { .. }
        | Frame::PaneHistorySnapshot { .. }
        | Frame::AcquisitionAcks(_)
        | Frame::PresentationAcks(_)
        | Frame::PresentationInterest(_) => Msg::SessionError {
            epoch,
            message: "unexpected client-direction session frame".to_string(),
        },
        Frame::PaneOutput {
            media,
            metadata,
            pane_id,
            local,
            generation,
            bytes,
        } => Msg::SessionOutput {
            media,
            metadata,
            epoch,
            pane_id,
            local,
            generation,
            bytes,
        },
        Frame::Control(message) => match message {
            ServerMessage::Attached {
                session_instance,
                session,
                client_id,
                panes,
                layout_rev,
                layout,
                controller,
                clients,
                input_locked,
                allow_takeover,
                origin,
                handoff_claimed,
                ..
            } => Msg::SessionAttached {
                epoch,
                session_instance,
                session,
                client_id,
                panes,
                layout_rev,
                layout,
                controller,
                read_only: clients
                    .iter()
                    .find(|client| client.id == client_id)
                    .is_some_and(|client| {
                        client.role.map_or(client.read_only, |role| {
                            role == protocol::SessionRole::Viewer
                        })
                    }),
                clients,
                input_locked,
                allow_takeover,
                origin,
                handoff_claimed,
            },
            // None reaches an attached client: a probe, a headless control request, and a session
            // `publish` stream each answer their own connection. Arriving here means the server
            // answered something this client never asked, which is a broken attach rather than a
            // message to act on.
            ServerMessage::SessionInfo { .. }
            | ServerMessage::SessionControlResult { .. }
            | ServerMessage::SessionSubscribeRecord { .. }
            | ServerMessage::PublishActivation { .. } => Msg::SessionError {
                epoch,
                message: String::new(),
            },
            ServerMessage::AgentReportResult {
                request_id,
                response,
            } => Msg::SessionAgentReportResult {
                epoch,
                request_id,
                response,
            },
            ServerMessage::AttachedControlResult {
                request_id,
                response,
            } => Msg::SessionAttachedControlResult {
                epoch,
                request_id,
                response,
            },
            ServerMessage::RelayedControl { relay_id, request } => Msg::SessionRelayedControl {
                epoch,
                relay_id,
                request,
            },
            ServerMessage::SendMouseResult {
                request_id,
                response,
            } => Msg::SessionSendMouseResult {
                epoch,
                request_id,
                response,
            },
            ServerMessage::SessionOriginSet { origin } => Msg::SessionOriginSet { epoch, origin },
            ServerMessage::PaneMetadata {
                local,
                meta,
                cell_width,
                cell_height,
            } => Msg::SessionPaneMetadata {
                epoch,
                local,
                meta,
                cell_width,
                cell_height,
            },
            ServerMessage::LayoutCommitted {
                rev,
                author,
                layout,
                live,
            } => Msg::SessionLayoutCommitted {
                epoch,
                rev,
                author,
                layout,
                live,
            },
            ServerMessage::LayoutRejected {
                current_rev,
                layout,
            } => Msg::SessionLayoutRejected {
                epoch,
                current_rev,
                layout,
            },
            ServerMessage::DragChanged { author, drag } => Msg::SessionDragChanged {
                epoch,
                author,
                drag,
            },
            ServerMessage::ControllerChanged { controller, reason } => {
                Msg::SessionControllerChanged {
                    epoch,
                    controller,
                    reason,
                }
            }
            ServerMessage::ClientsChanged {
                clients,
                input_locked,
                allow_takeover,
            } => Msg::SessionClientsChanged {
                epoch,
                clients,
                input_locked,
                allow_takeover,
            },
            ServerMessage::ControlRequested { from } => {
                Msg::SessionControlRequested { epoch, from }
            }
            ServerMessage::ControlDeclined => Msg::SessionControlDeclined { epoch },
            ServerMessage::HandoffPrepared {
                request_id,
                token,
                hold_ms,
                error,
            } => Msg::SessionHandoffPrepared {
                epoch,
                request_id,
                token,
                hold: std::time::Duration::from_millis(hold_ms),
                error,
            },
            ServerMessage::HandoffAborted { request_id } => {
                Msg::SessionHandoffAborted { epoch, request_id }
            }
            ServerMessage::HandoffCommitted { request_id, error } => Msg::SessionHandoffCommitted {
                epoch,
                request_id,
                error,
            },
            ServerMessage::Ping { seq } => Msg::SessionPing { epoch, seq },
            // A newer server's message that skipped its send gate. Ignoring it keeps the session
            // attached; acting on it is impossible and treating it as an error would reconnect.
            ServerMessage::Unknown => Msg::SessionIgnored,
            ServerMessage::InputMarked { token } => Msg::SessionInputMarked { epoch, token },
            ServerMessage::RuntimeMetrics { .. } => Msg::SessionRuntimeMetrics { epoch },
            ServerMessage::RecordingEnded { stopped } => {
                Msg::SessionRecordingEnded { epoch, stopped }
            }
            ServerMessage::DirectoryListing {
                path,
                entries,
                error,
            } => Msg::SessionDirectoryListing {
                epoch,
                path,
                entries,
                error,
            },
            ServerMessage::ChangeListing {
                root,
                changes,
                error,
            } => Msg::SessionChangeListing {
                epoch,
                root,
                changes,
                error,
            },
            ServerMessage::WorktreeResult { request_id, result } => Msg::SessionWorktreeResult {
                epoch,
                request_id,
                result,
            },
            ServerMessage::GitDiff {
                request_id,
                patches,
                error,
            } => Msg::GitDiff(crate::ops::git_diff::Message::Loaded {
                epoch,
                request_id,
                patches,
                error,
            }),
            ServerMessage::PaneFitChanged {
                pane_id,
                generation,
                fit,
                reason: _,
            } => Msg::SessionPaneFitChanged {
                epoch,
                pane_id,
                generation,
                fit,
            },
            ServerMessage::Resized {
                pane_id,
                local,
                generation,
                cols,
                rows,
                cell_width,
                cell_height,
            } => Msg::SessionResized {
                epoch,
                pane_id,
                local,
                generation,
                cols,
                rows,
                cell: protocol::wire_cell(cell_width, cell_height),
            },
            ServerMessage::PaneReset {
                pane_id,
                generation,
                cols,
                rows,
                cell_width,
                cell_height,
                history_pending,
            } => Msg::SessionPaneReset {
                epoch,
                pane_id,
                generation,
                cols,
                rows,
                cell: protocol::wire_cell(cell_width, cell_height),
                history_pending,
            },
            ServerMessage::Exited {
                pane_id,
                local,
                generation,
                code,
            } => Msg::SessionExited {
                epoch,
                pane_id,
                local,
                generation,
                code,
            },
            ServerMessage::SpawnResult {
                pane_id,
                local,
                generation,
                pid,
                ok,
                error,
            } => Msg::SessionSpawnResult {
                epoch,
                pane_id,
                local,
                generation,
                pid,
                ok,
                error,
            },
            // An eviction arrives as an error with a reserved code, immediately before the server
            // closes the connection. It has to be told apart from a dropped link here: the generic
            // path reconnects, which would walk straight back into the session we were removed from.
            ServerMessage::Error { code, message, .. }
                if code == crate::session::protocol::EVICTED_ERROR_CODE =>
            {
                Msg::SessionEvicted { epoch, message }
            }
            ServerMessage::Error { code, message, .. }
                if code == crate::session::protocol::PERMISSION_DENIED_ERROR_CODE =>
            {
                Msg::SessionError {
                    epoch,
                    message: plain_access_error(
                        &message,
                        &code,
                        "Your role in this session does not allow that",
                    ),
                }
            }
            ServerMessage::Error { code, message, .. }
                if code == crate::session::protocol::NOT_SHARED_ERROR_CODE =>
            {
                Msg::SessionError {
                    epoch,
                    message: plain_access_error(
                        &message,
                        &code,
                        "This session is not shared with you",
                    ),
                }
            }
            ServerMessage::AttachmentAck { .. } => Msg::RefreshPaintLayers,
            ServerMessage::Error { message, .. } => Msg::SessionError { epoch, message },
            ServerMessage::Renamed { session } => Msg::SessionRenamed { epoch, session },
            ServerMessage::PaneLoggingChanged {
                pane_id,
                local,
                generation,
                enabled,
                path,
                error,
            } => Msg::SessionPaneLoggingChanged {
                epoch,
                pane_id,
                local,
                generation,
                enabled,
                path,
                error,
            },
            ServerMessage::PaneDragAndDrop {
                pane_id,
                local,
                generation,
                escape_codes,
            } => Msg::DragAndDrop(crate::update::drag_and_drop::Msg::Pane {
                epoch,
                pane_id,
                local,
                generation,
                escape_codes,
            }),
            ServerMessage::ProgramStatusChanged {
                pane_id,
                local,
                generation,
                initial,
                snapshot,
            } => Msg::SessionProgramStatusChanged {
                epoch,
                pane_id,
                local,
                generation,
                initial,
                snapshot,
            },
            ServerMessage::PaneRuntimeChanged {
                pane_id,
                local,
                generation,
                agents,
                state,
            } => Msg::SessionPaneRuntimeChanged {
                epoch,
                pane_id,
                local,
                generation,
                agents,
                state,
            },
            ServerMessage::SessionNotifications {
                session_instance,
                session,
                notifications,
            } => Msg::SessionNotifications {
                epoch,
                session_instance,
                session,
                notifications,
            },
            // An event kind from a newer server: nothing here can act on it or name it to a hook.
            ServerMessage::SessionEvent { event }
                if event.kind == crate::session::protocol::EventKind::Unknown =>
            {
                Msg::SessionIgnored
            }
            ServerMessage::SessionEvent { event } => Msg::SessionEvent { epoch, event },
            ServerMessage::SessionActions { actions } => Msg::SessionActions { epoch, actions },
            ServerMessage::AgentRequestsChanged {
                requests,
                server_now_unix_ms,
            } => Msg::AgentRequestsChanged {
                epoch,
                requests,
                server_now_unix_ms,
            },
        },
    }
}

fn plain_access_error(message: &str, code: &str, fallback: &str) -> String {
    let trimmed = message.trim();
    if trimmed.is_empty() || trimmed.contains(code) {
        fallback.to_string()
    } else {
        trimmed.to_string()
    }
}

fn shared_target_mode_error(name: &str, mode: crate::state::AttachMode) -> Option<String> {
    use crate::state::AttachMode;

    if crate::session::naming::is_shared_target(name)
        && matches!(
            mode,
            AttachMode::Create | AttachMode::Recreate | AttachMode::JoinOrStart
        )
    {
        Some(format!("Cannot start another user's session `{name}`"))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a newer server sends that this client cannot read leaves the session as it is: no
    /// error, no reconnect, no hook fired for an event nobody here can name.
    #[test]
    fn newer_server_messages_and_event_kinds_are_ignored() {
        let unknown: ServerMessage =
            serde_json::from_str(r#"{"type":"pane-teleported","pane_id":3}"#).unwrap();
        assert!(matches!(
            server_message_to_msg(1, Frame::Control(unknown)),
            Msg::SessionIgnored
        ));

        let event: ServerMessage = serde_json::from_value(serde_json::json!({
            "type": "session-event",
            "event": {
                "session_instance": "dev",
                "seq": 4,
                "kind": "pane-teleported",
                "data": {},
            },
        }))
        .unwrap();
        assert!(matches!(
            server_message_to_msg(1, Frame::Control(event)),
            Msg::SessionIgnored
        ));
    }

    #[test]
    fn existing_only_attach_rejects_missing_or_autostarted_servers() {
        assert!(existing_remote_session_missing(true, false, true));
        assert!(existing_remote_session_missing(true, true, false));
        assert!(!existing_remote_session_missing(true, false, false));
        assert!(!existing_remote_session_missing(false, true, true));
    }

    #[test]
    fn only_a_rozi_that_does_not_know_restart_falls_back_to_killing() {
        let old_rozi = crate::session::remote::sessions_command_failure(
            "restart",
            "unknown sessions command `restart` (expected list, watch, attach, new, or kill)\n",
        );
        assert!(remote_rozi_cannot_restart(&old_rozi), "{old_rozi}");
        for other in [
            "ssh: Connection refused",
            "Session `dev` is not running. Start it with: rozi sessions new dev --detach",
            "could not shut down session \"dev\": timed out",
        ] {
            let failure = crate::session::remote::sessions_command_failure("restart", other);
            assert!(
                !remote_rozi_cannot_restart(&failure),
                "killing would delete the session's deployments: {failure}"
            );
        }
    }

    #[test]
    fn a_retry_after_replacing_a_server_joins_what_the_restart_started() {
        let create = RemoteAttachPolicy::new(
            crate::state::AttachMode::Create,
            crate::state::AttachPrompting::Allowed,
        );
        assert!(create.create_only);
        let retry = policy_after_replacing_server(create);
        assert!(!retry.create_only);
        assert_eq!(retry.may_install, create.may_install);
        assert_eq!(retry.existing_only, create.existing_only);
    }

    #[test]
    fn remote_creation_and_recovery_policies_are_independent() {
        use crate::state::AttachMode;

        for (mode, existing_only, create_only, reconnect, may_restart) in [
            (AttachMode::Join, true, false, false, false),
            (AttachMode::JoinOrStart, false, false, false, true),
            (AttachMode::Create, false, true, false, true),
            (AttachMode::Reconnect, true, false, true, false),
            (AttachMode::Recreate, false, true, true, false),
        ] {
            let policy = RemoteAttachPolicy::new(mode, crate::state::AttachPrompting::Allowed);
            assert!(policy.may_install, "{mode:?}");
            assert!(
                !RemoteAttachPolicy::new(mode, crate::state::AttachPrompting::Forbidden)
                    .may_install,
                "an attempt nobody asked for never installs: {mode:?}"
            );
            assert_eq!(policy.existing_only, existing_only, "{mode:?}");
            assert_eq!(policy.create_only, create_only, "{mode:?}");
            assert_eq!(policy.reconnect, reconnect, "{mode:?}");
            assert_eq!(
                may_restart_after_protocol_skew(policy),
                may_restart,
                "{mode:?}"
            );
            assert_eq!(
                create_only_rejects_existing(policy.create_only, false),
                create_only
            );
        }
        assert!(started_server_lacks_identity(true, None));
        assert!(!started_server_lacks_identity(true, Some("proof")));
    }

    #[test]
    fn a_busy_attach_retries_only_a_reconnect_or_a_server_it_just_spawned() {
        assert!(busy_attach_retry_delay(true, false).is_some());
        assert!(busy_attach_retry_delay(false, true).is_some());
        assert!(busy_attach_retry_delay(true, true).is_some());
        assert_eq!(busy_attach_retry_delay(false, false), None);
    }

    #[test]
    fn remote_attach_cancellation_is_visible_until_finished() {
        let epoch = u64::MAX - 7;
        assert!(!remote_attach_cancelled(epoch));
        cancel_remote_attach(epoch);
        assert!(remote_attach_cancelled(epoch));
        assert!(!wait_for_remote_retry(
            epoch,
            std::time::Duration::from_secs(1)
        ));
        finish_cancelled_remote_attach(epoch);
        assert!(!remote_attach_cancelled(epoch));
    }

    #[test]
    fn shared_target_refuses_create_or_join_or_start_and_maps_access_errors() {
        for mode in [
            crate::state::AttachMode::Create,
            crate::state::AttachMode::Recreate,
            crate::state::AttachMode::JoinOrStart,
        ] {
            let err = shared_target_mode_error("alice/dev", mode)
                .expect("guest cannot start or recreate another user's session");
            assert!(err.contains("another user's session"), "{mode:?}: {err}");
        }
        assert_eq!(
            shared_target_mode_error("alice/dev", crate::state::AttachMode::Join),
            None
        );

        let Msg::SessionError { message, .. } = server_message_to_msg(
            7,
            Frame::Control(ServerMessage::Error {
                code: super::protocol::PERMISSION_DENIED_ERROR_CODE.to_string(),
                message: "guest lacks permission".to_string(),
                peer: None,
            }),
        ) else {
            panic!("expected SessionError");
        };
        assert_eq!(message, "guest lacks permission");
        assert!(!message.contains(super::protocol::PERMISSION_DENIED_ERROR_CODE));

        let Msg::SessionError { message, .. } = server_message_to_msg(
            7,
            Frame::Control(ServerMessage::Error {
                code: super::protocol::NOT_SHARED_ERROR_CODE.to_string(),
                message: String::new(),
                peer: None,
            }),
        ) else {
            panic!("expected SessionError");
        };
        assert!(message.contains("not shared"), "{message}");
        assert!(!message.contains(super::protocol::NOT_SHARED_ERROR_CODE));
    }
}
