//! Unix-domain-socket IPC backend (cross-platform plan Phase 5).
//!
//! Preserves Unix sockets and the current private-directory protections
//! ([`super::super::fs_security`]) on Linux and macOS. Peer identification uses `SO_PEERCRED` on
//! Linux and `LOCAL_PEERPID` on macOS - both return the connecting process's pid directly, which is
//! all any call site in this codebase needs today (the orphaned-server `SIGTERM` fallback in
//! `ops/session.rs`). Every endpoint still requires the full protocol attach handshake to do
//! anything; `peer_pid` is a liveness/reaping aid, not an authorization check, matching the plan's
//! "every endpoint must complete the authenticated protocol handshake" rule for the Windows backend
//! - the same principle applies here even though Unix has no discovery-registry step to distrust.

use std::io::{self, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The longest path a Unix-domain socket can be bound at, terminator excluded.
///
/// `sockaddr_un.sun_path` is a fixed array the kernel copies the path into, NUL included: 104 bytes
/// on Apple platforms and NetBSD, and 108 on Linux. Nothing reports this as a limit until a bind fails, and
/// a bind that fails on a path length reads like a permissions or a "server did not start" problem.
/// So it is stated once, here, and everything that has to leave room for an endpoint measures
/// against it - see [`crate::platform::paths::fallback_runtime_dir_path`].
pub const MAX_ENDPOINT_PATH_LEN: usize = if cfg!(any(target_vendor = "apple", target_os = "netbsd"))
{
    103
} else {
    107
};

/// A Unix-domain-socket endpoint: a path in the filesystem namespace. Naming conventions for
/// control and session endpoints live in [`super::EndpointRegistry`]; this type only knows how to
/// bind/connect once a path has been decided.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IpcEndpoint {
    path: PathBuf,
}

impl IpcEndpoint {
    pub fn at_path(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Check the platform's socket path length before spawning a server or binding.
    pub fn validate_bind_path(&self) -> io::Result<()> {
        let len = self.path.as_os_str().len();
        if len > MAX_ENDPOINT_PATH_LEN {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "socket path is {len} bytes. The limit is {MAX_ENDPOINT_PATH_LEN} bytes. Use a shorter runtime directory"
                ),
            ));
        }
        Ok(())
    }

    /// Bind a listener at this endpoint. A stale socket file left behind by a crashed process (no
    /// live listener answers it) is replaced; a live one causes a normal `AddrInUse` bind error.
    pub fn bind(&self) -> io::Result<BoundEndpoint> {
        self.bind_with_mode(0o600)
    }

    /// Bind a listener that accounts other than the owner may connect to.
    ///
    /// The socket's file mode admits everyone; what a peer may do is decided from
    /// [`IpcConnection::peer_user`] after it connects. Only ever bound inside
    /// [`crate::platform::paths::ensure_own_shared_dir`].
    pub fn bind_shared(&self) -> io::Result<BoundEndpoint> {
        self.bind_with_mode(0o666)
    }

    fn bind_with_mode(&self, mode: u32) -> io::Result<BoundEndpoint> {
        use std::os::unix::fs::PermissionsExt;

        self.validate_bind_path()?;
        if self.path.exists() && !self.is_live() {
            let _ = std::fs::remove_file(&self.path);
        }
        let listener = UnixListener::bind(&self.path)?;
        if let Err(err) =
            std::fs::set_permissions(&self.path, std::fs::Permissions::from_mode(mode))
        {
            let _ = std::fs::remove_file(&self.path);
            return Err(err);
        }
        Ok(BoundEndpoint {
            listener: IpcListener(listener),
            endpoint: self.clone(),
        })
    }

    pub fn connect(&self) -> io::Result<IpcConnection> {
        Ok(IpcConnection::Local(UnixStream::connect(&self.path)?))
    }

    /// Whether some listener currently answers at this endpoint. Used to decide whether a socket
    /// file with no live listener behind it may be safely unlinked and replaced.
    pub fn is_live(&self) -> bool {
        UnixStream::connect(&self.path).is_ok()
    }

    /// Drop this endpoint's on-disk trace so a dead server stops being discoverable, without
    /// waiting for the (possibly never-arriving) teardown of the server that created it.
    ///
    /// Unlinking the socket file is *all* an endpoint is on Unix; the abstraction exists so the
    /// Windows backend - where the discoverable artifact and the transport are separate things -
    /// can retire the right one without the caller knowing the difference.
    pub fn remove_stale(&self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// A successfully bound endpoint: the listener plus the endpoint it is bound to, so a caller can
/// still unlink/rename/inspect the underlying path without re-deriving it.
pub struct BoundEndpoint {
    listener: IpcListener,
    endpoint: IpcEndpoint,
}

impl BoundEndpoint {
    pub fn listener(&self) -> &IpcListener {
        &self.listener
    }

    pub fn into_listener(self) -> IpcListener {
        self.listener
    }

    pub fn endpoint(&self) -> &IpcEndpoint {
        &self.endpoint
    }

    pub fn path(&self) -> &Path {
        self.endpoint.path()
    }
}

pub struct IpcListener(UnixListener);

impl IpcListener {
    pub fn set_nonblocking(&self, nonblocking: bool) -> io::Result<()> {
        self.0.set_nonblocking(nonblocking)
    }

    /// Accept one pending connection. Returns `WouldBlock` immediately when non-blocking and no
    /// connection is pending - callers loop this the same way they looped `UnixListener::accept`.
    /// The connection itself always starts blocking: macOS and the BSDs hand it the listener's
    /// non-blocking mode, Linux does not.
    pub fn accept(&self) -> io::Result<IpcConnection> {
        let (stream, _addr) = self.0.accept()?;
        stream.set_nonblocking(false)?;
        Ok(IpcConnection::Local(stream))
    }

    pub(super) fn raw_fd(&self) -> std::os::fd::RawFd {
        use std::os::fd::AsRawFd;
        self.0.as_raw_fd()
    }
}

pub enum IpcConnection {
    Local(UnixStream),
    Piped(super::piped::PipedConnection),
}

impl IpcConnection {
    pub fn connect(endpoint: &IpcEndpoint) -> io::Result<Self> {
        endpoint.connect()
    }

    /// Wrap an already-connected stream (e.g. one half of `UnixStream::pair()` in tests, or a
    /// freshly `accept`ed connection handled outside [`IpcListener::accept`]).
    pub fn from_unix(stream: UnixStream) -> Self {
        Self::Local(stream)
    }

    /// Wrap a pipe-backed duplex (remote SSH attach / tests).
    pub fn from_piped(piped: super::piped::PipedConnection) -> Self {
        Self::Piped(piped)
    }

    pub fn try_clone(&self) -> io::Result<Self> {
        match self {
            Self::Local(stream) => Ok(Self::Local(stream.try_clone()?)),
            Self::Piped(piped) => Ok(Self::Piped(piped.try_clone()?)),
        }
    }

    pub fn set_nonblocking(&self, nonblocking: bool) -> io::Result<()> {
        match self {
            Self::Local(stream) => stream.set_nonblocking(nonblocking),
            Self::Piped(piped) => piped.set_nonblocking(nonblocking),
        }
    }

    pub fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        match self {
            Self::Local(stream) => stream.set_read_timeout(timeout),
            Self::Piped(piped) => piped.set_read_timeout(timeout),
        }
    }

    pub fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        match self {
            Self::Local(stream) => stream.set_write_timeout(timeout),
            // Documented no-op for pipes — see [`super::piped`].
            Self::Piped(piped) => piped.set_write_timeout(timeout),
        }
    }

    /// Peer (connecting process) pid, if the platform can report one. `SO_PEERCRED` on Linux,
    /// `LOCAL_PEERPID` on macOS. Always `None` for [`Self::Piped`] (remote/proxy). Best-effort:
    /// `None` on any failure, never panics. A liveness/reaping aid, not an authorization check.
    pub fn peer_pid(&self) -> Option<u32> {
        match self {
            Self::Local(stream) => peer_pid(stream),
            Self::Piped(piped) => piped.peer_pid(),
        }
    }

    /// The account the connecting process runs as, read from the kernel. `None` for
    /// [`Self::Piped`] and on any failure, which callers treat as an unidentified peer.
    pub fn peer_user(&self) -> Option<crate::platform::user::UserId> {
        match self {
            Self::Local(stream) => peer_user(stream),
            Self::Piped(_) => None,
        }
    }

    pub fn shutdown(&self, how: std::net::Shutdown) -> io::Result<()> {
        match self {
            Self::Local(stream) => match stream.shutdown(how) {
                // Darwin stops SHUT_RDWR at the already-closed read half. The
                // peer still needs EOF even when another clone holds the socket.
                Err(err)
                    if how == std::net::Shutdown::Both
                        && err.kind() == io::ErrorKind::NotConnected =>
                {
                    stream.shutdown(std::net::Shutdown::Write)
                }
                result => result,
            },
            Self::Piped(piped) => piped.shutdown(),
        }
    }

    /// Stop writing, so the peer reads end of file once it has read everything written before.
    pub fn finish_writes(&self) -> io::Result<()> {
        self.shutdown(std::net::Shutdown::Write)
    }
}

impl Read for IpcConnection {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Local(stream) => stream.read(buf),
            Self::Piped(piped) => piped.read(buf),
        }
    }
}

impl Write for IpcConnection {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Local(stream) => stream.write(buf),
            Self::Piped(piped) => piped.write(buf),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Local(stream) => stream.flush(),
            Self::Piped(piped) => piped.flush(),
        }
    }
}

#[cfg(target_os = "linux")]
fn peer_pid(stream: &UnixStream) -> Option<u32> {
    use std::os::fd::AsRawFd;
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let ret = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast::<libc::c_void>(),
            &mut len,
        )
    };
    (ret == 0 && cred.pid > 0).then_some(cred.pid as u32)
}

#[cfg(target_os = "macos")]
fn peer_pid(stream: &UnixStream) -> Option<u32> {
    use std::os::fd::AsRawFd;
    let mut pid: libc::pid_t = 0;
    let mut len = std::mem::size_of::<libc::pid_t>() as libc::socklen_t;
    let ret = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_LOCAL,
            libc::LOCAL_PEERPID,
            (&mut pid as *mut libc::pid_t).cast::<libc::c_void>(),
            &mut len,
        )
    };
    (ret == 0 && pid > 0).then_some(pid as u32)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn peer_pid(_stream: &UnixStream) -> Option<u32> {
    None
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn peer_user(stream: &UnixStream) -> Option<crate::platform::user::UserId> {
    use std::os::fd::AsRawFd;
    let mut cred = libc::ucred {
        pid: 0,
        uid: libc::uid_t::MAX,
        gid: libc::gid_t::MAX,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let ret = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast::<libc::c_void>(),
            &mut len,
        )
    };
    #[allow(clippy::unnecessary_cast)]
    let uid = cred.uid as u32;
    (ret == 0 && len as usize == std::mem::size_of::<libc::ucred>() && cred.uid != libc::uid_t::MAX)
        .then_some(crate::platform::user::UserId::from_raw(uid))
}

#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly",
))]
fn peer_user(stream: &UnixStream) -> Option<crate::platform::user::UserId> {
    use std::os::fd::AsRawFd;
    let mut euid: libc::uid_t = libc::uid_t::MAX;
    let mut egid: libc::gid_t = libc::gid_t::MAX;
    let ret = unsafe { libc::getpeereid(stream.as_raw_fd(), &mut euid, &mut egid) };
    #[allow(clippy::unnecessary_cast)]
    let uid = euid as u32;
    (ret == 0 && euid != libc::uid_t::MAX).then_some(crate::platform::user::UserId::from_raw(uid))
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly",
)))]
fn peer_user(_stream: &UnixStream) -> Option<crate::platform::user::UserId> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_endpoint(name: &str) -> IpcEndpoint {
        IpcEndpoint::at_path(std::env::temp_dir().join(format!(
            "rozi-ipc-unix-test-{name}-{}.sock",
            std::process::id()
        )))
    }

    #[test]
    fn bind_then_connect_round_trips_bytes() {
        let endpoint = temp_endpoint("roundtrip");
        let _ = std::fs::remove_file(endpoint.path());
        let bound = endpoint.bind().expect("bind");
        let listener = bound.into_listener();
        listener.set_nonblocking(true).expect("nonblocking");

        let mut client = endpoint.connect().expect("connect");
        client.write_all(b"ping").expect("write");

        let mut server_conn = loop {
            match listener.accept() {
                Ok(conn) => break conn,
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => continue,
                Err(err) => panic!("accept failed: {err}"),
            }
        };
        let mut buf = [0u8; 4];
        server_conn.read_exact(&mut buf).expect("read");
        assert_eq!(&buf, b"ping");

        let _ = std::fs::remove_file(endpoint.path());
    }

    #[test]
    fn stale_socket_file_is_replaced_on_bind() {
        let endpoint = temp_endpoint("stale");
        let _ = std::fs::remove_file(endpoint.path());
        {
            let bound = endpoint.bind().expect("first bind");
            drop(bound); // listener dropped, but the socket file itself is left behind on Unix.
        }
        assert!(endpoint.path().exists());
        // Allow the kernel to finish tearing down the listener before checking the stale path.
        let deadline = std::time::Instant::now() + Duration::from_secs(1);
        while endpoint.is_live() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!endpoint.is_live());

        // A second bind at the same path must succeed by replacing the dead file rather than
        // failing with AddrInUse.
        let rebound = endpoint.bind().expect("rebind over stale socket");
        drop(rebound);

        let _ = std::fs::remove_file(endpoint.path());
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn peer_pid_reports_this_process() {
        let (a, _b) = UnixStream::pair().expect("socket pair");
        let conn = IpcConnection::Local(a);
        assert_eq!(conn.peer_pid(), Some(std::process::id()));
    }

    #[test]
    fn bind_shared_sets_mode_0666_keeps_live_socket_and_reports_peer_user() {
        use std::os::unix::fs::PermissionsExt;

        let endpoint = temp_endpoint("shared");
        let _ = std::fs::remove_file(endpoint.path());
        let bound = endpoint.bind_shared().expect("bind_shared");
        let mode = std::fs::metadata(endpoint.path())
            .expect("socket metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o666);

        let err = match endpoint.bind_shared() {
            Ok(_) => panic!("rebinding a live shared socket must fail"),
            Err(err) => err,
        };
        assert_eq!(err.kind(), io::ErrorKind::AddrInUse);

        let listener = bound.into_listener();
        let client = endpoint.connect().expect("connect");
        let server = listener.accept().expect("accept");
        let expected_uid = Some(crate::platform::user::current_user_id());
        assert_eq!(server.peer_user(), expected_uid);
        assert_eq!(client.peer_user(), expected_uid);

        drop(client);
        drop(server);
        drop(listener);

        let deadline = std::time::Instant::now() + Duration::from_secs(1);
        while endpoint.is_live() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!endpoint.is_live());

        let rebound = endpoint.bind_shared().expect("rebind over stale shared");
        drop(rebound);
        let _ = std::fs::remove_file(endpoint.path());
    }
}
