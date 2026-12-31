#![allow(dead_code)]

use std::fs;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::Child;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rozi::platform::ipc::{IpcConnection, IpcEndpoint, is_busy_error};
use rozi::session::protocol::{
    ClientMessage, Frame, FrameDecoder, MIN_SUPPORTED_PROTOCOL, PROTOCOL_VERSION, ServerMessage,
    write_control_frame, write_pane_input_frame,
};
use rozi::session::server::{ServerSettings, SessionServer, bind_session_socket, session_endpoint};

/// Default deadline for every wait in this harness.
///
/// This is a safety net against a hang, not an assertion about speed: a wait returns the moment its
/// condition holds, so a generous value costs nothing on a passing run and only changes how long a
/// genuine failure takes to report. Five seconds was tight enough that these tests failed
/// intermittently on CI - a shared runner with a few vCPUs, executing test binaries in parallel,
/// while each of these spawns a real session server or subprocess - and the test that lost the race
/// moved from run to run.
const DEFAULT_IO_TIMEOUT_SECS: u64 = 30;

/// The deadline in force, which `ROZI_TEST_IO_TIMEOUT_SECS` may raise.
///
/// Thirty seconds is ample on a runner and marginal in an emulated one: the NetBSD job builds and
/// runs inside qemu, where `change_scan_reports_repository_state_from_the_server_host` spent the
/// whole budget waiting to be granted control and failed on the deadline rather than on anything it
/// asserts. Raising the constant for everyone would slow down how fast a genuine hang is reported
/// on the three platforms that do not need it, so the slow machine says so instead.
///
/// Read once, and only read: a test must never `set_var` this, and the NetBSD job passes it in the
/// environment the way an isolated child process is given one.
pub(crate) fn io_timeout() -> Duration {
    static TIMEOUT: OnceLock<Duration> = OnceLock::new();
    *TIMEOUT.get_or_init(|| {
        let secs = std::env::var("ROZI_TEST_IO_TIMEOUT_SECS")
            .ok()
            .and_then(|raw| raw.trim().parse::<u64>().ok())
            .filter(|secs| *secs > 0)
            .unwrap_or(DEFAULT_IO_TIMEOUT_SECS);
        Duration::from_secs(secs.max(DEFAULT_IO_TIMEOUT_SECS))
    })
}

static NEXT_TEST_ID: AtomicU64 = AtomicU64::new(0);

pub(crate) struct ServerGuard {
    child: Option<Child>,
    runtime_base: PathBuf,
}

impl ServerGuard {
    pub(crate) fn new(child: Child, runtime_base: PathBuf) -> Self {
        Self {
            child: Some(child),
            runtime_base,
        }
    }

    pub(crate) fn child_mut(&mut self) -> &mut Child {
        self.child.as_mut().expect("server process is running")
    }

    pub(crate) fn kill_for_restart(&mut self) {
        let child = self.child_mut();
        if child.try_wait().expect("poll server before kill").is_none() {
            child.kill().expect("kill server for restart");
        }
        child.wait().expect("reap killed server");
    }

    pub(crate) fn replace_child(&mut self, child: Child) {
        assert!(
            self.child_mut()
                .try_wait()
                .expect("poll old server")
                .is_some(),
            "old server is still running"
        );
        self.child = Some(child);
    }

    pub(crate) fn wait_for_exit(&mut self) {
        let deadline = Instant::now() + io_timeout();
        loop {
            if self
                .child_mut()
                .try_wait()
                .expect("poll server shutdown")
                .is_some()
            {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "session server did not shut down"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for ServerGuard {
    fn drop(&mut self) {
        if let Some(child) = self.child.as_mut()
            && child.try_wait().ok().flatten().is_none()
        {
            let _ = child.kill();
            let _ = child.wait();
        }
        // A killed server leaves sealed deployment directories that remove_dir_all cannot empty.
        #[cfg(unix)]
        {
            let deployments = self.runtime_base.join("state/rozi/session-deployments");
            if !deployments
                .ancestors()
                .take_while(|path| path.starts_with(&self.runtime_base))
                .any(std::path::Path::is_symlink)
                && let Ok(sessions) = fs::read_dir(&deployments)
            {
                for session in sessions.flatten() {
                    let bundles = session.path().join("bundles");
                    if session.file_type().is_ok_and(|kind| kind.is_dir())
                        && bundles.symlink_metadata().is_ok_and(|meta| meta.is_dir())
                        && let Ok(store) =
                            rozi::extension_runtime::store::BundleStore::open(bundles)
                    {
                        store.remove_all();
                    }
                }
            }
        }
        let _ = fs::remove_dir_all(&self.runtime_base);
    }
}

pub(crate) struct TestConnection {
    stream: IpcConnection,
    decoder: FrameDecoder,
}

impl TestConnection {
    fn new(stream: IpcConnection) -> Self {
        stream
            .set_read_timeout(Some(io_timeout()))
            .expect("set client read timeout");
        stream
            .set_write_timeout(Some(io_timeout()))
            .expect("set client write timeout");
        Self {
            stream,
            decoder: FrameDecoder::default(),
        }
    }

    pub(crate) fn connect(endpoint: &IpcEndpoint) -> Self {
        // A headless request can take the last waiting Windows pipe instance just
        // before a test client attaches. Give the listener time to replace it.
        let deadline = Instant::now() + io_timeout();
        loop {
            match IpcConnection::connect(endpoint) {
                Ok(stream) => return Self::new(stream),
                Err(err) if is_busy_error(&err) && Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(err) => panic!("connect to session server: {err}"),
            }
        }
    }

    pub(crate) fn write_control(&mut self, message: &ClientMessage) {
        write_control_frame(&mut self.stream, message).expect("write client frame");
        self.stream.flush().expect("flush client frame");
    }

    pub(crate) fn write_pane_input(&mut self, pane_id: u32, generation: u64, bytes: &[u8]) {
        self.write_pane_input_ns(pane_id, generation, false, bytes)
    }

    pub(crate) fn write_pane_input_ns(
        &mut self,
        pane_id: u32,
        generation: u64,
        local: bool,
        bytes: &[u8],
    ) {
        write_pane_input_frame(&mut self.stream, pane_id, generation, local, bytes)
            .expect("write pane input frame");
        self.stream.flush().expect("flush pane input frame");
    }

    pub(crate) fn write_raw(&mut self, bytes: &[u8]) {
        self.stream
            .write_all(bytes)
            .expect("write raw client bytes");
        self.stream.flush().expect("flush raw client bytes");
    }

    /// Read and discard until the server closes this connection, failing if it never does.
    pub(crate) fn wait_closed(&mut self) {
        let deadline = Instant::now() + io_timeout();
        let mut scratch = [0u8; 16 * 1024];
        while Instant::now() < deadline {
            match self.stream.read(&mut scratch) {
                Ok(0) => return,
                Ok(_) => continue,
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock
                            | io::ErrorKind::TimedOut
                            | io::ErrorKind::Interrupted
                    ) =>
                {
                    continue;
                }
                Err(_) => return,
            }
        }
        panic!("the server did not close this connection");
    }

    /// Read and discard whatever the server has sent, briefly.
    ///
    /// An attached client that stops reading is not a passive observer: the server queues its
    /// outbound frames per client and drops one whose backlog exceeds `max_backlog`, discarding
    /// everything that client had already sent in the other direction. A connection that has to
    /// stay alive while waiting therefore has to keep consuming, the way a real attached client
    /// does.
    pub(crate) fn drain_available(&mut self) {
        let _ = self.stream.set_read_timeout(Some(Duration::from_millis(5)));
        let mut scratch = [0u8; 16 * 1024];
        // Bounded so a server streaming continuously cannot hold this loop forever.
        for _ in 0..64 {
            match self.stream.read(&mut scratch) {
                Ok(0) => break,
                Ok(_) => continue,
                Err(_) => break,
            }
        }
        let _ = self.stream.set_read_timeout(Some(io_timeout()));
    }
}

pub(crate) struct ListenerGuard {
    session: String,
    endpoint: IpcEndpoint,
    thread: Option<JoinHandle<io::Result<()>>>,
}

impl ListenerGuard {
    pub(crate) fn session(&self) -> &str {
        &self.session
    }

    pub(crate) fn endpoint(&self) -> &IpcEndpoint {
        &self.endpoint
    }

    fn stop(&mut self) {
        let Some(thread) = self.thread.take() else {
            return;
        };
        let deadline = Instant::now() + io_timeout();
        // Held, not dropped, once the shutdown is sent. Attaching seeds this client with the whole
        // session state; if it stops reading, that backlog passes `max_backlog` and the server
        // drops it as a slow consumer - throwing away the `Shutdown` sitting unread in the other
        // direction. The server then runs until the join deadline and the test reports a hang whose
        // cause is several layers away. Keeping the connection and draining it is what a real
        // attached client does.
        let mut shutdown_client: Option<TestConnection> = None;
        while Instant::now() < deadline && shutdown_client.is_none() {
            if let Ok(stream) = IpcConnection::connect(&self.endpoint) {
                let mut client = TestConnection::new(stream);
                client.write_control(&attach_message(&self.session, "test-harness-shutdown"));
                let mut owns_control = false;
                // The outcome is `owns_control`, not the wait: this loop retries until some
                // connection is granted control, so an attach that never answered is one more
                // attempt rather than a failure to report. The enclosing `expect` on the deadline
                // is what reports never getting there.
                let _ = read_until_deadline(&mut client, deadline, |frame| {
                    if let Frame::Control(ServerMessage::Attached {
                        client_id,
                        controller,
                        ..
                    }) = frame
                    {
                        owns_control = *controller == Some(*client_id);
                        true
                    } else {
                        false
                    }
                });
                if owns_control {
                    client.write_control(&ClientMessage::Shutdown);
                    shutdown_client = Some(client);
                }
            }
            if shutdown_client.is_none() {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        let mut shutdown_client =
            shutdown_client.expect("could not acquire control to stop test server");
        // Bound the join too. Every other wait here has a deadline, and a listener that misses the
        // shutdown would otherwise park the whole test binary indefinitely instead of failing.
        let join_deadline = Instant::now() + io_timeout();
        while !thread.is_finished() {
            assert!(
                Instant::now() < join_deadline,
                "session listener thread did not exit after shutdown"
            );
            shutdown_client.drain_available();
        }
        drop(shutdown_client);
        let result = thread.join().expect("session listener thread panicked");
        result.expect("session listener failed");
        self.endpoint.remove_stale();
    }
}

impl Drop for ListenerGuard {
    fn drop(&mut self) {
        self.stop();
    }
}

pub(crate) fn spawn_listener(settings: ServerSettings) -> ListenerGuard {
    rozi::test_support::isolate_user_dirs();
    let session = unique_session_name();
    let (listener, endpoint) = bind_session_socket(&session).expect("bind test session listener");
    let server_session = session.clone();
    let thread = std::thread::Builder::new()
        .name(format!("session-test-{session}"))
        .spawn(move || {
            SessionServer::new_named_with_settings(server_session, settings).run_listener(listener)
        })
        .expect("spawn session listener thread");
    ListenerGuard {
        session,
        endpoint,
        thread: Some(thread),
    }
}

/// Why a wait for server frames ended without the caller's condition being met.
///
/// A dropped connection and an expiring deadline are different failures with different causes, and
/// reporting both as "timed out" sends anyone reading a CI log looking for a slow machine when the
/// server may simply have gone away.
enum WaitFailure {
    Deadline,
    Disconnected(io::Error),
}

/// Read frames until `done` accepts one, or fail saying how far it got.
///
/// `#[track_caller]` so the panic names the wait that actually stalled rather than this line. Every
/// session test funnels through here, so without it a timeout reports one shared location and the
/// first question — *which* wait — costs a CI round trip to answer. The frame count separates a
/// server that said nothing from one that talked steadily and never said the awaited thing; they
/// look identical in a bare timeout and have nothing else in common.
#[track_caller]
pub(crate) fn read_until(
    client: &mut TestConnection,
    mut done: impl FnMut(&Frame<ServerMessage>) -> bool,
) {
    let started = Instant::now();
    let mut frames = 0_usize;
    if let Err(failure) = read_until_deadline(client, started + io_timeout(), |frame| {
        frames += 1;
        done(frame)
    }) {
        let waited = started.elapsed();
        match failure {
            WaitFailure::Deadline => panic!(
                "timed out after {waited:?} waiting for a server frame; {frames} frames arrived first"
            ),
            WaitFailure::Disconnected(err) => panic!(
                "server connection ended after {waited:?} ({err}); {frames} frames arrived first"
            ),
        }
    }
}

fn read_until_deadline(
    client: &mut TestConnection,
    deadline: Instant,
    mut done: impl FnMut(&Frame<ServerMessage>) -> bool,
) -> Result<(), WaitFailure> {
    loop {
        if Instant::now() >= deadline {
            return Err(WaitFailure::Deadline);
        }

        while let Some(frame) = client
            .decoder
            .next_frame::<ServerMessage>()
            .expect("decode server frame")
        {
            if done(&frame) {
                return Ok(());
            }
        }

        match client.decoder.read_from_status(&mut client.stream) {
            Ok(_) => {}
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) => {}
            Err(err) => return Err(WaitFailure::Disconnected(err)),
        }
    }
}

pub(crate) fn attach_message(session: &str, label: &str) -> ClientMessage {
    ClientMessage::Attach {
        capabilities: None,
        session: session.to_string(),
        protocol_version: PROTOCOL_VERSION,
        min_protocol_version: MIN_SUPPORTED_PROTOCOL,
        label: label.to_string(),
        read_only: false,
        shares_filesystem: true,
        expected_server_nonce: None,
        handoff_token: None,
        window: None,
    }
}

pub(crate) fn attach_client(
    endpoint: &IpcEndpoint,
    session: &str,
    label: &str,
) -> (TestConnection, ServerMessage) {
    let mut client = TestConnection::connect(endpoint);
    client.write_control(&attach_message(session, label));
    let mut attached = None;
    read_until(&mut client, |frame| {
        if let Frame::Control(message @ ServerMessage::Attached { .. }) = frame {
            attached = Some(message.clone());
            true
        } else {
            false
        }
    });
    (client, attached.expect("attached response"))
}

pub(crate) fn connect_when_ready(endpoint: &IpcEndpoint, child: &mut Child) -> TestConnection {
    let deadline = Instant::now() + io_timeout();
    loop {
        if let Ok(stream) = IpcConnection::connect(endpoint) {
            return TestConnection::new(stream);
        }
        if let Some(status) = child.try_wait().expect("poll server process") {
            let mut stderr = String::new();
            if let Some(pipe) = child.stderr.as_mut() {
                let _ = pipe.read_to_string(&mut stderr);
            }
            panic!("session server exited early ({status}): {stderr}");
        }
        assert!(
            Instant::now() < deadline,
            "session server did not create {}",
            endpoint.path().display()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Base directory for a test's runtime state, kept short enough to hold a Unix socket.
///
/// The length rule and the reason for `/private/tmp` live in
/// [`rozi::test_support::socket_safe_temp_dir`], which the unit tests and the other suites resolve
/// their roots through too.
pub(crate) fn private_temp_dir() -> PathBuf {
    let base = rozi::test_support::socket_safe_temp_dir();
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock after epoch")
        .subsec_nanos();
    let path = base.join(format!(
        "hmux-{}-{nonce:x}-{}",
        std::process::id(),
        NEXT_TEST_ID.fetch_add(1, Ordering::Relaxed)
    ));
    rozi::platform::fs_security::ensure_private_dir(&path).expect("create private runtime base");
    path
}

pub(crate) fn unique_session_name() -> String {
    format!(
        "protocol-test-{}-{}",
        std::process::id(),
        NEXT_TEST_ID.fetch_add(1, Ordering::Relaxed)
    )
}

/// Keep shells launched under a subprocess test from reading the developer's dotfiles or
/// appending test commands to their real history file.
pub(crate) fn isolate_shell_env(command: &mut std::process::Command, home: &std::path::Path) {
    command
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("HISTFILE", "")
        .env_remove("ROZI_RUNTIME_DIR")
        .env_remove("ZDOTDIR")
        .env_remove("ROZI_ORIG_ZDOTDIR")
        .env_remove("ENV")
        .env_remove("BASH_ENV")
        .env_remove("XDG_DATA_DIRS");
}

/// Resolve the platform interactive shell and command runner for subprocess tests, adding
/// `-NoProfile` to PowerShell and `/D` to `cmd.exe` so Windows panes do not load `$PROFILE` or
/// `Command Processor\AutoRun` from the registry even when `USERPROFILE` is redirected.
pub(crate) fn test_launch_argv() -> (Vec<String>, Vec<String>) {
    let (mut shell, command_shell) = rozi::platform::command::resolve_launch_argv(
        None,
        None,
        &rozi::platform::command::ShellEnv::from_process(),
        rozi::platform::command::LoginShell::Never,
    );
    if let Some(program) = shell.first() {
        let basename = program
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(program)
            .to_ascii_lowercase();
        match basename.as_str() {
            "pwsh" | "pwsh.exe" | "powershell" | "powershell.exe" => {
                let has_no_profile = shell.iter().skip(1).any(|arg| {
                    let lower = arg.to_ascii_lowercase();
                    lower.starts_with("-nop") && "-noprofile".starts_with(&lower)
                });
                if !has_no_profile {
                    let insert_at = if shell.get(1).is_some_and(|arg| {
                        let lower = arg.to_ascii_lowercase();
                        lower.starts_with("-l") && "-login".starts_with(&lower)
                    }) {
                        2
                    } else {
                        1
                    };
                    shell.insert(insert_at, "-NoProfile".to_string());
                }
            }
            "cmd" | "cmd.exe"
                if !shell
                    .iter()
                    .skip(1)
                    .any(|arg| arg.eq_ignore_ascii_case("/d")) =>
            {
                shell.insert(1, "/D".to_string());
            }
            _ => {}
        }
    }
    (shell, command_shell)
}

/// Top-level `config.toml` preamble that pins PowerShell to `-NoProfile` for subprocess servers on
/// Windows, so server-resolved interactive panes (initial detached shells, headless splits, and
/// resurrection) do not load `$PROFILE` from the registry-backed Documents folder.
pub(crate) fn isolated_shell_config_prefix() -> String {
    if !cfg!(windows) {
        return String::new();
    }
    let (shell, _) = test_launch_argv();
    let encoded = toml::Value::Array(shell.into_iter().map(toml::Value::String).collect());
    format!("shell = {encoded}\n")
}

pub(crate) fn subprocess_endpoint(runtime_base: &std::path::Path, session: &str) -> IpcEndpoint {
    if cfg!(windows) {
        session_endpoint(session).expect("resolve subprocess session endpoint")
    } else {
        rozi::platform::ipc::EndpointRegistry::session_endpoint(&runtime_base.join("rozi"), session)
    }
}

pub(crate) fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

/// Explicit resulting document for tests that do not care about placement policy.
pub(crate) fn spawn_placement(
    base_rev: u64,
    panes: &[(u32, u64)],
) -> rozi::session::protocol::SpawnPlacementCommit {
    use rozi::layout::shared::*;
    rozi::session::protocol::SpawnPlacementCommit {
        base_rev,
        layout: SharedLayout {
            version: SHARED_LAYOUT_VERSION,
            canvas_cols: 80,
            canvas_rows: 24,
            pane_geometry: Default::default(),
            workspaces: vec![SharedWorkspace {
                spatial: false,
                index: 0,
                name: None,
                synchronized: false,
                layout: SharedLayoutKind::Dwindle,
                start_axis: SharedSplitAxis::Horizontal,
                split_ratios: Vec::new(),
                tree: None,
                panes: panes
                    .iter()
                    .map(|(id, generation)| SharedPane {
                        place: None,
                        pane_id: *id,
                        generation: *generation,
                        title: None,
                        profile_name: None,
                        cwd: None,
                        launch: None,
                        replay: false,
                        keep_open: false,
                        floating: false,
                        pinned: false,
                        minimized: false,
                        fullscreen: false,
                        rect: None,
                        scrollable_width: 0.5,
                    })
                    .collect(),
                canvas: None,
                window: None,
                reopen: None,
            }],
        },
    }
}
