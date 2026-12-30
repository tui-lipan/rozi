use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::platform::ipc::IpcEndpoint;
use crate::platform::server_lifecycle::DetachedServer;
use crate::session::protocol::{self, ClientMessage, ServerMessage};

const READY_TIMEOUT: Duration = Duration::from_secs(5);
const READY_POLL_INTERVAL: Duration = Duration::from_millis(50);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_millis(500);
const MAX_STARTUP_REPORT_BYTES: u64 = 4096;

/// Start a new named session server and return once it answers, without leaving a client attached.
///
/// The server starts with no panes; the first `split` against it opens one. A name that is already
/// running is refused rather than joined. The spawned server carries a startup nonce, and success
/// means a server proved it holds that nonce in a completed attach handshake, so a server another
/// process started under the same name is never claimed, on any platform. Every failure after the
/// spawn stops the spawned server, so a reported failure never leaves a session behind.
pub(crate) fn create_detached_session(
    name: &str,
    resurrect: bool,
    cwd: Option<&std::path::Path>,
) -> io::Result<()> {
    start_detached_session(name, resurrect, true, cwd)
}

/// Start a detached server for `name`. `fresh` discards any snapshot left under the name;
/// otherwise the server restores it, as a session reopened from the picker does.
pub(crate) fn start_detached_session(
    name: &str,
    resurrect: bool,
    fresh: bool,
    cwd: Option<&std::path::Path>,
) -> io::Result<()> {
    if !crate::session::discovery::valid_session_name(name) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid session name",
        ));
    }
    let endpoint = super::session_endpoint(name)?;
    endpoint.validate_bind_path()?;
    if crate::session::discovery::discover_session(name)?.is_some() {
        return Err(already_running(name));
    }
    let exe = crate::platform::paths::rozi_executable()?;
    // An updated binary unlinks the one this process runs from; see `session::bootstrap`.
    if !exe.exists() {
        return Err(io::Error::other(
            "rozi was updated on disk; run the new binary to start sessions",
        ));
    }
    let nonce = crate::session::remote::fresh_server_nonce();
    let startup_report = StartupReport::create(&nonce)?;
    let child = crate::platform::server_lifecycle::spawn_detached_server(
        &exe,
        name,
        crate::platform::server_lifecycle::ServerStart {
            fresh,
            startup_nonce: Some(&nonce),
            no_resurrect: !resurrect,
            cwd,
        },
    )
    .map_err(|err| {
        io::Error::other(format!(
            "Could not start server for `{name}` ({}): {err}",
            exe.display()
        ))
    })?;
    let mut spawned = SpawnedServer(Some(child));
    let deadline = Instant::now() + READY_TIMEOUT;
    loop {
        match prove_ownership(&endpoint, name, &nonce) {
            Ok(Ownership::Ours(notifications)) => {
                spawned.keep();
                // The session is ready even if the caller's stderr has been closed.
                let _ = write_startup_notifications(&mut io::stderr().lock(), &notifications);
                return Ok(());
            }
            Ok(Ownership::Another) => return Err(already_running(name)),
            Ok(Ownership::Refused(message)) => {
                return Err(io::Error::other(format!("Session `{name}`: {message}")));
            }
            // Not listening yet, or still starting up and not answering in time.
            Err(_) => {}
        }
        if let Some(status) = spawned.try_wait()? {
            // The server words its refusal to stand alone.
            if let Some(reason) = startup_report.read() {
                return Err(io::Error::other(reason));
            }
            if !fresh
                && resurrect
                && let Some(reason) = super::unrestorable_snapshot(name)
            {
                return Err(super::unrestorable_snapshot_error(name, &reason));
            }
            return Err(io::Error::other(format!(
                "Session `{name}` server exited before it was ready ({status})"
            )));
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!(
                    "Session `{name}` did not start within {}s",
                    READY_TIMEOUT.as_secs()
                ),
            ));
        }
        std::thread::sleep(READY_POLL_INTERVAL);
    }
}

/// Stop a running named session and start it again with fresh panes, keeping its deployments, and
/// return once the new server answers. A session that is not running is refused, because
/// `sessions new` is what starts one.
///
/// A server from an incompatible build is the exception: it saves a final snapshot as it stops,
/// and the new server restores the session from it rather than starting it empty.
pub(crate) fn restart_named_session(name: &str, resurrect: bool) -> io::Result<()> {
    if !crate::session::discovery::valid_session_name(name) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid session name",
        ));
    }
    // Checked first, so this cannot stop a session that it then has no way to start again.
    if !crate::platform::paths::rozi_executable()?.exists() {
        return Err(io::Error::other(
            "rozi was updated on disk; run the new binary to restart sessions",
        ));
    }
    let Some(stopped) = super::stop_named_session_for_restart(name)? else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "Session `{name}` is not running. Start it with: rozi sessions new {name} --detach"
            ),
        ));
    };
    let restore = resurrect && stopped == super::StoppedForRestart::Incompatible;
    start_detached_session(name, resurrect, !restore, None)
}

/// Stop a running named session so it saves its snapshot, then start it on this binary and restore
/// that snapshot, keeping its deployments.
pub(crate) fn upgrade_named_session(name: &str) -> io::Result<()> {
    if !crate::session::discovery::valid_session_name(name) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid session name",
        ));
    }
    if !crate::platform::paths::rozi_executable()?.exists() {
        return Err(io::Error::other(
            "rozi was updated on disk; run the new binary to upgrade sessions",
        ));
    }
    if !super::stop_named_session_for_upgrade(name)? {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "Session `{name}` is not running. Start it with: rozi sessions new {name} --detach"
            ),
        ));
    }
    start_detached_session(name, true, false, None)
}

fn already_running(name: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!("Session `{name}` is already running"),
    )
}

enum Ownership {
    /// The server on the endpoint holds this nonce and has finished starting.
    Ours(Vec<crate::control::SessionNotification>),
    /// A different server owns the name.
    Another,
    /// The server answered but refused the handshake for another reason.
    Refused(String),
}

/// Attach read-only while presenting `nonce`, then detach at once. An I/O error means the server is
/// not reachable or not answering yet, and is worth retrying.
fn prove_ownership(endpoint: &IpcEndpoint, name: &str, nonce: &str) -> io::Result<Ownership> {
    let mut stream = endpoint.connect()?;
    stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    stream.set_write_timeout(Some(HANDSHAKE_TIMEOUT))?;
    protocol::write_frame(
        &mut stream,
        &protocol::attach_message_with_proof(
            name,
            crate::platform::user::current_user_label(),
            true,
            true,
            protocol::AttachProof::server_nonce(Some(nonce.to_string())),
        ),
    )?;
    match protocol::read_frame::<_, ServerMessage>(&mut stream)? {
        ServerMessage::Attached { .. } => {
            let notifications = read_startup_notifications(&mut stream)?;
            protocol::write_frame(&mut stream, &ClientMessage::Detach)?;
            let _ = stream.flush();
            Ok(Ownership::Ours(notifications))
        }
        ServerMessage::Error { code, .. } if code == "server-identity-mismatch" => {
            Ok(Ownership::Another)
        }
        ServerMessage::Error { message, .. } => Ok(Ownership::Refused(message)),
        other => Ok(Ownership::Refused(format!(
            "unexpected handshake reply: {other:?}"
        ))),
    }
}

/// Where a server started with `nonce` explains a failed start. The launcher creates the file
/// and removes it once the start is settled; a server writes to it only if it exists, so a
/// launcher that does not ask for a report never gets one left behind.
fn startup_report_path(nonce: &str) -> io::Result<PathBuf> {
    if nonce.is_empty() || !nonce.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid startup nonce",
        ));
    }
    Ok(crate::control::runtime_dir()?.join(format!("startup-{nonce}.err")))
}

struct StartupReport(PathBuf);

impl StartupReport {
    fn create(nonce: &str) -> io::Result<Self> {
        let path = startup_report_path(nonce)?;
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        Ok(Self(path))
    }

    fn read(&self) -> Option<String> {
        let mut bytes = Vec::new();
        std::fs::File::open(&self.0)
            .ok()?
            .take(MAX_STARTUP_REPORT_BYTES)
            .read_to_end(&mut bytes)
            .ok()?;
        let reason = String::from_utf8_lossy(&bytes);
        let reason = reason.trim();
        (!reason.is_empty()).then(|| reason.to_owned())
    }
}

impl Drop for StartupReport {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Write why a server started with `nonce` failed, when its launcher asked for a report.
pub(crate) fn report_startup_error(nonce: &str, message: &str) {
    let Ok(path) = startup_report_path(nonce) else {
        return;
    };
    // Never create the file: an unasked-for report would outlive the launcher.
    let Ok(mut report) = std::fs::OpenOptions::new().write(true).open(path) else {
        return;
    };
    let len = message.len().min(MAX_STARTUP_REPORT_BYTES as usize);
    let _ = report.write_all(&message.as_bytes()[..len]);
}

fn write_startup_notifications(
    stderr: &mut impl Write,
    notifications: &[crate::control::SessionNotification],
) -> io::Result<()> {
    for notice in notifications {
        writeln!(stderr, "rozi: {}", notice.message)?;
    }
    Ok(())
}

/// Attach queues retained notifications before SessionActions, even when either list is empty.
/// Consume that existing boundary before detaching so CLI startup can report recovery warnings
/// from the detached server without inheriting its stdio or changing the wire protocol.
fn read_startup_notifications(
    stream: &mut impl std::io::Read,
) -> io::Result<Vec<crate::control::SessionNotification>> {
    let mut notifications = Vec::new();
    loop {
        match protocol::read_frame::<_, ServerMessage>(stream)? {
            ServerMessage::SessionNotifications {
                notifications: retained,
                ..
            } => {
                notifications.extend(retained);
            }
            ServerMessage::SessionActions { .. } => return Ok(notifications),
            _ => {}
        }
    }
}

/// The spawned server until it has proved it is ready: dropped without [`Self::keep`], it is
/// killed and reaped, so no early return can leave a half-started session running.
struct SpawnedServer(Option<DetachedServer>);

impl SpawnedServer {
    fn keep(&mut self) {
        self.0 = None;
    }

    fn try_wait(&mut self) -> io::Result<Option<std::process::ExitStatus>> {
        match self.0.as_mut() {
            Some(child) => child.try_wait(),
            None => Ok(None),
        }
    }
}

impl Drop for SpawnedServer {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::session::server::{
        ServerSettings, SessionServer, bind_session_socket, shutdown_named_session,
    };

    #[test]
    fn startup_handshake_returns_recovery_warnings_to_the_invoking_process() {
        let name = format!("notice-{}", std::process::id());
        let (listener, endpoint) = bind_session_socket(&name).unwrap();
        let thread_name = name.clone();
        let thread_endpoint = endpoint.clone();
        let worker = std::thread::spawn(move || {
            crate::test_support::isolate_user_dirs();
            let mut server = SessionServer::new_named_with_settings(
                &thread_name,
                ServerSettings {
                    resurrect: true,
                    startup_nonce: Some("notice-test".into()),
                    ..Default::default()
                },
            );
            super::super::resurrect::write_empty_snapshot_for_test(&thread_name);
            std::fs::write(
                server.snapshot_path().unwrap().join("layout.json"),
                b"broken",
            )
            .unwrap();
            assert_eq!(server.restore().unwrap(), 0);
            server.endpoint = Some(thread_endpoint);
            server.run_listener(listener)
        });
        let ownership = prove_ownership(&endpoint, &name, "notice-test");
        shutdown_named_session(&name).unwrap();
        worker.join().unwrap().unwrap();
        let Ownership::Ours(notifications) = ownership.unwrap() else {
            panic!("startup was not acknowledged")
        };
        assert_eq!(notifications.len(), 1);
        let mut stderr = Vec::new();
        write_startup_notifications(&mut stderr, &notifications).unwrap();
        let stderr = String::from_utf8(stderr).unwrap();
        assert!(
            stderr.contains("rozi: Saved layout could not be read"),
            "{stderr}"
        );
    }
}
