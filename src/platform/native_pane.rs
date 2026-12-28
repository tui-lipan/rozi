//! Private local presentation endpoints. The server and Desktop derive the same name
//! independently. No client-supplied path or pane output ever selects a socket to open.

use std::io;

use sha2::{Digest, Sha256};

use super::ipc::IpcEndpoint;
use super::paths::{PlatformEnv, runtime_dir};

pub(crate) fn endpoint(instance: &str, pane: u32, generation: u64) -> io::Result<IpcEndpoint> {
    let dir = runtime_dir(&PlatformEnv::from_process())?;
    if !dir.is_absolute() {
        return Err(io::Error::other("relative presentation socket directory"));
    }
    // Leave room under sockaddr_un's path limit, including for large generations.
    let digest = Sha256::new()
        .chain_update(instance.as_bytes())
        .chain_update(pane.to_le_bytes())
        .chain_update(generation.to_le_bytes())
        .finalize();
    let mut name = String::from("lp-");
    for byte in &digest[..16] {
        use std::fmt::Write as _;
        let _ = write!(name, "{byte:02x}");
    }
    let endpoint = IpcEndpoint::at_path(dir.join(name));
    endpoint.validate_bind_path()?;
    Ok(endpoint)
}

/// A child may pass the environment on to a nested terminal. In Linux, use
/// kernel credentials to check that this peer belongs to the pane's PTY session.
#[cfg(feature = "native-pane")]
pub(crate) fn matches_pty(stream: &super::ipc::IpcConnection, child_pid: u32) -> bool {
    if stream.peer_user() != Some(super::user::current_user_id()) {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        let Some(peer) = stream.peer_pid() else {
            return false;
        };
        // SAFETY: getsid takes a PID by value, with no pointers or shared state.
        let (child, peer) = unsafe {
            (
                libc::getsid(child_pid as libc::pid_t),
                libc::getsid(peer as libc::pid_t),
            )
        };
        child > 0 && child == peer
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = child_pid;
        true
    }
}

#[cfg(feature = "native-pane")]
pub(crate) use listener::Listener;

#[cfg(feature = "native-pane")]
mod listener {
    use std::fs::{self, File, Metadata};
    use std::io;
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    use std::path::Path;

    use super::IpcEndpoint;
    use crate::platform::ipc::{BoundEndpoint, IpcListener};
    use crate::platform::persist::open_private_lock;

    pub(crate) struct Listener {
        socket: BoundEndpoint,
        identity: Metadata,
        lock: File,
    }

    fn same_file(path: &Path, identity: &Metadata) -> bool {
        fs::symlink_metadata(path).is_ok_and(|metadata| {
            (metadata.dev(), metadata.ino()) == (identity.dev(), identity.ino())
        })
    }

    impl Listener {
        pub(crate) fn bind(endpoint: IpcEndpoint) -> io::Result<Self> {
            // Serialize stale-socket reclamation with a second window taking over
            // this pane. A failed claim must never probe the live app's connection.
            let lock_path = endpoint.path().with_extension("lock");
            let lock = open_private_lock(&lock_path)?;
            lock.try_lock()?;
            if !same_file(&lock_path, &lock.metadata()?) {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            if let Ok(existing) = fs::symlink_metadata(endpoint.path())
                && !existing.file_type().is_socket()
            {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            let socket = endpoint.bind()?;
            let identity = fs::symlink_metadata(socket.path())?;
            let bound = Self {
                socket,
                identity,
                lock,
            };
            bound.listener().set_nonblocking(true)?;
            Ok(bound)
        }

        pub(crate) fn listener(&self) -> &IpcListener {
            self.socket.listener()
        }
    }

    impl Drop for Listener {
        fn drop(&mut self) {
            let path = self.socket.path();
            if same_file(path, &self.identity) {
                self.socket.endpoint().remove_stale();
            }
            let lock = path.with_extension("lock");
            if self
                .lock
                .metadata()
                .is_ok_and(|identity| same_file(&lock, &identity))
            {
                let _ = fs::remove_file(lock);
            }
        }
    }
}
