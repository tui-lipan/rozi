//! Shell and command-runner resolution (cross-platform plan Phase 4).
//!
//! Two separate resolved launch policies, per the plan:
//!
//! - [`resolve_interactive_shell`] - the persistent shell a plain pane runs. Resolution order:
//!   configured `shell` -> Unix/macOS `$SHELL` -> `/bin/sh`; Windows `pwsh.exe` ->
//!   `powershell.exe` -> `%COMSPEC%` -> `cmd.exe`.
//! - [`resolve_command_shell`] - the shell used to run a one-off command line (pane/popup
//!   commands, hooks, workbar `command:` segments, `[keys] run`, profile commands, control-socket
//!   run requests). Deterministic and **never** detection-based, so a `command_shell`-invoked
//!   config snippet behaves identically on every machine: Linux/macOS `["/bin/sh", "-c"]`;
//!   Windows `[%COMSPEC%, "/D", "/S", "/C"]`.
//!
//! Both accept an argument-preserving `Vec<String>` (first element is the program, the rest are
//! fixed leading arguments) rather than a single string, so `shell = ["pwsh.exe", "-NoLogo"]`
//! round-trips exactly; the historical bare-string config form is normalized to a one-element
//! vector by the config loader (`config::file`), not here.
//!
//! Callers resolve these client-side (the controlling client has the live, possibly hot-reloaded
//! config) and send the resolved argv across the wire in `ClientMessage::SpawnPane`, so a
//! detached server never falls back to its own process environment or a stale on-disk config.

/// A resolved, ready-to-spawn shell or command-runner: `program` plus fixed leading `args`.
///
/// Wire representation is a single non-empty `Vec<String>` (`program` followed by `args`); see
/// [`ShellCommand::as_argv`] / [`ShellCommand::from_argv`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShellCommand {
    pub program: String,
    pub args: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub status: Option<i32>,
    pub timed_out: bool,
}

/// Run one command line through an already-resolved command shell. Output is drained to avoid
/// pipe deadlocks but only `capture_limit` bytes from each stream are retained. The shell and its
/// descendants are terminated on timeout and after the shell exits, so command tabs cannot leave
/// background workers behind.
pub fn run_bounded_shell_command(
    shell: &ShellCommand,
    command_line: &str,
    timeout: std::time::Duration,
    capture_limit: usize,
) -> std::io::Result<CommandOutput> {
    run_bounded_shell_command_with_env(shell, command_line, &[], None, timeout, capture_limit)
}

/// As [`run_bounded_shell_command`], with extra environment for the child. Used by an extension's
/// sidebar tab, whose polling process is told where it is installed and what the user configured
/// the same way the extension's commands and services are.
pub fn run_bounded_shell_command_with_env(
    shell: &ShellCommand,
    command_line: &str,
    env: &[(String, String)],
    cwd: Option<&std::path::Path>,
    timeout: std::time::Duration,
    capture_limit: usize,
) -> std::io::Result<CommandOutput> {
    let mut args = shell.args.clone();
    args.push(command_line.to_string());
    run_bounded_argv_command_with_env(&shell.program, &args, env, cwd, timeout, capture_limit)
}

/// Run a program with an already-separated argv. Stdout and stderr are drained to avoid pipe
/// deadlocks but only `capture_limit` bytes from each stream are retained. The process group/job is
/// terminated on timeout and after the process exits, so a bounded caller cannot leave descendants
/// behind or wait forever on a command that outlives its direct child.
pub fn run_bounded_argv_command<P, A>(
    program: P,
    args: &[A],
    timeout: std::time::Duration,
    capture_limit: usize,
) -> std::io::Result<CommandOutput>
where
    P: AsRef<std::ffi::OsStr>,
    A: AsRef<std::ffi::OsStr>,
{
    run_bounded_argv_command_with_env(program, args, &[], None, timeout, capture_limit)
}

/// A bounded command runs with null or piped standard streams ([`run_bounded_command`]), never in
/// a pane. A client inside another rozi's pane has that pane's `ROZI_TERMINAL`; an explicit `env`
/// value still wins.
fn bounded_command<P, A>(program: P, args: &[A], env: &[(String, String)]) -> std::process::Command
where
    P: AsRef<std::ffi::OsStr>,
    A: AsRef<std::ffi::OsStr>,
{
    let mut command = std::process::Command::new(program);
    // Extension polls only get a session name when explicitly scoped to one by the caller.
    if env.iter().any(|(key, _)| key == "ROZI_EXTENSION") {
        command.env_remove(crate::config::SESSION_NAME_ENV);
    }
    command
        .args(args)
        .env_remove(crate::pane::TERMINAL_MARKER_ENV)
        .env_remove(crate::pane::LAUNCH_ID_ENV)
        .env_remove(crate::pane::NATIVE_PANE_ENV)
        .env_remove(tui_lipan::program_resume::TOKEN_ENV)
        .envs(env.iter().map(|(key, value)| (key, value)));
    command
}

pub fn run_bounded_argv_command_with_env<P, A>(
    program: P,
    args: &[A],
    env: &[(String, String)],
    cwd: Option<&std::path::Path>,
    timeout: std::time::Duration,
    capture_limit: usize,
) -> std::io::Result<CommandOutput>
where
    P: AsRef<std::ffi::OsStr>,
    A: AsRef<std::ffi::OsStr>,
{
    let mut command = bounded_command(program, args, env);
    if let Some(cwd) = cwd.filter(|cwd| cwd.is_dir()) {
        command.current_dir(cwd);
    }
    run_bounded_command(&mut command, None, timeout, capture_limit)
}

/// Which of a command's streams a chunk of its output came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputStream {
    Stdout,
    Stderr,
}

/// Receives a command's output as it arrives, one chunk at a time and labelled with its stream, on
/// the thread draining that stream. A chunk can end anywhere, including inside a line, and the two
/// streams interleave however the command wrote them.
pub type OutputObserver = std::sync::Arc<dyn Fn(OutputStream, &[u8]) + Send + Sync>;

/// The owner's hold on a command running on another thread: asking it to stop ends the command and
/// everything it started, and the owner can wait until that has happened.
///
/// The runner checks it as often as it checks the command, so a stop takes effect within one poll.
#[derive(Debug, Default)]
pub struct CommandStop {
    requested: std::sync::atomic::AtomicBool,
    finished: std::sync::Mutex<bool>,
    done: std::sync::Condvar,
}

impl CommandStop {
    /// Ask the command to stop, then wait up to `timeout` for it and its group to be gone.
    pub fn stop_and_wait(&self, timeout: std::time::Duration) {
        self.requested
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let finished = self
            .finished
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let _ = self
            .done
            .wait_timeout_while(finished, timeout, |finished| !*finished);
    }

    fn requested(&self) -> bool {
        self.requested.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn finish(&self) {
        *self
            .finished
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = true;
        self.done.notify_all();
    }
}

/// Run one command line through an already-resolved command shell, as
/// [`run_bounded_shell_command`], and show `observer` every chunk of its output as it arrives
/// rather than only when the command is done.
///
/// The command belongs to its caller for as long as it runs: `stop` ends it and everything it
/// started. If this process dies without stopping it, Linux still ends the command's own process,
/// but not what that process started, which only a stop or the Windows job reaches. Call this from
/// a thread that lives as long as the command, since that is what Linux ties the signal to.
pub fn run_observed_shell_command(
    shell: &ShellCommand,
    command_line: &str,
    timeout: std::time::Duration,
    capture_limit: usize,
    observer: OutputObserver,
    stop: std::sync::Arc<CommandStop>,
) -> std::io::Result<CommandOutput> {
    let mut args = shell.args.clone();
    args.push(command_line.to_string());
    let mut command = bounded_command(&shell.program, &args, &[]);
    kill_on_supervisor_death(&mut command);
    let output = run_observed_command(
        &mut command,
        None,
        timeout,
        capture_limit,
        Some(observer),
        Some(&stop),
    );
    stop.finish();
    output
}

/// Run a prepared command with bounded output and a deadline, including any stdin transfer.
/// The process group/job is terminated and reaped before returning. Input must be a finite,
/// nonblocking source such as a file or an in-memory script.
pub(crate) fn run_bounded_command(
    command: &mut std::process::Command,
    input: Option<Box<dyn std::io::Read + Send>>,
    timeout: std::time::Duration,
    capture_limit: usize,
) -> std::io::Result<CommandOutput> {
    run_observed_command(command, input, timeout, capture_limit, None, None)
}

/// What sets one supervised command apart from an ordinary one.
#[derive(Clone, Copy, Debug, Default)]
struct Supervision {
    /// Lend this process's controlling terminal to the command while it runs.
    lend_terminal: bool,
    /// Leave the command's process group alone once `ssh` finished a remote command in it.
    keep_shared_connection: bool,
}

/// `ssh`'s own failures exit with this; anything else is the remote command's status.
pub(crate) const SSH_FAILURE_STATUS: i32 = 255;

/// How long output may stay open behind a command that has exited and left its group running.
/// Everything the command itself wrote is in the pipe by then.
const LEFTOVER_OUTPUT_GRACE: std::time::Duration = std::time::Duration::from_millis(500);

/// As [`run_bounded_command`], for an `ssh` that may leave a shared connection behind and, with
/// `ask_on_terminal`, may ask for a host key or a password on this process's controlling terminal.
///
/// An `ssh` with `ControlPersist` hands its connection to a master in a session of its own, which
/// outlives the process group. The `ProxyCommand` that connection runs through, which is also how
/// OpenSSH implements `ProxyJump`, stays in the group. Killing it with the group ends the shared
/// connection, so every later command would log in again, through every hop. The group is
/// therefore spared once `ssh` has finished a remote command, whatever that command's status. On a
/// timeout or a failure of `ssh` itself it is killed as usual, and an `ssh` that shares nothing
/// ends its own `ProxyCommand` on the way out.
///
/// A bounded command runs in a process group of its own, so that everything it starts can be
/// stopped with it. A terminal belongs to one foreground group at a time, and the kernel stops any
/// other group that reads from it or changes its settings: the command would sit stopped behind a
/// prompt that was never drawn. This lends the terminal to the command's group while it runs and
/// takes it back afterwards, the way a shell runs a foreground job. Only a caller that is itself in
/// the foreground lends anything, so a background run still gets no prompt.
pub(crate) fn run_bounded_ssh_command(
    command: &mut std::process::Command,
    input: Option<Box<dyn std::io::Read + Send>>,
    timeout: std::time::Duration,
    capture_limit: usize,
    ask_on_terminal: bool,
) -> std::io::Result<CommandOutput> {
    run_grouped_command(
        command,
        input,
        timeout,
        capture_limit,
        None,
        None,
        Supervision {
            lend_terminal: ask_on_terminal,
            keep_shared_connection: true,
        },
    )
}

fn run_observed_command(
    command: &mut std::process::Command,
    input: Option<Box<dyn std::io::Read + Send>>,
    timeout: std::time::Duration,
    capture_limit: usize,
    observer: Option<OutputObserver>,
    stop: Option<&CommandStop>,
) -> std::io::Result<CommandOutput> {
    run_grouped_command(
        command,
        input,
        timeout,
        capture_limit,
        observer,
        stop,
        Supervision::default(),
    )
}

fn run_grouped_command(
    command: &mut std::process::Command,
    input: Option<Box<dyn std::io::Read + Send>>,
    timeout: std::time::Duration,
    capture_limit: usize,
    observer: Option<OutputObserver>,
    stop: Option<&CommandStop>,
    supervision: Supervision,
) -> std::io::Result<CommandOutput> {
    use std::io::Read;
    use std::process::Stdio;

    command
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    configure_command_group(command);
    let mut child = command.spawn()?;
    let group = match CommandGroup::new(&child) {
        Ok(group) => group,
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
    };
    // Held until the command is reaped or killed, then the terminal comes back to this process.
    let terminal = supervision
        .lend_terminal
        .then(|| TerminalLoan::to(&group))
        .flatten();
    let sender = input.map(|mut input| {
        let mut stdin = child.stdin.take().expect("piped stdin");
        std::thread::spawn(move || std::io::copy(&mut input, &mut stdin))
    });
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let capture = |mut stream: Box<dyn Read + Send>, label: OutputStream| {
        let observer = observer.clone();
        let retained = std::sync::Arc::new(std::sync::Mutex::new(Vec::with_capacity(
            capture_limit.min(8192),
        )));
        let sink = std::sync::Arc::clone(&retained);
        let reader = std::thread::spawn(move || {
            let mut buffer = [0u8; 8192];
            loop {
                match stream.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => {
                        if let Some(observer) = &observer {
                            observer(label, &buffer[..read]);
                        }
                        let mut retained = sink.lock().unwrap_or_else(|held| held.into_inner());
                        let keep = capture_limit.saturating_sub(retained.len()).min(read);
                        retained.extend_from_slice(&buffer[..keep]);
                    }
                }
            }
        });
        CapturedStream { retained, reader }
    };
    let stdout = capture(Box::new(stdout), OutputStream::Stdout);
    let stderr = capture(Box::new(stderr), OutputStream::Stderr);

    let started = std::time::Instant::now();
    // Whether the group outlived the command, which can hold its output open indefinitely.
    let mut spared = false;
    let (status, timed_out) = loop {
        // Reaping here also stops descendants deliberately backgrounded by a command whose shell
        // already exited, and does it before the pid is released rather than after.
        let reaped = group.reap_if_exited_unless(&mut child, |code| {
            spared = supervision.keep_shared_connection
                && code.is_some_and(|code| code != SSH_FAILURE_STATUS);
            spared
        });
        match reaped {
            Ok(Some(status)) => break (Some(status), false),
            Ok(None) => {}
            Err(error) => {
                group.terminate(&mut child);
                return Err(error);
            }
        }
        if let Some(terminal) = &terminal {
            terminal.follow_stops(&child);
        }
        if started.elapsed() >= timeout {
            group.terminate(&mut child);
            break (child.wait().ok(), true);
        }
        if stop.is_some_and(CommandStop::requested) {
            group.terminate(&mut child);
            break (None, false);
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    if let Some(sender) = sender {
        let sent = sender
            .join()
            .unwrap_or_else(|_| Err(std::io::Error::other("stdin writer panicked")));
        if !timed_out && status.is_some_and(|status| status.success()) {
            sent?;
        }
    }
    let output_deadline = spared.then(|| std::time::Instant::now() + LEFTOVER_OUTPUT_GRACE);
    Ok(CommandOutput {
        stdout: stdout.collect(output_deadline),
        stderr: stderr.collect(output_deadline),
        status: status.and_then(|status| status.code()),
        timed_out,
    })
}

/// One output stream being drained in the background.
struct CapturedStream {
    retained: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
    reader: std::thread::JoinHandle<()>,
}

impl CapturedStream {
    /// What the stream held once it closed, or by `deadline` when something still holds it open.
    fn collect(self, deadline: Option<std::time::Instant>) -> Vec<u8> {
        match deadline {
            None => {
                let _ = self.reader.join();
            }
            Some(deadline) => {
                while !self.reader.is_finished() && std::time::Instant::now() < deadline {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            }
        }
        std::mem::take(
            &mut *self
                .retained
                .lock()
                .unwrap_or_else(|held| held.into_inner()),
        )
    }
}

/// Spawn, retrying briefly while the executable reports as busy.
///
/// A concurrent fork can inherit a writer to a freshly staged executable until it execs.
/// Retry only `ExecutableFileBusy`; other failures are returned immediately, and a file that
/// stays busy beyond the bounded backoff is still reported as a failure.
pub(crate) fn spawn_retrying_on_busy(
    command: &mut std::process::Command,
) -> std::io::Result<std::process::Child> {
    retry_executable_busy(|| command.spawn(), std::thread::sleep)
}

fn retry_executable_busy<T>(
    mut spawn: impl FnMut() -> std::io::Result<T>,
    mut wait: impl FnMut(std::time::Duration),
) -> std::io::Result<T> {
    const ATTEMPTS: u32 = 10;
    let mut attempt = 0;
    loop {
        match spawn() {
            Err(error)
                if error.kind() == std::io::ErrorKind::ExecutableFileBusy
                    && attempt + 1 < ATTEMPTS =>
            {
                attempt += 1;
                wait(std::time::Duration::from_millis(10 * u64::from(attempt)));
            }
            result => return result,
        }
    }
}

#[cfg(unix)]
pub(crate) fn configure_command_group(command: &mut std::process::Command) {
    use std::os::unix::process::CommandExt;
    unsafe {
        command.pre_exec(|| {
            if libc::setpgid(0, 0) == 0 {
                Ok(())
            } else {
                Err(std::io::Error::last_os_error())
            }
        });
    }
}

#[cfg(windows)]
pub(crate) fn configure_command_group(_command: &mut std::process::Command) {}

/// Have the kernel kill the child if this process dies without stopping it.
///
/// A clean exit stops supervised children itself; this covers the exits that run no code at all
/// (`SIGKILL`, an abort, the OOM killer), which otherwise leave them running forever, reparented to
/// init. Linux delivers the signal when the *thread* that spawned the child exits, so spawn from a
/// thread that lives as long as the supervisor does. Only the direct child is signalled; anything
/// it started stays its own responsibility. Windows gets the same guarantee from the kill-on-close
/// job in [`CommandGroup`], and other Unix systems have no equivalent.
#[cfg(target_os = "linux")]
pub(crate) fn kill_on_supervisor_death(command: &mut std::process::Command) {
    use std::os::unix::process::CommandExt;
    let supervisor = std::process::id() as libc::pid_t;
    unsafe {
        command.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as libc::c_ulong) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            // A supervisor that died between the fork and the `prctl` would never signal us.
            if libc::getppid() != supervisor {
                return Err(std::io::Error::from_raw_os_error(libc::ESRCH));
            }
            Ok(())
        });
    }
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn kill_on_supervisor_death(_command: &mut std::process::Command) {}

#[cfg(unix)]
pub(crate) fn process_is_alive(pid: u32) -> bool {
    let result = unsafe { libc::kill(pid as libc::pid_t, 0) };
    result == 0 || std::io::Error::last_os_error().kind() == std::io::ErrorKind::PermissionDenied
}

#[cfg(windows)]
pub(crate) fn process_is_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return false;
        }
        let mut code = 0;
        let alive = GetExitCodeProcess(handle, &mut code) != 0 && code == 259;
        CloseHandle(handle);
        alive
    }
}

#[cfg(unix)]
#[derive(Debug)]
pub struct CommandGroup(pub(crate) libc::pid_t);

#[cfg(unix)]
impl CommandGroup {
    pub(crate) fn new(child: &std::process::Child) -> std::io::Result<Self> {
        Ok(Self(child.id() as libc::pid_t))
    }

    pub(crate) fn terminate(&self, child: &mut std::process::Child) {
        unsafe {
            libc::kill(-self.0, libc::SIGKILL);
        }
        let _ = child.kill();
        let _ = child.wait();
    }

    /// Reap `child` if it has exited on its own, killing whatever it left in the group first.
    ///
    /// The order is the whole point. Reaping releases the pid, and on Unix the pid *is* the group
    /// id - so signalling the group after reaping can land on a group that has since recycled that
    /// number, killing something unrelated. Peeking with `WNOWAIT` leaves the zombie in place,
    /// which holds the pid reserved until the survivors are dead.
    ///
    /// Returns `None` while the child is still running; [`Self::terminate`] stays the right call
    /// for one that is, since it signals before any reap.
    pub(crate) fn reap_if_exited(
        &self,
        child: &mut std::process::Child,
    ) -> std::io::Result<Option<std::process::ExitStatus>> {
        self.reap_if_exited_unless(child, |_| false)
    }

    /// As [`Self::reap_if_exited`], leaving the rest of the group running when `spare` says so for
    /// the child's exit code, which is `None` for a child a signal ended.
    fn reap_if_exited_unless(
        &self,
        child: &mut std::process::Child,
        spare: impl FnOnce(Option<i32>) -> bool,
    ) -> std::io::Result<Option<std::process::ExitStatus>> {
        // `WNOWAIT` is a `waitid` flag; `waitpid` rejects it with `EINVAL`. Zero `si_pid` first,
        // because a `WNOHANG` call that finds nothing leaves it untouched rather than clearing it.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let rc = unsafe {
            libc::waitid(
                libc::P_PID,
                child.id() as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if rc == -1 {
            return Err(std::io::Error::last_os_error());
        }
        if unsafe { info.si_pid() } == 0 {
            return Ok(None);
        }
        let code = (info.si_code == libc::CLD_EXITED).then(|| unsafe { info.si_status() });
        if !spare(code) {
            unsafe {
                libc::kill(-self.0, libc::SIGKILL);
            }
        }
        child.wait().map(Some)
    }
}

/// The controlling terminal, lent to a command's process group for as long as this lives.
///
/// Dropping it makes this process's group the terminal's foreground group again and puts the
/// terminal's settings back, so a command killed halfway through a hidden-input prompt does not
/// leave the terminal without echo.
#[cfg(unix)]
struct TerminalLoan {
    tty: std::fs::File,
    owner: libc::pid_t,
    borrower: libc::pid_t,
    settings: Option<libc::termios>,
    /// False while this process is suspended with its command, or continued in the background,
    /// and the terminal is not lent.
    lent: std::cell::Cell<bool>,
}

#[cfg(unix)]
impl TerminalLoan {
    /// Lend the terminal to `group`. `None` when there is no controlling terminal or this process
    /// is not its foreground group, in which case the terminal is not this process's to lend.
    fn to(group: &CommandGroup) -> Option<Self> {
        use std::os::fd::AsRawFd;
        let tty = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/tty")
            .ok()?;
        let fd = tty.as_raw_fd();
        let owner = unsafe { libc::getpgrp() };
        if unsafe { libc::tcgetpgrp(fd) } != owner {
            return None;
        }
        let settings = unsafe {
            let mut settings: libc::termios = std::mem::zeroed();
            (libc::tcgetattr(fd, &mut settings) == 0).then_some(settings)
        };
        if unsafe { libc::tcsetpgrp(fd, group.0) } != 0 {
            return None;
        }
        Some(Self {
            tty,
            owner,
            borrower: group.0,
            settings,
            lent: std::cell::Cell::new(true),
        })
    }

    /// Act on a stop of the command the terminal is lent to, the way a shell treats its job.
    /// Called on every pass of the wait loop.
    ///
    /// A stop for reading or configuring the terminal (`SIGTTIN`, `SIGTTOU`) is the command having
    /// reached the terminal before it was lent, and being made the foreground group does not wake
    /// a stopped group, so it is continued. Any other stop was asked for, by `Ctrl+Z` or a signal:
    /// this process hands the terminal back and suspends its own group too, so the shell that
    /// started rozi gets its prompt back. Once the terminal is this process's again, after `fg`,
    /// it lends it again and continues the command. Continued in the background (`bg`), it waits:
    /// a command continued there would only be stopped again for reading the terminal.
    fn follow_stops(&self, child: &std::process::Child) {
        if !self.lent.get() {
            self.lend_again();
            return;
        }
        let Some(signal) = stop_signal(child) else {
            return;
        };
        if signal == libc::SIGTTIN || signal == libc::SIGTTOU {
            // The terminal was not the command's when it reached for it: not lent yet, or taken
            // back by the shell, which can hand its job the terminal again after continuing it.
            // Lend it (again) before continuing, or the command is only stopped again.
            self.lent.set(false);
            self.lend_again();
            return;
        }
        self.take_back();
        self.lent.set(false);
        // Returns once continued. In a group the shell does not manage (an orphaned group) the
        // kernel discards the signal, and the command is lent the terminal again at once.
        unsafe {
            libc::kill(0, libc::SIGTSTP);
        }
        self.lend_again();
    }

    /// Lend the terminal back and continue the command, once the terminal is this process's or
    /// already the command's. The shell may continue a job before it hands the job the terminal,
    /// or hand it over again afterwards, so this is retried on every pass rather than tried once.
    fn lend_again(&self) {
        use std::os::fd::AsRawFd;
        let fd = self.tty.as_raw_fd();
        let holder = unsafe { libc::tcgetpgrp(fd) };
        if holder == self.borrower
            || (holder == self.owner && unsafe { libc::tcsetpgrp(fd, self.borrower) } == 0)
        {
            self.lent.set(true);
            self.continue_borrower();
        }
    }

    fn continue_borrower(&self) {
        unsafe {
            libc::kill(-self.borrower, libc::SIGCONT);
        }
    }

    fn take_back(&self) {
        use std::os::fd::AsRawFd;
        let fd = self.tty.as_raw_fd();
        // This process is in the background until the terminal is back, and the kernel answers a
        // background group that changes the terminal with `SIGTTOU`, which stops it. Blocking the
        // signal for these calls is what lets a background group take the terminal back.
        unsafe {
            let mut block: libc::sigset_t = std::mem::zeroed();
            let mut before: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut block);
            libc::sigaddset(&mut block, libc::SIGTTOU);
            libc::pthread_sigmask(libc::SIG_BLOCK, &block, &mut before);
            libc::tcsetpgrp(fd, self.owner);
            if let Some(settings) = &self.settings {
                libc::tcsetattr(fd, libc::TCSADRAIN, settings);
            }
            libc::pthread_sigmask(libc::SIG_SETMASK, &before, std::ptr::null_mut());
        }
    }
}

#[cfg(unix)]
impl Drop for TerminalLoan {
    fn drop(&mut self) {
        // Not lent means this process is in the background or was never given the terminal back:
        // taking it then would take it from whoever holds it, such as the shell after `bg`.
        if self.lent.get() {
            self.take_back();
        }
    }
}

/// The signal that stopped `child`, once for each time it stops. Each stop is consumed as it is
/// reported: a child just continued can still read as stopped until it runs, and peeking would
/// report that old stop again as a new one. Without `WEXITED`, an exit is never reported or
/// reaped here.
#[cfg(unix)]
fn stop_signal(child: &std::process::Child) -> Option<libc::c_int> {
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let rc = unsafe {
        libc::waitid(
            libc::P_PID,
            child.id() as libc::id_t,
            &mut info,
            libc::WSTOPPED | libc::WNOHANG,
        )
    };
    (rc == 0 && unsafe { info.si_pid() } != 0).then(|| unsafe { info.si_status() })
}

/// Windows has no foreground process group: every process attached to a console may read it.
#[cfg(windows)]
struct TerminalLoan;

#[cfg(windows)]
impl TerminalLoan {
    fn to(_group: &CommandGroup) -> Option<Self> {
        None
    }

    fn follow_stops(&self, _child: &std::process::Child) {}
}

#[cfg(windows)]
#[derive(Debug)]
pub struct CommandGroup(pub(crate) windows_sys::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl CommandGroup {
    pub(crate) fn new(child: &std::process::Child) -> std::io::Result<Self> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        };

        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                std::ptr::from_ref(&limits).cast(),
                std::mem::size_of_val(&limits) as u32,
            ) == 0
                || AssignProcessToJobObject(job, child.as_raw_handle() as _) == 0
            {
                windows_sys::Win32::Foundation::CloseHandle(job);
                return Err(std::io::Error::last_os_error());
            }
            Ok(Self(job))
        }
    }

    pub(crate) fn terminate(&self, child: &mut std::process::Child) {
        unsafe {
            windows_sys::Win32::System::JobObjects::TerminateJobObject(self.0, 1);
        }
        let _ = child.kill();
        let _ = child.wait();
    }

    /// Reap `child` if it has exited on its own, killing whatever it left in the job first.
    ///
    /// Windows carries no pid-reuse hazard here: the handle names the job directly, so terminating
    /// after the child is reaped still names the same job. The method exists to give the callers
    /// one shape across platforms - see the Unix half for what it is protecting against there.
    pub(crate) fn reap_if_exited(
        &self,
        child: &mut std::process::Child,
    ) -> std::io::Result<Option<std::process::ExitStatus>> {
        let Some(status) = child.try_wait()? else {
            return Ok(None);
        };
        unsafe {
            windows_sys::Win32::System::JobObjects::TerminateJobObject(self.0, 1);
        }
        Ok(Some(status))
    }

    /// As [`Self::reap_if_exited`]. Nothing is spared: OpenSSH for Windows shares no connections,
    /// and closing the job ends whatever is left in it anyway.
    fn reap_if_exited_unless(
        &self,
        child: &mut std::process::Child,
        _spare: impl FnOnce(Option<i32>) -> bool,
    ) -> std::io::Result<Option<std::process::ExitStatus>> {
        self.reap_if_exited(child)
    }
}

#[cfg(windows)]
impl Drop for CommandGroup {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

impl ShellCommand {
    pub fn new(program: impl Into<String>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
        }
    }

    #[must_use]
    pub fn arg(mut self, arg: impl Into<String>) -> Self {
        self.args.push(arg.into());
        self
    }

    /// Flatten to the wire/argv form: `[program, …args]`.
    pub fn as_argv(&self) -> Vec<String> {
        let mut argv = Vec::with_capacity(1 + self.args.len());
        argv.push(self.program.clone());
        argv.extend(self.args.iter().cloned());
        argv
    }

    /// Parse the wire/argv form back into a [`ShellCommand`]. `None` for an empty argv (the
    /// caller should treat that as "not configured" and fall through to a resolver default rather
    /// than spawning a program with an empty name).
    pub fn from_argv(argv: &[String]) -> Option<Self> {
        let (program, args) = argv.split_first()?;
        if program.is_empty() {
            return None;
        }
        Some(Self {
            program: program.clone(),
            args: args.to_vec(),
        })
    }
}

/// Environment inputs needed to resolve shell launch policies, injectable for testability (mirrors
/// [`super::paths::PlatformEnv`]) rather than reading `std::env` directly inside the resolvers.
#[derive(Clone, Debug, Default)]
pub struct ShellEnv {
    /// `$SHELL` (Unix/macOS only), if set to a non-empty value.
    pub shell_var: Option<String>,
    /// `%COMSPEC%` (Windows only), if set to a non-empty value.
    pub comspec: Option<String>,
    /// Directories to search for a program on Windows, in `PATH` order.
    pub windows_path_dirs: Vec<std::path::PathBuf>,
    /// `%PATHEXT%` split into extensions (`.COM`, `.EXE`, `.BAT`, …), in precedence order. Empty
    /// on Unix, which has no such concept.
    pub windows_path_exts: Vec<String>,
}

impl ShellEnv {
    pub fn from_process() -> Self {
        Self {
            shell_var: non_empty_env("SHELL"),
            comspec: non_empty_env("COMSPEC"),
            windows_path_dirs: std::env::var_os("PATH")
                .map(|path| std::env::split_paths(&path).collect())
                .unwrap_or_default(),
            windows_path_exts: windows_path_exts(),
        }
    }
}

/// `%PATHEXT%`, split and normalized. Falls back to the documented Windows default when the
/// variable is unset - which happens more often than one would like (a bare `CreateProcess`
/// environment, a service, a CI shell), and a `PATHEXT`-less lookup would find nothing at all.
fn windows_path_exts() -> Vec<String> {
    const DEFAULT: &str = ".COM;.EXE;.BAT;.CMD";
    if !cfg!(windows) {
        return Vec::new();
    }
    non_empty_env("PATHEXT")
        .unwrap_or_else(|| DEFAULT.to_string())
        .split(';')
        .map(|ext| ext.trim().to_string())
        .filter(|ext| ext.starts_with('.'))
        .collect()
}

fn non_empty_env(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|value| !value.is_empty())
}

/// Find `program` on the current process's `PATH`, honoring `%PATHEXT%` (cross-platform plan
/// Phase 10, "Windows `PATH`/`PATHEXT` command lookup").
///
/// Returns the resolved absolute path, or `None` if nothing matches. A `program` that already
/// contains a separator is treated as a path, not a name to search for - the same rule the OS's own
/// loader applies.
///
/// Windows-only: on Unix, `Command::new` resolves a bare program name against `PATH` itself, so
/// there is nothing for a caller here to do that the OS does not already do correctly.
#[cfg(windows)]
pub fn lookup_program(program: &str) -> Option<std::path::PathBuf> {
    lookup_program_in(program, &ShellEnv::from_process())
}

fn lookup_program_in(program: &str, env: &ShellEnv) -> Option<std::path::PathBuf> {
    if program.contains('/') || (cfg!(windows) && program.contains('\\')) {
        let path = std::path::PathBuf::from(program);
        return path.is_file().then_some(path);
    }
    for dir in &env.windows_path_dirs {
        // An explicit extension (`pwsh.exe`) is tried as given before any PATHEXT expansion, so a
        // caller that already knows the exact file name never pays for a fruitless `.COM` probe -
        // and, on Unix, so the extensionless name is the only thing tried at all.
        let exact = dir.join(program);
        if exact.is_file() {
            return Some(exact);
        }
        for ext in &env.windows_path_exts {
            let candidate = dir.join(format!("{program}{ext}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Directories programs are commonly installed to that a long-running process may not have on its
/// `PATH`, such as one started before the user's shell added them.
fn user_program_dirs() -> Vec<std::path::PathBuf> {
    const IN_HOME: &[&str] = &[
        ".local/bin",
        ".local/share/mise/shims",
        ".npm-global/bin",
        ".bun/bin",
        ".cargo/bin",
        ".volta/bin",
    ];
    let home = super::paths::home_directory().map(std::path::PathBuf::from);
    let mut dirs: Vec<_> = home
        .iter()
        .flat_map(|home| IN_HOME.iter().map(|dir| home.join(dir)))
        .collect();
    if cfg!(unix) {
        dirs.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(Into::into));
    }
    dirs
}

/// Finds the absolute path of an installed program, on `PATH` first and then where installers
/// commonly put one. Reads directories, which can be slow on a network or WSL mount.
pub struct ProgramFinder {
    dirs: Vec<std::path::PathBuf>,
    #[cfg(windows)]
    exts: Vec<String>,
}

impl ProgramFinder {
    pub fn from_process() -> Self {
        let mut dirs: Vec<_> = std::env::var_os("PATH")
            .map(|path| std::env::split_paths(&path).collect())
            .unwrap_or_default();
        dirs.extend(user_program_dirs());
        // A relative entry would name another program in the pane's directory than it does here.
        dirs.retain(|dir| dir.is_absolute());
        Self {
            dirs,
            #[cfg(windows)]
            exts: windows_path_exts(),
        }
    }

    /// `None` when nothing by the bare name `program` can be run.
    pub fn find(&self, program: &str) -> Option<std::path::PathBuf> {
        if program.contains(['/', '\\']) {
            return None;
        }
        self.dirs.iter().find_map(|dir| self.find_in(dir, program))
    }

    #[cfg(unix)]
    fn find_in(&self, dir: &std::path::Path, program: &str) -> Option<std::path::PathBuf> {
        Some(dir.join(program)).filter(|path| is_executable_file(path))
    }

    /// Only names `%PATHEXT%` makes runnable: npm puts a shell script without an extension beside
    /// the `.cmd` that Windows can start.
    #[cfg(windows)]
    fn find_in(&self, dir: &std::path::Path, program: &str) -> Option<std::path::PathBuf> {
        let runnable = |name: &str| {
            let name = name.to_ascii_lowercase();
            self.exts
                .iter()
                .any(|ext| name.ends_with(&ext.to_ascii_lowercase()))
        };
        std::iter::once(program.to_string())
            .filter(|name| runnable(name))
            .chain(self.exts.iter().map(|ext| format!("{program}{ext}")))
            .map(|name| dir.join(name))
            .find(|path| path.is_file())
    }
}

/// The comparable form of an executable name: basename only, lowercased, with a Windows `.exe`
/// suffix dropped. Use it whenever two spellings of the same program have to be recognized as
/// one - a shell-reported `ZSH.EXE` against a configured `zsh`, an inspector's absolute path
/// against the name a pane reports running.
pub fn normalized_program_name(program: &str) -> String {
    let basename = std::path::Path::new(program)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(program);
    let normalized = basename.to_ascii_lowercase();
    normalized
        .strip_suffix(".exe")
        .unwrap_or(&normalized)
        .to_string()
}

/// Whether `program` names an executable available to the current process.
pub fn program_exists(program: &str) -> bool {
    #[cfg(windows)]
    {
        lookup_program(program).is_some()
    }
    #[cfg(unix)]
    {
        if program.contains('/') {
            return is_executable_file(std::path::Path::new(program));
        }
        std::env::var_os("PATH").is_some_and(|path| program_on_path(program, &path))
    }
}

/// Whether the bare name `program` is an executable file in one of `path`'s directories.
#[cfg(unix)]
pub fn program_on_path(program: &str, path: &std::ffi::OsStr) -> bool {
    std::env::split_paths(path).any(|dir| is_executable_file(&dir.join(program)))
}

#[cfg(unix)]
fn is_executable_file(path: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;

    path.metadata()
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

/// Whether starting `program` - a path, or a name looked up on `PATH` - runs the file at
/// `executable` itself.
///
/// A symlink or hard link (`vi` to `vim`, a rustup proxy) does: the process is the program, so its
/// arguments are the ones it was given. A wrapper script that `exec -a "$0"`s an interpreter does
/// not, even though the process still carries the wrapper's name as `argv[0]`. Anything that cannot
/// be resolved is not shown to be the same file.
pub fn program_launches(program: &str, executable: &std::path::Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;

        let identity = |path: &std::path::Path| {
            path.metadata()
                .ok()
                .filter(|metadata| metadata.is_file())
                .map(|metadata| (metadata.dev(), metadata.ino()))
        };
        let Some(target) = identity(executable) else {
            return false;
        };
        if program.contains('/') {
            return identity(std::path::Path::new(program)) == Some(target);
        }
        std::env::var_os("PATH").is_some_and(|path| {
            std::env::split_paths(&path)
                .map(|dir| dir.join(program))
                .find(|candidate| program_exists(&candidate.to_string_lossy()))
                .is_some_and(|candidate| identity(&candidate) == Some(target))
        })
    }
    #[cfg(windows)]
    {
        let canonical = |path: &std::path::Path| std::fs::canonicalize(path).ok();
        lookup_program(program)
            .and_then(|path| canonical(&path))
            .is_some_and(|path| Some(path) == canonical(executable))
    }
}

/// Locate the script boundary in a borrowed-name Node invocation. This deliberately accepts only
/// a small option vocabulary: skipping arbitrary dash-prefixed words can mistake an option's
/// value for the script. Unsupported interpreters and options retain the name-only fallback.
pub(crate) fn wrapper_script_position(
    executable: &std::path::Path,
    argv: &[String],
) -> Option<usize> {
    if !matches!(
        executable.file_name()?.to_str()?,
        "node" | "nodejs" | "node.exe"
    ) {
        return None;
    }
    let position = node_script_position(argv)?;
    let script = std::path::Path::new(argv.get(position)?);
    if !script.is_absolute() || !script.is_file() {
        return None;
    }
    let script = script.canonicalize().ok()?;
    let beside_launcher = [Some(executable), argv.first().map(std::path::Path::new)]
        .into_iter()
        .flatten()
        .filter_map(|path| path.canonicalize().ok())
        .any(|path| path.parent() == script.parent());
    beside_launcher.then_some(position)
}

fn node_script_position(argv: &[String]) -> Option<usize> {
    let mut position = 1;
    loop {
        match argv.get(position)?.as_str() {
            "--use-system-ca" => position += 1,
            "-r" | "--require" => {
                argv.get(position + 1)?;
                position += 2;
            }
            option if option.starts_with("--require=") => position += 1,
            "--" => {
                position += 1;
                break;
            }
            option if option.starts_with('-') => return None,
            _ => break,
        }
    }
    Some(position)
}

/// `login_shell`: whether a pane's interactive shell starts as a login shell, reading the login
/// files (`~/.zprofile`, `~/.bash_profile`, `~/.profile`, …) where `PATH` is usually set.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LoginShell {
    /// Login shells on macOS, where every terminal starts one; plain shells elsewhere.
    #[default]
    Auto,
    Always,
    /// Add nothing. A login flag the user put in `shell` still applies.
    Never,
}

impl LoginShell {
    pub fn id(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Always => "always",
            Self::Never => "never",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "always" => Some(Self::Always),
            "never" => Some(Self::Never),
            _ => None,
        }
    }

    fn wanted_on(self, host: ShellHost) -> bool {
        match self {
            Self::Auto => host == ShellHost::MacOs,
            Self::Always => true,
            Self::Never => false,
        }
    }
}

/// The OS a shell launch is resolved for, passed in so every branch is testable on any host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShellHost {
    MacOs,
    Windows,
    OtherUnix,
}

impl ShellHost {
    fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(windows) {
            Self::Windows
        } else {
            Self::OtherUnix
        }
    }
}

/// A shell's lowercased program name without directory or `.exe`, for matching shell families.
pub(crate) fn shell_name(program: &str) -> String {
    let name = program
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(program)
        .to_ascii_lowercase();
    match name.strip_suffix(".exe") {
        Some(stem) => stem.to_string(),
        None => name,
    }
}

/// Whether `args` already ask `shell` to start as a login shell.
pub(crate) fn is_login_shell(shell: &ShellCommand) -> bool {
    if matches!(shell_name(&shell.program).as_str(), "pwsh" | "powershell") {
        return shell
            .args
            .iter()
            .any(|arg| arg.eq_ignore_ascii_case("-login") || arg.eq_ignore_ascii_case("-l"));
    }
    shell.args.iter().any(|arg| is_login_arg(arg))
}

/// Whether `arg` starts a POSIX-style shell as a login shell: `--login`, `-l`, or `l` among
/// bundled short options, as in `-il`.
pub(crate) fn is_login_arg(arg: &str) -> bool {
    if arg == "--login" {
        return true;
    }
    arg.strip_prefix('-').is_some_and(|options| {
        !options.starts_with('-')
            && options.contains('l')
            && options.chars().all(|option| option.is_ascii_alphabetic())
    })
}

/// `shell` with its login flag added when `login` asks for one on `host`.
///
/// Each shell is told with its own flag rather than the `-` prefix on `argv[0]` that `login(1)`
/// uses, because a pane's launch is an argv that crosses the session wire. A shell this does not
/// recognize starts unchanged, as does one whose arguments already make it a login shell.
fn with_login_flag(shell: ShellCommand, login: LoginShell, host: ShellHost) -> ShellCommand {
    if !login.wanted_on(host) || is_login_shell(&shell) {
        return shell;
    }
    let flag = match shell_name(&shell.program).as_str() {
        // bash takes long options only before short ones, so its flag is the long spelling.
        "bash" => "--login",
        "sh" | "zsh" | "ksh" | "mksh" | "dash" | "ash" | "yash" | "fish" | "nu" | "xonsh" => "-l",
        // csh and tcsh accept `-l` only as their sole argument.
        "csh" | "tcsh" if shell.args.is_empty() => "-l",
        // `-Login` is Unix-only and must come first.
        "pwsh" if host != ShellHost::Windows => "-Login",
        _ => return shell,
    };
    let mut args = Vec::with_capacity(shell.args.len() + 1);
    args.push(flag.to_string());
    args.extend(shell.args);
    ShellCommand {
        program: shell.program,
        args,
    }
}

/// Resolve the interactive-shell launch policy. `configured` is the user's `shell` config value
/// (already normalized to argv form by `config::file`); empty is treated as "not configured".
/// `login` then adds the shell's login flag (see [`LoginShell`]).
pub fn resolve_interactive_shell(
    configured: Option<&[String]>,
    env: &ShellEnv,
    login: LoginShell,
) -> ShellCommand {
    with_login_flag(
        configured_or_default_shell(configured, env),
        login,
        ShellHost::current(),
    )
}

fn configured_or_default_shell(configured: Option<&[String]>, env: &ShellEnv) -> ShellCommand {
    if let Some(command) = configured.and_then(ShellCommand::from_argv) {
        return command;
    }
    if cfg!(windows) {
        windows_interactive_shell(env)
    } else {
        ShellCommand::new(
            env.shell_var
                .clone()
                .unwrap_or_else(|| "/bin/sh".to_string()),
        )
    }
}

fn windows_interactive_shell(env: &ShellEnv) -> ShellCommand {
    for candidate in ["pwsh.exe", "powershell.exe"] {
        if lookup_program_in(candidate, env).is_some() {
            return ShellCommand::new(candidate).arg("-NoLogo");
        }
    }
    ShellCommand::new(env.comspec.clone().unwrap_or_else(|| "cmd.exe".to_string()))
}

/// Resolve the command-runner launch policy: the shell used to run one-off command lines
/// (pane/popup commands, hooks, workbar `command:` segments, `[keys] run`, control-socket run
/// requests; profile commands instead replay through the interactive shell - see
/// [`crate::state::PaneIdentity::replay`]). Never probes the environment for "the best" shell - only the
/// user's explicit `command_shell` override (if any) or the fixed per-platform default - so a
/// config snippet using it behaves identically on every machine.
pub fn resolve_command_shell(configured: Option<&[String]>, env: &ShellEnv) -> ShellCommand {
    if let Some(command) = configured.and_then(ShellCommand::from_argv) {
        return command;
    }
    if cfg!(windows) {
        windows_command_shell(env)
    } else {
        ShellCommand::new("/bin/sh").arg("-c")
    }
}

fn windows_command_shell(env: &ShellEnv) -> ShellCommand {
    ShellCommand::new(env.comspec.clone().unwrap_or_else(|| "cmd.exe".to_string()))
        .arg("/D")
        .arg("/S")
        .arg("/C")
}

/// Resolve both launch policies at once, in the flattened argv form the wire protocol carries
/// (see `ClientMessage::SpawnPane`). Convenience wrapper over [`resolve_interactive_shell`] and
/// [`resolve_command_shell`] for call sites that only need the argv, not the [`ShellCommand`].
pub fn resolve_launch_argv(
    shell: Option<&[String]>,
    command_shell: Option<&[String]>,
    env: &ShellEnv,
    login: LoginShell,
) -> (Vec<String>, Vec<String>) {
    (
        resolve_interactive_shell(shell, env, login).as_argv(),
        resolve_command_shell(command_shell, env).as_argv(),
    )
}

/// Quote one literal POSIX shell argument. This can also quote a complete script as the single
/// argument after `sh -c`; it does not quote Fish, PowerShell, or cmd.exe input.
pub fn quote_posix_arg(word: &str) -> String {
    format!("'{}'", word.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bounded_command_is_never_marked_as_running_in_a_pane() {
        assert!(
            bounded_command("true", &[] as &[&str], &[])
                .get_envs()
                .any(|(key, value)| key == crate::pane::TERMINAL_MARKER_ENV && value.is_none())
        );
        // A caller that names the marker itself still gets it.
        let explicit = [(
            crate::pane::TERMINAL_MARKER_ENV.to_string(),
            "1".to_string(),
        )];
        assert!(
            bounded_command("true", &[] as &[&str], &explicit)
                .get_envs()
                .any(|(key, value)| key == crate::pane::TERMINAL_MARKER_ENV
                    && value == Some("1".as_ref()))
        );
    }

    #[cfg(unix)]
    #[test]
    fn posix_arguments_round_trip_hostile_text() {
        for word in [
            "",
            "plain",
            "it's",
            "two words",
            "; echo injected",
            "$HOME",
            "`whoami`",
            "first\nsecond",
            "' ; $x `id`\n",
        ] {
            let quoted = quote_posix_arg(word);
            let output = std::process::Command::new("sh")
                .args(["-c", &format!("printf '%s' {quoted}")])
                .output()
                .unwrap();
            assert!(output.status.success());
            assert_eq!(output.stdout, word.as_bytes());
        }
    }

    #[cfg(unix)]
    #[test]
    fn posix_script_argument_is_literal_through_sh_c() {
        let script = "printf '%s' 'apostrophe: '\\'' ; $HOME `id`\n'";
        let command = format!("sh -c {}", quote_posix_arg(script));
        let output = std::process::Command::new("sh")
            .args(["-c", &command])
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", output);
        assert_eq!(output.stdout, b"apostrophe: ' ; $HOME `id`\n");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_busy_executable_starts_once_its_writer_closes() {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;
        let mut executable = tempfile::NamedTempFile::new().unwrap();
        executable.write_all(b"#!/bin/sh\nexit 0\n").unwrap();
        executable
            .as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o700))
            .unwrap();
        let (file, path) = executable.into_parts();
        let mut writer = Some(file);
        let mut command = std::process::Command::new(&path);
        // Keep the write handle open through the first actual exec. Close it only when the
        // retry waits, reproducing the transient busy window without a timing assertion. The
        // wait still sleeps: a test forking on another thread can inherit the writer until it
        // execs, which is the very race the backoff exists for.
        let mut child = retry_executable_busy(
            || command.spawn(),
            |delay| {
                drop(writer.take());
                std::thread::sleep(delay);
            },
        )
        .unwrap();
        assert!(
            writer.is_none(),
            "the initial exec must encounter the held writer"
        );
        assert!(child.wait().unwrap().success());
    }

    #[test]
    fn spawn_failures_other_than_busy_are_not_retried() {
        let result: std::io::Result<()> = retry_executable_busy(
            || Err(std::io::ErrorKind::PermissionDenied.into()),
            |_| panic!("permanent failures must not be retried"),
        );
        assert_eq!(
            result.unwrap_err().kind(),
            std::io::ErrorKind::PermissionDenied
        );
    }

    #[test]
    fn an_executable_that_stays_busy_eventually_fails() {
        let mut attempts = 0;
        let result: std::io::Result<()> = retry_executable_busy(
            || {
                attempts += 1;
                assert!(attempts < 100, "busy retries must be bounded");
                Err(std::io::ErrorKind::ExecutableFileBusy.into())
            },
            |_| {},
        );
        assert_eq!(
            result.unwrap_err().kind(),
            std::io::ErrorKind::ExecutableFileBusy
        );
        assert!(attempts > 1, "a busy executable must be retried");
    }

    fn argv(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn shell_command_round_trips_through_argv() {
        let command = ShellCommand::new("pwsh.exe").arg("-NoLogo");
        assert_eq!(command.as_argv(), vec!["pwsh.exe", "-NoLogo"]);
        assert_eq!(ShellCommand::from_argv(&command.as_argv()), Some(command));
    }

    #[test]
    fn from_argv_rejects_empty_argv_and_empty_program() {
        assert_eq!(ShellCommand::from_argv(&[]), None);
        assert_eq!(ShellCommand::from_argv(&argv(&[""])), None);
    }

    #[cfg(unix)]
    #[test]
    fn program_exists_requires_an_executable_file() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!(
            "rozi-command-test-executable-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("editor");
        std::fs::write(&path, b"#!/bin/sh\n").unwrap();
        assert!(!program_exists(&path.to_string_lossy()));
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(program_exists(&path.to_string_lossy()));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn program_launches_follows_links_but_not_wrappers() {
        use std::os::unix::fs::PermissionsExt;

        let dir =
            std::env::temp_dir().join(format!("rozi-command-test-launches-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let executable = |name: &str| {
            let path = dir.join(name);
            std::fs::write(&path, b"#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
            path
        };
        let path_of = |name: &str| dir.join(name).to_string_lossy().into_owned();
        let node = executable("node");
        executable("agent");
        std::os::unix::fs::symlink(&node, dir.join("nodejs")).unwrap();
        std::fs::hard_link(&node, dir.join("node-hardlink")).unwrap();

        assert!(program_launches(&path_of("node"), &node));
        assert!(program_launches(&path_of("nodejs"), &node), "a symlink");
        assert!(
            program_launches(&path_of("node-hardlink"), &node),
            "a hard link"
        );
        assert!(
            !program_launches(&path_of("agent"), &node),
            "a wrapper that execs the file under its own name is a different file"
        );
        assert!(!program_launches(&path_of("missing"), &node));
        assert!(!program_launches(&path_of("node"), &dir.join("missing")));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn interactive_shell_prefers_configured_value_over_everything() {
        let env = ShellEnv {
            shell_var: Some("/bin/zsh".to_string()),
            ..ShellEnv::default()
        };
        let configured = argv(&["fish", "--login"]);
        assert_eq!(
            resolve_interactive_shell(Some(&configured), &env, LoginShell::Never),
            ShellCommand::new("fish").arg("--login")
        );
    }

    #[test]
    fn login_flag_is_each_shells_own_and_never_doubled() {
        let login = |shell: ShellCommand, host| with_login_flag(shell, LoginShell::Auto, host);
        // Auto means login shells on macOS only.
        assert_eq!(
            login(ShellCommand::new("/bin/zsh"), ShellHost::MacOs),
            ShellCommand::new("/bin/zsh").arg("-l")
        );
        assert_eq!(
            login(ShellCommand::new("/bin/zsh"), ShellHost::OtherUnix),
            ShellCommand::new("/bin/zsh")
        );
        // bash rejects a short option before a long one, so it gets `--login`, first.
        assert_eq!(
            login(ShellCommand::new("bash").arg("--norc"), ShellHost::MacOs),
            ShellCommand::new("bash").arg("--login").arg("--norc")
        );
        // A shell already told to log in is left alone, also with bundled options.
        assert_eq!(
            login(ShellCommand::new("fish").arg("--login"), ShellHost::MacOs),
            ShellCommand::new("fish").arg("--login")
        );
        assert_eq!(
            login(ShellCommand::new("bash").arg("-il"), ShellHost::MacOs),
            ShellCommand::new("bash").arg("-il")
        );
        // pwsh's flag must lead and exists only on Unix.
        assert_eq!(
            login(ShellCommand::new("pwsh").arg("-NoLogo"), ShellHost::MacOs),
            ShellCommand::new("pwsh").arg("-Login").arg("-NoLogo")
        );
        assert_eq!(
            with_login_flag(
                ShellCommand::new("pwsh.exe"),
                LoginShell::Always,
                ShellHost::Windows
            ),
            ShellCommand::new("pwsh.exe")
        );
        // csh takes `-l` only alone; an unknown shell starts unchanged.
        assert_eq!(
            login(ShellCommand::new("tcsh").arg("-f"), ShellHost::MacOs),
            ShellCommand::new("tcsh").arg("-f")
        );
        assert_eq!(
            login(ShellCommand::new("elvish"), ShellHost::MacOs),
            ShellCommand::new("elvish")
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn interactive_shell_falls_back_to_shell_env_var_then_bin_sh() {
        let env = ShellEnv {
            shell_var: Some("/bin/zsh".to_string()),
            ..ShellEnv::default()
        };
        assert_eq!(
            resolve_interactive_shell(None, &env, LoginShell::Never),
            ShellCommand::new("/bin/zsh")
        );
        assert_eq!(
            resolve_interactive_shell(None, &ShellEnv::default(), LoginShell::Never),
            ShellCommand::new("/bin/sh")
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn interactive_shell_ignores_empty_configured_argv() {
        let env = ShellEnv {
            shell_var: Some("/bin/zsh".to_string()),
            ..ShellEnv::default()
        };
        assert_eq!(
            resolve_interactive_shell(Some(&[]), &env, LoginShell::Never),
            ShellCommand::new("/bin/zsh")
        );
    }

    #[test]
    fn lookup_program_expands_pathext_and_prefers_an_exact_name() {
        let dir =
            std::env::temp_dir().join(format!("rozi-command-test-pathext-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("tool.CMD"), b"").unwrap();
        std::fs::write(dir.join("tool.EXE"), b"").unwrap();

        let env = ShellEnv {
            windows_path_dirs: vec![dir.clone()],
            windows_path_exts: vec![".EXE".to_string(), ".CMD".to_string()],
            ..ShellEnv::default()
        };

        // PATHEXT order decides between two candidates that both exist.
        assert_eq!(lookup_program_in("tool", &env), Some(dir.join("tool.EXE")));
        // A name that already carries its extension is taken as-is, never re-expanded.
        assert_eq!(
            lookup_program_in("tool.CMD", &env),
            Some(dir.join("tool.CMD"))
        );
        assert_eq!(lookup_program_in("absent", &env), None);

        // Something that is already a path is checked, not searched for.
        let exact = dir.join("tool.EXE");
        assert_eq!(
            lookup_program_in(&exact.to_string_lossy(), &env),
            Some(exact)
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn windows_interactive_shell_prefers_pwsh_then_powershell_then_comspec_then_cmd() {
        let dir = std::env::temp_dir().join(format!(
            "rozi-command-test-windows-shell-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("powershell.exe"), b"").unwrap();
        std::fs::write(dir.join("pwsh.exe"), b"").unwrap();

        let mut env = ShellEnv {
            comspec: Some(r"C:\Windows\system32\cmd.exe".to_string()),
            windows_path_dirs: vec![dir.clone()],
            ..ShellEnv::default()
        };
        assert_eq!(
            windows_interactive_shell(&env),
            ShellCommand::new("pwsh.exe").arg("-NoLogo")
        );

        std::fs::remove_file(dir.join("pwsh.exe")).unwrap();
        assert_eq!(
            windows_interactive_shell(&env),
            ShellCommand::new("powershell.exe").arg("-NoLogo")
        );

        env.windows_path_dirs.clear();
        assert_eq!(
            windows_interactive_shell(&env),
            ShellCommand::new(r"C:\Windows\system32\cmd.exe")
        );

        env.comspec = None;
        assert_eq!(
            windows_interactive_shell(&env),
            ShellCommand::new("cmd.exe")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn command_shell_prefers_configured_value() {
        let configured = argv(&["bash", "-c"]);
        assert_eq!(
            resolve_command_shell(Some(&configured), &ShellEnv::default()),
            ShellCommand::new("bash").arg("-c")
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn command_shell_default_is_deterministic_bin_sh_and_ignores_shell_env_var() {
        // Unlike resolve_interactive_shell, the command runner never reads $SHELL - it must
        // behave identically regardless of the invoking user's interactive shell choice.
        let env = ShellEnv {
            shell_var: Some("/bin/fish".to_string()),
            ..ShellEnv::default()
        };
        assert_eq!(
            resolve_command_shell(None, &env),
            ShellCommand::new("/bin/sh").arg("-c")
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn resolve_launch_argv_resolves_both_policies_independently() {
        let env = ShellEnv {
            shell_var: Some("/bin/fish".to_string()),
            ..ShellEnv::default()
        };
        let (shell, command_shell) = resolve_launch_argv(None, None, &env, LoginShell::Never);
        assert_eq!(shell, vec!["/bin/fish".to_string()]);
        assert_eq!(command_shell, vec!["/bin/sh".to_string(), "-c".to_string()]);
    }

    #[test]
    fn command_shell_windows_default_uses_comspec_with_fixed_flags() {
        // `windows_command_shell` has no OS-specific dependency (just string building), so it is
        // exercised directly here regardless of host OS; only the `cfg!(windows)` dispatch in
        // `resolve_command_shell`/`resolve_interactive_shell` is unverified on this Linux host.
        let env = ShellEnv {
            comspec: Some(r"C:\Windows\system32\cmd.exe".to_string()),
            ..ShellEnv::default()
        };
        assert_eq!(
            windows_command_shell(&env),
            ShellCommand::new(r"C:\Windows\system32\cmd.exe")
                .arg("/D")
                .arg("/S")
                .arg("/C")
        );
        assert_eq!(
            windows_command_shell(&ShellEnv::default()),
            ShellCommand::new("cmd.exe").arg("/D").arg("/S").arg("/C")
        );
    }

    #[cfg(unix)]
    #[test]
    fn bounded_shell_command_enforces_capture_limit_and_status() {
        // A shell builtin produces twice the capture limit without an external program
        // whose failure could be hidden by the final exit status. This tests capture, not timing;
        // leave room for the shell and reader threads to run on a busy CI host.
        let output = run_bounded_shell_command(
            &ShellCommand::new("/bin/sh").arg("-c"),
            "printf '%131072s' '' && printf err >&2 && exit 7",
            std::time::Duration::from_secs(10),
            64 * 1024,
        )
        .unwrap();
        assert!(
            !output.timed_out,
            "capture command timed out: status {:?}, stdout {} bytes, stderr {:?}",
            output.status,
            output.stdout.len(),
            output.stderr,
        );
        assert_eq!(output.status, Some(7), "stderr: {:?}", output.stderr);
        assert_eq!(output.stdout.len(), 64 * 1024);
        assert!(output.stdout.iter().all(|byte| *byte == b' '));
        assert_eq!(output.stderr, b"err");
    }

    #[cfg(unix)]
    #[test]
    fn an_observed_command_shows_its_output_as_it_arrives() {
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = seen.clone();
        let output = run_observed_shell_command(
            &ShellCommand::new("/bin/sh").arg("-c"),
            "printf 'one\\n' && printf 'two\\n' >&2 && exit 3",
            std::time::Duration::from_secs(10),
            1024,
            std::sync::Arc::new(move |stream: OutputStream, chunk: &[u8]| {
                sink.lock().unwrap().push((stream, chunk.to_vec()));
            }),
            std::sync::Arc::new(CommandStop::default()),
        )
        .unwrap();
        assert_eq!(output.status, Some(3));
        let seen = seen.lock().unwrap().clone();
        let from = |wanted: OutputStream| -> Vec<u8> {
            seen.iter()
                .filter(|(stream, _)| *stream == wanted)
                .flat_map(|(_, chunk)| chunk.clone())
                .collect()
        };
        assert_eq!(from(OutputStream::Stdout), b"one\n");
        assert_eq!(from(OutputStream::Stderr), b"two\n");
        assert_eq!(output.stdout, b"one\n", "observing keeps the capture");
    }

    /// The owner stopping a command ends it and what it started, and is told once that is done,
    /// rather than leaving it running on a thread nobody watches.
    #[cfg(unix)]
    #[test]
    fn stopping_an_observed_command_ends_its_group_and_reports_it_gone() {
        let root = tempfile::tempdir().unwrap();
        let pid_file = root.path().join("descendant");
        let stop = std::sync::Arc::new(CommandStop::default());
        let runner = {
            let stop = stop.clone();
            let script = format!("sleep 30 & echo $! > {} ; wait", pid_file.display());
            std::thread::spawn(move || {
                run_observed_shell_command(
                    &ShellCommand::new("/bin/sh").arg("-c"),
                    &script,
                    std::time::Duration::from_secs(60),
                    1024,
                    std::sync::Arc::new(|_: OutputStream, _: &[u8]| {}),
                    stop,
                )
            })
        };
        let started = std::time::Instant::now();
        while std::fs::read_to_string(&pid_file).map_or(true, |pid| pid.trim().is_empty()) {
            assert!(started.elapsed() < std::time::Duration::from_secs(10));
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let descendant: u32 = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();

        let stopping = std::time::Instant::now();
        stop.stop_and_wait(std::time::Duration::from_secs(5));
        assert!(stopping.elapsed() < std::time::Duration::from_secs(2));
        let output = runner.join().unwrap().unwrap();
        assert_eq!(output.status, None, "a stopped command has no exit status");
        assert!(!output.timed_out);
        let gone = std::time::Instant::now();
        while process_is_alive(descendant) {
            assert!(
                gone.elapsed() < std::time::Duration::from_secs(2),
                "descendant {descendant} outlived the stop"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[cfg(unix)]
    #[test]
    fn bounded_shell_command_times_out_and_terminates_its_group() {
        let started = std::time::Instant::now();
        let output = run_bounded_shell_command(
            &ShellCommand::new("/bin/sh").arg("-c"),
            "sleep 10 & wait",
            std::time::Duration::from_millis(50),
            1024,
        )
        .unwrap();
        assert!(output.timed_out);
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
    }

    #[cfg(unix)]
    #[test]
    fn bounded_command_deadline_includes_a_blocked_stdin_transfer() {
        let mut command = std::process::Command::new("/bin/sh");
        command.args(["-c", "sleep 10 & wait"]);
        let started = std::time::Instant::now();
        let output = run_bounded_command(
            &mut command,
            Some(Box::new(std::io::Cursor::new(vec![0; 1024 * 1024]))),
            std::time::Duration::from_millis(50),
            1024,
        )
        .unwrap();
        assert!(output.timed_out);
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
    }

    /// Stands in for the `ProxyCommand` of a connection `ssh` left open: it stays in the group and
    /// holds the inherited output open.
    #[cfg(unix)]
    #[test]
    fn an_ssh_that_ran_its_command_keeps_the_helper_of_its_shared_connection() {
        let root = tempfile::tempdir().unwrap();
        let helper_after = |exit: i32, timeout: std::time::Duration| {
            let pid_file = root.path().join(format!("helper-{exit}"));
            let mut command = std::process::Command::new("/bin/sh");
            command
                .args([
                    "-c",
                    "sleep 20 & echo $! > \"$0\"; echo answer; [ \"$1\" = -1 ] && wait; exit \"$1\"",
                ])
                .arg(&pid_file)
                .arg(exit.to_string());
            let started = std::time::Instant::now();
            let output = run_bounded_ssh_command(&mut command, None, timeout, 1024, false).unwrap();
            assert!(
                started.elapsed() < std::time::Duration::from_secs(10),
                "waited for a helper that outlives the command"
            );
            assert_eq!(output.stdout, b"answer\n");
            let pid: libc::pid_t = std::fs::read_to_string(pid_file)
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            let alive = !process_is_gone(pid);
            unsafe { libc::kill(pid, libc::SIGKILL) };
            (output, alive)
        };
        let patient = std::time::Duration::from_secs(10);
        // The first probe of a POSIX host fails there, after ssh opened the shared connection.
        for exit in [0, 127] {
            let (output, alive) = helper_after(exit, patient);
            assert_eq!(output.status, Some(exit));
            assert!(alive, "the shared connection died after status {exit}");
        }
        let (output, alive) = helper_after(255, patient);
        assert_eq!(output.status, Some(255));
        assert!(!alive, "a failed ssh left its helper running");
        let (output, alive) = helper_after(-1, std::time::Duration::from_millis(200));
        assert!(output.timed_out);
        assert!(!alive, "a timed out ssh left its helper running");
    }

    /// Whether `pid` stops running soon: a killed process stays visible until init reaps it.
    #[cfg(unix)]
    fn process_is_gone(pid: libc::pid_t) -> bool {
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        while std::time::Instant::now() < deadline {
            if !process_is_alive(pid as u32) {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        false
    }

    #[test]
    fn bounded_command_closes_inherited_output_after_parent_exit() {
        let root = tempfile::tempdir().unwrap();
        let ready = root.path().join("descendant-ready");
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "platform::command::tests::inherited_output_child",
                "--nocapture",
            ])
            .env("ROZI_INHERITED_OUTPUT_CHILD", "parent")
            .env("ROZI_INHERITED_OUTPUT_READY", &ready);
        let timeout = std::time::Duration::from_secs(10);
        let started = std::time::Instant::now();
        let output = run_bounded_command(&mut command, None, timeout, 4096).unwrap();
        assert_eq!(output.status, Some(0), "{output:?}");
        assert!(!output.timed_out, "{output:?}");
        assert!(
            started.elapsed() < timeout,
            "collector waited for a descendant's inherited pipe"
        );
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("descendant stdout"),
            "{output:?}"
        );
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("descendant stderr"),
            "{output:?}"
        );
        #[cfg(windows)]
        {
            let pid = std::fs::read_to_string(ready).unwrap().parse().unwrap();
            assert!(
                !process_is_alive(pid),
                "descendant {pid} survived job cleanup"
            );
        }
    }

    #[test]
    #[expect(
        clippy::zombie_processes,
        reason = "the bounded runner must reap the parent and terminate its orphaned descendant"
    )]
    fn inherited_output_child() {
        let Ok(role) = std::env::var("ROZI_INHERITED_OUTPUT_CHILD") else {
            return;
        };
        let ready = std::env::var_os("ROZI_INHERITED_OUTPUT_READY").unwrap();
        if role == "descendant" {
            use std::io::Write;
            println!("descendant stdout");
            eprintln!("descendant stderr");
            std::io::stdout().flush().unwrap();
            std::io::stderr().flush().unwrap();
            std::fs::write(ready, std::process::id().to_string()).unwrap();
            std::thread::sleep(std::time::Duration::from_secs(30));
            return;
        }
        let _descendant = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "platform::command::tests::inherited_output_child",
                "--nocapture",
            ])
            .env("ROZI_INHERITED_OUTPUT_CHILD", "descendant")
            .spawn()
            .unwrap();
        let started = std::time::Instant::now();
        while !std::path::Path::new(&ready).exists() {
            assert!(
                started.elapsed() < std::time::Duration::from_secs(10),
                "descendant never became ready"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[cfg(unix)]
    #[test]
    fn bounded_argv_command_preserves_argument_boundaries() {
        let output = run_bounded_argv_command(
            "/usr/bin/printf",
            &["%s|%s", "a path with spaces", "literal;$(not-a-command)"],
            std::time::Duration::from_secs(2),
            1024,
        )
        .unwrap();
        assert_eq!(
            output.stdout,
            b"a path with spaces|literal;$(not-a-command)"
        );
        assert_eq!(output.status, Some(0));
        assert!(!output.timed_out);
    }
}
