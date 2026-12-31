//! Cross-platform server existence and process control (cross-platform plan Phase 5b).
//!
//! Everything the app needs in order to *start*, *stop*, and *survive the death of* a session
//! server, expressed without Unix signal APIs or Win32 handles leaking into higher-level modules:
//!
//! - [`spawn_detached_server`] - background server spawn during session bootstrap. Unix starts a
//!   new process session and redirects its stdio streams; Windows additionally passes
//!   `DETACHED_PROCESS | CREATE_NO_WINDOW` so the server never inherits (or pops up) a console, and
//!   stops this process's own stdio handles reaching the server by inheritance.
//! - [`DetachedServer`] - the spawned server's handle. Dropping it never kills the server, but on
//!   Unix it hands the still-running child to a single shared reaper thread, so the server's exit
//!   is reaped rather than left behind as a zombie for the client's whole lifetime.
//! - [`on_hangup`] - the *client* half of console-control handling. Unix installs a `SIGHUP`/
//!   `SIGTERM` handler; Windows installs a `SetConsoleCtrlHandler` for Ctrl+C/close/logoff/shutdown.
//!   Both map to the same thing: run a clean detach instead of dying where we stand.
//! - [`install_shutdown_handler`] / [`shutdown_requested`] - the *server* half. The authenticated
//!   `ClientMessage::Shutdown` control message remains the primary, cross-platform stop mechanism;
//!   these make a signal/console event a courtesy path onto that same graceful teardown rather than
//!   an abrupt kill that would strand PTY children.
//! - [`contain_children`] - Windows orphan containment: the server puts itself and every ConPTY
//!   child into a kill-on-close Job Object, so a killed or crashed server cannot leave orphaned
//!   shells behind. Unix has no equivalent need (a signalled server reaps its own PTYs, and the
//!   escalation below guarantees it dies).
//! - [`terminate_server`] - forced termination of an unresponsive server, the last resort after the
//!   protocol handshake itself fails. Unix escalates `SIGTERM` to `SIGKILL`; Windows opens the
//!   process and terminates it (which, thanks to [`contain_children`], takes the job's ConPTY
//!   children with it).
//!
//! The Windows half is written against documented API contracts, with one exception: listing this
//! process's inherited handles uses `NtQueryInformationProcess`, which Microsoft documents as an
//! internal interface that may change. If it ever fails, rozi falls back to withholding only its
//! standard handles. The Windows half is compiled and linted on
//! `windows-latest` in CI. Integration tests run the detached spawn there, but this module's own
//! tests are `cfg(unix)`, and the situations the other functions exist for - a job reaping live
//! ConPTY children when a server is killed or crashes, and the console-control events a clean detach
//! depends on - are not states the suite puts any host into. Treat a change to those as unproven
//! until it has been run by hand on a Windows console.

use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

/// Set by [`install_shutdown_handler`]'s handler; polled by the session server's accept loop.
static SHUTDOWN_REQUESTED: AtomicBool = AtomicBool::new(false);

/// Set once [`on_hangup`] has actually claimed this process's signal dispositions.
static HANGUP_WATCH_INSTALLED: AtomicBool = AtomicBool::new(false);

/// Whether a signal (Unix) or console control event (Windows) has asked this server to stop.
///
/// The server loop polls this and takes the *same* teardown path an authenticated
/// `ClientMessage::Shutdown` takes, so a `SIGTERM`ed server still snapshots, closes its PTYs, and
/// unlinks its endpoint rather than dying mid-write.
pub fn shutdown_requested() -> bool {
    SHUTDOWN_REQUESTED.load(Ordering::SeqCst)
}

/// Spawn a background session server for `name` (`rozi --session <name> --server`), fully
/// detached from this process's terminal so it outlives the client that started it.
///
/// On Windows, OpenSSH runs each session inside a Job Object and kills the whole job when the SSH
/// connection drops — `DETACHED_PROCESS` alone does not escape that. `CREATE_BREAKAWAY_FROM_JOB`
/// pulls the server out of the job so it survives detach, but only works when the job carries
/// `JOB_OBJECT_LIMIT_BREAKAWAY_OK`; OpenSSH's job may not permit it. So the Windows path tries the
/// breakaway flag first and, if the spawn is refused for that reason, retries without it (matching
/// the pre-existing local behavior). A local server is not in a restrictive job, so breakaway is a
/// harmless no-op there.
pub fn spawn_detached_server(
    exe: &Path,
    name: &str,
    start: ServerStart<'_>,
) -> io::Result<DetachedServer> {
    spawn_server_child(exe, name, start).map(|child| DetachedServer(Some(child)))
}

/// How a spawned session server starts.
#[derive(Clone, Copy, Debug, Default)]
pub struct ServerStart<'a> {
    /// Discard any saved snapshot instead of restoring it.
    pub fresh: bool,
    /// Identity the server proves to the process that spawned it in its attach handshake.
    pub startup_nonce: Option<&'a str>,
    /// Never write a resurrection snapshot, whatever `[session] resurrect` says. Requires a
    /// `startup_nonce`: only the nonce form of the server command carries it.
    pub no_resurrect: bool,
    /// Directory for the first shell in a fresh detached server.
    pub cwd: Option<&'a Path>,
}

fn spawn_server_child(
    exe: &Path,
    name: &str,
    start: ServerStart<'_>,
) -> io::Result<std::process::Child> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{
            CREATE_BREAKAWAY_FROM_JOB, CREATE_NO_WINDOW, DETACHED_PROCESS,
        };
        withhold_own_stdio_from_children();
        let base = DETACHED_PROCESS | CREATE_NO_WINDOW;
        match spawn_server_with_flags(exe, name, start, base | CREATE_BREAKAWAY_FROM_JOB) {
            Ok(child) => Ok(child),
            // A job without `JOB_OBJECT_LIMIT_BREAKAWAY_OK` refuses the flag with ACCESS_DENIED;
            // fall back to a plain detached spawn so at least the local path keeps working.
            Err(err) if err.raw_os_error() == Some(5) => {
                spawn_server_with_flags(exe, name, start, base)
            }
            Err(err) => Err(err),
        }
    }
    #[cfg(not(windows))]
    {
        let mut command = base_server_command(exe, name, start)?;
        configure_detached_server(&mut command);
        command.spawn()
    }
}

/// A session server this process spawned. It derefs to the [`std::process::Child`] for polling,
/// signalling, and waiting during startup.
///
/// The server is meant to outlive the handle, so dropping it never kills anything. A Unix child
/// that has not been reaped by then would turn into a zombie when it exits and stay one until this
/// process does, so the drop passes it to the shared reaper. Windows has no zombies; the
/// drop just closes the process handle.
#[derive(Debug)]
pub struct DetachedServer(Option<std::process::Child>);

impl std::ops::Deref for DetachedServer {
    type Target = std::process::Child;

    fn deref(&self) -> &Self::Target {
        self.0.as_ref().expect("child is present until drop")
    }
}

impl std::ops::DerefMut for DetachedServer {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.0.as_mut().expect("child is present until drop")
    }
}

impl Drop for DetachedServer {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(mut child) = self.0.take()
            && reaper::still_running(&mut child)
        {
            reaper::adopt(child);
        }
    }
}

/// One thread reaps every server this process has let go of.
///
/// A named session is durable, so a client can hold several servers for as long as it runs. A
/// blocked waiter per server would keep one thread per server alive for all of that time. Instead,
/// a single thread polls the adopted children without blocking and exits once none are left; the
/// next adoption starts it again. Each child is waited on by its own pid, so the poll never takes
/// an exit status that belongs to another part of rozi.
#[cfg(unix)]
mod reaper {
    use std::process::Child;
    use std::sync::Mutex;
    use std::time::Duration;

    /// How long an exited server can stay a zombie before it is reaped.
    #[cfg(not(test))]
    const POLL_INTERVAL: Duration = Duration::from_secs(5);
    #[cfg(test)]
    const POLL_INTERVAL: Duration = Duration::from_millis(20);

    pub(super) const THREAD_NAME: &str = "rozi-reaper";

    struct Adopted {
        children: Vec<Child>,
        polling: bool,
    }

    static ADOPTED: Mutex<Adopted> = Mutex::new(Adopted {
        children: Vec::new(),
        polling: false,
    });

    fn adopted() -> std::sync::MutexGuard<'static, Adopted> {
        ADOPTED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Whether `child` has yet to exit, reaping it if it has.
    ///
    /// A non-blocking wait can still be interrupted by a signal, and treating that as an exit
    /// would drop the only handle to a live server, which then becomes a zombie when it exits.
    /// Any other error is permanent (the child is already reaped), so the child is let go.
    pub(super) fn still_running(child: &mut Child) -> bool {
        loop {
            match child.try_wait() {
                Ok(None) => return true,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Ok(Some(_)) | Err(_) => return false,
            }
        }
    }

    pub(super) fn adopt(child: Child) {
        let mut adopted = adopted();
        adopted.children.push(child);
        if adopted.polling {
            return;
        }
        // A refused thread leaves the children queued for the next adoption to retry; the servers
        // themselves are unaffected either way.
        adopted.polling = std::thread::Builder::new()
            .name(THREAD_NAME.to_string())
            .stack_size(64 * 1024)
            .spawn(poll)
            .is_ok();
    }

    fn poll() {
        loop {
            std::thread::sleep(POLL_INTERVAL);
            let mut adopted = adopted();
            adopted.children.retain_mut(still_running);
            if adopted.children.is_empty() {
                adopted.polling = false;
                return;
            }
        }
    }
}

fn base_server_command(
    exe: &Path,
    name: &str,
    start: ServerStart<'_>,
) -> io::Result<std::process::Command> {
    let mut command = std::process::Command::new(exe);
    if let Some(nonce) = start.startup_nonce {
        command
            .arg(if start.fresh {
                "--fresh-server-start"
            } else {
                "--server-start"
            })
            .arg(name)
            .arg(nonce);
        if start.no_resurrect {
            command.arg("--no-resurrect");
        }
        if let Some(cwd) = start.cwd {
            command.arg("--cwd").arg(cwd);
        }
    } else {
        debug_assert!(
            !start.no_resurrect,
            "--no-resurrect rides only on the nonce form of the server command"
        );
        command.arg("--session").arg(name).arg(if start.fresh {
            "--fresh-server"
        } else {
            "--server"
        });
    }
    // A server started from a non-interactive SSH command runs with the user's login environment,
    // so its panes find what a terminal on that host would.
    super::login_environment::apply_to(&mut command);
    // A server is not in a pane, even when started from one. It stamps `ROZI_TERMINAL` into each
    // pane it spawns; nothing else it starts should inherit it.
    command
        .env_remove(crate::pane::TERMINAL_MARKER_ENV)
        .env_remove(crate::pane::LAUNCH_ID_ENV)
        .env_remove(crate::pane::NATIVE_PANE_ENV)
        .env_remove(tui_lipan::program_resume::TOKEN_ENV)
        .envs(
            std::env::var_os(super::paths::ROZI_RUNTIME_DIR_ENV)
                .map(|root| (super::paths::ROZI_RUNTIME_DIR_ENV, root)),
        )
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    Ok(command)
}

#[cfg(unix)]
fn configure_detached_server(command: &mut std::process::Command) {
    use std::os::unix::process::CommandExt;

    unsafe {
        command.pre_exec(|| {
            if libc::setsid() >= 0 {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            }
        });
    }
}

/// Stop every handle this process inherited from reaching the processes it starts.
///
/// `Command::spawn` creates every Windows child with `bInheritHandles`, which hands it each
/// inheritable handle in this process whatever its `Stdio` says. Whatever started rozi decides
/// which handles those are, and it can pass more than the three standard ones: a shell or `sshd`
/// that captures rozi's output hands down the pipe it reads, sometimes under more than one handle.
/// A session server started from here would keep that pipe open for its whole life, and the
/// caller's read, the `ssh` command, or the PowerShell pipeline would never end.
///
/// So the first thing rozi does on Windows is make every handle it inherited non-inheritable. Run
/// it before any thread starts: a spawn on another thread marks its own pipes inheritable for the
/// moment it starts a child, and clearing those would cut that child off from its output.
/// `Stdio::inherit()` is unaffected, because it duplicates the handle for the child instead of
/// relying on this flag, and rozi passes nothing else to a child by inheritance.
///
/// A failure leaves the handles as they were; [`spawn_detached_server`] still withholds the standard
/// ones, which is all a caller that only redirects rozi's output gives it.
pub fn withhold_inherited_handles_from_children() {
    #[cfg(windows)]
    withhold_inherited_handles();
}

#[cfg(windows)]
fn withhold_inherited_handles() {
    use windows_sys::Wdk::System::Threading::{
        NtQueryInformationProcess, ProcessHandleInformation,
    };
    use windows_sys::Win32::Foundation::{HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    /// `PROCESS_HANDLE_TABLE_ENTRY_INFO`, one entry of a process handle snapshot.
    #[repr(C)]
    struct HandleEntry {
        handle: HANDLE,
        handle_count: usize,
        pointer_count: usize,
        granted_access: u32,
        object_type_index: u32,
        attributes: u32,
        reserved: u32,
    }
    /// `PROCESS_HANDLE_SNAPSHOT_INFORMATION`: a count and a reserved word, then the entries.
    const HEADER: usize = 2 * std::mem::size_of::<usize>();
    const OBJ_INHERIT: u32 = 0x2;
    const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004_u32 as i32;

    // The table can grow between the size query and the read, so retry with what was reported.
    let mut buffer: Vec<usize> = vec![0; 1024];
    for _ in 0..4 {
        let bytes = buffer.len() * std::mem::size_of::<usize>();
        let mut needed = 0u32;
        let status = unsafe {
            NtQueryInformationProcess(
                GetCurrentProcess(),
                ProcessHandleInformation,
                buffer.as_mut_ptr().cast(),
                bytes as u32,
                &mut needed,
            )
        };
        if status == STATUS_INFO_LENGTH_MISMATCH {
            let words = (needed as usize).div_ceil(std::mem::size_of::<usize>()) + 64;
            buffer.resize(words, 0);
            continue;
        }
        if status < 0 {
            return;
        }
        let count = buffer[0];
        let room = (bytes - HEADER) / std::mem::size_of::<HandleEntry>();
        let entries = unsafe {
            std::slice::from_raw_parts(
                buffer
                    .as_ptr()
                    .cast::<u8>()
                    .add(HEADER)
                    .cast::<HandleEntry>(),
                count.min(room),
            )
        };
        for entry in entries
            .iter()
            .filter(|entry| entry.attributes & OBJ_INHERIT != 0)
        {
            unsafe {
                SetHandleInformation(entry.handle, HANDLE_FLAG_INHERIT, 0);
            }
        }
        return;
    }
}

/// Stop this process's own stdio handles reaching its children by inheritance.
///
/// `Command::spawn` creates every Windows child with `bInheritHandles`, which hands it each
/// inheritable handle in this process whatever its `Stdio` says. A parent capturing this process's
/// output gave it inheritable pipe handles, so a server would keep those pipes open for its whole
/// life and the parent's read would never end. `Stdio::inherit()` is unaffected, because it
/// duplicates the handle for the child instead of relying on this flag.
///
/// A failure leaves the handle as it was, and the only cost is the wait described above, so it is
/// not worth refusing to start a server over.
#[cfg(windows)]
fn withhold_own_stdio_from_children() {
    use windows_sys::Win32::Foundation::{
        HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation,
    };
    use windows_sys::Win32::System::Console::{
        GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    };

    for stream in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        unsafe {
            let handle = GetStdHandle(stream);
            if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
                SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0);
            }
        }
    }
}

#[cfg(windows)]
fn spawn_server_with_flags(
    exe: &Path,
    name: &str,
    start: ServerStart<'_>,
    flags: u32,
) -> io::Result<std::process::Child> {
    use std::os::windows::process::CommandExt;
    let mut command = base_server_command(exe, name, start)?;
    command.creation_flags(flags);
    command.spawn()
}

#[cfg(unix)]
mod imp {
    use super::{Ordering, SHUTDOWN_REQUESTED};
    use crate::platform::errno::errno_slot;
    use std::io;
    use std::sync::OnceLock;
    use std::sync::atomic::AtomicI32;

    /// Write end of the self-pipe the signal handler pokes. `-1` until [`super::on_hangup`] runs.
    static HANGUP_PIPE_WRITE: AtomicI32 = AtomicI32::new(-1);

    /// Async-signal-safe: only `write(2)` on a pipe, with `errno` saved and restored so the
    /// interrupted thread never observes a clobbered value.
    extern "C" fn hangup_handler(_signal: libc::c_int) {
        let fd = HANGUP_PIPE_WRITE.load(Ordering::Relaxed);
        if fd < 0 {
            return;
        }
        unsafe {
            let saved = *errno_slot();
            let byte: u8 = 1;
            let _ = libc::write(fd, std::ptr::from_ref(&byte).cast::<libc::c_void>(), 1);
            *errno_slot() = saved;
        }
    }

    /// Async-signal-safe: a single relaxed atomic store.
    extern "C" fn shutdown_handler(_signal: libc::c_int) {
        SHUTDOWN_REQUESTED.store(true, Ordering::SeqCst);
    }

    fn install(signal: libc::c_int, handler: extern "C" fn(libc::c_int)) -> io::Result<()> {
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = handler as usize;
            action.sa_flags = libc::SA_RESTART;
            libc::sigemptyset(&mut action.sa_mask);
            if libc::sigaction(signal, &action, std::ptr::null_mut()) != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }

    pub fn on_hangup(callback: Box<dyn Fn() + Send + 'static>) -> io::Result<()> {
        static INSTALLED: OnceLock<()> = OnceLock::new();
        if INSTALLED.get().is_some() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "hangup handler already installed",
            ));
        }

        let mut fds = [0 as libc::c_int; 2];
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // Neither end may survive into a spawned pane: a PTY child holding the write end open
        // would be harmless, but a child holding the *read* end open is a leak with no owner.
        for fd in fds {
            unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
        }
        let (read_fd, write_fd) = (fds[0], fds[1]);
        HANGUP_PIPE_WRITE.store(write_fd, Ordering::SeqCst);

        install(libc::SIGHUP, hangup_handler)?;
        install(libc::SIGTERM, hangup_handler)?;
        let _ = INSTALLED.set(());

        std::thread::Builder::new()
            .name("rozi-hangup".to_string())
            .spawn(move || {
                let mut byte = [0u8; 1];
                loop {
                    let read =
                        unsafe { libc::read(read_fd, byte.as_mut_ptr().cast::<libc::c_void>(), 1) };
                    match read {
                        1 => callback(),
                        // EINTR: another signal interrupted the blocking read; go around again.
                        -1 if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted => {}
                        // 0 (write end closed) or a hard error: nothing left to watch.
                        _ => return,
                    }
                }
            })?;
        Ok(())
    }

    pub fn interrupt_is_hangup() -> io::Result<()> {
        install(libc::SIGINT, hangup_handler)
    }

    pub fn install_shutdown_handler() -> io::Result<()> {
        install(libc::SIGTERM, shutdown_handler)?;
        install(libc::SIGHUP, shutdown_handler)?;
        Ok(())
    }

    pub fn contain_children() -> io::Result<()> {
        // A Unix session server reaps its own PTY children on teardown, and `terminate_server`
        // guarantees it reaches teardown, so there is nothing extra to contain.
        Ok(())
    }

    /// `SIGTERM`, then `SIGKILL` if the process is still alive after `grace`.
    ///
    /// The server is not our child (it was detached at bootstrap, or predates this client
    /// entirely), so liveness is polled with `kill(pid, 0)` rather than `waitpid`.
    pub fn terminate_server(
        pid: u32,
        grace: std::time::Duration,
        endpoint: Option<&crate::platform::ipc::IpcEndpoint>,
    ) {
        use std::time::{Duration, Instant};

        let pid = pid as libc::pid_t;
        unsafe { libc::kill(pid, libc::SIGTERM) };

        let deadline = Instant::now() + grace;
        while Instant::now() < deadline {
            if !alive(pid) || endpoint.is_some_and(|endpoint| !endpoint.path().exists()) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        // The retiring process may still host a PTY it handed to another
        // session. Never escalate after it gave up its name.
        if endpoint.is_some_and(|endpoint| {
            endpoint.connect().ok().and_then(|stream| stream.peer_pid()) != Some(pid as u32)
        }) {
            return;
        }
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }

    fn alive(pid: libc::pid_t) -> bool {
        // Signal 0 performs the permission/existence check without delivering anything. A live but
        // unreapable zombie is still "alive" here, which is correct: it is our caller's cue that
        // SIGTERM did not take, and SIGKILL on a zombie is harmless.
        unsafe { libc::kill(pid, 0) == 0 }
    }
}

#[cfg(windows)]
mod imp {
    use super::{Ordering, SHUTDOWN_REQUESTED};
    use std::io;
    use std::sync::OnceLock;

    use windows_sys::Win32::Foundation::{CloseHandle, FALSE, HANDLE, TRUE};
    use windows_sys::Win32::System::Console::{
        CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT, CTRL_LOGOFF_EVENT, CTRL_SHUTDOWN_EVENT,
        SetConsoleCtrlHandler,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, PROCESS_TERMINATE, TerminateProcess,
    };

    static HANGUP_CALLBACK: OnceLock<Box<dyn Fn() + Send + Sync + 'static>> = OnceLock::new();
    static HANDLE_SHUTDOWN: OnceLock<()> = OnceLock::new();

    /// Windows runs console control handlers on an OS-injected thread, not in a signal context, so
    /// this may call arbitrary code (unlike the Unix handler, which must stay async-signal-safe).
    ///
    /// Returning `TRUE` claims the event, suppressing the default "terminate the process" action so
    /// the clean detach/shutdown path gets to run. For `CTRL_CLOSE_EVENT`/`CTRL_LOGOFF_EVENT`/
    /// `CTRL_SHUTDOWN_EVENT` Windows still hard-kills us after a short timeout, which is exactly the
    /// window `on_hangup`'s detach needs.
    ///
    /// In practice the events that actually arrive in the *client* are the close/logoff/shutdown
    /// ones. The TUI puts the console in raw mode, which clears `ENABLE_PROCESSED_INPUT`, so a typed
    /// `Ctrl+C` is delivered as a key event to the focused pane rather than raised as a
    /// `CTRL_C_EVENT` here - as it should be. `CTRL_C_EVENT`/`CTRL_BREAK_EVENT` are still handled
    /// because a *server* has no raw-mode console, and because the client can receive one in the
    /// window before raw mode is entered; a clean detach is the right answer in both cases.
    unsafe extern "system" fn console_handler(event: u32) -> i32 {
        match event {
            CTRL_C_EVENT | CTRL_BREAK_EVENT | CTRL_CLOSE_EVENT | CTRL_LOGOFF_EVENT
            | CTRL_SHUTDOWN_EVENT => {
                if HANDLE_SHUTDOWN.get().is_some() {
                    SHUTDOWN_REQUESTED.store(true, Ordering::SeqCst);
                }
                if let Some(callback) = HANGUP_CALLBACK.get() {
                    callback();
                }
                TRUE
            }
            _ => FALSE,
        }
    }

    fn install_console_handler() -> io::Result<()> {
        // `SetConsoleCtrlHandler` is idempotent per function pointer only in the sense that adding
        // the same handler twice queues it twice; both call sites here funnel through this, and the
        // OnceLocks above make a second registration a no-op in effect, but guard it anyway.
        static INSTALLED: OnceLock<()> = OnceLock::new();
        if INSTALLED.set(()).is_err() {
            return Ok(());
        }
        if unsafe { SetConsoleCtrlHandler(Some(console_handler), TRUE) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn on_hangup(callback: Box<dyn Fn() + Send + 'static>) -> io::Result<()> {
        // The console handler runs on an OS thread, so the callback must be `Sync` to be shared
        // with it. Every caller passes a `CommandLink`-sending closure, which is; the `Send`-only
        // signature is kept so the two platform impls present one API.
        struct Shared(Box<dyn Fn() + Send + 'static>);
        // SAFETY: the handler thread is the only reader, and it only ever calls the closure; the
        // closures this module is given (`CommandLink::send`) are internally synchronized.
        unsafe impl Sync for Shared {}
        impl Shared {
            fn call(&self) {
                (self.0)();
            }
        }
        let shared = Shared(callback);
        if HANGUP_CALLBACK
            .set(Box::new(move || shared.call()))
            .is_err()
        {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "hangup handler already installed",
            ));
        }
        install_console_handler()
    }

    pub fn install_shutdown_handler() -> io::Result<()> {
        let _ = HANDLE_SHUTDOWN.set(());
        // Ignoring Ctrl+C is inherited: a server started from a process that ignores it, as an
        // OpenSSH session does, would pass that on to every pane, where Ctrl+C would then
        // interrupt nothing. Clearing it here, before any pane spawns, gives panes the normal
        // processing. The server itself has no console to receive Ctrl+C from.
        // SAFETY: a null handler with `FALSE` only clears this process's ignore flag.
        unsafe { SetConsoleCtrlHandler(None, FALSE) };
        install_console_handler()
    }

    /// Put this process - and therefore every ConPTY child it later spawns - into a Job Object
    /// whose limits say "kill everything in the job when the last handle to it closes". The only
    /// handle is ours, so any exit path (clean, crashed, `TerminateProcess`d) closes it and takes
    /// the whole PTY tree down. Deliberately leaks the job handle: it must stay open for exactly as
    /// long as this process lives.
    pub fn contain_children() -> io::Result<()> {
        unsafe {
            let job: HANDLE = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return Err(io::Error::last_os_error());
            }
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                std::ptr::from_mut(&mut limits).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if ok == 0 {
                let err = io::Error::last_os_error();
                CloseHandle(job);
                return Err(err);
            }
            if AssignProcessToJobObject(job, GetCurrentProcess()) == 0 {
                let err = io::Error::last_os_error();
                CloseHandle(job);
                return Err(err);
            }
            // `job` is a raw `HANDLE` with no `Drop`, so simply letting it fall out of scope leaks
            // it - which is the intent. Closing it would trip the kill-on-close limit and take this
            // process's own PTY children down immediately.
        }
        Ok(())
    }

    /// `TerminateProcess` on the server. Because the server called [`contain_children`] at startup,
    /// killing it closes its job handle and the job's kill-on-close limit takes every ConPTY child
    /// with it - the Windows equivalent of the Unix `SIGTERM`-then-`SIGKILL` escalation, minus the
    /// grace window (there is no signal to ask nicely with; the graceful ask was the protocol
    /// `Shutdown` message that already failed by the time we get here).
    pub fn terminate_server(
        pid: u32,
        _grace: std::time::Duration,
        _endpoint: Option<&crate::platform::ipc::IpcEndpoint>,
    ) {
        unsafe {
            let handle = OpenProcess(PROCESS_TERMINATE, FALSE, pid);
            if handle.is_null() {
                return;
            }
            TerminateProcess(handle, 1);
            CloseHandle(handle);
        }
    }
}

/// Treat Ctrl+C as a hang-up too, for a command that only waits. Call after [`on_hangup`].
/// Windows does so already.
pub fn interrupt_is_hangup() -> io::Result<()> {
    #[cfg(unix)]
    imp::interrupt_is_hangup()?;
    Ok(())
}

/// Run `callback` when this process is asked to go away by its controlling terminal (Unix `SIGHUP`/
/// `SIGTERM`) or its console (Windows Ctrl+C/close/logoff/shutdown).
///
/// Installed once per process; a second call is an error rather than a silent replacement. The
/// callback runs on a dedicated worker thread (Unix: draining a self-pipe the signal handler pokes,
/// which is what keeps the handler itself async-signal-safe), so it may do arbitrary work - in
/// practice it pushes one `Msg` onto the app's `CommandLink` and returns.
pub fn on_hangup(callback: impl Fn() + Send + 'static) -> io::Result<()> {
    imp::on_hangup(Box::new(callback))?;
    HANGUP_WATCH_INSTALLED.store(true, Ordering::SeqCst);
    Ok(())
}

/// Whether [`on_hangup`] has claimed this process's signal dispositions.
///
/// The distinction that matters is "a real client run" versus "a test dispatching `Msg::Hangup` by
/// hand". Only the former installs the watch, and only the former owns a terminal it is entitled to
/// reset on the way out - a test process shares its terminal with the harness and everything else
/// in the suite. Callers that would touch process-wide or terminal-wide state on hangup should ask
/// this first rather than assume the message could only have come from a signal.
pub fn hangup_watch_installed() -> bool {
    HANGUP_WATCH_INSTALLED.load(Ordering::SeqCst)
}

/// Server-side: route a stop signal/console event onto the same graceful teardown the authenticated
/// protocol `Shutdown` message takes, observable via [`shutdown_requested`].
pub fn install_shutdown_handler() -> io::Result<()> {
    imp::install_shutdown_handler()
}

/// Server-side: ensure this process's PTY children cannot outlive it. No-op on Unix; a kill-on-close
/// Job Object on Windows.
pub fn contain_children() -> io::Result<()> {
    imp::contain_children()
}

/// Forcibly terminate a server that would not stop through the protocol. Best-effort and silent:
/// there is no recovery to offer a caller whose last resort just failed.
pub fn terminate_server(pid: u32) {
    terminate_server_after(pid, std::time::Duration::from_millis(1500));
}

/// [`terminate_server`], with `grace` for a server that can still stop on its own: on Unix the
/// stop signal comes first and the kill only after `grace`. Windows has no signal to ask with, so
/// there the termination is immediate.
pub fn terminate_server_after(pid: u32, grace: std::time::Duration) {
    imp::terminate_server(pid, grace, None);
}

/// For a named server endpoint retirement ends the wait, even when the process
/// stays alive to host another session's PTY.
pub(crate) fn terminate_named_server_after(
    pid: u32,
    grace: std::time::Duration,
    endpoint: &crate::platform::ipc::IpcEndpoint,
) {
    imp::terminate_server(pid, grace, Some(endpoint));
}

/// Whether this host can run rozi at all, with a user-facing reason when it cannot
/// (cross-platform plan Phase 10).
///
/// The one real gate is Windows: every pane is a PTY, and on Windows that means ConPTY, which
/// arrived in Windows 10 1809 (build 17763). On an older build there is no PTY to fall back to and
/// no partial mode worth offering - so this is checked once at startup and refused with an
/// explanation, rather than surfacing later as an inscrutable "failed to spawn pane" on every
/// single pane the user opens.
///
/// A modern VT-capable terminal host (Windows Terminal, or any conhost from that same build
/// onwards) is implied by the same check: the console-VT support rozi's rendering needs shipped
/// alongside ConPTY.
pub fn check_host_supported() -> Result<(), String> {
    #[cfg(windows)]
    {
        // `kernel32!CreatePseudoConsole` exists exactly on builds that have ConPTY. Probing for the
        // export is more honest than reading a version number, which lies under compatibility
        // shims and app-manifest quirks.
        use windows_sys::Win32::Foundation::FARPROC;
        use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};

        let has_conpty: bool = unsafe {
            let kernel32 = GetModuleHandleA(c"kernel32.dll".as_ptr().cast());
            if kernel32.is_null() {
                false
            } else {
                let proc: FARPROC =
                    GetProcAddress(kernel32, c"CreatePseudoConsole".as_ptr().cast());
                proc.is_some()
            }
        };
        if !has_conpty {
            return Err(
                "rozi needs ConPTY, which requires Windows 10 version 1809 (build 17763) or \
                 newer. Update Windows, or run rozi under WSL."
                    .to_string(),
            );
        }
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn a_session_server_is_never_marked_as_running_in_a_pane() {
        let command =
            base_server_command(Path::new("rozi"), "dev", ServerStart::default()).unwrap();
        assert!(
            command
                .get_envs()
                .any(|(key, value)| key == crate::pane::TERMINAL_MARKER_ENV && value.is_none())
        );
    }

    /// One test rather than two: `on_hangup` is process-global and install-once, so a separate
    /// "rejects a second install" test would race the first install non-deterministically.
    #[test]
    fn sighup_reaches_the_callback_and_a_second_install_is_rejected() {
        let (tx, rx) = mpsc::channel();
        on_hangup(move || {
            let _ = tx.send(());
        })
        .expect("install hangup handler");

        unsafe { libc::raise(libc::SIGHUP) };
        rx.recv_timeout(Duration::from_secs(2))
            .expect("SIGHUP reached the callback");

        assert_eq!(
            on_hangup(|| {}).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists,
            "a second install must be rejected, not silently replace the live handler"
        );
    }

    #[test]
    fn terminate_server_escalates_to_sigkill_when_sigterm_is_ignored() {
        use std::io::Read;
        use std::os::unix::process::ExitStatusExt;

        // Wait for the trap before sending SIGTERM. exec keeps the same PID and ignored signal.
        let mut child = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg("trap '' TERM && printf R && exec /bin/sleep 5")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn SIGTERM-ignoring child");
        let mut ready = [0];
        child.stdout.take().unwrap().read_exact(&mut ready).unwrap();
        assert_eq!(ready, *b"R");

        terminate_server_after(child.id(), Duration::from_millis(50));

        let status = child.wait().expect("child reaped");
        assert_eq!(status.signal(), Some(libc::SIGKILL));
    }

    fn sleeping_server(seconds: &str) -> DetachedServer {
        let child = std::process::Command::new("/bin/sleep")
            .arg(seconds)
            .spawn()
            .expect("spawn sleeping child");
        DetachedServer(Some(child))
    }

    /// Whether `pid` still exists. A zombie still answers `kill(pid, 0)`; only a reaped pid does
    /// not.
    fn exists(pid: libc::pid_t) -> bool {
        unsafe { libc::kill(pid, 0) == 0 }
    }

    fn wait_until_reaped(pids: &[libc::pid_t]) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while pids.iter().any(|&pid| exists(pid)) {
            assert!(
                std::time::Instant::now() < deadline,
                "server exit was never reaped"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    #[cfg(target_os = "linux")]
    fn reaper_threads() -> usize {
        std::fs::read_dir("/proc/self/task")
            .unwrap()
            .filter_map(Result::ok)
            .filter(|task| {
                std::fs::read_to_string(task.path().join("comm"))
                    .is_ok_and(|comm| comm.trim_end() == reaper::THREAD_NAME)
            })
            .count()
    }

    /// Named sessions are durable, so a client can let go of many servers that keep running. One
    /// thread reaps them all, both the ones that exit soon and the ones still running.
    #[test]
    fn dropped_server_handles_share_one_reaper() {
        let lasting: Vec<DetachedServer> = (0..4).map(|_| sleeping_server("30")).collect();
        let lasting: Vec<libc::pid_t> = lasting
            .into_iter()
            .map(|server| server.id() as libc::pid_t)
            .collect();
        let brief: Vec<libc::pid_t> = (0..4)
            .map(|_| sleeping_server("0.1").id() as libc::pid_t)
            .collect();

        // A thread takes its name a moment after it starts, so wait for it to show.
        #[cfg(target_os = "linux")]
        {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while reaper_threads() == 0 && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert_eq!(
                reaper_threads(),
                1,
                "every adoption should share one reaper"
            );
        }
        wait_until_reaped(&brief);
        assert!(
            lasting.iter().all(|&pid| exists(pid)),
            "a reaper killed a live server"
        );

        for &pid in &lasting {
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
        wait_until_reaped(&lasting);
    }

    #[test]
    fn detached_server_starts_a_new_process_session() {
        let mut command = std::process::Command::new("/bin/sh");
        command
            .arg("-c")
            .arg("sleep 30")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        configure_detached_server(&mut command);

        let mut child = command.spawn().expect("spawn detached child");
        let pid = child.id() as libc::pid_t;
        assert_eq!(unsafe { libc::getsid(pid) }, pid);

        let _ = child.kill();
        let _ = child.wait();
    }
}
