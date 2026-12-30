use std::fs;
use std::io::{self, Write};
use std::time::{Duration, Instant};

use crate::platform::ipc::{IpcConnection, IpcEndpoint};
use crate::session::protocol::{self, ClientMessage, ServerMessage};

const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(1);
const RETIRE_WAIT_TIMEOUT: Duration = Duration::from_secs(5);
const SNAPSHOT_WAIT: Duration = super::resurrect::SNAPSHOT_SHUTDOWN_GRACE
    .saturating_mul(2)
    .saturating_add(Duration::from_secs(1));
const RETIRE_POLL_INTERVAL: Duration = Duration::from_millis(20);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Retirement {
    Retired,
    Recreated,
    TimedOut,
}

/// What stopping the server is for, which decides what stays under the session's name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ending {
    /// Delete the session: its snapshot and deployments go too.
    Delete,
    /// Something starts under this name next. Its deployments stay, and a server stopped any way
    /// but the protocol leaves a snapshot for that start to discard, or to restore when the server
    /// was [incompatible](StoppedForRestart::Incompatible).
    Restart,
    /// Restart the session on this build from its own final snapshot, keeping its deployments.
    ///
    /// Legacy servers leave that snapshot only when stopped by signal.
    Upgrade,
}

impl Ending {
    fn message(self) -> ClientMessage {
        match self {
            Self::Delete => ClientMessage::Shutdown,
            Self::Restart => ClientMessage::ShutdownForRestart,
            Self::Upgrade => ClientMessage::ShutdownForUpgrade,
        }
    }

    /// Discard the snapshot and deployments if this ending deletes them. Forgetting them is what
    /// makes this a deletion, so a restart leaves both alone.
    fn forget_session(self, name: &str) -> Option<io::Error> {
        match self {
            Self::Delete => super::delete_snapshot(name).err(),
            Self::Restart | Self::Upgrade => None,
        }
    }
}

#[derive(Debug)]
enum EndpointProbe {
    Retired,
    Live,
    LivePeerUnknown,
    Busy,
    Recreated,
}

/// Stop one local named-session server through the authenticated protocol first.
///
/// A failed attach or shutdown write may leave an older or wedged local server behind. The peer pid
/// is captured before the handshake so the platform lifecycle fallback can reap that server without
/// ever targeting an SSH transport. A successful protocol stop lets the server retire its own
/// endpoint; the client never unlinks a live endpoint after that path.
pub(crate) fn shutdown_named_session(name: &str) -> io::Result<()> {
    shutdown_named_session_if_present(name).map(|_| ())
}

/// Stop a named session and report whether a live endpoint, stale endpoint, or snapshot existed.
///
/// The CLI uses the result to distinguish a successful cleanup from a missing name. Other callers
/// retain idempotent shutdown through [`shutdown_named_session`].
pub(crate) fn shutdown_named_session_if_present(name: &str) -> io::Result<bool> {
    let endpoint = super::session_endpoint(name)?;
    let endpoint_exists = path_entry_exists(endpoint.path())?;
    let snapshot_exists = super::list_snapshot_names_by_recency()
        .iter()
        .any(|snapshot| snapshot == name);
    if !endpoint_exists && !snapshot_exists {
        return Ok(false);
    }

    shutdown_existing_named_session(&endpoint, name, Ending::Delete, None)?;
    Ok(true)
}

/// How a server stopped for a restart went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StoppedForRestart {
    /// It stopped through the protocol, or was already gone.
    Stopped,
    /// It refused this build's protocol version, so it was stopped by its process instead.
    ///
    /// That stop is a stop signal on Unix, which a server of any version answers by saving a final
    /// snapshot it keeps; it is killed only once its own snapshot grace has passed, leaving the
    /// newest periodic snapshot. On Windows it is a forced termination, and the newest periodic
    /// snapshot is what remains. Either way the snapshot belongs to the session's own server, so a restart
    /// can restore it rather than start the session empty.
    Incompatible,
}

/// Stop a named session's server so it can start again under the same name, keeping its
/// deployments. Reports whether a server was there to stop, and how it stopped.
///
/// A server this build cannot talk to, such as one left running across an update, is stopped by
/// its process instead, the same fallback a kill uses.
pub(crate) fn stop_named_session_for_restart(name: &str) -> io::Result<Option<StoppedForRestart>> {
    let endpoint = super::session_endpoint(name)?;
    if !path_entry_exists(endpoint.path())? {
        return Ok(None);
    }
    shutdown_existing_named_session(&endpoint, name, Ending::Restart, None).map(Some)
}

/// Stop a named session's server by signal so it saves its snapshot before exiting, keeping both
/// its snapshot and its deployments for the replacement server to restore.
///
/// A session on a newer release is refused, whether it answers this build or turns it away as
/// incompatible: replacing it would downgrade it, and this build may not read its snapshot.
pub(crate) fn stop_named_session_for_upgrade(name: &str) -> io::Result<bool> {
    let endpoint = super::session_endpoint(name)?;
    if !path_entry_exists(endpoint.path())? {
        return Ok(false);
    }
    let (release, checked_server) = crate::session::discovery::session_release_and_server(name);
    // A name with no server behind it has nothing to stop. Its stale endpoint is replaced when the
    // session starts again, and that start fails if a server has taken the name in the meantime,
    // so no server is stopped that was not checked.
    if release == crate::session::discovery::SessionRelease::NotRunning {
        return Ok(true);
    }
    match release.upgrade_disposition() {
        crate::session::discovery::UpgradeDisposition::Replace => {}
        crate::session::discovery::UpgradeDisposition::RefuseNewer(newer) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "Session `{name}` runs rozi {newer}, newer than this rozi {}. Upgrade it with \
                     rozi {newer} or newer instead.",
                    env!("CARGO_PKG_VERSION")
                ),
            ));
        }
        crate::session::discovery::UpgradeDisposition::RefuseUnverified => {
            return Err(io::Error::other(format!(
                "Session `{name}` did not say which rozi it runs, so it was not stopped. Try again \
                 once it answers."
            )));
        }
    }
    // Stop only the server that was just checked. Another one may have taken the name since.
    shutdown_existing_named_session(&endpoint, name, Ending::Upgrade, checked_server).map(|_| true)
}

/// Whether a refused shutdown handshake was a protocol-version refusal.
#[derive(Debug)]
struct GracefulFailure {
    error: io::Error,
    incompatible: bool,
}

impl From<io::Error> for GracefulFailure {
    fn from(error: io::Error) -> Self {
        Self {
            error,
            incompatible: false,
        }
    }
}

/// `expected_server`, when given, is the process the caller already checked: a different server
/// behind the endpoint is left alone and the stop fails.
fn shutdown_existing_named_session(
    endpoint: &IpcEndpoint,
    name: &str,
    ending: Ending,
    expected_server: Option<u32>,
) -> io::Result<StoppedForRestart> {
    let mut stream = match endpoint.connect() {
        Ok(stream) => stream,
        Err(connect_error) => {
            return handle_connect_failure(endpoint, name, connect_error, ending)
                .map(|()| StoppedForRestart::Stopped);
        }
    };

    let server_pid = stream.peer_pid();
    if let Some(expected) = expected_server
        && server_pid != Some(expected)
    {
        return Err(io::Error::other(format!(
            "Session `{name}` was replaced by another server while it was being checked; nothing \
             was stopped. Run the command again."
        )));
    }
    let graceful = (|| -> Result<(), GracefulFailure> {
        stream.set_read_timeout(Some(SHUTDOWN_TIMEOUT))?;
        stream.set_write_timeout(Some(SHUTDOWN_TIMEOUT))?;
        graceful_shutdown(&mut stream, name, &ending.message())
    })();

    let graceful_error = match graceful {
        Ok(()) => {
            // Keep the authenticated connection open until the server retires so Shutdown remains
            // associated with a live attached client throughout delivery. Dropping immediately
            // makes the final control frame race the peer-EOF teardown under load.
            let timeout = if ending == Ending::Upgrade {
                SNAPSHOT_WAIT
            } else {
                RETIRE_WAIT_TIMEOUT
            };
            let retirement = wait_for_retirement(endpoint, server_pid, timeout)?;
            drop(stream);
            return match retirement {
                // The server deletes its own state before retiring. A second deletion here
                // could remove a replacement's state; doing it before retirement races the
                // server's directory deletion on Windows.
                Retirement::Retired => Ok(StoppedForRestart::Stopped),
                Retirement::Recreated => Err(recreated_server_error(name)),
                Retirement::TimedOut => Err(retirement_timeout_error(name)),
            };
        }
        Err(failure) => failure,
    };
    drop(stream);
    let stopped = if graceful_error.incompatible {
        StoppedForRestart::Incompatible
    } else {
        StoppedForRestart::Stopped
    };
    let graceful_error = graceful_error.error;

    let Some(server_pid) = server_pid else {
        // Without a local peer pid there is no safe forced-termination path. Do not unlink a live
        // endpoint or pretend an incompatible live server was stopped.
        return match probe_endpoint(endpoint, None)? {
            EndpointProbe::Retired => {
                cleanup_stale_session(endpoint, name, ending).map(|()| StoppedForRestart::Stopped)
            }
            EndpointProbe::Live | EndpointProbe::LivePeerUnknown | EndpointProbe::Busy => {
                Err(io::Error::other(format!(
                    "could not shut down session {name:?}: {graceful_error}; peer pid unavailable"
                )))
            }
            EndpointProbe::Recreated => Err(recreated_server_error(name)),
        };
    };

    // The protocol failed, so the captured local pid is the only permitted fallback. Re-probe the
    // endpoint immediately before termination and require the same peer pid; a different peer (or
    // an endpoint that cannot report its peer) must be left completely alone.
    match probe_endpoint(endpoint, Some(server_pid))? {
        // An incompatible server is still healthy and answers the stop signal by saving a final
        // snapshot, which the restart then restores. Its shutdown first finishes a save already in
        // flight and then the final one, each within the snapshot grace, so allow both and a
        // margin to exit before killing it.
        EndpointProbe::Live => {
            let grace = if stopped == StoppedForRestart::Incompatible || ending == Ending::Upgrade {
                SNAPSHOT_WAIT
            } else {
                Duration::from_millis(1500)
            };
            crate::platform::server_lifecycle::terminate_named_server_after(
                server_pid, grace, endpoint,
            );
        }
        EndpointProbe::Retired => {
            return cleanup_stale_session(endpoint, name, ending)
                .map(|()| StoppedForRestart::Stopped);
        }
        EndpointProbe::Recreated => return Err(recreated_server_error(name)),
        EndpointProbe::LivePeerUnknown | EndpointProbe::Busy => {
            return Err(io::Error::other(format!(
                "could not shut down session {name:?}: could not verify the captured peer pid"
            )));
        }
    }
    match wait_for_retirement(endpoint, Some(server_pid), RETIRE_WAIT_TIMEOUT)? {
        Retirement::Retired => cleanup_stale_session(endpoint, name, ending).map(|()| stopped),
        Retirement::Recreated => Err(recreated_server_error(name)),
        Retirement::TimedOut => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            format!(
                "could not shut down session {name:?}: forced termination did not retire the old endpoint"
            ),
        )),
    }
}

fn path_entry_exists(path: &std::path::Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn handle_connect_failure(
    endpoint: &IpcEndpoint,
    name: &str,
    connect_error: io::Error,
    ending: Ending,
) -> io::Result<()> {
    match probe_endpoint(endpoint, None)? {
        EndpointProbe::Retired => cleanup_stale_session(endpoint, name, ending),
        EndpointProbe::Live | EndpointProbe::LivePeerUnknown | EndpointProbe::Busy => {
            Err(io::Error::new(
                connect_error.kind(),
                format!(
                    "could not connect to session {name:?}: endpoint is live or busy: {connect_error}"
                ),
            ))
        }
        EndpointProbe::Recreated => Err(recreated_server_error(name)),
    }
}

fn cleanup_stale_session(endpoint: &IpcEndpoint, name: &str, ending: Ending) -> io::Result<()> {
    // Bind the endpoint before deleting any snapshot. This claims the stale name while the old
    // server is gone; a replacement that appeared in the meantime makes the bind fail instead of
    // letting a later unlink remove its endpoint. Keep the claim alive while removing the registry
    // entry: Unix listeners remain valid after unlink, and Windows keeps the named pipe alive until
    // the claim is dropped.
    let _claim = endpoint.bind().map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("could not claim stale endpoint for session {name:?}: {error}"),
        )
    })?;
    let snapshot_error = ending.forget_session(name);
    endpoint.remove_stale();
    snapshot_error.map_or(Ok(()), Err)
}

fn wait_for_retirement(
    endpoint: &IpcEndpoint,
    old_pid: Option<u32>,
    timeout: Duration,
) -> io::Result<Retirement> {
    let deadline = Instant::now() + timeout;
    loop {
        match probe_endpoint(endpoint, old_pid)? {
            EndpointProbe::Retired => return Ok(Retirement::Retired),
            EndpointProbe::Recreated => return Ok(Retirement::Recreated),
            EndpointProbe::Live | EndpointProbe::LivePeerUnknown | EndpointProbe::Busy => {
                let now = Instant::now();
                if now >= deadline {
                    return Ok(Retirement::TimedOut);
                }
                let remaining = deadline.saturating_duration_since(now);
                std::thread::sleep(RETIRE_POLL_INTERVAL.min(remaining));
            }
        }
    }
}

fn probe_endpoint(endpoint: &IpcEndpoint, old_pid: Option<u32>) -> io::Result<EndpointProbe> {
    match endpoint.connect() {
        Ok(stream) => {
            let peer_pid = stream.peer_pid();
            match old_pid {
                Some(old_pid) => match peer_pid {
                    Some(peer_pid) if peer_pid != old_pid => Ok(EndpointProbe::Recreated),
                    Some(_) => Ok(EndpointProbe::Live),
                    None => Ok(EndpointProbe::LivePeerUnknown),
                },
                None => Ok(EndpointProbe::Live),
            }
        }
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(EndpointProbe::Busy),
        Err(_error) if endpoint.is_live() => Ok(EndpointProbe::Busy),
        Err(error) if is_stale_connection_error(error.kind()) => Ok(EndpointProbe::Retired),
        Err(error) => Err(error),
    }
}

fn is_stale_connection_error(kind: io::ErrorKind) -> bool {
    matches!(
        kind,
        io::ErrorKind::NotFound
            | io::ErrorKind::ConnectionRefused
            | io::ErrorKind::AddrNotAvailable
    )
}

fn recreated_server_error(name: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!("session {name:?} was recreated while the old server was shutting down"),
    )
}

fn retirement_timeout_error(name: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        format!("timed out waiting for session {name:?} server endpoint to retire"),
    )
}

fn graceful_shutdown(
    stream: &mut IpcConnection,
    name: &str,
    message: &ClientMessage,
) -> Result<(), GracefulFailure> {
    protocol::write_frame(
        stream,
        &protocol::attach_message(
            name,
            crate::platform::user::current_user_label(),
            false,
            true,
        ),
    )?;
    match protocol::read_frame::<_, ServerMessage>(stream)? {
        ServerMessage::Attached { capabilities, .. } => {
            if let Some(required) = message.required_capability()
                && !protocol::Capabilities::negotiated(capabilities.as_ref()).supports(required)
            {
                // Older servers only save the final snapshot when stopped by signal.
                return Err(GracefulFailure {
                    error: io::Error::other("server cannot save a snapshot on protocol shutdown"),
                    incompatible: true,
                });
            }
            protocol::write_frame(stream, message)?;
            Ok(stream.flush()?)
        }
        other => Err(GracefulFailure {
            incompatible: matches!(
                &other,
                ServerMessage::Error { code, .. } if code == protocol::PROTOCOL_MISMATCH_ERROR_CODE
            ),
            error: io::Error::new(
                io::ErrorKind::InvalidData,
                format!("server refused shutdown handshake: {other:?}"),
            ),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::ipc::PipedConnection;

    /// An upgrade checks a session's server and then stops it over a second connection. When a
    /// different server answers that second connection, the one that was checked is gone and the
    /// replacement - possibly a newer release - must be left running, untouched.
    #[cfg(unix)]
    #[test]
    fn an_upgrade_never_stops_a_server_it_did_not_check() {
        use std::io::Read;
        let dir = tempfile::Builder::new()
            .prefix("rz")
            .tempdir_in("/tmp")
            .unwrap();
        let endpoint = IpcEndpoint::at_path(dir.path().join("s.sock"));
        let bound = endpoint
            .bind()
            .expect("bind the replacement server's endpoint");
        // The server behind the endpoint is this test process; the checked one was another.
        let replacement = std::process::id();
        let checked = replacement.wrapping_add(1);
        let server = std::thread::spawn(move || {
            let mut conn = bound.listener().accept().expect("accept");
            // macOS refuses the option, with EINVAL, once the peer has already hung up - which is
            // what a refusing client does.
            let _ = conn.set_read_timeout(Some(Duration::from_secs(2)));
            let mut received = Vec::new();
            let _ = conn.read_to_end(&mut received);
            received
        });

        let err = shutdown_existing_named_session(&endpoint, "dev", Ending::Upgrade, Some(checked))
            .expect_err("a server other than the checked one is refused");

        assert!(err.to_string().contains("replaced"), "{err}");
        assert!(
            server.join().expect("server thread").is_empty(),
            "nothing is sent to the replacement"
        );
        assert!(endpoint.path().exists(), "its endpoint is left in place");
    }

    /// Run the shutdown handshake against a scripted server that answers the attach with `reply`.
    fn handshake_against(reply: ServerMessage) -> Result<(), GracefulFailure> {
        let (server_reader, client_writer) = std::io::pipe().expect("client->server pipe");
        let (client_reader, server_writer) = std::io::pipe().expect("server->client pipe");
        let server = std::thread::spawn(move || {
            let mut conn = PipedConnection::from_reader_writer(server_writer, server_reader);
            let attach: ClientMessage = protocol::read_frame(&mut conn).expect("read attach");
            assert!(matches!(attach, ClientMessage::Attach { .. }), "{attach:?}");
            protocol::write_frame(&mut conn, &reply).expect("reply");
        });
        let mut client = IpcConnection::from_piped(PipedConnection::from_reader_writer(
            client_writer,
            client_reader,
        ));
        let result = graceful_shutdown(&mut client, "skew", &ClientMessage::ShutdownForRestart);
        server.join().expect("scripted server");
        result
    }

    /// A restart restores the session only when its server refused this build's protocol, the one
    /// case where the fallback stop leaves a snapshot that is the session's work rather than debris.
    #[test]
    fn only_a_protocol_refusal_marks_a_server_incompatible() {
        let refusal = handshake_against(ServerMessage::Error {
            code: protocol::PROTOCOL_MISMATCH_ERROR_CODE.to_string(),
            message: "server supports 41-41".to_string(),
            peer: None,
        })
        .expect_err("a refused handshake cannot shut the server down");
        assert!(refusal.incompatible, "{:?}", refusal.error);

        let other = handshake_against(ServerMessage::Error {
            code: "auth".to_string(),
            message: "refused".to_string(),
            peer: None,
        })
        .expect_err("a refused handshake cannot shut the server down");
        assert!(!other.incompatible, "{:?}", other.error);
    }
}
