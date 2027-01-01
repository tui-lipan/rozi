//! Independently owned SSH local port forwarding (`ssh -N -L ...`).
//!
//! Each tunnel owns its own `ssh` child process and process group / job object rather than riding
//! on Rozi's shared `ControlMaster`, so dropping a [`ForwardHandle`] tears down the listener
//! deterministically without affecting any session attachment.

use std::io::{self, BufRead, BufReader, Read};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, TcpListener};
use std::process::{ChildStderr, Command, Stdio};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::config::RemoteConfig;
use crate::platform::command::{CommandGroup, configure_command_group, kill_on_supervisor_death};

use super::{
    RemoteTarget, ResolvedRemote, SshMultiplexing, append_ssh_destination, ssh_base_command_with,
    validate_remote_target,
};

const READY_POLL_INTERVAL: Duration = Duration::from_millis(20);
const STEADY_POLL_INTERVAL: Duration = Duration::from_millis(200);
const MAX_BIND_RETRIES: u32 = 3;
const STDERR_CAPTURE_CAP: usize = 16 * 1024;

/// Which host the remote `sshd` connects to at the far end of a tunnel.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ForwardHost {
    /// Remote `localhost`, letting the remote host's resolver pick IPv4 or IPv6 loopback.
    Localhost,
    /// Remote IPv4 loopback (`127.0.0.1`). Covers `127.0.0.1` and `0.0.0.0`.
    Ipv4Loopback,
    /// Remote IPv6 loopback (`::1`). Covers `::1` and `::`.
    Ipv6Loopback,
    /// An explicit remote host (for example `127.0.0.2` or `database.internal`).
    Host(String),
}

impl ForwardHost {
    /// Host token passed to `ssh -L` on the remote side.
    pub fn connect_host(&self) -> &str {
        match self {
            Self::Localhost => "localhost",
            Self::Ipv4Loopback => "127.0.0.1",
            Self::Ipv6Loopback => "::1",
            Self::Host(host) => host.as_str(),
        }
    }

    /// Compact host label for UI display.
    pub fn display_label(&self) -> &str {
        match self {
            Self::Localhost => "localhost",
            Self::Ipv4Loopback => "127.0.0.1",
            Self::Ipv6Loopback => "::1",
            Self::Host(host) => host.as_str(),
        }
    }

    /// Classify a loopback or wildcard IP address into its remote forward target.
    pub fn from_loopback_ip(ip: IpAddr) -> Option<Self> {
        match ip {
            IpAddr::V4(ip) => {
                if ip == Ipv4Addr::LOCALHOST || ip.is_unspecified() {
                    Some(Self::Ipv4Loopback)
                } else if ip.is_loopback() {
                    Some(Self::Host(ip.to_string()))
                } else {
                    None
                }
            }
            IpAddr::V6(ip) => {
                if ip.is_unspecified() || ip == Ipv6Addr::LOCALHOST {
                    Some(Self::Ipv6Loopback)
                } else if let Some(v4) = ip.to_ipv4_mapped() {
                    Self::from_loopback_ip(IpAddr::V4(v4))
                } else {
                    None
                }
            }
        }
    }

    /// Parse and validate a user-entered remote forward host.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim().trim_start_matches('[').trim_end_matches(']');
        validate_connect_host(trimmed)?;
        if trimmed.eq_ignore_ascii_case("localhost") {
            return Ok(Self::Localhost);
        }
        if let Ok(ip) = trimmed.parse::<IpAddr>()
            && let Some(loopback) = Self::from_loopback_ip(ip)
        {
            return Ok(loopback);
        }
        Ok(Self::Host(trimmed.to_string()))
    }
}

/// Stable client-global identity of a port forward.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ForwardKey {
    pub target: RemoteTarget,
    pub remote_host: ForwardHost,
    pub remote_port: u16,
}

/// How a forward chooses its initial local loopback bind port before its first `Ready`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LocalPortMode {
    /// Try the requested or remote port first, falling back to an ephemeral port if unavailable.
    #[default]
    Auto,
    /// Bind only the exact requested local port, failing if it is unavailable.
    Exact,
}

/// Concrete SSH forward parameters for one `ssh -N -L` process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForwardSpec {
    pub target: RemoteTarget,
    pub connect_host: String,
    pub remote_port: u16,
    pub local_port: u16,
    /// Refuse remapping `local_port` on bind conflicts even before the first `Ready`
    /// (for example when using an explicit local port or restarting a previously pinned forward).
    pub pin_local_port: bool,
}

/// Lifecycle notifications emitted by a [`ForwardHandle`] worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ForwardEvent {
    Ready { local_port: u16 },
    Reconnecting { error: String },
    AuthRequired { error: String },
    Failed { error: String },
}

#[derive(Default)]
struct StopSignal {
    stopped: Mutex<bool>,
    changed: Condvar,
}

impl StopSignal {
    fn request(&self) {
        let mut stopped = self.stopped.lock().unwrap_or_else(|p| p.into_inner());
        *stopped = true;
        self.changed.notify_all();
    }

    fn is_stopped(&self) -> bool {
        *self.stopped.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Wait up to `duration` unless stop was requested. Returns `true` when stopped.
    fn wait_timeout(&self, duration: Duration) -> bool {
        let guard = self.stopped.lock().unwrap_or_else(|p| p.into_inner());
        if *guard {
            return true;
        }
        let (guard, _) = self
            .changed
            .wait_timeout_while(guard, duration, |stopped| !*stopped)
            .unwrap_or_else(|p| p.into_inner());
        *guard
    }
}

/// Owned handle to a supervised `ssh -N` port-forward worker.
///
/// Dropping the handle signals the worker, kills the active SSH child's process group / job
/// object, and waits for the worker to reap and exit so no local listener survives.
pub struct ForwardHandle {
    stop: Arc<StopSignal>,
    thread: Option<JoinHandle<()>>,
    #[cfg(test)]
    pub(crate) pin_local_port: bool,
}

impl ForwardHandle {
    #[cfg(test)]
    pub(crate) fn dormant() -> Self {
        Self {
            stop: Arc::new(StopSignal::default()),
            thread: None,
            pin_local_port: false,
        }
    }
}

#[cfg(test)]
thread_local! {
    static SUSPEND_WORKER_SPAWN_FOR_TEST: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) struct SuspendWorkerSpawnGuard;

#[cfg(test)]
impl Drop for SuspendWorkerSpawnGuard {
    fn drop(&mut self) {
        SUSPEND_WORKER_SPAWN_FOR_TEST.with(|depth| {
            depth.set(depth.get().saturating_sub(1));
        });
    }
}

#[cfg(test)]
pub(crate) fn suspend_worker_spawn_for_test() -> SuspendWorkerSpawnGuard {
    SUSPEND_WORKER_SPAWN_FOR_TEST.with(|depth| depth.set(depth.get() + 1));
    SuspendWorkerSpawnGuard
}

impl Drop for ForwardHandle {
    fn drop(&mut self) {
        self.stop.request();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Pick a free local loopback port, trying `preferred` first before falling back to an ephemeral
/// port.
pub fn preferred_local_port(preferred: Option<u16>) -> io::Result<u16> {
    if let Some(port) = preferred.filter(|&port| port != 0)
        && let Ok(listener) = TcpListener::bind(("127.0.0.1", port))
    {
        drop(listener);
        return Ok(port);
    }
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let port = listener.local_addr()?.port();
    drop(listener);
    Ok(port)
}

/// Verify that `port` can be bound on local loopback without falling back to an ephemeral port.
pub fn exact_local_port(port: u16) -> io::Result<u16> {
    if port == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "explicit local port must be non-zero",
        ));
    }
    let listener = TcpListener::bind(("127.0.0.1", port))?;
    drop(listener);
    Ok(port)
}

pub(crate) fn validate_connect_host(host: &str) -> Result<(), String> {
    if host.is_empty() {
        return Err("remote forward host cannot be empty".to_string());
    }
    if host.chars().any(|ch| ch.is_control() || ch.is_whitespace()) || host.contains('/') {
        return Err(format!("invalid remote forward host `{host}`"));
    }
    Ok(())
}

/// Format `-L` argument, always binding local loopback `127.0.0.1` so forwarded ports are never
/// exposed on LAN interfaces.
pub(crate) fn format_local_forward(
    local_port: u16,
    connect_host: &str,
    remote_port: u16,
) -> String {
    let remote = if connect_host.contains(':') {
        let host = connect_host.trim_matches(['[', ']']);
        format!("[{host}]")
    } else {
        connect_host.to_string()
    };
    format!("127.0.0.1:{local_port}:{remote}:{remote_port}")
}

/// Build the `ssh -N -T` command for one local port forward, reusing Rozi's SSH target/config
/// resolution while explicitly disabling `ControlMaster` multiplexing.
pub(crate) fn build_forward_command(spec: &ForwardSpec, config: &RemoteConfig) -> Command {
    let resolved = ResolvedRemote::resolve(&spec.target, config);
    let mut command = ssh_base_command_with(
        &resolved,
        config,
        config.connection_timeout_secs,
        SshMultiplexing::Disabled,
    );
    command.arg("-N");
    command.arg("-o").arg("ExitOnForwardFailure=yes");
    command.arg("-L").arg(format_local_forward(
        spec.local_port,
        &spec.connect_host,
        spec.remote_port,
    ));
    // `ListenerWatch` reads the log for proof that this ssh holds the local port. After the host's
    // own `ssh_args`, so a `-q` or `LogLevel` among them cannot silence it.
    command.arg("-v");
    append_ssh_destination(&mut command, &resolved);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    command
}

/// Start a supervised `ssh -N` port forward.
///
/// The initial connection respects `interactive` (allowing Rozi's UI askpass dialog when
/// `[remote] batch_mode = false`). Once the tunnel has become ready, subsequent automatic
/// reconnects after a drop always run unattended (`RemoteConfig::unattended`).
pub fn start_forward(
    mut spec: ForwardSpec,
    config: RemoteConfig,
    interactive: bool,
    report: impl Fn(ForwardEvent) + Send + 'static,
) -> io::Result<ForwardHandle> {
    validate_remote_target(&spec.target).map_err(io::Error::other)?;
    validate_connect_host(&spec.connect_host).map_err(io::Error::other)?;
    if spec.remote_port == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "remote port must be non-zero",
        ));
    }
    if spec.pin_local_port && spec.local_port == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "pinned local port must be non-zero",
        ));
    }
    if spec.local_port == 0 {
        spec.local_port = preferred_local_port(Some(spec.remote_port))?;
    }

    #[cfg(test)]
    let pin_local_port = spec.pin_local_port;
    let stop = Arc::new(StopSignal::default());
    #[cfg(test)]
    if SUSPEND_WORKER_SPAWN_FOR_TEST.with(std::cell::Cell::get) > 0 {
        return Ok(ForwardHandle {
            stop,
            thread: None,
            pin_local_port,
        });
    }
    let worker_stop = stop.clone();
    let thread = thread::Builder::new()
        .name("rozi-port-forward".to_string())
        .spawn(move || {
            run_forward_loop(spec, config, interactive, &worker_stop, &report);
        })?;

    Ok(ForwardHandle {
        stop,
        thread: Some(thread),
        #[cfg(test)]
        pin_local_port,
    })
}

fn run_forward_loop(
    spec: ForwardSpec,
    config: RemoteConfig,
    interactive: bool,
    stop: &StopSignal,
    report: &impl Fn(ForwardEvent),
) {
    run_forward_loop_with(
        spec,
        config,
        interactive,
        stop,
        report,
        retry_delay,
        |spec, attempt_config, stop, on_ready| {
            run_single_attempt(spec, attempt_config, stop, on_ready)
        },
    );
}

fn run_forward_loop_with(
    mut spec: ForwardSpec,
    config: RemoteConfig,
    interactive: bool,
    stop: &StopSignal,
    report: &impl Fn(ForwardEvent),
    delay_for_attempt: fn(u32) -> Duration,
    mut run_attempt: impl FnMut(&ForwardSpec, &RemoteConfig, &StopSignal, &dyn Fn()) -> AttemptOutcome,
) {
    let has_been_ready = std::cell::Cell::new(false);
    let port_pinned = std::cell::Cell::new(spec.pin_local_port);
    let mut reconnect_attempt: u32 = 0;
    let mut bind_retries: u32 = 0;

    loop {
        if stop.is_stopped() {
            return;
        }
        // Check local port availability before spawning ssh:
        // - While unpinned before the first Ready, a bind conflict can remap to a fresh ephemeral
        //   port.
        // - Once pinned (either from a prior session or after Ready), the local port stays fixed
        //   so existing URLs/tabs never silently point at a different service or port. Checking here
        //   also avoids mistaking a thief's listener for ssh during its handshake.
        if let Err(error) = TcpListener::bind(("127.0.0.1", spec.local_port)) {
            if !port_pinned.get()
                && bind_retries < MAX_BIND_RETRIES
                && let Ok(next_port) = preferred_local_port(None)
            {
                bind_retries += 1;
                spec.local_port = next_port;
                continue;
            }
            let message = format!("Local port {} is already in use: {error}", spec.local_port);
            if !has_been_ready.get() {
                report(ForwardEvent::Failed { error: message });
                return;
            }
            if wait_reconnect_backoff(
                message,
                &mut reconnect_attempt,
                stop,
                report,
                delay_for_attempt,
            ) {
                return;
            }
            continue;
        }

        let attempt_config = if !has_been_ready.get() && interactive {
            config.clone()
        } else {
            config.unattended()
        };

        let on_ready = || {
            has_been_ready.set(true);
            port_pinned.set(true);
            report(ForwardEvent::Ready {
                local_port: spec.local_port,
            });
        };
        match run_attempt(&spec, &attempt_config, stop, &on_ready) {
            AttemptOutcome::Stopped => return,
            AttemptOutcome::ReadyThenExited(stderr) => {
                has_been_ready.set(true);
                port_pinned.set(true);
                reconnect_attempt = 0;
                bind_retries = 0;
                if handle_disconnect(
                    &stderr,
                    &spec.target,
                    &mut reconnect_attempt,
                    stop,
                    report,
                    delay_for_attempt,
                ) {
                    return;
                }
            }
            AttemptOutcome::ExitedBeforeReady {
                stderr,
                spawn_not_found,
            } => {
                if should_retry_bind_race(port_pinned.get(), spawn_not_found, &stderr, bind_retries)
                    && let Ok(next_port) = preferred_local_port(None)
                {
                    bind_retries += 1;
                    spec.local_port = next_port;
                    continue;
                }

                let message = format_forward_error(&stderr, &spec.target);
                if crate::session::discovery::ssh_failure_needs_user(&stderr) {
                    report(ForwardEvent::AuthRequired { error: message });
                    return;
                }
                if !has_been_ready.get() {
                    report(ForwardEvent::Failed { error: message });
                    return;
                }
                if wait_reconnect_backoff(
                    message,
                    &mut reconnect_attempt,
                    stop,
                    report,
                    delay_for_attempt,
                ) {
                    return;
                }
            }
        }
    }
}

fn handle_disconnect(
    stderr: &str,
    target: &RemoteTarget,
    reconnect_attempt: &mut u32,
    stop: &StopSignal,
    report: &impl Fn(ForwardEvent),
    delay_for_attempt: fn(u32) -> Duration,
) -> bool {
    let message = format_forward_error(stderr, target);
    if crate::session::discovery::ssh_failure_needs_user(stderr) {
        report(ForwardEvent::AuthRequired { error: message });
        return true;
    }
    wait_reconnect_backoff(message, reconnect_attempt, stop, report, delay_for_attempt)
}

fn wait_reconnect_backoff(
    message: String,
    attempt: &mut u32,
    stop: &StopSignal,
    report: &impl Fn(ForwardEvent),
    delay_for_attempt: fn(u32) -> Duration,
) -> bool {
    report(ForwardEvent::Reconnecting { error: message });
    let delay = delay_for_attempt(*attempt);
    *attempt = attempt.saturating_add(1);
    stop.wait_timeout(delay)
}

enum AttemptOutcome {
    Stopped,
    ReadyThenExited(String),
    ExitedBeforeReady {
        stderr: String,
        spawn_not_found: bool,
    },
}

fn run_single_attempt(
    spec: &ForwardSpec,
    config: &RemoteConfig,
    stop: &StopSignal,
    on_ready: impl Fn(),
) -> AttemptOutcome {
    let command = build_forward_command(spec, config);
    run_single_attempt_command(command, spec.local_port, stop, on_ready)
}

fn run_single_attempt_command(
    mut command: Command,
    local_port: u16,
    stop: &StopSignal,
    on_ready: impl Fn(),
) -> AttemptOutcome {
    configure_command_group(&mut command);
    kill_on_supervisor_death(&mut command);

    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            let spawn_not_found = error.kind() == io::ErrorKind::NotFound;
            let message = if spawn_not_found {
                "ssh was not found on PATH".to_string()
            } else {
                format!("failed to spawn ssh: {error}")
            };
            return AttemptOutcome::ExitedBeforeReady {
                stderr: message,
                spawn_not_found,
            };
        }
    };

    let group = match CommandGroup::new(&child) {
        Ok(group) => group,
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            return AttemptOutcome::ExitedBeforeReady {
                stderr: format!("failed to supervise ssh process: {error}"),
                spawn_not_found: false,
            };
        }
    };

    let listener_state = Arc::new(AtomicU8::new(LISTENER_PENDING));
    let stderr_thread = child.stderr.take().map(|stderr| {
        spawn_stderr_collector(
            stderr,
            ListenerWatch::new(local_port),
            listener_state.clone(),
        )
    });

    // Phase 1: wait for ssh to bind `local_port` (or exit). Connecting to the port would not tell:
    // another program that took it after the check in `run_forward_loop_with` answers just as well.
    loop {
        if stop.is_stopped() {
            group.terminate(&mut child);
            return AttemptOutcome::Stopped;
        }
        match group.reap_if_exited(&mut child) {
            Ok(Some(status)) => {
                let stderr = finish_stderr(stderr_thread, status.code());
                return AttemptOutcome::ExitedBeforeReady {
                    stderr,
                    spawn_not_found: false,
                };
            }
            Ok(None) => {}
            Err(error) => {
                group.terminate(&mut child);
                return AttemptOutcome::ExitedBeforeReady {
                    stderr: error.to_string(),
                    spawn_not_found: false,
                };
            }
        }
        match listener_state.load(Ordering::Acquire) {
            LISTENER_READY => break,
            LISTENER_FAILED => {
                // `ssh_args` can disable `ExitOnForwardFailure`, leaving ssh alive after its bind
                // fails. Tear it down here so the forward fails or remaps instead of hanging.
                group.terminate(&mut child);
                let stderr = finish_stderr(stderr_thread, None);
                return AttemptOutcome::ExitedBeforeReady {
                    stderr,
                    spawn_not_found: false,
                };
            }
            _ => {}
        }
        if stop.wait_timeout(READY_POLL_INTERVAL) {
            group.terminate(&mut child);
            return AttemptOutcome::Stopped;
        }
    }

    on_ready();

    // Phase 2: monitor the running tunnel until stopped or ssh exits.
    loop {
        if stop.wait_timeout(STEADY_POLL_INTERVAL) {
            group.terminate(&mut child);
            return AttemptOutcome::Stopped;
        }
        match group.reap_if_exited(&mut child) {
            Ok(Some(status)) => {
                let stderr = finish_stderr(stderr_thread, status.code());
                return AttemptOutcome::ReadyThenExited(stderr);
            }
            Ok(None) => {}
            Err(error) => {
                group.terminate(&mut child);
                return AttemptOutcome::ReadyThenExited(error.to_string());
            }
        }
    }
}

const LISTENER_PENDING: u8 = 0;
const LISTENER_READY: u8 = 1;
const LISTENER_FAILED: u8 = 2;

/// Follows `ssh -v` output until this ssh holds the forward's local port or fails to bind it.
///
/// The steps only count in order. ssh names the port before it tries to bind it, and a `ProxyJump`
/// ssh writes to the same stderr and enters its own session before this one has a forward.
struct ListenerWatch {
    naming_line: String,
    cannot_listen_suffix: String,
    step: ListenerStep,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ListenerStep {
    Connecting,
    Binding,
    Bound,
    Running,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ListenerState {
    Pending,
    Ready,
    Failed,
}

impl ListenerWatch {
    fn new(local_port: u16) -> Self {
        Self {
            naming_line: format!("Local forwarding listening on 127.0.0.1 port {local_port}."),
            cannot_listen_suffix: format!("cannot listen to port: {local_port}"),
            step: ListenerStep::Connecting,
        }
    }

    /// Take in the next line and report whether this ssh holds the port, failed to bind it, or is
    /// still starting up.
    fn observe(&mut self, line: &str) -> ListenerState {
        if let Some(message) = line.strip_prefix("debug1: ") {
            self.step = match self.step {
                ListenerStep::Connecting if message == self.naming_line => ListenerStep::Binding,
                ListenerStep::Binding if message.contains("[port listener]") => ListenerStep::Bound,
                // OpenSSH creates the `[port listener]` channel immediately after naming the port
                // when bind/listen succeeds. Moving on to another forward or entering the session
                // means this port never bound, so a later forward's listener must not count for it.
                ListenerStep::Binding
                    if message.starts_with("Local connections to ")
                        || message.starts_with("Local forwarding listening on ")
                        || message == "Entering interactive session." =>
                {
                    ListenerStep::Failed
                }
                // Every other forward the user configured for the host is set up by now too, so
                // `ExitOnForwardFailure` no longer ends this ssh.
                ListenerStep::Bound if message == "Entering interactive session." => {
                    ListenerStep::Running
                }
                step => step,
            };
        } else if matches!(self.step, ListenerStep::Connecting | ListenerStep::Binding)
            && line.ends_with(&self.cannot_listen_suffix)
        {
            self.step = ListenerStep::Failed;
        }
        match self.step {
            ListenerStep::Running => ListenerState::Ready,
            ListenerStep::Failed => ListenerState::Failed,
            ListenerStep::Connecting | ListenerStep::Binding | ListenerStep::Bound => {
                ListenerState::Pending
            }
        }
    }
}

/// Whether ssh printed `line` only because of `-v`, so it does not belong in an error message.
fn is_verbose_ssh_line(line: &str) -> bool {
    [
        "debug1: ",
        "debug2: ",
        "debug3: ",
        "OpenSSH_",
        "Authenticated to ",
        "Transferred: sent ",
        "Bytes per second: sent ",
    ]
    .iter()
    .any(|prefix| line.starts_with(prefix))
}

/// Collect what ssh reports, without its `-v` log, and update `listener_state` once `watch`
/// decides whether the forward bound or failed.
fn spawn_stderr_collector(
    stderr: ChildStderr,
    mut watch: ListenerWatch,
    listener_state: Arc<AtomicU8>,
) -> JoinHandle<String> {
    thread::spawn(move || {
        let mut reader = BufReader::new(stderr);
        let mut kept = Vec::new();
        let mut line = Vec::new();
        loop {
            line.clear();
            match (&mut reader)
                .take(STDERR_CAPTURE_CAP as u64)
                .read_until(b'\n', &mut line)
            {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            let text = String::from_utf8_lossy(&line);
            let text = text.trim_end();
            if !is_verbose_ssh_line(text) {
                kept.extend_from_slice(&line);
                let overflow = kept.len().saturating_sub(STDERR_CAPTURE_CAP);
                kept.drain(..overflow);
            }
            match watch.observe(text) {
                ListenerState::Pending => {}
                ListenerState::Ready => listener_state.store(LISTENER_READY, Ordering::Release),
                ListenerState::Failed => listener_state.store(LISTENER_FAILED, Ordering::Release),
            }
        }
        String::from_utf8_lossy(&kept).into_owned()
    })
}

fn finish_stderr(thread: Option<JoinHandle<String>>, exit_code: Option<i32>) -> String {
    let text = thread
        .and_then(|handle| handle.join().ok())
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    if !text.is_empty() {
        return text;
    }
    match exit_code {
        Some(code) => format!("ssh exited with status {code}"),
        None => "ssh exited unexpectedly".to_string(),
    }
}

fn should_retry_bind_race(
    port_pinned: bool,
    spawn_not_found: bool,
    stderr: &str,
    bind_retries: u32,
) -> bool {
    !port_pinned
        && !spawn_not_found
        && bind_retries < MAX_BIND_RETRIES
        && is_local_bind_race(stderr)
}

fn is_local_bind_race(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("address already in use")
        || lower.contains("cannot listen to port")
        || lower.contains("could not request local forwarding")
}

fn format_forward_error(stderr: &str, target: &RemoteTarget) -> String {
    let trimmed = stderr.trim();
    if trimmed.is_empty() {
        return format!("SSH tunnel to {} closed", target.display_label());
    }
    let summary = crate::session::discovery::probe_failure_reason(trimmed);
    if summary != "Connection failed" {
        format!("{summary}: {trimmed}")
    } else {
        trimmed.to_string()
    }
}

fn retry_delay(attempt: u32) -> Duration {
    Duration::from_millis((500_u64 << attempt.min(6)).min(30_000))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forward_command_argv_disables_multiplexing_and_reuses_ssh_config() {
        let mut hosts = std::collections::HashMap::new();
        hosts.insert(
            "workbox".to_string(),
            crate::config::RemoteHostConfig {
                host: Some("workbox.internal".into()),
                user: Some("alice".into()),
                port: Some(2222),
                identity_file: Some("/tmp/test-key".into()),
                ssh_args: vec!["-J".into(), "bastion".into()],
                binary_path: None,
            },
        );
        let config = RemoteConfig {
            hosts,
            connection_timeout_secs: 9,
            server_alive_interval_secs: 7,
            server_alive_count_max: 4,
            batch_mode: true,
            ..RemoteConfig::default()
        };
        let spec = ForwardSpec {
            target: RemoteTarget::Alias("workbox".into()),
            connect_host: "127.0.0.1".into(),
            remote_port: 5173,
            local_port: 49184,
            pin_local_port: false,
        };
        let command = build_forward_command(&spec, &config);
        let args: Vec<String> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();

        assert!(args.iter().any(|arg| arg == "-N"));
        assert!(args.iter().any(|arg| arg == "-T"));
        assert!(args.iter().any(|arg| arg == "ExitOnForwardFailure=yes"));
        assert!(args.iter().any(|arg| arg == "ControlMaster=no"));
        assert!(args.iter().any(|arg| arg == "ControlPath=none"));
        assert!(!args.iter().any(|arg| arg == "ControlMaster=auto"));
        assert!(args.iter().any(|arg| arg == "ConnectTimeout=9"));
        assert!(args.iter().any(|arg| arg == "ServerAliveInterval=7"));
        assert!(args.iter().any(|arg| arg == "ServerAliveCountMax=4"));
        assert!(args.iter().any(|arg| arg == "BatchMode=yes"));
        assert!(args.iter().any(|arg| arg == "-v"));

        let fwd_pos = args.iter().position(|arg| arg == "-L").expect("-L");
        assert_eq!(args[fwd_pos + 1], "127.0.0.1:49184:127.0.0.1:5173");

        let port_pos = args.iter().position(|arg| arg == "-p").expect("-p");
        assert_eq!(args[port_pos + 1], "2222");

        let id_pos = args.iter().position(|arg| arg == "-i").expect("-i");
        assert_eq!(args[id_pos + 1], "/tmp/test-key");

        let jump_pos = args.iter().position(|arg| arg == "-J").expect("-J");
        assert_eq!(args[jump_pos + 1], "bastion");

        let marker = args.iter().position(|arg| arg == "--").expect("--");
        assert_eq!(args[marker + 1], "alice@workbox.internal");
    }

    #[test]
    fn only_this_sshs_own_listener_makes_a_forward_ready() {
        const JUMP_HOST: [&str; 2] = [
            "Authenticated to bastion ([192.0.2.1]:22) using \"publickey\".",
            "debug1: Entering interactive session.",
        ];
        const NAMED: &str = "debug1: Local forwarding listening on 127.0.0.1 port 5173.";
        const OTHER_NAMED: &str = "debug1: Local forwarding listening on 127.0.0.1 port 9000.";
        const RUNNING: &str = "debug1: Entering interactive session.";
        let outcome_of = |lines: &[&str]| {
            let mut watch = ListenerWatch::new(5173);
            let mut states = Vec::with_capacity(lines.len());
            for line in lines {
                states.push(watch.observe(line));
            }
            states
        };

        // OpenSSH words the listener's channel differently across versions.
        for channel in [
            "debug1: channel 0: new [port listener]",
            "debug1: channel 0: new port-listener [port listener] (inactive timeout: 0)",
        ] {
            let lines = [JUMP_HOST[0], JUMP_HOST[1], NAMED, channel, RUNNING];
            assert_eq!(
                outcome_of(&lines),
                vec![
                    ListenerState::Pending,
                    ListenerState::Pending,
                    ListenerState::Pending,
                    ListenerState::Pending,
                    ListenerState::Ready,
                ],
                "{channel}"
            );
        }

        // Another program holds the port and `ssh_args` keep ssh running regardless.
        let failed = outcome_of(&[
            NAMED,
            "bind [127.0.0.1]:5173: Address already in use",
            "channel_setup_fwd_listener_tcpip: cannot listen to port: 5173",
            "Could not request local forwarding.",
            RUNNING,
        ]);
        assert_eq!(failed.last(), Some(&ListenerState::Failed));
        assert!(!failed.contains(&ListenerState::Ready));

        // Another `LocalForward` from the user's ssh config succeeds after ours fails under
        // `ExitOnForwardFailure=no`: its `[port listener]` must not count for our port.
        let later_forward_bound = outcome_of(&[
            NAMED,
            "bind [127.0.0.1]:5173: Address already in use",
            "channel_setup_fwd_listener_tcpip: cannot listen to port: 5173",
            "debug1: Local connections to 127.0.0.1:9000 forwarded to remote address 127.0.0.1:9000",
            OTHER_NAMED,
            "debug1: channel 0: new port-listener [port listener] (inactive timeout: 0)",
            RUNNING,
        ]);
        assert_eq!(later_forward_bound.last(), Some(&ListenerState::Failed));
        assert!(!later_forward_bound.contains(&ListenerState::Ready));

        // Even without the `cannot listen to port` error line, moving to the next forward before
        // `[port listener]` marks our bind failed so the later forward cannot flip us ready.
        let later_forward_without_error = outcome_of(&[
            NAMED,
            OTHER_NAMED,
            "debug1: channel 0: new port-listener [port listener] (inactive timeout: 0)",
            RUNNING,
        ]);
        assert_eq!(
            later_forward_without_error.last(),
            Some(&ListenerState::Failed)
        );
        assert!(!later_forward_without_error.contains(&ListenerState::Ready));

        // Conversely, once our own port bound, an unrelated ssh-config forward failing under
        // `ExitOnForwardFailure=no` must not mark our forward failed.
        let unrelated_forward_failed = outcome_of(&[
            NAMED,
            "debug1: channel 0: new port-listener [port listener] (inactive timeout: 0)",
            OTHER_NAMED,
            "bind [127.0.0.1]:9000: Address already in use",
            "channel_setup_fwd_listener_tcpip: cannot listen to port: 9000",
            RUNNING,
        ]);
        assert_eq!(unrelated_forward_failed.last(), Some(&ListenerState::Ready));
    }

    #[cfg(unix)]
    #[test]
    fn bind_failure_under_exit_on_forward_failure_no_terminates_ssh_instead_of_hanging() {
        // Simulate an ssh that kept running after failing to bind 5173 (e.g. because `ssh_args`
        // passed `-o ExitOnForwardFailure=no`), followed by another ssh-config forward succeeding.
        let mut command = Command::new("/bin/sh");
        command
            .arg("-c")
            .arg(
                "printf '%s\\n' \
                    'debug1: Local forwarding listening on 127.0.0.1 port 5173.' \
                    'bind [127.0.0.1]:5173: Address already in use' \
                    'channel_setup_fwd_listener_tcpip: cannot listen to port: 5173' \
                    'debug1: Local forwarding listening on 127.0.0.1 port 9000.' \
                    'debug1: channel 0: new port-listener [port listener] (inactive timeout: 0)' \
                    'debug1: Entering interactive session.' >&2; \
                 exec sleep 30",
            )
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());

        let (tx, rx) = std::sync::mpsc::channel();
        let stop = Arc::new(StopSignal::default());
        let worker_stop = stop.clone();
        let worker = thread::spawn(move || {
            let ready = std::cell::Cell::new(false);
            let outcome = run_single_attempt_command(command, 5173, &worker_stop, || {
                ready.set(true);
            });
            let _ = tx.send((ready.get(), outcome));
        });

        let (ready, outcome) = match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(result) => result,
            Err(err) => {
                stop.request();
                let _ = worker.join();
                panic!("forward attempt hung instead of failing after bind error: {err}");
            }
        };
        worker.join().expect("worker thread");

        assert!(!ready, "a failed bind must not report Ready");
        let AttemptOutcome::ExitedBeforeReady { stderr, .. } = outcome else {
            panic!("expected ExitedBeforeReady after bind failure");
        };
        assert!(
            is_local_bind_race(&stderr),
            "bind race should remain retryable/reportable: {stderr}"
        );
        assert!(!stderr.contains("debug1:"), "ssh's log in: {stderr}");
    }

    #[test]
    fn another_program_answering_on_the_local_port_is_not_a_ready_forward() {
        if !crate::platform::command::program_exists("ssh") {
            eprintln!("skipping: ssh executable is not installed");
            return;
        }
        // A host that accepts the connection and says nothing, so ssh runs without a tunnel. The
        // other program already has the local port, as if it took it just after rozi's check.
        let host = TcpListener::bind("127.0.0.1:0").expect("bind silent host");
        let host_port = host.local_addr().expect("host addr").port();
        let other_program = TcpListener::bind("127.0.0.1:0").expect("bind other program");
        let local_port = other_program.local_addr().expect("local addr").port();
        let config = RemoteConfig {
            hosts: std::collections::HashMap::from([(
                "silent".to_string(),
                crate::config::RemoteHostConfig {
                    host: Some("127.0.0.1".into()),
                    port: Some(host_port),
                    // Leave the developer's own ssh configuration out of it.
                    ssh_args: vec!["-F".into(), "none".into()],
                    ..Default::default()
                },
            )]),
            connection_timeout_secs: 10,
            ..RemoteConfig::default()
        }
        .unattended();

        let host = thread::spawn(move || {
            let (connection, _) = host.accept().expect("ssh connects to the silent host");
            thread::sleep(READY_POLL_INTERVAL * 20);
            drop(connection);
        });
        let ready = std::cell::Cell::new(false);
        let outcome = run_single_attempt(
            &ForwardSpec {
                target: RemoteTarget::Alias("silent".into()),
                connect_host: "127.0.0.1".into(),
                remote_port: 8080,
                local_port,
                pin_local_port: true,
            },
            &config,
            &StopSignal::default(),
            || ready.set(true),
        );

        assert!(!ready.get(), "ssh never held the port");
        let AttemptOutcome::ExitedBeforeReady { stderr, .. } = outcome else {
            panic!("ssh ended without a tunnel");
        };
        assert!(!stderr.contains("debug1:"), "ssh's log in: {stderr}");
        host.join().expect("silent host");
    }

    #[test]
    fn ipv6_and_localhost_connect_hosts_are_preserved_in_forward_spec() {
        assert_eq!(
            format_local_forward(3000, ForwardHost::Ipv6Loopback.connect_host(), 3000),
            "127.0.0.1:3000:[::1]:3000"
        );
        assert_eq!(
            format_local_forward(3000, ForwardHost::Localhost.connect_host(), 3000),
            "127.0.0.1:3000:localhost:3000"
        );
    }

    #[test]
    fn preferred_local_port_preserves_free_port_and_remaps_occupied_port() {
        let ephemeral = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let occupied_port = ephemeral.local_addr().unwrap().port();
        // While held, preferred_local_port must pick a different free port.
        let remapped = preferred_local_port(Some(occupied_port)).unwrap();
        assert_ne!(remapped, occupied_port);
        assert_ne!(remapped, 0);

        // Once released, preferred_local_port can reclaim that port.
        drop(ephemeral);
        let reclaimed = preferred_local_port(Some(occupied_port)).unwrap();
        assert_eq!(reclaimed, occupied_port);
    }

    #[test]
    fn exact_local_port_fails_when_occupied_and_disables_bind_race_fallback() {
        let ephemeral = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let occupied_port = ephemeral.local_addr().unwrap().port();
        assert!(exact_local_port(occupied_port).is_err());

        assert!(should_retry_bind_race(
            false,
            false,
            "Address already in use",
            0
        ));
        assert!(!should_retry_bind_race(
            true,
            false,
            "Address already in use",
            0
        ));

        drop(ephemeral);
        assert_eq!(exact_local_port(occupied_port).unwrap(), occupied_port);
    }

    #[test]
    fn forward_host_distinguishes_localhost_ipv4_and_ipv6_loopbacks() {
        assert_eq!(
            ForwardHost::parse("localhost").unwrap(),
            ForwardHost::Localhost
        );
        assert_eq!(ForwardHost::Localhost.connect_host(), "localhost");
        assert_eq!(
            ForwardHost::parse("127.0.0.1").unwrap(),
            ForwardHost::Ipv4Loopback
        );
        assert_eq!(
            ForwardHost::parse("0.0.0.0").unwrap(),
            ForwardHost::Ipv4Loopback
        );
        assert_eq!(ForwardHost::Ipv4Loopback.connect_host(), "127.0.0.1");
        assert_eq!(ForwardHost::parse("::").unwrap(), ForwardHost::Ipv6Loopback);
        assert_eq!(
            ForwardHost::parse("[::1]").unwrap(),
            ForwardHost::Ipv6Loopback
        );
        assert_eq!(ForwardHost::Ipv6Loopback.connect_host(), "::1");
        assert_eq!(
            ForwardHost::parse("127.0.0.2").unwrap(),
            ForwardHost::Host("127.0.0.2".into())
        );
        assert!(ForwardHost::parse("bad host").is_err());
        assert!(ForwardHost::parse("").is_err());
    }

    #[test]
    fn forward_loop_remaps_before_first_ready_and_pins_local_port_after_ready() {
        let stop = StopSignal::default();
        let initial_port = preferred_local_port(None).unwrap();
        let spec = ForwardSpec {
            target: RemoteTarget::Alias("workbox".into()),
            connect_host: "127.0.0.1".into(),
            remote_port: 5173,
            local_port: initial_port,
            pin_local_port: false,
        };

        let events = std::sync::Mutex::new(Vec::new());
        let thief = std::sync::Mutex::new(None::<TcpListener>);
        let mut pinned_port = None;
        let mut step = 0_u32;

        run_forward_loop_with(
            spec,
            RemoteConfig::default(),
            false,
            &stop,
            &|event| {
                if let ForwardEvent::Reconnecting { error } = &event
                    && error.contains("already in use")
                {
                    *thief.lock().unwrap() = None;
                }
                events.lock().unwrap().push(event);
            },
            |_| Duration::from_millis(1),
            |spec, _cfg, stop, on_ready| {
                step += 1;
                match step {
                    // 1. Keep the contested port busy so the OS cannot hand it straight back
                    //    when the worker asks for a fresh ephemeral port.
                    1 => {
                        *thief.lock().unwrap() =
                            Some(TcpListener::bind(("127.0.0.1", spec.local_port)).unwrap());
                        AttemptOutcome::ExitedBeforeReady {
                            stderr: "bind [127.0.0.1]: Address already in use".into(),
                            spawn_not_found: false,
                        }
                    }
                    // 2. First Ready locks in `spec.local_port`, then disconnects while another
                    //    local service steals that port.
                    2 => {
                        assert_ne!(spec.local_port, initial_port);
                        pinned_port = Some(spec.local_port);
                        on_ready();
                        *thief.lock().unwrap() =
                            Some(TcpListener::bind(("127.0.0.1", spec.local_port)).unwrap());
                        AttemptOutcome::ReadyThenExited("connection reset".into())
                    }
                    // 3. Even after the thief releases the port and an in-attempt bind race
                    //    happens, post-Ready recovery must keep the pinned port.
                    3 => {
                        assert_eq!(Some(spec.local_port), pinned_port);
                        AttemptOutcome::ExitedBeforeReady {
                            stderr: "Address already in use".into(),
                            spawn_not_found: false,
                        }
                    }
                    4 => {
                        assert_eq!(Some(spec.local_port), pinned_port);
                        on_ready();
                        stop.request();
                        AttemptOutcome::Stopped
                    }
                    other => panic!("unexpected attempt {other}"),
                }
            },
        );

        let pinned = pinned_port.expect("first ready port");
        let events = events.into_inner().unwrap();
        assert_eq!(
            events.first(),
            Some(&ForwardEvent::Ready { local_port: pinned })
        );
        assert!(events.iter().any(
            |event| matches!(event, ForwardEvent::Reconnecting { error } if error.contains("already in use"))
        ));
        assert_eq!(
            events.last(),
            Some(&ForwardEvent::Ready { local_port: pinned })
        );
    }

    #[test]
    fn pinned_pre_ready_forward_allows_interactive_auth_and_refuses_remapping() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind occupied port");
        let occupied_port = listener.local_addr().expect("local addr").port();

        let target = RemoteTarget::Alias("workbox".into());
        let config = RemoteConfig {
            batch_mode: false,
            ..RemoteConfig::default()
        };

        // Even while still pre-Ready and interactive, a pinned port must not remap on bind races
        // or pre-spawn bind conflicts, nor silently force BatchMode on the initial attempt.
        let attempts = std::cell::Cell::new(0u32);
        let race_port = {
            let probe = TcpListener::bind("127.0.0.1:0").expect("bind free probe port");
            probe.local_addr().expect("probe addr").port()
        };
        let events = std::sync::Mutex::new(Vec::new());
        let stop = StopSignal::default();
        run_forward_loop_with(
            ForwardSpec {
                target: target.clone(),
                connect_host: "127.0.0.1".into(),
                remote_port: 5173,
                local_port: race_port,
                pin_local_port: true,
            },
            config.clone(),
            true,
            &stop,
            &|event| events.lock().unwrap().push(event),
            |_| Duration::ZERO,
            |spec, attempt_config, _stop, _on_ready| {
                attempts.set(attempts.get() + 1);
                assert_eq!(spec.local_port, race_port);
                assert!(
                    !attempt_config.batch_mode,
                    "pinned restart from AuthRequired must keep interactive auth on first attempt"
                );
                AttemptOutcome::ExitedBeforeReady {
                    stderr: "Address already in use".into(),
                    spawn_not_found: false,
                }
            },
        );
        assert_eq!(attempts.get(), 1);
        let race_events = events.into_inner().unwrap();
        assert!(matches!(
            race_events.as_slice(),
            [ForwardEvent::Failed { .. }]
        ));

        let occupied_attempts = std::cell::Cell::new(0u32);
        let occupied_events = std::sync::Mutex::new(Vec::new());
        run_forward_loop_with(
            ForwardSpec {
                target,
                connect_host: "127.0.0.1".into(),
                remote_port: 5173,
                local_port: occupied_port,
                pin_local_port: true,
            },
            config,
            true,
            &stop,
            &|event| occupied_events.lock().unwrap().push(event),
            |_| Duration::ZERO,
            |_spec, _attempt_config, _stop, _on_ready| {
                occupied_attempts.set(occupied_attempts.get() + 1);
                AttemptOutcome::Stopped
            },
        );
        assert_eq!(occupied_attempts.get(), 0);
        let occupied_events = occupied_events.into_inner().unwrap();
        assert!(matches!(
            occupied_events.as_slice(),
            [ForwardEvent::Failed { error }] if error.contains(&occupied_port.to_string())
        ));
    }
}
