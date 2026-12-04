//! `--remote-serve <NAME>`: proxy between stdio and the local session endpoint.

use std::io::{self, Read, Write};
use std::thread;
use std::time::{Duration, Instant};

use crate::platform::ipc::IpcConnection;
use crate::platform::server_lifecycle;
use crate::session::server;

use super::preamble::{RemotePreamble, write_preamble};

/// Connect to the named local session, optionally autostarting it, emit a preamble, then pump
/// bytes. Recovery uses `autostart = false` so a missing original is reported without creating an
/// empty replacement.
///
/// When the session socket closes, this process exits so the local ssh client's stdout pipe sees
/// EOF (a blocked `stdin.read` on this side cannot otherwise notice). When stdin closes first,
/// the socket is dropped and the stdout pump joins normally.
pub fn run_remote_serve(name: &str, autostart: bool) -> io::Result<()> {
    let Some(address) = crate::session::naming::SessionAddress::parse(name) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid session name `{name}`"),
        ));
    };
    if address.is_shared() && autostart {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("cannot start another user's session `{name}`"),
        ));
    }

    let endpoint = server::attach_endpoint(name)?;
    let (mut socket, server_nonce) = if autostart {
        connect_or_autostart(name)?
    } else {
        match endpoint.connect() {
            Ok(socket) => (socket, None),
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                ) =>
            {
                let mut stdout = io::stdout().lock();
                write_preamble(&mut stdout, &RemotePreamble::missing())?;
                stdout.flush()?;
                return Ok(());
            }
            Err(err) => return Err(err),
        }
    };
    {
        let mut stdout = io::stdout().lock();
        write_preamble(
            &mut stdout,
            &RemotePreamble::current_with_nonce(server_nonce.is_some(), server_nonce),
        )?;
        stdout.flush()?;
    }

    let mut socket_reader = socket.try_clone()?;
    // Windows only, and only on the reader clone: a pending synchronous `ReadFile` on a duplicated
    // named-pipe handle holds up `WriteFile` on its sibling, so a blocking pump here would stall
    // the stdin->socket direction and the server would never see the client's `Attach`. Polling
    // keeps the duplex live, exactly as `session::client` does. It must not be set on `socket`
    // itself — `PIPE_NOWAIT` applies per handle and would break the blocking `write_all` below.
    // Unix sockets have no such coupling and stay blocking, so they never spin.
    #[cfg(windows)]
    let _ = socket_reader.set_nonblocking(true);
    let to_stdout = thread::spawn(move || -> io::Result<()> {
        let mut stdout = io::stdout();
        let mut buf = [0u8; 64 * 1024];
        loop {
            match socket_reader.read(&mut buf) {
                Ok(0) => {
                    let _ = stdout.flush();
                    // Session closed while stdin may still be blocked — exit so ssh tears down.
                    std::process::exit(0);
                }
                Ok(n) => {
                    stdout.write_all(&buf[..n])?;
                    stdout.flush()?;
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                // Only reachable on the non-blocking (Windows) path; see `set_nonblocking` above.
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(2));
                }
                Err(err) => {
                    eprintln!("rozi --remote-serve: socket read failed: {err}");
                    std::process::exit(1);
                }
            }
        }
    });

    let mut stdin = io::stdin().lock();
    let mut buf = [0u8; 64 * 1024];
    let stdin_result = (|| -> io::Result<()> {
        loop {
            match stdin.read(&mut buf) {
                Ok(0) => return Ok(()),
                Ok(n) => {
                    socket.write_all(&buf[..n])?;
                    socket.flush()?;
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(err),
            }
        }
    })();

    // Stdin closed first: the client (or ssh) is gone. Do *not* join the stdout pump — it holds a
    // `try_clone` of this same socket, so dropping our handle does not half-close the fd and the
    // pump would block in `read` forever. Returning here exits the process, which closes every
    // remaining fd and lets the session server see the disconnect.
    drop(socket);
    drop(to_stdout);
    stdin_result
}

pub(crate) fn connect_or_autostart(name: &str) -> io::Result<(IpcConnection, Option<String>)> {
    let endpoint = server::session_endpoint(name)?;
    if let Ok(stream) = endpoint.connect() {
        return Ok((stream, None));
    }

    let exe = crate::platform::paths::rozi_executable()?;
    let nonce = fresh_server_nonce();
    let mut child = server_lifecycle::spawn_detached_server(
        &exe,
        name,
        server_lifecycle::ServerStart {
            startup_nonce: Some(&nonce),
            ..Default::default()
        },
    )?;
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut last_err = None;
    while Instant::now() < deadline {
        match endpoint.connect() {
            Ok(stream) => {
                // Detached session server outlives this proxy; dropping the handle only reaps it.
                drop(child);
                return Ok((stream, Some(nonce)));
            }
            Err(err) => {
                last_err = Some(err);
                thread::sleep(Duration::from_millis(40));
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    Err(last_err.unwrap_or_else(|| {
        io::Error::new(
            io::ErrorKind::TimedOut,
            format!("timed out waiting for session `{name}` to start"),
        )
    }))
}

pub(crate) fn fresh_server_nonce() -> String {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes).expect("operating-system randomness unavailable");
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::server::ServerSettings;
    use std::thread;
    use std::time::Duration;

    /// Pins why [`run_remote_serve`] must not join its stdout pump after stdin EOF: a `try_clone`d
    /// sibling shares the same underlying socket, so dropping one handle does *not* deliver EOF to
    /// the other. Joining would block forever and leak the ssh child on every detach.
    #[cfg(unix)]
    #[test]
    fn dropping_one_handle_does_not_eof_a_try_cloned_sibling() {
        use crate::platform::ipc::IpcConnection;
        use std::io::Read;
        use std::os::unix::net::UnixStream;
        use std::sync::mpsc;

        let (ours, _peer) = UnixStream::pair().expect("socket pair");
        let socket = IpcConnection::from_unix(ours);
        let mut sibling = socket.try_clone().expect("try_clone");

        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let mut buf = [0u8; 64];
            let _ = tx.send(sibling.read(&mut buf));
        });

        // Mirrors the stdin-EOF path: drop our handle while the pump still holds its clone.
        drop(socket);
        assert!(
            rx.recv_timeout(Duration::from_millis(300)).is_err(),
            "dropping one handle must NOT wake a try_cloned sibling's read — \
             run_remote_serve therefore cannot join its stdout pump"
        );
    }

    #[test]
    fn live_endpoint_reports_server_started_false() {
        let name = format!("rserve-live-{}", std::process::id());
        let (listener, endpoint) = server::bind_session_socket(&name).expect("bind session socket");
        listener.set_nonblocking(true).unwrap();
        let session = name.clone();
        let thread = thread::spawn(move || {
            let mut server =
                server::SessionServer::new_named_with_settings(session, ServerSettings::default());
            let _ = server.run_listener(listener);
        });

        // Wait until the endpoint answers.
        let deadline = Instant::now() + Duration::from_secs(2);
        while endpoint.connect().is_err() {
            assert!(Instant::now() < deadline, "listener never became live");
            thread::sleep(Duration::from_millis(10));
        }

        let (_stream, nonce) = connect_or_autostart(&name).expect("connect existing");
        assert!(nonce.is_none());

        // Tear down: remove the socket so run_listener eventually stops accepting usefully,
        // then detach by dropping — the server thread may linger briefly.
        endpoint.remove_stale();
        drop(thread);
    }

    #[test]
    fn preamble_carries_the_ssh_connection_and_tolerates_a_proxy_without_one() {
        let mut buf = Vec::new();
        write_preamble(
            &mut buf,
            &RemotePreamble {
                ssh_connection: Some("10.0.0.2 5000 10.0.0.1 22".to_string()),
                ..RemotePreamble::current(false)
            },
        )
        .unwrap();
        let decoded = crate::session::remote::preamble::read_preamble(&mut &buf[..]).unwrap();
        assert_eq!(
            decoded.ssh_connection.as_deref(),
            Some("10.0.0.2 5000 10.0.0.1 22")
        );

        let mut older = serde_json::to_value(RemotePreamble::current(false)).unwrap();
        older.as_object_mut().unwrap().remove("ssh_connection");
        let decoded: RemotePreamble = serde_json::from_value(older).unwrap();
        assert_eq!(decoded.ssh_connection, None);
    }

    #[test]
    fn preamble_server_started_flag_round_trips_for_create_only() {
        let mut buf = Vec::new();
        write_preamble(
            &mut buf,
            &RemotePreamble::current_with_nonce(true, Some("proof".to_string())),
        )
        .unwrap();
        let decoded = crate::session::remote::preamble::read_preamble(&mut &buf[..]).unwrap();
        assert!(decoded.server_started);
        assert_eq!(decoded.server_nonce.as_deref(), Some("proof"));
        decoded.validate_for_client().unwrap();
    }

    #[test]
    fn generated_server_nonce_is_strong_hex() {
        let first = fresh_server_nonce();
        let second = fresh_server_nonce();
        assert_eq!(first.len(), 32);
        assert!(first.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert_ne!(first, second);
    }
}
