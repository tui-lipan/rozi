//! Waking a loop when local IPC endpoints become ready, so it can sleep while they are quiet.
//!
//! The session server drives its listener and connections with non-blocking reads and writes from
//! one thread that otherwise waits on its event queue. [`ReadinessWatcher`] lets that wait end
//! when a socket needs attention: the server describes what it would read or write next in a
//! [`ReadinessSet`], arms the watcher with it before sleeping, and the watcher calls its wake
//! function when any of those sockets is ready.
//!
//! Readiness is level-triggered and the watcher disarms after it fires. Data that arrives after
//! the server's last read and before it arms is still pending when the watcher looks, so it wakes
//! at once; nothing that arrives while armed is missed. A set equal to the armed one (same
//! tokens, descriptors and interests) leaves the watcher undisturbed, so an idle loop costs no
//! extra wakeups.
//!
//! Unix uses a thread blocked in `poll(2)` with a socket pair to re-arm it. Windows named pipes
//! have no equivalent here yet: [`ReadinessWatcher::start`] returns `None` there, and every
//! [`ReadinessSet`] reports itself incomplete, so callers keep polling.

use super::{IpcConnection, IpcListener};

/// What a caller wants to be woken for: listeners to accept from, connections to read, and
/// connections whose writes are blocked. Reused between arms to avoid reallocating.
#[derive(Default)]
pub struct ReadinessSet {
    #[cfg(unix)]
    entries: Vec<unix::Entry>,
    /// Something in the set cannot be watched, so the caller must not rely on a wake for it.
    incomplete: bool,
}

impl ReadinessSet {
    pub fn clear(&mut self) {
        #[cfg(unix)]
        self.entries.clear();
        self.incomplete = false;
    }

    /// Wake when `listener` has a connection to accept. `token` names the listener for as long as
    /// it lives; a different listener must use a different token.
    pub fn listener(&mut self, token: u64, listener: &IpcListener) {
        #[cfg(unix)]
        {
            self.entries.push(unix::Entry {
                token,
                fd: listener.raw_fd(),
                writable: false,
            });
        }
        #[cfg(not(unix))]
        {
            let _ = (token, listener);
            self.incomplete = true;
        }
    }

    /// Wake when `connection` has data or has closed, and with `writable` also when it accepts
    /// writes again. `token` names the connection for as long as it lives; a later connection must
    /// use a different token even if the OS reuses its descriptor.
    pub fn connection(&mut self, token: u64, connection: &IpcConnection, writable: bool) {
        #[cfg(unix)]
        match connection {
            IpcConnection::Local(stream) => {
                use std::os::fd::AsRawFd;
                self.entries.push(unix::Entry {
                    token,
                    fd: stream.as_raw_fd(),
                    writable,
                });
            }
            IpcConnection::Piped(_) => self.incomplete = true,
        }
        #[cfg(not(unix))]
        {
            let _ = (token, connection, writable);
            self.incomplete = true;
        }
    }
}

/// A background watcher that calls a wake function when an armed [`ReadinessSet`] is ready.
pub struct ReadinessWatcher {
    #[cfg(unix)]
    inner: unix::Watcher,
}

impl ReadinessWatcher {
    /// Start watching, calling `wake` from the watcher thread whenever an armed set is ready.
    /// `None` where readiness cannot be watched, or if the watcher could not start.
    pub fn start(wake: impl Fn() + Send + Sync + 'static) -> Option<Self> {
        #[cfg(unix)]
        {
            unix::Watcher::start(Box::new(wake))
                .ok()
                .map(|inner| Self { inner })
        }
        #[cfg(not(unix))]
        {
            let _ = wake;
            None
        }
    }

    /// Watch `set` until it is ready, replacing what was armed. Returns whether every entry is
    /// covered, which is when a caller may sleep past its own polling interval.
    pub fn arm(&self, set: &ReadinessSet) -> bool {
        #[cfg(unix)]
        {
            self.inner.arm(&set.entries) && !set.incomplete
        }
        #[cfg(not(unix))]
        {
            let _ = set;
            false
        }
    }
}

#[cfg(unix)]
mod unix {
    use std::io::{self, Read, Write};
    use std::os::fd::{AsRawFd, RawFd};
    use std::os::unix::net::UnixStream;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread::JoinHandle;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) struct Entry {
        pub(super) token: u64,
        pub(super) fd: RawFd,
        pub(super) writable: bool,
    }

    #[derive(Default)]
    struct State {
        entries: Vec<Entry>,
        armed: bool,
        /// Bumped by every arm, so a fire for an older set does not disarm a newer one.
        generation: u64,
        stop: bool,
    }

    struct Shared {
        state: Mutex<State>,
        /// `poll` failed in a way retrying cannot fix; arming reports nothing as covered.
        failed: AtomicBool,
    }

    pub(super) struct Watcher {
        shared: Arc<Shared>,
        control: UnixStream,
        thread: Option<JoinHandle<()>>,
    }

    impl Watcher {
        pub(super) fn start(wake: Box<dyn Fn() + Send + Sync>) -> io::Result<Self> {
            let (control, signal) = UnixStream::pair()?;
            control.set_nonblocking(true)?;
            signal.set_nonblocking(true)?;
            let shared = Arc::new(Shared {
                state: Mutex::new(State::default()),
                failed: AtomicBool::new(false),
            });
            let thread_shared = Arc::clone(&shared);
            let thread = std::thread::Builder::new()
                .name("rozi-readiness".into())
                .spawn(move || run(&thread_shared, signal, &*wake))?;
            Ok(Self {
                shared,
                control,
                thread: Some(thread),
            })
        }

        pub(super) fn arm(&self, entries: &[Entry]) -> bool {
            if self.shared.failed.load(Ordering::Acquire) {
                return false;
            }
            {
                let mut state = self.shared.state.lock().expect("readiness state");
                if state.armed && state.entries == entries {
                    return true;
                }
                state.entries.clear();
                state.entries.extend_from_slice(entries);
                state.armed = true;
                state.generation = state.generation.wrapping_add(1);
            }
            self.signal();
            !self.shared.failed.load(Ordering::Acquire)
        }

        fn signal(&self) {
            // A full buffer already holds an unread signal, which is all the thread needs.
            let _ = (&self.control).write(&[1]);
        }
    }

    impl Drop for Watcher {
        fn drop(&mut self) {
            self.shared.state.lock().expect("readiness state").stop = true;
            self.signal();
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    fn run(shared: &Shared, mut signal: UnixStream, wake: &(dyn Fn() + Send + Sync)) {
        let mut fds: Vec<libc::pollfd> = Vec::new();
        loop {
            let generation = {
                let state = shared.state.lock().expect("readiness state");
                if state.stop {
                    return;
                }
                fds.clear();
                fds.push(libc::pollfd {
                    fd: signal.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                });
                if state.armed {
                    fds.extend(state.entries.iter().map(|entry| libc::pollfd {
                        fd: entry.fd,
                        events: libc::POLLIN | if entry.writable { libc::POLLOUT } else { 0 },
                        revents: 0,
                    }));
                }
                state.generation
            };
            // SAFETY: `fds` is a live, correctly sized array of `pollfd` for the whole call.
            let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, -1) };
            if ready < 0 {
                if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                shared.failed.store(true, Ordering::Release);
                wake();
                return;
            }
            if fds[0].revents != 0 {
                let mut drain = [0_u8; 64];
                while matches!(signal.read(&mut drain), Ok(n) if n > 0) {}
            }
            // Any event counts, including a hang-up, an error, or a descriptor closed under the
            // watch: each is something the caller has to look at, and disarming stops it from
            // firing again until the caller has.
            if fds[1..].iter().any(|fd| fd.revents != 0) {
                {
                    let mut state = shared.state.lock().expect("readiness state");
                    if state.generation == generation {
                        state.armed = false;
                    }
                }
                wake();
            }
        }
    }
}
