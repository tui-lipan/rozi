//! Per-user activation endpoint for the primary desktop window.

use std::fs::{File, TryLockError};
use std::io::{self, Read, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use super::ipc::{IpcConnection, IpcEndpoint, IpcListener};
use super::paths::{PlatformEnv, runtime_dir};
use super::persist::open_private_lock;

const DEADLINE: Duration = Duration::from_secs(2);
const IO_TIMEOUT: Duration = Duration::from_millis(250);
const TOKEN_LIMIT: usize = 4096;
const MAGIC: [u8; 4] = *b"rza1";

pub(crate) enum Instance {
    Primary(InstanceGuard, InstanceListener),
    Forwarded,
    Independent,
}

pub(crate) fn claim(focus_primary: bool, token: Option<&str>) -> io::Result<Instance> {
    let dir = runtime_dir(&PlatformEnv::from_process())?;
    let endpoint = IpcEndpoint::at_path(dir.join("desktop.sock"));
    let lock = open_private_lock(&dir.join("desktop.lock"))?;
    let deadline = Instant::now() + DEADLINE;
    loop {
        match lock.try_lock() {
            Ok(()) => {
                let bound = endpoint.bind()?;
                let stop = Arc::new(AtomicBool::new(false));
                return Ok(Instance::Primary(
                    InstanceGuard {
                        _lock: lock,
                        endpoint,
                        stop: stop.clone(),
                    },
                    InstanceListener {
                        listener: bound.into_listener(),
                        stop,
                    },
                ));
            }
            Err(TryLockError::WouldBlock) if !focus_primary => return Ok(Instance::Independent),
            Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Error(err)) => return Err(err),
        }
        if forward(&endpoint, token).is_ok() {
            return Ok(Instance::Forwarded);
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "the primary rozi window did not answer",
            ));
        }
        std::thread::sleep(Duration::from_millis(30));
    }
}

pub(crate) struct InstanceGuard {
    _lock: File,
    endpoint: IpcEndpoint,
    stop: Arc<AtomicBool>,
}

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        // Unblock a waiting accept before removing the endpoint while the lock is still held.
        let _ = self.endpoint.connect();
        self.endpoint.remove_stale();
    }
}

pub(crate) struct InstanceListener {
    listener: IpcListener,
    stop: Arc<AtomicBool>,
}

impl InstanceListener {
    pub(crate) fn run(self, mut deliver: impl FnMut(Option<String>) -> bool) {
        while !self.stop.load(Ordering::Acquire) {
            let Ok(mut stream) = self.listener.accept() else {
                break;
            };
            if self.stop.load(Ordering::Acquire) {
                break;
            }
            if let Ok(token) = read_request(&mut stream)
                && deliver(token)
            {
                let _ = stream.write_all(&[1]);
            }
        }
    }
}

fn forward(endpoint: &IpcEndpoint, token: Option<&str>) -> io::Result<()> {
    let token = token.filter(|token| valid_token(token)).unwrap_or_default();
    let mut stream = endpoint.connect()?;
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    let len = (token.len() as u16).to_be_bytes();
    stream.write_all(&MAGIC)?;
    stream.write_all(&len)?;
    stream.write_all(token.as_bytes())?;
    let mut acknowledgment = [0];
    stream.read_exact(&mut acknowledgment)?;
    if acknowledgment == [1] {
        Ok(())
    } else {
        Err(bad_request())
    }
}

fn read_request(stream: &mut IpcConnection) -> io::Result<Option<String>> {
    if stream
        .peer_user()
        .is_some_and(|user| user != super::user::current_user_id())
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    let mut prefix = [0; 6];
    stream.read_exact(&mut prefix)?;
    let len = usize::from(u16::from_be_bytes([prefix[4], prefix[5]]));
    if prefix[..4] != MAGIC || len > TOKEN_LIMIT {
        return Err(bad_request());
    }
    if len == 0 {
        return Ok(None);
    }
    let mut token = vec![0; len];
    stream.read_exact(&mut token)?;
    let token = String::from_utf8(token).map_err(|_| bad_request())?;
    if valid_token(&token) {
        Ok(Some(token))
    } else {
        Err(bad_request())
    }
}

fn valid_token(token: &str) -> bool {
    token.len() <= TOKEN_LIMIT && !token.chars().any(char::is_control)
}

fn bad_request() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid desktop activation request",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primary_window_receives_tokens_and_releases_its_endpoint() {
        crate::test_support::isolate_user_dirs();

        let Instance::Primary(guard, listener) = claim(true, None).unwrap() else {
            panic!("expected the first client to own the endpoint");
        };
        let (send, received) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || listener.run(|token| send.send(token).is_ok()));

        assert!(matches!(claim(false, None).unwrap(), Instance::Independent));
        assert!(matches!(
            claim(true, Some("launch-token")).unwrap(),
            Instance::Forwarded
        ));
        assert_eq!(
            received
                .recv_timeout(Duration::from_secs(1))
                .unwrap()
                .as_deref(),
            Some("launch-token")
        );

        drop(guard);
        worker.join().unwrap();
        assert!(matches!(
            claim(true, None).unwrap(),
            Instance::Primary(_, _)
        ));
    }
}
