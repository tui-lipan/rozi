//! Local client: spawn `ssh … rozi --remote-serve` and return a Piped connection.

use std::io::{self, Read};
use std::process::{ChildStderr, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::config::RemoteConfig;
use crate::platform::command::program_exists;
use crate::platform::ipc::{self, IpcConnection};

use super::askpass::INTERACTIVE_AUTH_ALLOWANCE;
use super::bootstrap::{
    append_remote_rozi_command, append_ssh_destination, ssh_base_command,
    ssh_base_command_with_connect_timeout,
};
use super::preamble::{self, RemotePreamble};
use super::{
    RemoteTarget, ResolvedRemote, validate_remote_executable_token, validate_remote_target,
};

#[derive(Debug)]
pub enum RemoteConnectError {
    Io(io::Error),
    Message(String),
    /// The rozi that should have answered is no longer at the path it was started from.
    BinaryGone(String),
    /// Remote session server protocol could not be negotiated; caller may offer a restart.
    ProtocolSkew(String),
}

impl RemoteConnectError {
    pub fn is_protocol_skew(&self) -> bool {
        matches!(self, Self::ProtocolSkew(_))
    }
}

impl std::fmt::Display for RemoteConnectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(err) => write!(f, "{err}"),
            Self::Message(msg) | Self::BinaryGone(msg) | Self::ProtocolSkew(msg) => {
                write!(f, "{msg}")
            }
        }
    }
}

impl From<io::Error> for RemoteConnectError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<String> for RemoteConnectError {
    fn from(value: String) -> Self {
        Self::Message(value)
    }
}

/// Spawn ssh to the resolved remote and return a protocol-ready pipe plus the preamble.
///
/// Uses the shared executable resolver. Missing binaries can be installed through the TUI's
/// confirmation broker; without a UI this remains a non-interactive, read-only check.
pub fn connect_remote(
    target: &RemoteTarget,
    session: &str,
    config: &RemoteConfig,
) -> Result<(IpcConnection, RemotePreamble), RemoteConnectError> {
    connect_remote_within(target, session, config, None, None, false, true)
}

/// Like [`connect_remote`], but cap SSH `ConnectTimeout` and the preamble read to `budget` so a
/// reconnect attempt cannot outrun the advertised retry window.
///
/// `cancel_epoch` is set exactly when this is a reconnect of an attachment that already worked.
/// A `budget` alone is only a deadline: a one-shot command still finds the remote binary itself.
pub(crate) fn connect_remote_within(
    target: &RemoteTarget,
    session: &str,
    config: &RemoteConfig,
    budget: Option<Duration>,
    cancel_epoch: Option<u64>,
    existing_only: bool,
    may_install: bool,
) -> Result<(IpcConnection, RemotePreamble), RemoteConnectError> {
    let Some(address) = crate::session::naming::SessionAddress::parse(session) else {
        return Err(RemoteConnectError::Message(
            "invalid session name".to_string(),
        ));
    };
    if address.is_shared() && !existing_only {
        return Err(RemoteConnectError::Message(format!(
            "cannot start another user's session `{session}`"
        )));
    }
    validate_remote_target(target).map_err(RemoteConnectError::Message)?;
    let resolved = ResolvedRemote::resolve(target, config);
    if !program_exists("ssh") {
        return Err(RemoteConnectError::Message(
            "ssh was not found on PATH (required for --remote)".to_string(),
        ));
    }

    let started = Instant::now();
    let remaining = || budget.map(|budget| budget.saturating_sub(started.elapsed()));
    let attach = |binary: &super::binary::RemoteBinary| {
        validate_remote_executable_token(&binary.path).map_err(RemoteConnectError::Message)?;
        let proxy = spawn_remote_proxy(
            &resolved,
            session,
            binary,
            config,
            remaining(),
            cancel_epoch,
            existing_only,
        )?;
        read_remote_preamble(proxy, target, &resolved, config, remaining(), cancel_epoch)
    };
    // A rozi an earlier run found is started without probing the host again. When it is not there
    // any more, or was replaced by one this client cannot talk to, the host is probed after all.
    if cancel_epoch.is_none()
        && let Some(binary) = super::binary::assumed(target, config)
        && binary.family == super::bootstrap::RemoteFamily::Posix
    {
        match attach(&binary) {
            Ok(answer) if validate_remote_preamble(&answer.1).is_ok() => {
                let _ = super::binary::remember(target, config, binary.path, binary.family);
                return Ok(answer);
            }
            Ok(_) => super::binary::invalidate(target, config),
            Err(RemoteConnectError::BinaryGone(_)) => {}
            Err(error) => return Err(error),
        }
    }
    let binary = resolve_attach_binary(target, config, remaining(), cancel_epoch, may_install)?;
    let answer = attach(&binary)?;
    validate_remote_preamble(&answer.1)?;
    Ok(answer)
}

struct SpawnedRemoteProxy {
    connection: IpcConnection,
    stderr_tail: Option<thread::JoinHandle<String>>,
    started: Instant,
    family: super::bootstrap::RemoteFamily,
}

fn spawn_remote_proxy(
    resolved: &ResolvedRemote,
    session: &str,
    remote_bin: &super::binary::RemoteBinary,
    config: &RemoteConfig,
    budget: Option<Duration>,
    cancel_epoch: Option<u64>,
    existing_only: bool,
) -> Result<SpawnedRemoteProxy, RemoteConnectError> {
    if budget.is_some_and(|remaining| remaining.is_zero()) {
        return Err(RemoteConnectError::Message(
            "reconnect deadline elapsed".to_string(),
        ));
    }

    let started = Instant::now();
    // Keepalive comes from `ssh_base_command` now: with connection multiplexing the master decides
    // it for every client riding on it, so it has to be set wherever the master might be opened.
    let mut command = match budget {
        Some(remaining) => ssh_base_command_with_connect_timeout(
            resolved,
            config,
            capped_connect_timeout_secs(config, remaining),
        ),
        None => ssh_base_command(resolved, config),
    };
    if let Some(epoch) = cancel_epoch {
        super::askpass::scope_attach(&mut command, epoch);
    }
    append_ssh_destination(&mut command, resolved);
    let serve_flag = if existing_only {
        "--remote-serve-existing"
    } else {
        "--remote-serve"
    };
    append_remote_rozi_command(
        &mut command,
        &remote_bin.path,
        &[serve_flag, session],
        remote_bin.family,
    );
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = command.spawn().map_err(|err| {
        RemoteConnectError::Message(format!("failed to spawn ssh to {}: {err}", resolved.host))
    })?;
    let stderr_tail = child.stderr.take().map(spawn_stderr_collector);
    let connection = ipc::connection_from_child(child)?;
    Ok(SpawnedRemoteProxy {
        connection,
        stderr_tail,
        started,
        family: remote_bin.family,
    })
}

fn read_remote_preamble(
    proxy: SpawnedRemoteProxy,
    target: &RemoteTarget,
    resolved: &ResolvedRemote,
    config: &RemoteConfig,
    budget: Option<Duration>,
    cancel_epoch: Option<u64>,
) -> Result<(IpcConnection, RemotePreamble), RemoteConnectError> {
    let SpawnedRemoteProxy {
        mut connection,
        stderr_tail,
        started,
        family,
    } = proxy;
    let preamble_wait = match budget {
        Some(remaining) => {
            capped_preamble_timeout(config, remaining.saturating_sub(started.elapsed()))
        }
        None => preamble_timeout(config),
    };
    let preamble_deadline = Instant::now() + preamble_wait;
    let poll = preamble_wait
        .min(Duration::from_millis(200))
        .max(Duration::from_millis(1));
    let _ = connection.set_read_timeout(Some(poll));
    let preamble = match preamble::read_preamble(&mut DeadlineReader {
        inner: &mut connection,
        deadline: preamble_deadline,
        cancel_epoch,
    }) {
        Ok(preamble) => preamble,
        Err(err) => {
            // A quiet or dropped SSH pipe is not evidence the remote binary disappeared.
            // Reconnect must not flush the remembered path and spend the retry window re-probing.
            let status = connection.child_exit_code(EXIT_REPORT_GRACE);
            if cancel_epoch.is_none() {
                super::binary::invalidate_after_failure(target, config, status);
            }
            let gone = super::binary::never_started(family, status);
            // Kill the proxy, then give its stderr collector a moment, never longer. ssh's own
            // report is what tells a host that is down from anything else, and the collector
            // may not have read it yet. An askpass helper can outlive the killed ssh process while
            // it waits for the UI and keep the inherited stderr pipe open, so joining outright
            // would let that helper outrun the reconnect deadline.
            let _ = connection.shutdown(std::net::Shutdown::Both);
            drop(connection);
            let detail = stderr_tail
                .and_then(|handle| stderr_tail_within(handle, STDERR_REPORT_GRACE))
                .filter(|s| !s.trim().is_empty())
                .map(|s| format!(" ({})", s.trim()))
                .unwrap_or_default();
            let message = format!(
                "remote proxy on {} did not send a valid preamble: {err}{detail}",
                resolved.host
            );
            return Err(if gone {
                RemoteConnectError::BinaryGone(message)
            } else {
                RemoteConnectError::Message(message)
            });
        }
    };
    let _ = connection.set_read_timeout(None);
    Ok((connection, preamble))
}

fn validate_remote_preamble(preamble: &RemotePreamble) -> Result<(), RemoteConnectError> {
    if let Err(message) = preamble.validate_for_client() {
        let lowered = message.to_ascii_lowercase();
        return if lowered.contains("protocol") || lowered.contains("incompatible") {
            Err(RemoteConnectError::ProtocolSkew(message))
        } else {
            Err(RemoteConnectError::Message(message))
        };
    }
    Ok(())
}

struct DeadlineReader<'a> {
    inner: &'a mut IpcConnection,
    deadline: Instant,
    cancel_epoch: Option<u64>,
}

impl Read for DeadlineReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            if self
                .cancel_epoch
                .is_some_and(crate::session::bootstrap::remote_attach_cancelled)
            {
                return Err(io::Error::new(
                    io::ErrorKind::ConnectionAborted,
                    "reconnect cancelled",
                ));
            }
            let remaining = self.deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "remote preamble deadline elapsed",
                ));
            }
            self.inner.set_read_timeout(Some(
                remaining
                    .min(Duration::from_millis(200))
                    .max(Duration::from_millis(1)),
            ))?;
            match self.inner.read(buf) {
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                    ) =>
                {
                    continue;
                }
                result => return result,
            }
        }
    }
}

fn resolve_attach_binary(
    target: &RemoteTarget,
    config: &RemoteConfig,
    budget: Option<Duration>,
    cancel_epoch: Option<u64>,
    may_install: bool,
) -> Result<super::binary::RemoteBinary, RemoteConnectError> {
    if let Some(epoch) = cancel_epoch {
        if crate::session::bootstrap::remote_attach_cancelled(epoch) {
            return Err(RemoteConnectError::Message(
                "reconnect cancelled".to_string(),
            ));
        }
        if budget.is_some_and(|remaining| remaining.is_zero()) {
            return Err(RemoteConnectError::Message(
                "reconnect deadline elapsed".to_string(),
            ));
        }
        // Reconnect uses the path that already worked. A dead transport is not a missing
        // binary. Never fall back to a multi-hop probe here: it can outlive the reconnect budget,
        // and an established attachment always remembered the path that launched its proxy.
        if let Some(path) = super::binary::last_known(target, config) {
            return Ok(path);
        }
        let resolved = ResolvedRemote::resolve(target, config);
        if resolved.binary_path.is_some() {
            return super::binary::resolve(target, config)
                .map_err(|error| RemoteConnectError::Message(error.message));
        }
        return Err(RemoteConnectError::Message(
            "remote Rozi path is no longer known; reopen the host to probe it again".to_string(),
        ));
    }
    // Not `ensure_*` with an install policy of `never`: those upload `ROZI_REMOTE_BINARY` before
    // they read the policy. `resolve` finds a compatible binary and can do nothing else.
    if !may_install {
        return super::binary::resolve(target, config)
            .map_err(|error| RemoteConnectError::Message(error.message));
    }
    let path = if super::askpass::may_prompt() {
        super::ensure_remote_binary_in_ui(target, config, None)
    } else {
        super::ensure_remote_binary(target, config, false)
    }
    .map_err(RemoteConnectError::Message)?;
    let binary = super::binary::resolve(target, config)
        .map_err(|error| RemoteConnectError::Message(error.message))?;
    if binary.path != path {
        return Err(RemoteConnectError::Message(
            "remote Rozi path changed while preparing the connection; retry".into(),
        ));
    }
    Ok(binary)
}

/// The handshake after the proxy's preamble: a busy server answering its attach.
const ATTACH_HANDSHAKE_ALLOWANCE: Duration = Duration::from_secs(15);

/// The longest a join to an existing session on a host can take with `config`, prompts included:
/// finding rozi there, connecting and authenticating - a password typed into the dialog included -
/// and the attach handshake. A relaunched client asks each server to hold its place at least this
/// long, so the user typing a password is never what loses it.
pub(crate) fn join_budget(config: &RemoteConfig) -> Duration {
    join_budget_for(
        config,
        super::askpass::SshPrompts::interactive().allows_prompt(config.batch_mode),
    )
}

/// `interactive` is whether this ssh may prompt at all, `batch_mode` included.
fn join_budget_for(config: &RemoteConfig, interactive: bool) -> Duration {
    super::bootstrap::SshDeadline::with_prompts(config.connection_timeout_secs, interactive)
        .command()
        + preamble_timeout_for(config, interactive)
        + ATTACH_HANDSHAKE_ALLOWANCE
}

/// How much longer the preamble wait lasts than ssh's `ConnectTimeout`, so a host that never
/// answers is reported by ssh, in ssh's words, rather than cut off by the preamble deadline.
///
/// Only ssh's report marks a host offline after a failed attach. With `connection_timeout_secs = 0`
/// ssh has no `ConnectTimeout` and never reports one: the preamble deadline ends the attempt, and
/// it fails as a plain attach failure, because a host that is silent and one that is slow look the
/// same from here. The same holds for the last moments of a reconnect window, where ssh's
/// one-second floor can outlast the preamble wait.
const SSH_REPORT_GRACE: Duration = Duration::from_secs(2);

/// Default wait for the proxy's first bytes when `[remote] connection_timeout_secs` is `0`.
const DEFAULT_PREAMBLE_TIMEOUT: Duration = Duration::from_secs(15);

/// How long to wait for the proxy's preamble.
fn preamble_timeout(config: &RemoteConfig) -> Duration {
    preamble_timeout_for(
        config,
        super::askpass::SshPrompts::interactive().allows_prompt(config.batch_mode),
    )
}

/// `interactive` is whether this ssh may prompt at all, `batch_mode` included.
fn preamble_timeout_for(config: &RemoteConfig, interactive: bool) -> Duration {
    let base = if config.connection_timeout_secs > 0 {
        Duration::from_secs(config.connection_timeout_secs.max(1))
    } else {
        DEFAULT_PREAMBLE_TIMEOUT
    };
    let base = base + SSH_REPORT_GRACE;
    if interactive {
        base + INTERACTIVE_AUTH_ALLOWANCE
    } else {
        base
    }
}

fn capped_connect_timeout_secs(config: &RemoteConfig, remaining: Duration) -> u64 {
    // The preamble wait is capped by the same remaining time; leave room for ssh to report first.
    let remaining_secs = remaining.saturating_sub(SSH_REPORT_GRACE).as_secs().max(1);
    if config.connection_timeout_secs > 0 {
        config.connection_timeout_secs.min(remaining_secs)
    } else {
        remaining_secs
    }
}

fn capped_preamble_timeout(config: &RemoteConfig, remaining: Duration) -> Duration {
    if remaining.is_zero() {
        Duration::from_millis(1)
    } else {
        preamble_timeout(config).min(remaining)
    }
}

/// Kill a named session on the remote host via `rozi sessions kill` over ssh.
pub fn kill_remote_session(
    target: &RemoteTarget,
    session: &str,
    config: &RemoteConfig,
) -> Result<(), String> {
    if !crate::session::discovery::valid_attach_target(session) {
        return Err("invalid session name".to_string());
    }
    run_remote_sessions_command(
        target,
        config,
        "kill",
        session,
        &["sessions", "kill", session],
    )
    .map(|_| ())
}

/// Start a named session on the remote host, with no UI, via `rozi sessions new --detach` over ssh.
pub fn create_remote_detached_session(
    target: &RemoteTarget,
    session: &str,
    resurrect: bool,
    cwd: Option<&str>,
    config: &RemoteConfig,
) -> Result<(), String> {
    if !crate::session::discovery::valid_session_name(session) {
        return Err("invalid session name".to_string());
    }
    let mut args = vec!["sessions", "new", session, "--detach"];
    if !resurrect {
        args.push("--no-resurrect");
    }
    if let Some(cwd) = cwd {
        args.extend(["--cwd", cwd]);
    }
    run_remote_sessions_command(target, config, "new", session, &args).map(|_| ())
}

/// Restart a named session on the remote host via `rozi sessions restart` over ssh.
/// Returns successful stderr for the caller to present. UI callers rely on the retained session
/// notifications delivered by their subsequent attach instead of printing SSH output.
pub fn restart_remote_session(
    target: &RemoteTarget,
    session: &str,
    resurrect: bool,
    config: &RemoteConfig,
) -> Result<Vec<u8>, String> {
    if !crate::session::discovery::valid_session_name(session) {
        return Err("invalid session name".to_string());
    }
    let mut args = vec!["sessions", "restart", session];
    if !resurrect {
        args.push("--no-resurrect");
    }
    run_remote_sessions_command(target, config, "restart", session, &args)
}

/// Upgrade a named session on the remote host via `rozi sessions upgrade` over ssh.
pub fn upgrade_remote_session(
    target: &RemoteTarget,
    session: &str,
    config: &RemoteConfig,
) -> Result<Vec<u8>, String> {
    if !crate::session::discovery::valid_session_name(session) {
        return Err("invalid session name".to_string());
    }
    let args = ["sessions", "upgrade", session];
    run_remote_sessions_command(target, config, "upgrade", session, &args)
}

fn run_remote_sessions_command(
    target: &RemoteTarget,
    config: &RemoteConfig,
    verb: &str,
    session: &str,
    args: &[&str],
) -> Result<Vec<u8>, String> {
    validate_remote_target(target)?;
    let resolved = ResolvedRemote::resolve(target, config);
    let remote_bin = super::binary::resolve(target, config).map_err(|error| error.message)?;
    validate_remote_executable_token(&remote_bin.path)?;
    let mut command = ssh_base_command(&resolved, config);
    append_ssh_destination(&mut command, &resolved);
    append_remote_rozi_command(&mut command, &remote_bin.path, args, remote_bin.family);
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let output = super::bootstrap::run_ssh_command(
        &mut command,
        None,
        super::bootstrap::SshDeadline::for_config(config).command(),
    )
    .map_err(|err| format!("remote sessions {verb} ssh failed: {err}"))?;
    if output.status != Some(0) {
        let stderr = String::from_utf8_lossy(&output.stderr);
        // A rozi that answered is where it was. Forgetting its path would leave a reconnect to
        // this host, which never probes for one, retrying until its deadline.
        if !super::reports_session_not_found(&stderr, session) {
            super::binary::invalidate_after_failure(target, config, output.status);
        }
        return Err(super::sessions_command_failure(verb, &stderr));
    }
    Ok(output.stderr)
}

pub(super) fn spawn_stderr_collector(mut stderr: ChildStderr) -> thread::JoinHandle<String> {
    thread::spawn(move || {
        let mut buf = Vec::new();
        let mut bytes = [0u8; 4096];
        const CAP: usize = 16 * 1024;
        loop {
            match stderr.read(&mut bytes) {
                Ok(0) => break,
                Ok(n) => {
                    let overflow = (buf.len() + n).saturating_sub(CAP);
                    buf.drain(..overflow);
                    buf.extend_from_slice(&bytes[..n]);
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        // The byte cap can cut through the first retained character. Discard its suffix
        // before decoding, while preserving lossy diagnostics for invalid bytes elsewhere.
        let start = buf.iter().take_while(|byte| **byte & 0xc0 == 0x80).count();
        String::from_utf8_lossy(&buf[start..]).into_owned()
    })
}

/// How long a proxy that closed its output gets to exit, for its status to say why.
pub(super) const EXIT_REPORT_GRACE: Duration = Duration::from_millis(100);

/// How long a failed proxy waits for ssh's stderr after ssh has gone.
const STDERR_REPORT_GRACE: Duration = Duration::from_millis(300);

fn stderr_tail_within(handle: thread::JoinHandle<String>, grace: Duration) -> Option<String> {
    let deadline = Instant::now() + grace;
    while !handle.is_finished() {
        if Instant::now() >= deadline {
            return None;
        }
        thread::sleep(Duration::from_millis(5));
    }
    handle.join().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::RemoteConfig;

    #[test]
    fn stderr_collector_keeps_the_tail_and_decodes_across_reads() {
        for (case, expected_len) in [("ascii", 16 * 1024), ("utf8", 16 * 1024 - 1)] {
            let mut command = std::process::Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--exact",
                    "session::remote::connect::tests::stderr_writer_child",
                    "--nocapture",
                ])
                .env("ROZI_STDERR_WRITER", case)
                .stdout(Stdio::null())
                .stderr(Stdio::piped());
            let mut child = command.spawn().unwrap();
            let collector = spawn_stderr_collector(child.stderr.take().unwrap());
            assert!(child.wait().unwrap().success());
            let tail = collector.join().unwrap();
            assert!(tail.ends_with("é終 diagnostic tail"), "{tail:?}");
            assert!(!tail.contains('�'));
            assert_eq!(tail.len(), expected_len);
            if case == "utf8" {
                assert!(tail.starts_with("é"));
            }
        }
    }

    #[test]
    fn stderr_writer_child() {
        use std::io::Write;
        let Ok(case) = std::env::var("ROZI_STDERR_WRITER") else {
            return;
        };
        let mut stderr = std::io::stderr().lock();
        if case == "utf8" {
            stderr.write_all("é".repeat(16 * 1024).as_bytes()).unwrap();
        } else {
            stderr.write_all(&vec![b'x'; 32 * 1024 - 1]).unwrap();
        }
        for byte in "é終 diagnostic tail".as_bytes() {
            stderr.write_all(&[*byte]).unwrap();
            stderr.flush().unwrap();
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn creating_a_remote_session_rejects_a_hostile_name_before_spawning_ssh() {
        let target = RemoteTarget::Alias("workbox".to_string());
        let config = RemoteConfig::default();
        for session in ["dev;touch /tmp/pwned", "dev\nnext", "dev\u{1b}[31m"] {
            let error = create_remote_detached_session(&target, session, true, None, &config)
                .expect_err("hostile session must be rejected before ssh");
            assert_eq!(error, "invalid session name");
            let error = kill_remote_session(&target, session, &config)
                .expect_err("hostile session must be rejected before ssh");
            assert_eq!(error, "invalid session name");
        }
    }

    #[cfg(unix)]
    #[test]
    fn session_command_child() {
        let Ok(case) = std::env::var("ROZI_SSH_CASE") else {
            return;
        };
        let target = RemoteTarget::Alias("fixture".into());
        let config = RemoteConfig {
            connection_timeout_secs: 1,
            ..RemoteConfig::default().unattended()
        };
        super::super::binary::remember(
            &target,
            &config,
            "rozi".into(),
            super::super::bootstrap::RemoteFamily::Posix,
        )
        .unwrap();
        if case == "hang" || case == "list_hang" {
            let started = Instant::now();
            let error = if case == "hang" {
                kill_remote_session(&target, "gone", &config).unwrap_err()
            } else {
                let source = crate::session::discovery::SessionSource::Remote(target.clone());
                crate::session::discovery::discover_sessions_from(&source, &config)
                    .unwrap_err()
                    .to_string()
            };
            assert!(error.contains("timed out"), "{error}");
            assert!(started.elapsed() < Duration::from_secs(10));
            let pid: i32 = std::fs::read_to_string(std::env::var_os("ROZI_SSH_PID").unwrap())
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            // This process spawned SSH: ECHILD proves it has already reaped it, ESRCH that it is gone.
            assert_eq!(
                unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) },
                -1
            );
            assert_eq!(
                std::io::Error::last_os_error().raw_os_error(),
                Some(libc::ECHILD)
            );
            assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
            assert_eq!(
                std::io::Error::last_os_error().raw_os_error(),
                Some(libc::ESRCH)
            );
            return;
        }
        let entry = crate::session::discovery::DiscoveredSession {
            name: "gone".into(),
            origin: Default::default(),
            ephemeral: false,
            host: Some("fixture".into()),
            remote_target: Some(target.clone()),
            status: crate::session::discovery::DiscoveredSessionStatus::Busy,
        };
        let killed = crate::ops::session::lifecycle::shutdown_discovered_session(&entry, &config);
        let path = super::super::binary::last_known(&target, &config);
        if case == "missing" {
            killed.expect("a session its host does not have is already killed");
            assert!(path.is_some(), "a reconnect still needs the path");
        } else {
            assert!(killed.is_err(), "an unreached host proves nothing");
            assert!(path.is_some(), "nor does it say the rozi there is gone");
        }
    }

    /// The host's own "not found" completes a kill, and an ssh failure does not. Both keep the
    /// remembered rozi path, which a reconnect to that host cannot look up again.
    #[cfg(unix)]
    #[test]
    fn killing_a_session_its_host_does_not_have_succeeds() {
        run_session_command_case("missing");
        run_session_command_case("unreached");
    }

    #[cfg(unix)]
    #[test]
    fn hung_ssh_is_killed_and_reaped() {
        run_session_command_case("hang");
    }

    #[cfg(unix)]
    #[test]
    fn hung_remote_session_list_is_killed_and_reaped() {
        run_session_command_case("list_hang");
    }

    #[cfg(unix)]
    fn run_session_command_case(case: &str) {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let ssh = root.path().join("ssh");
        let pid = root.path().join("pid");
        std::fs::write(
            &ssh,
            r#"#!/bin/sh
echo $$ > "$ROZI_SSH_PID"
case "$ROZI_SSH_CASE:$*" in
  "missing:"*) echo 'rozi: Session `gone` was not found.' >&2; exit 1 ;;
  "unreached:"*) echo 'ssh: connect to host fixture port 22: Connection timed out' >&2; exit 255 ;;
  "hang:"*"'sessions' 'kill'"* | "list_hang:"*"'sessions' 'list'"*) exec sleep 120 ;;
  *) exit 2 ;;
esac
"#,
        )
        .unwrap();
        std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o700)).unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "session::remote::connect::tests::session_command_child",
                "--nocapture",
            ])
            .env("ROZI_SSH_CASE", case)
            .env("ROZI_SSH_PID", &pid)
            .env("PATH", format!("{}:/usr/bin:/bin", root.path().display()))
            .output()
            .unwrap();
        assert!(
            output.status.success() && pid.exists(),
            "{case}: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn kill_remote_session_rejects_control_characters_in_configured_executable_before_ssh() {
        let target = RemoteTarget::Alias("workbox".to_string());
        let mut config = RemoteConfig::default();
        config.hosts.insert(
            "workbox".to_string(),
            crate::config::RemoteHostConfig {
                binary_path: Some("rozi\nnext".to_string()),
                ..crate::config::RemoteHostConfig::default()
            },
        );
        let error = kill_remote_session(&target, "dev", &config)
            .expect_err("control characters must be rejected before ssh");
        assert!(error.contains("control characters"), "{error}");
    }

    #[test]
    fn reconnect_budget_caps_ssh_connect_and_preamble_timeouts() {
        let config = RemoteConfig::default().unattended();
        assert_eq!(
            capped_connect_timeout_secs(&config, Duration::from_secs(120)),
            15
        );
        assert_eq!(
            capped_connect_timeout_secs(&config, Duration::from_secs(5)),
            3,
            "ssh gives up before the preamble wait does, so ssh says why"
        );
        assert_eq!(
            capped_preamble_timeout(&config, Duration::from_secs(120)),
            Duration::from_secs(17),
            "ssh gives up before the preamble wait does, so ssh says why"
        );
        assert_eq!(
            capped_preamble_timeout(&config, Duration::from_secs(5)),
            Duration::from_secs(5)
        );
        assert_eq!(
            capped_preamble_timeout(&config, Duration::ZERO),
            Duration::from_millis(1)
        );

        let interactive = RemoteConfig::default();
        let remaining = Duration::from_secs(120);
        assert_eq!(
            preamble_timeout_for(&interactive, true),
            Duration::from_secs(17) + INTERACTIVE_AUTH_ALLOWANCE
        );
        let requested = preamble_timeout_for(&interactive, true);
        assert_eq!(
            requested.min(remaining),
            remaining,
            "interactive auth allowance must not outrun the reconnect deadline"
        );
    }

    #[test]
    fn a_first_attach_that_may_not_install_reuses_the_binary_its_monitor_resolved() {
        let target = RemoteTarget::Alias("no-install-attach.invalid".into());
        let config = RemoteConfig::default().unattended();
        super::super::binary::remember(
            &target,
            &config,
            "/opt/rozi".into(),
            super::super::bootstrap::RemoteFamily::Posix,
        )
        .unwrap();
        let binary = resolve_attach_binary(&target, &config, None, None, false)
            .unwrap_or_else(|_| panic!("the remembered binary is reused"));
        assert_eq!(binary.path, "/opt/rozi");
        super::super::binary::invalidate(&target, &config);
    }

    #[test]
    fn a_deadline_without_a_reconnect_still_looks_for_the_binary() {
        // `rozi --remote <host> --session <name> agents ask` checks a capability under a short
        // deadline from a fresh process, whose cache is empty. It must probe the host, as an
        // unbudgeted lookup does, rather than refuse as a reconnect would.
        let target = RemoteTarget::Alias("deadline-only-probe.invalid".into());
        let config = RemoteConfig::default().unattended();
        super::super::binary::invalidate(&target, &config);
        let lookup = super::super::binary::resolve(&target, &config)
            .err()
            .map(|error| error.message);
        let message = |result: Result<_, RemoteConnectError>| match result {
            Err(RemoteConnectError::Message(message)) => Some(message),
            _ => None,
        };
        assert_eq!(
            message(resolve_attach_binary(
                &target,
                &config,
                Some(Duration::from_secs(5)),
                None,
                false,
            )),
            lookup
        );
        assert_eq!(
            message(resolve_attach_binary(
                &target,
                &config,
                Some(Duration::from_secs(5)),
                Some(u64::MAX),
                false,
            ))
            .as_deref(),
            Some("remote Rozi path is no longer known; reopen the host to probe it again")
        );
    }

    #[test]
    fn preamble_reader_enforces_one_deadline_across_poll_timeouts() {
        let (reader, writer) = std::io::pipe().unwrap();
        let piped =
            crate::platform::ipc::PipedConnection::from_reader_writer(std::io::sink(), reader);
        let mut connection = IpcConnection::from_piped(piped);
        let started = Instant::now();
        let error = DeadlineReader {
            inner: &mut connection,
            deadline: started + Duration::from_millis(30),
            cancel_epoch: None,
        }
        .read(&mut [0u8; 1])
        .expect_err("a silent pipe must hit the shared preamble deadline");
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_millis(500));
        drop(writer);
    }

    #[test]
    fn reconnect_failure_does_not_wait_for_an_inherited_stderr_pipe() {
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let handle = thread::spawn(move || {
            release_rx.recv().unwrap();
            "late stderr".to_string()
        });

        let started = Instant::now();
        assert_eq!(stderr_tail_within(handle, Duration::from_millis(50)), None);
        assert!(started.elapsed() < Duration::from_secs(1));
        release_tx.send(()).unwrap();

        // ssh's report arriving just after its stdout closed is still read.
        let late = thread::spawn(|| {
            thread::sleep(Duration::from_millis(30));
            "ssh: connect to host workbox port 22: Connection timed out".to_string()
        });
        assert!(
            stderr_tail_within(late, Duration::from_secs(2))
                .is_some_and(|tail| tail.contains("ssh: connect to host"))
        );
    }

    /// A relaunch asks each server to hold its place this long, so it has to cover a password typed
    /// twice - once to find rozi on the host, once to connect - wherever ssh can prompt.
    #[test]
    fn a_join_budget_allows_for_every_prompt_the_join_can_raise() {
        let config = RemoteConfig::default();
        let quiet = join_budget_for(&config, false);
        let prompting = join_budget_for(&config, true);
        assert_eq!(prompting, quiet + INTERACTIVE_AUTH_ALLOWANCE * 2);
        assert!(quiet >= preamble_timeout_for(&config, false) + ATTACH_HANDSHAKE_ALLOWANCE);
    }
}
