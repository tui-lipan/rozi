#[path = "support/mod.rs"]
mod bench_support;

use criterion::{BenchmarkId, Criterion, SamplingMode, Throughput};
use rozi::platform::ipc::{EndpointRegistry, IpcConnection};
use rozi::runtime_metrics::ServerRuntimeMetrics;
use rozi::session::client::{SessionClient, SpawnPaneRequest};
use rozi::session::protocol::{self, ClientMessage, Frame, ServerMessage};
use rozi::session::server::{ServerSettings, SessionServer};
use std::collections::HashMap;
use std::hint::black_box;
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tui_lipan::TerminalColorPalette;

fn spawn_placement(last_pane: u32) -> protocol::SpawnPlacementCommit {
    use rozi::layout::shared::*;
    protocol::SpawnPlacementCommit {
        base_rev: u64::from(last_pane - 1),
        layout: SharedLayout {
            version: SHARED_LAYOUT_VERSION,
            canvas_cols: 250,
            canvas_rows: 60,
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
                panes: (1..=last_pane)
                    .map(|pane_id| SharedPane {
                        place: None,
                        pane_id,
                        generation: GENERATION,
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
                        scrollable_width: rozi::layout::model::DEFAULT_SCROLLABLE_WIDTH,
                    })
                    .collect(),
                canvas: None,
                window: None,
                reopen: None,
            }],
        },
    }
}

const HELPER_ARG: &str = "--server-fairness-helper";
const IDLE_HELPER_ARG: &str = "--idle-latency-helper";
const SNAPSHOT_HELPER_ARG: &str = "--resurrection-snapshot-helper";
const SERVER_ARG: &str = "--server-fairness-server";
const SATURATION_PROBE_ARG: &str = "--saturation-probe";
const IDLE_LATENCY_PROBE_ARG: &str = "--idle-latency-probe";
const PANE_ID: u32 = 1;
const SNAPSHOT_PANE_ID: u32 = 1;
const SATURATION_PANES: u32 = 2;
const GENERATION: u64 = 1;
const READY: &[u8] = b"__ROZI_FAIRNESS_READY__";
const ACK_PREFIX: &[u8] = b"__ROZI_ACK_";
const SNAPSHOT_READY_PREFIX: &[u8] = b"__ROZI_SNAPSHOT_READY_";
const IO_TIMEOUT: Duration = Duration::from_secs(10);
const SNAPSHOT_IO_TIMEOUT: Duration = Duration::from_secs(30);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_PTY_EVENT_CHUNK: u64 = 64 * 1024;
const FAIRNESS_TAIL_CAP: usize = 256;
const IDLE_LATENCY_SAMPLES: usize = 200;
const IDLE_SETTLE_MIN_MS: u64 = 50;
const IDLE_SETTLE_PHASES_MS: u64 = 17;
const IDLE_SETTLE_PHASE_STEP_MS: u64 = 5;

#[derive(Clone, Copy)]
struct ServerLaunch {
    resurrect: bool,
    scrollback: usize,
}

impl Default for ServerLaunch {
    fn default() -> Self {
        Self {
            resurrect: false,
            scrollback: 5_000,
        }
    }
}

enum DrainEvent {
    SpawnResult {
        pane_id: u32,
        ok: bool,
        error: Option<String>,
    },
    Ready(u32),
    Ack {
        pane_id: u32,
        key: String,
        /// When the drain thread took the frame carrying this acknowledgement from the client.
        received: SystemTime,
    },
}

enum SnapshotDrainEvent {
    SpawnResult {
        pane_id: u32,
        ok: bool,
        error: Option<String>,
    },
    Ready(u32),
}

struct ServerOwner {
    child: Option<Child>,
    session: String,
    endpoint: rozi::platform::ipc::IpcEndpoint,
    root: PathBuf,
}

impl ServerOwner {
    fn start(launch: ServerLaunch) -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos() as u64;
        let root = std::env::temp_dir().join(format!("hmsf-{}-{nonce:x}", std::process::id()));
        let session = format!("b{nonce:x}");
        let endpoint = EndpointRegistry::session_endpoint(&root, &session);
        let mut owner = Self {
            child: None,
            session,
            endpoint,
            root,
        };
        rozi::platform::fs_security::ensure_private_dir(&owner.root)
            .expect("create private benchmark runtime");
        let executable = std::env::current_exe().expect("locate benchmark executable");
        owner.child = Some(
            Command::new(executable)
                .arg(SERVER_ARG)
                .arg(&owner.root)
                .arg(&owner.session)
                .arg(if launch.resurrect { "1" } else { "0" })
                .arg(launch.scrollback.to_string())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::inherit())
                .spawn()
                .expect("spawn benchmark server process"),
        );
        owner
    }

    fn stop(&mut self, primary: Option<&SessionClient>) {
        if let Some(primary) = primary {
            primary.shutdown();
        }
        let Some(mut child) = self.child.take() else {
            self.cleanup_files();
            return;
        };
        if !wait_for_child(&mut child, SHUTDOWN_TIMEOUT) {
            let (tx, rx) = mpsc::channel();
            std::thread::spawn(move || while rx.recv().is_ok() {});
            if let Ok((fallback, _)) =
                SessionClient::connect_attached(&self.endpoint, self.session.clone(), tx, false)
            {
                fallback.request_control();
                fallback.shutdown();
            }
        }
        if !wait_for_child(&mut child, SHUTDOWN_TIMEOUT) {
            rozi::platform::server_lifecycle::terminate_server(child.id());
        }
        if !wait_for_child(&mut child, SHUTDOWN_TIMEOUT) {
            let _ = child.kill();
            let _ = wait_for_child(&mut child, SHUTDOWN_TIMEOUT);
        }
        self.cleanup_files();
    }

    fn cleanup_files(&self) {
        self.endpoint.remove_stale();
        let _ = std::fs::remove_dir_all(&self.root);
    }

    fn snapshot_path(&self) -> PathBuf {
        self.root.join("snapshots").join(&self.session)
    }
}

impl Drop for ServerOwner {
    fn drop(&mut self) {
        self.stop(None);
    }
}

struct FairnessFixture {
    image_output_bytes: Arc<AtomicU64>,
    client: Option<SessionClient>,
    events: mpsc::Receiver<DrainEvent>,
    drain_done: mpsc::Receiver<()>,
    drain: Option<JoinHandle<()>>,
    server: ServerOwner,
}

impl FairnessFixture {
    fn new(pane_count: u32, pace_millis: u64) -> Self {
        let fixture = Self::new_with_helper(
            pane_count,
            vec![HELPER_ARG.to_string(), pace_millis.to_string()],
        );
        fixture.start_ingress(pane_count);
        fixture
    }

    fn idle() -> Self {
        let fixture = Self::new_with_helper(1, vec![IDLE_HELPER_ARG.to_string()]);
        fixture.start_ingress(1);
        fixture
    }

    fn new_with_helper(pane_count: u32, helper_args: Vec<String>) -> Self {
        Self::with_helpers(vec![helper_args; pane_count as usize])
    }

    fn with_helpers(helpers: Vec<Vec<String>>) -> Self {
        let pane_count = helpers.len() as u32;
        let mut server = ServerOwner::start(ServerLaunch::default());
        let session = server.session.clone();
        let endpoint = server.endpoint.clone();
        let executable = std::env::current_exe().expect("locate benchmark executable");

        let (tx, inbound) = mpsc::channel();
        let deadline = Instant::now() + IO_TIMEOUT;
        let (client, attached) = loop {
            match SessionClient::connect_attached(&endpoint, session.clone(), tx.clone(), false) {
                Ok(attached) => break attached,
                Err(error) => {
                    if let Some(status) = server
                        .child
                        .as_mut()
                        .expect("server child installed")
                        .try_wait()
                        .expect("poll benchmark server")
                    {
                        panic!("benchmark server exited during startup ({status}): {error}");
                    }
                    assert!(
                        Instant::now() < deadline,
                        "benchmark server did not accept connections: {error}"
                    );
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        };
        assert!(matches!(attached, ServerMessage::Attached { .. }));
        let image_output_bytes = Arc::new(AtomicU64::new(0));
        let (events, drain_done, drain) = spawn_drain(inbound, Arc::clone(&image_output_bytes));

        let helper = executable.to_string_lossy().into_owned();
        for pane_id in 1..=pane_count {
            let mut shell = vec![helper.clone()];
            shell.extend(helpers[pane_id as usize - 1].iter().cloned());
            client.spawn_pane(SpawnPaneRequest {
                placement: Some(spawn_placement(pane_id)),
                pane_id,
                local: false,
                generation: GENERATION,
                launch: None,
                cwd: None,
                cols: 250,
                rows: 60,
                keep_open: false,
                env: Vec::new(),
                title: Some(format!("server-fairness-{pane_id}")),
                palette: TerminalColorPalette::default(),
                shell,
                command_shell: Vec::new(),
                spawn_env: Vec::new(),
                agent_resume: None,
            });
            wait_for_fairness_pane(&events, pane_id);
        }
        Self {
            image_output_bytes,
            client: Some(client),
            events,
            drain_done,
            drain: Some(drain),
            server,
        }
    }

    fn start_ingress(&self, pane_count: u32) {
        for pane_id in 1..=pane_count {
            self.client
                .as_ref()
                .expect("fairness client available")
                .send_input(pane_id, GENERATION, false, b"GO\n".to_vec());
        }
    }

    fn wait_for_saturation(&self) -> ServerRuntimeMetrics {
        let deadline = Instant::now() + IO_TIMEOUT;
        let mut observed_high_water = 0;
        loop {
            let client = self.client.as_ref().expect("fairness client available");
            client.request_runtime_metrics();
            if let Some(server) = client.runtime_stats().server {
                let ingress = server.sample.pty_ingress.bytes;
                observed_high_water = observed_high_water.max(ingress.high_water_bytes);
                assert_eq!(
                    ingress.capacity_bytes,
                    4 * 1024 * 1024,
                    "unexpected PTY ingress capacity"
                );
                if ingress.high_water_bytes + MAX_PTY_EVENT_CHUNK >= ingress.capacity_bytes {
                    eprintln!(
                        "saturated PTY ingress: high_water={} capacity={} outbox={}/{}/{} clients={}",
                        ingress.high_water_bytes,
                        ingress.capacity_bytes,
                        server.sample.client_outboxes.bytes.current_bytes,
                        server.sample.client_outboxes.bytes.high_water_bytes,
                        server.sample.client_outboxes.bytes.capacity_bytes,
                        server.sample.client_outboxes.clients,
                    );
                    return server.sample;
                }
            }
            assert!(
                Instant::now() < deadline,
                "PTY ingress did not saturate within {IO_TIMEOUT:?}; expected high-water within \
                 {MAX_PTY_EVENT_CHUNK} bytes of the 4 MiB capacity, observed {observed_high_water}"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn wait_for_ack(&self, expected: &str) {
        self.wait_for_pane_ack(PANE_ID, expected);
    }

    fn wait_for_pane_ack(&self, expected_pane: u32, expected: &str) {
        let deadline = Instant::now() + IO_TIMEOUT;
        loop {
            let event = self
                .events
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("timed out waiting for helper acknowledgement");
            if let DrainEvent::Ack { pane_id, key, .. } = event
                && pane_id == expected_pane
                && key == expected
            {
                return;
            }
        }
    }
}

impl Drop for FairnessFixture {
    fn drop(&mut self) {
        self.server.stop(self.client.as_ref());
        self.client.take();
        if self.drain.is_some()
            && self.drain_done.recv_timeout(SHUTDOWN_TIMEOUT).is_ok()
            && let Some(drain) = self.drain.take()
        {
            let _ = drain.join();
        }
    }
}

fn wait_for_fairness_pane(events: &mpsc::Receiver<DrainEvent>, pane_id: u32) {
    let deadline = Instant::now() + IO_TIMEOUT;
    let mut spawned = false;
    let mut ready = false;
    while !(spawned && ready) {
        let event = events
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("fairness helper did not become ready");
        match event {
            DrainEvent::SpawnResult {
                pane_id: event_pane,
                ok,
                error,
            } if event_pane == pane_id => {
                assert!(ok, "fairness helper {pane_id} spawn failed: {error:?}");
                spawned = true;
            }
            DrainEvent::Ready(event_pane) if event_pane == pane_id => ready = true,
            _ => {}
        }
    }
}

struct SnapshotFixture {
    client: Option<SessionClient>,
    last_attempts: u64,
    /// Server-loop blocking of the most recent attempt. Criterion times the whole attempt, so this
    /// is reported alongside rather than through the measured value.
    last_blocking_us: u64,
    drain_done: mpsc::Receiver<()>,
    drain: Option<JoinHandle<()>>,
    server: ServerOwner,
}

impl SnapshotFixture {
    fn new(pane_count: usize, history_rows: usize) -> Self {
        let mut server = ServerOwner::start(ServerLaunch {
            resurrect: true,
            scrollback: history_rows,
        });
        let (tx, inbound) = mpsc::channel();
        let deadline = Instant::now() + SNAPSHOT_IO_TIMEOUT;
        let (client, attached) = loop {
            match SessionClient::connect_attached(
                &server.endpoint,
                server.session.clone(),
                tx.clone(),
                false,
            ) {
                Ok(attached) => break attached,
                Err(error) => {
                    if let Some(status) = server
                        .child
                        .as_mut()
                        .expect("server child installed")
                        .try_wait()
                        .expect("poll benchmark server")
                    {
                        panic!("snapshot server exited during startup ({status}): {error}");
                    }
                    assert!(
                        Instant::now() < deadline,
                        "snapshot server did not accept connections: {error}"
                    );
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        };
        assert!(matches!(attached, ServerMessage::Attached { .. }));
        let (events, drain_done, drain) = spawn_snapshot_drain(inbound);
        let executable = std::env::current_exe()
            .expect("locate benchmark executable")
            .to_string_lossy()
            .into_owned();

        for pane_index in 0..pane_count {
            let pane_id = pane_index as u32 + 1;
            client.spawn_pane(SpawnPaneRequest {
                placement: Some(spawn_placement(pane_id)),
                pane_id,
                local: false,
                generation: GENERATION,
                launch: None,
                cwd: None,
                cols: bench_support::SNAPSHOT_COLS,
                rows: bench_support::SNAPSHOT_ROWS,
                keep_open: false,
                env: Vec::new(),
                title: Some(format!("snapshot-{pane_id:02}")),
                palette: TerminalColorPalette::default(),
                shell: vec![
                    executable.clone(),
                    SNAPSHOT_HELPER_ARG.to_string(),
                    pane_id.to_string(),
                    history_rows.to_string(),
                ],
                command_shell: Vec::new(),
                spawn_env: Vec::new(),
                agent_resume: None,
            });
            wait_for_snapshot_pane(&events, pane_id);
        }

        let metrics = wait_for_server_metrics(&client, SNAPSHOT_IO_TIMEOUT, |metrics| {
            metrics.resurrection.attempts > 0
                && metrics.resurrection.attempts
                    == metrics.resurrection.successes + metrics.resurrection.failures
        });
        assert_eq!(
            metrics.resurrection.failures, 0,
            "snapshot fixture setup must complete successfully"
        );
        validate_snapshot_shape(&server.snapshot_path(), pane_count, history_rows);

        Self {
            client: Some(client),
            last_attempts: metrics.resurrection.attempts,
            last_blocking_us: 0,
            drain_done,
            drain: Some(drain),
            server,
        }
    }

    fn measure_snapshot(&mut self, sequence: u64) -> Duration {
        let client = self.client.as_ref().expect("snapshot client available");
        client.send_input(
            SNAPSHOT_PANE_ID,
            GENERATION,
            false,
            format!("{sequence:016x}\n").into_bytes(),
        );
        let expected_attempts = self.last_attempts.saturating_add(1);
        // Attempts are counted when the server dispatches, durations only when the worker reports
        // back. Waiting on the completion counters is what keeps `last_duration_us` from being
        // read off the *previous* attempt.
        let metrics = wait_for_server_metrics(client, SNAPSHOT_IO_TIMEOUT, |metrics| {
            metrics.resurrection.successes + metrics.resurrection.failures >= expected_attempts
        });
        assert_eq!(
            metrics.resurrection.attempts, expected_attempts,
            "one trigger must produce exactly one dirty snapshot generation"
        );
        assert_eq!(
            metrics.resurrection.failures, 0,
            "timed snapshot attempt failed"
        );
        assert!(
            metrics.resurrection.last_duration_us > 0,
            "server reported a zero-duration snapshot"
        );
        assert!(
            metrics.resurrection.last_blocking_us <= metrics.resurrection.last_duration_us,
            "server-loop blocking cannot exceed the whole attempt"
        );
        self.last_attempts = expected_attempts;
        self.last_blocking_us = metrics.resurrection.last_blocking_us;
        Duration::from_micros(metrics.resurrection.last_duration_us)
    }
}

impl Drop for SnapshotFixture {
    fn drop(&mut self) {
        self.server.stop(self.client.as_ref());
        self.client.take();
        if self.drain_done.recv_timeout(SHUTDOWN_TIMEOUT).is_ok()
            && let Some(drain) = self.drain.take()
        {
            let _ = drain.join();
        }
    }
}

fn wait_for_server_metrics(
    client: &SessionClient,
    timeout: Duration,
    predicate: impl Fn(&ServerRuntimeMetrics) -> bool,
) -> ServerRuntimeMetrics {
    let deadline = Instant::now() + timeout;
    loop {
        client.request_runtime_metrics();
        if let Some(server) = client.runtime_stats().server
            && predicate(&server.sample)
        {
            return server.sample;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for server metrics: {:?}",
            client.runtime_stats().server.map(|server| (
                server.sample.client_outboxes.clients,
                server.sample.attach_seed.active_clients,
                server.sample.graphics.graphics_transactions
            ))
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn wait_for_snapshot_pane(events: &mpsc::Receiver<SnapshotDrainEvent>, pane_id: u32) {
    let deadline = Instant::now() + SNAPSHOT_IO_TIMEOUT;
    let mut spawned = false;
    let mut ready = false;
    while !(spawned && ready) {
        let event = events
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("snapshot helper did not become ready");
        match event {
            SnapshotDrainEvent::SpawnResult {
                pane_id: event_pane,
                ok,
                error,
            } if event_pane == pane_id => {
                assert!(ok, "snapshot helper {pane_id} spawn failed: {error:?}");
                spawned = true;
            }
            SnapshotDrainEvent::Ready(event_pane) if event_pane == pane_id => ready = true,
            _ => {}
        }
    }
}

fn validate_snapshot_shape(path: &std::path::Path, pane_count: usize, history_rows: usize) {
    let meta: serde_json::Value = serde_json::from_slice(
        &std::fs::read(path.join("meta.json")).expect("read snapshot fixture metadata"),
    )
    .expect("parse snapshot fixture metadata");
    let panes = meta["panes"]
        .as_array()
        .expect("snapshot metadata panes array");
    assert_eq!(panes.len(), pane_count, "snapshot fixture pane count");
    for pane in panes {
        let pane_id = pane["pane_id"].as_u64().expect("snapshot pane id") as u32;
        assert_eq!(
            pane["cols"].as_u64(),
            Some(u64::from(bench_support::SNAPSHOT_COLS))
        );
        assert_eq!(
            pane["rows"].as_u64(),
            Some(u64::from(bench_support::SNAPSHOT_ROWS))
        );
        let replay = std::fs::read(path.join("panes").join(format!("{pane_id}.replay")))
            .expect("read snapshot pane replay");
        let mut screen = tui_lipan::TerminalScreen::new(
            bench_support::SNAPSHOT_ROWS,
            bench_support::SNAPSHOT_COLS,
            history_rows,
        );
        screen.process_bytes(&replay);
        assert_eq!(
            screen.total_scrollback_rows(),
            history_rows,
            "snapshot pane {pane_id} retained history"
        );
    }
}

fn wait_for_child(child: &mut Child, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok(None) | Err(_) => return false,
        }
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn spawn_drain(
    inbound: mpsc::Receiver<Frame<ServerMessage>>,
    image_output_bytes: Arc<AtomicU64>,
) -> (
    mpsc::Receiver<DrainEvent>,
    mpsc::Receiver<()>,
    JoinHandle<()>,
) {
    let (event_tx, event_rx) = mpsc::sync_channel(8);
    let (done_tx, done_rx) = mpsc::sync_channel(1);
    let drain = std::thread::Builder::new()
        .name("server-fairness-drain".to_string())
        .spawn(move || {
            let mut tails: HashMap<u32, Vec<u8>> = HashMap::new();
            let mut ready = HashMap::<u32, bool>::new();
            while let Ok(frame) = inbound.recv() {
                match frame {
                    Frame::Control(ServerMessage::SpawnResult {
                        pane_id,
                        generation: GENERATION,
                        ok,
                        error,
                        ..
                    }) => {
                        if event_tx
                            .send(DrainEvent::SpawnResult { pane_id, ok, error })
                            .is_err()
                        {
                            break;
                        }
                    }
                    Frame::PaneOutput {
                        pane_id,
                        generation: GENERATION,
                        bytes,
                        ..
                    } => {
                        let received = SystemTime::now();
                        if pane_id == 2 {
                            image_output_bytes.fetch_add(bytes.len() as u64, Ordering::Relaxed);
                        }
                        let tail = tails.entry(pane_id).or_default();
                        tail.extend_from_slice(&bytes);
                        if !ready.get(&pane_id).copied().unwrap_or(false) && contains(tail, READY) {
                            ready.insert(pane_id, true);
                            if event_tx.send(DrainEvent::Ready(pane_id)).is_err() {
                                break;
                            }
                        }
                        while let Some(start) = find_bytes(tail, ACK_PREFIX) {
                            let value_start = start + ACK_PREFIX.len();
                            let Some(relative_end) = find_bytes(&tail[value_start..], b"__") else {
                                tail.drain(..start);
                                break;
                            };
                            let value_end = value_start + relative_end;
                            let key =
                                String::from_utf8_lossy(&tail[value_start..value_end]).into_owned();
                            tail.drain(..value_end + 2);
                            let ack = DrainEvent::Ack {
                                pane_id,
                                key,
                                received,
                            };
                            if event_tx.send(ack).is_err() {
                                break;
                            }
                        }
                        if tail.len() > FAIRNESS_TAIL_CAP {
                            tail.drain(..tail.len() - FAIRNESS_TAIL_CAP);
                        }
                    }
                    _ => {}
                }
            }
            let _ = done_tx.send(());
        })
        .expect("spawn continuous frame drain");
    (event_rx, done_rx, drain)
}

fn spawn_snapshot_drain(
    inbound: mpsc::Receiver<Frame<ServerMessage>>,
) -> (
    mpsc::Receiver<SnapshotDrainEvent>,
    mpsc::Receiver<()>,
    JoinHandle<()>,
) {
    let (event_tx, event_rx) = mpsc::sync_channel(4);
    let (done_tx, done_rx) = mpsc::sync_channel(1);
    let drain = std::thread::Builder::new()
        .name("resurrection-snapshot-drain".to_string())
        .spawn(move || {
            let mut tails: HashMap<u32, Vec<u8>> = HashMap::new();
            let mut ready = HashMap::<u32, bool>::new();
            while let Ok(frame) = inbound.recv() {
                match frame {
                    Frame::Control(ServerMessage::SpawnResult {
                        pane_id, ok, error, ..
                    }) => {
                        if event_tx
                            .send(SnapshotDrainEvent::SpawnResult { pane_id, ok, error })
                            .is_err()
                        {
                            break;
                        }
                    }
                    Frame::PaneOutput { pane_id, bytes, .. }
                        if !ready.get(&pane_id).copied().unwrap_or(false) =>
                    {
                        let tail = tails.entry(pane_id).or_default();
                        tail.extend_from_slice(&bytes);
                        let marker = format!(
                            "{}{pane_id:08x}__",
                            String::from_utf8_lossy(SNAPSHOT_READY_PREFIX)
                        );
                        if contains(tail, marker.as_bytes()) {
                            ready.insert(pane_id, true);
                            tails.remove(&pane_id);
                            if event_tx.send(SnapshotDrainEvent::Ready(pane_id)).is_err() {
                                break;
                            }
                        } else {
                            let keep = marker.len().saturating_sub(1).min(tail.len());
                            tail.drain(..tail.len() - keep);
                        }
                    }
                    _ => {}
                }
            }
            let _ = done_tx.send(());
        })
        .expect("spawn snapshot frame drain");
    (event_rx, done_rx, drain)
}

fn saturation_probe() {
    // Attach before starting output so the paused peer starts from a small, complete baseline.
    // SessionClient's channel reader never applies backpressure, even if its channel consumer
    // pauses, so use the public IPC/protocol helpers for a peer that really stops reading.
    let mut fixture = FairnessFixture::new_with_helper(
        SATURATION_PANES,
        vec![HELPER_ARG.to_string(), "0".to_string()],
    );
    let mut slow = fixture
        .server
        .endpoint
        .connect()
        .expect("connect slow client");
    slow.set_read_timeout(Some(IO_TIMEOUT))
        .expect("slow client read timeout");
    slow.set_write_timeout(Some(IO_TIMEOUT))
        .expect("slow client write timeout");
    protocol::write_control_frame(
        &mut slow,
        &ClientMessage::Attach {
            capabilities: Some(protocol::Capabilities::current()),
            session: fixture.server.session.clone(),
            protocol_version: protocol::PROTOCOL_VERSION,
            min_protocol_version: protocol::MIN_SUPPORTED_PROTOCOL,
            label: "saturation-paused-reader".to_string(),
            read_only: true,
            shares_filesystem: true,
            expected_server_nonce: None,
            handoff_token: None,
            window: None,
        },
    )
    .expect("attach slow client");
    let attached: ServerMessage = protocol::read_frame(&mut slow).expect("slow client attached");
    assert!(matches!(attached, ServerMessage::Attached { .. }));
    let client = fixture
        .client
        .as_ref()
        .expect("saturation observer available");
    wait_for_server_metrics(client, IO_TIMEOUT, |metrics| {
        metrics.client_outboxes.clients == 2 && metrics.attach_seed.active_clients == 0
    });
    // Consume the entire initial seed before pausing. A later PaneReset must then be a
    // recovery replay, rather than an unread reset from the initial attach.
    let mut decoder = protocol::FrameDecoder::default();
    protocol::write_control_frame(&mut slow, &ClientMessage::RequestRuntimeMetrics)
        .expect("slow client baseline barrier");
    let deadline = Instant::now() + IO_TIMEOUT;
    'baseline: loop {
        while let Some(frame) = decoder
            .next_frame::<ServerMessage>()
            .expect("decode baseline")
        {
            if matches!(frame, Frame::Control(ServerMessage::RuntimeMetrics { .. })) {
                break 'baseline;
            }
        }
        assert!(
            Instant::now() < deadline,
            "slow client baseline barrier timed out"
        );
        assert_ne!(
            decoder.read_from_status(&mut slow).expect("read baseline"),
            protocol::FrameReadStatus::Eof,
            "slow client disconnected during attach"
        );
    }

    fixture.start_ingress(SATURATION_PANES);
    fixture.wait_for_saturation();
    let client = fixture
        .client
        .as_ref()
        .expect("saturation observer available");
    let saturated = wait_for_server_metrics(client, IO_TIMEOUT, |metrics| {
        metrics.client_resync.shed_bytes > 0
    });
    assert_saturation_bounds(&saturated);
    client.send_input(PANE_ID, GENERATION, false, b"saturation-live\n".to_vec());
    fixture.wait_for_ack("saturation-live");

    // Stop producing without exiting the panes. Their replay must recover the paused peer,
    // rather than disappearing because the producers were killed or the peer was disconnected.
    for pane_id in 1..=SATURATION_PANES {
        client.send_input(pane_id, GENERATION, false, b"PAUSE\n".to_vec());
        fixture.wait_for_pane_ack(pane_id, "PAUSE");
    }
    let paused = wait_for_server_metrics(client, IO_TIMEOUT, |metrics| {
        metrics.pty_ingress.bytes.current_bytes == 0
    });
    let resume_started = Instant::now();
    let (reset_tx, reset_rx) = mpsc::sync_channel(1);
    let drain = std::thread::spawn(move || drain_saturation_peer(slow, decoder, reset_tx));
    reset_rx
        .recv_timeout(IO_TIMEOUT)
        .expect("slow client did not receive recovery replay");
    let recovered = wait_for_server_metrics(client, IO_TIMEOUT, |metrics| {
        metrics.client_resync.completed > paused.client_resync.completed
            && metrics.client_resync.active_clients == 0
            && metrics.pty_ingress.bytes.current_bytes == 0
    });
    assert_saturation_bounds(&recovered);
    assert!(
        fixture
            .server
            .child
            .as_mut()
            .expect("saturation server child installed")
            .try_wait()
            .expect("poll saturation server")
            .is_none(),
        "saturation probe server exited"
    );
    eprintln!(
        "saturation_probe pty_high_water={} pty_capacity={} outbox_high_water={} \
         outbox_capacity={} shed_bytes={} resync_completed={} recovery_ms={} clients={}",
        recovered.pty_ingress.bytes.high_water_bytes,
        recovered.pty_ingress.bytes.capacity_bytes,
        recovered.client_outboxes.bytes.high_water_bytes,
        recovered.client_outboxes.bytes.capacity_bytes,
        recovered.client_resync.shed_bytes,
        recovered.client_resync.completed,
        resume_started.elapsed().as_millis(),
        recovered.client_outboxes.clients,
    );
    fixture.server.stop(fixture.client.as_ref());
    drain
        .join()
        .expect("join resumed slow client")
        .expect("drain resumed slow client");
}

fn assert_saturation_bounds(metrics: &ServerRuntimeMetrics) {
    assert_eq!(
        metrics.client_outboxes.clients, 2,
        "both clients must stay attached"
    );
    assert_eq!(metrics.pty_ingress.bytes.capacity_bytes, 4 * 1024 * 1024);
    assert_eq!(
        metrics.client_outboxes.bytes.capacity_bytes,
        2 * 8 * 1024 * 1024
    );
    for bytes in [metrics.pty_ingress.bytes, metrics.client_outboxes.bytes] {
        assert!(
            bytes.current_bytes <= bytes.capacity_bytes,
            "queue exceeds capacity"
        );
        assert!(
            bytes.high_water_bytes <= bytes.capacity_bytes,
            "queue exceeded capacity"
        );
    }
}

fn drain_saturation_peer(
    mut stream: IpcConnection,
    mut decoder: protocol::FrameDecoder,
    reset: mpsc::SyncSender<()>,
) -> io::Result<()> {
    let mut reset_sent = false;
    loop {
        while let Some(frame) = decoder.next_frame::<ServerMessage>()? {
            match frame {
                Frame::Control(ServerMessage::Ping { seq }) => {
                    protocol::write_control_frame(&mut stream, &ClientMessage::Pong { seq })?;
                }
                Frame::Control(ServerMessage::PaneReset { .. }) if !reset_sent => {
                    reset_sent = true;
                    let _ = reset.send(());
                }
                _ => {}
            }
        }
        match decoder.read_from_status(&mut stream)? {
            protocol::FrameReadStatus::Eof => return Ok(()),
            protocol::FrameReadStatus::WouldBlock => continue,
            protocol::FrameReadStatus::Read(_) => {}
        }
    }
}

fn idle_latency_probe() {
    let fixture = FairnessFixture::idle();
    let mut samples = Vec::with_capacity(IDLE_LATENCY_SAMPLES);
    for sequence in 0..IDLE_LATENCY_SAMPLES {
        // Let both the server and client return to their steady idle cadence before every sample;
        // deterministic jitter prevents the probe from locking to the server's polling phase.
        let phase_ms = (sequence as u64 * IDLE_SETTLE_PHASE_STEP_MS) % IDLE_SETTLE_PHASES_MS;
        std::thread::sleep(Duration::from_millis(IDLE_SETTLE_MIN_MS + phase_ms));
        let key = format!("idle-{sequence:016x}");
        let started = Instant::now();
        fixture
            .client
            .as_ref()
            .expect("idle-latency client available")
            .send_input(PANE_ID, GENERATION, false, format!("{key}\n").into_bytes());
        fixture.wait_for_ack(&key);
        samples.push(started.elapsed());
    }
    samples.sort_unstable();
    eprintln!(
        "idle_latency_probe samples={} settle_ms={}-{} p50_us={} p95_us={} p99_us={} max_us={}",
        samples.len(),
        IDLE_SETTLE_MIN_MS,
        IDLE_SETTLE_MIN_MS + IDLE_SETTLE_PHASES_MS - 1,
        percentile(&samples, 50).as_micros(),
        percentile(&samples, 95).as_micros(),
        percentile(&samples, 99).as_micros(),
        samples.last().expect("idle latency samples").as_micros(),
    );
}

fn percentile(samples: &[Duration], percentile: usize) -> Duration {
    let rank = samples
        .len()
        .saturating_mul(percentile)
        .div_ceil(100)
        .saturating_sub(1);
    samples[rank.min(samples.len().saturating_sub(1))]
}

// Consuming-media slots are enabled after the server accepts them. Keep the same fixture and
// timing boundary when filling them, so comparisons include acquisition, retention and relay.
const IMAGE_PROBE_ARG: &str = "--image-relay-probe";
const IMAGE_HELPER_ARG: &str = "--image-relay-helper";
const IMAGE_TEXT_HELPER_ARG: &str = "--image-text-helper";
const IMAGE_SIZES: [usize; 4] = [1, 8, 32, 64];

fn image_text_helper() -> io::Result<()> {
    disable_stdin_echo()?;
    let mut stdout = io::stdout().lock();
    stdout.write_all(READY)?;
    stdout.write_all(b"\r\n")?;
    stdout.flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    loop {
        // Cross-process output-only boundary. Wall-clock discontinuities invalidate this probe;
        // the driver rejects negative delays. No input round trip is included in a sample.
        let sent = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        writeln!(
            stdout,
            "ordinary text output 0123456789abcdef __ROZI_ACK_{sent}__\r"
        )?;
        stdout.flush()?;
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn image_relay_helper(path: &str, format: u32, height: u32, medium: u8) -> io::Result<()> {
    use base64::Engine as _;
    disable_stdin_echo()?;
    let shared_pixels = (medium == b's').then(|| std::fs::read(path).expect("shared image corpus"));
    let size = std::fs::metadata(path)?.len();
    let mut sources = Vec::new();
    let mut sequence = 0;
    let mut stdout = io::stdout().lock();
    stdout.write_all(READY)?;
    stdout.write_all(b"\r\n")?;
    stdout.flush()?;
    for line in io::stdin().lock().lines() {
        let line = line?;
        if line == "GO" {
            continue;
        }
        if line == "STOP" {
            stdout.write_all(b"__ROZI_ACK_STOP__\r\n")?;
            stdout.flush()?;
            continue;
        }
        let name = image_source_name(
            path,
            medium,
            sequence,
            shared_pixels.as_deref(),
            &mut sources,
        )?;
        sequence += 1;
        let name = base64::engine::general_purpose::STANDARD.encode(name);
        let window = if medium == b's' {
            format!(",S={size}")
        } else {
            String::new()
        };
        let medium = char::from(medium);
        write!(
            stdout,
            "\x1b_Ga=T,t={medium},f={format},s=4096,v={height},i=51,p=1,c=1,r=1,q=2{window};{name}\x1b\\"
        )?;
        if line == "WARM" {
            stdout.write_all(b"__ROZI_ACK_WARM__\r\n")?;
        }
        stdout.flush()?;
    }
    Ok(())
}

fn image_source_name(
    path: &str,
    medium: u8,
    sequence: usize,
    shared_pixels: Option<&[u8]>,
    sources: &mut Vec<rozi::platform::media_fixture::SharedMemoryFixture>,
) -> io::Result<Vec<u8>> {
    match medium {
        b't' => {
            let name = std::path::Path::new(path).with_file_name(format!(
                "tty-graphics-protocol-{}-{sequence}",
                std::process::id()
            ));
            std::fs::hard_link(path, &name)?;
            Ok(name.as_os_str().as_encoded_bytes().to_vec())
        }
        b's' => {
            let source = rozi::platform::media_fixture::SharedMemoryFixture::new(
                shared_pixels.expect("shared corpus"),
            )?;
            let name = source.name().to_vec();
            let registry = std::path::Path::new(path).with_extension("shm-names");
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .create(true)
                .open(registry)?;
            file.write_all(&name)?;
            file.write_all(b"\n")?;
            sources.push(source);
            Ok(name)
        }
        _ => Ok(path.as_bytes().to_vec()),
    }
}

struct SharedCorpusCleanup(PathBuf);
impl Drop for SharedCorpusCleanup {
    fn drop(&mut self) {
        cleanup_shared_corpus(&self.0);
    }
}

fn cleanup_shared_corpus(path: &std::path::Path) {
    let registry = path.with_extension("shm-names");
    if let Ok(names) = std::fs::read(&registry) {
        for name in names
            .split(|byte| *byte == b'\n')
            .filter(|name| !name.is_empty())
        {
            rozi::platform::media_fixture::SharedMemoryFixture::cleanup(name)
                .expect("cleanup unclaimed benchmark source");
        }
    }
}

fn image_corpus(path: &std::path::Path, mib: usize, format: u32) -> u32 {
    let height = mib * 1024 * 1024 / (4096 * 4);
    let mut pixels = vec![0; height * 4096 * 4];
    let mut state = 0x12345678_u32;
    for pixel in pixels.chunks_exact_mut(4) {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        pixel.copy_from_slice(&state.to_le_bytes());
        pixel[3] = 255;
    }
    if format == 32 {
        std::fs::write(path, pixels).expect("write raw image corpus");
    } else {
        let file = std::fs::File::create(path).expect("create PNG corpus");
        let mut encoder = png::Encoder::new(file, 4096, height as u32);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder
            .write_header()
            .expect("PNG header")
            .write_image_data(&pixels)
            .expect("PNG pixels");
    }
    assert!(std::fs::metadata(path).unwrap().len() <= 64 * 1024 * 1024);
    height as u32
}

fn image_relay_probe() {
    let repeats = std::env::var("ROZI_IMAGE_PROBE_REPEATS")
        .ok()
        .map(|value| value.parse::<usize>().expect("repeat count"))
        .unwrap_or(3);
    for repeat in 0..repeats {
        image_relay_case(repeat, None, false, b'f');
        for format in [100, 32] {
            for mib in IMAGE_SIZES {
                for relay in [false, true] {
                    for medium in *b"fts" {
                        if medium == b's'
                            && !rozi::platform::media_fixture::SharedMemoryFixture::supported()
                        {
                            continue;
                        }
                        image_relay_case(repeat, Some((format, mib)), relay, medium);
                    }
                }
            }
        }
    }
}

fn unix_ms() -> u64 {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

fn attach_relay_observer(server: &ServerOwner) -> JoinHandle<io::Result<()>> {
    let mut stream = server.endpoint.connect().expect("connect remote observer");
    stream.set_read_timeout(Some(IO_TIMEOUT)).unwrap();
    protocol::write_control_frame(
        &mut stream,
        &ClientMessage::Attach {
            capabilities: Some(protocol::Capabilities::current()),
            session: server.session.clone(),
            protocol_version: protocol::PROTOCOL_VERSION,
            min_protocol_version: protocol::MIN_SUPPORTED_PROTOCOL,
            label: "image-relay-remote".to_string(),
            read_only: true,
            shares_filesystem: false,
            expected_server_nonce: None,
            handoff_token: None,
            window: None,
        },
    )
    .expect("attach remote observer");
    let attached: ServerMessage = protocol::read_frame(&mut stream).unwrap();
    assert!(matches!(attached, ServerMessage::Attached { .. }));
    let (reset, _) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        drain_saturation_peer(stream, protocol::FrameDecoder::default(), reset)
    })
}

struct ImageDelaySamples {
    epoch_start: u128,
    epoch_end: u128,
    delays: Vec<Duration>,
    stopped: bool,
    text_finished: bool,
}

impl ImageDelaySamples {
    fn new() -> Self {
        let epoch_start = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        Self {
            epoch_start,
            epoch_end: epoch_start + Duration::from_secs(2).as_nanos(),
            delays: Vec::new(),
            stopped: false,
            text_finished: false,
        }
    }

    fn record(&mut self, event: DrainEvent) {
        match event {
            DrainEvent::Ack {
                pane_id: 1,
                key,
                received,
            } => {
                let sent: u128 = key.parse().expect("text emission timestamp");
                self.text_finished |= sent >= self.epoch_end;
                if (self.epoch_start..self.epoch_end).contains(&sent) {
                    let at = UNIX_EPOCH + Duration::from_nanos(u64::try_from(sent).unwrap());
                    self.delays.push(
                        received
                            .duration_since(at)
                            .expect("wall clock moved backwards"),
                    );
                }
            }
            DrainEvent::Ack {
                pane_id: 2, key, ..
            } if key == "STOP" => self.stopped = true,
            _ => {}
        }
    }
}

/// Returns sorted delays, submitted images, offered-load CPU, and elapsed time including drain.
fn sample_image_delays(
    fixture: &FairnessFixture,
    has_image: bool,
) -> (Vec<Duration>, usize, Option<f64>, Duration) {
    let client = fixture.client.as_ref().unwrap();
    let start = Instant::now();
    // Both interval marks live here so CPU and latency share one boundary.
    let mut cpu_mark = start_cpu_sample(&fixture.server);
    let mut cpu = None;
    let mut samples = ImageDelaySamples::new();
    let mut images = 0;
    let mut stop_requested = false;
    let mut next_image = start;
    let end = start + Duration::from_secs(2);
    while !samples.stopped || !samples.text_finished {
        let now = Instant::now();
        if now < end {
            if has_image && now >= next_image {
                client.send_input(2, GENERATION, false, b"FRAME\n".to_vec());
                images += 1;
                next_image = now + Duration::from_millis(100);
            }
        } else if !stop_requested {
            // Close the CPU interval before the backlog drains after STOP.
            cpu = finish_cpu_sample(cpu_mark.take());
            if has_image {
                client.send_input(2, GENERATION, false, b"STOP\n".to_vec());
            } else {
                samples.stopped = true;
            }
            stop_requested = true;
        }
        // Delays are stamped by the drain thread, so this wait only paces image submissions.
        let wake = if now < end && has_image {
            next_image.min(end)
        } else {
            end.max(now + Duration::from_millis(10))
        };
        match fixture
            .events
            .recv_timeout(wake.saturating_duration_since(Instant::now()))
        {
            Ok(event) => samples.record(event),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => panic!("frame drain stopped"),
        }
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "image probe timed out"
        );
    }
    samples.delays.sort_unstable();
    (samples.delays, images, cpu, start.elapsed())
}

/// Server CPU time at the start of the offered-load interval, read from `/proc` on Linux.
#[cfg(target_os = "linux")]
type CpuMark = (u32, rozi::platform::process::linux::ProcessCpuTime, Instant);
#[cfg(not(target_os = "linux"))]
type CpuMark = ();

#[cfg(target_os = "linux")]
fn start_cpu_sample(server: &ServerOwner) -> Option<CpuMark> {
    let pid = server.child.as_ref().unwrap().id();
    let cpu = rozi::platform::process::linux::cpu_time(pid)?;
    Some((pid, cpu, Instant::now()))
}

#[cfg(not(target_os = "linux"))]
fn start_cpu_sample(_server: &ServerOwner) -> Option<CpuMark> {
    None
}

/// Mean server CPU over the interval, as percent of one core.
#[cfg(target_os = "linux")]
fn finish_cpu_sample(mark: Option<CpuMark>) -> Option<f64> {
    use rozi::platform::process::linux::{clock_ticks_per_second, cpu_time};
    let (pid, before, at) = mark?;
    let after = cpu_time(pid).expect("server CPU time");
    assert_eq!(
        after.start_ticks, before.start_ticks,
        "server PID was reused"
    );
    let elapsed = at.elapsed().as_secs_f64();
    let busy = (after.cpu_ticks - before.cpu_ticks) as f64 / clock_ticks_per_second() as f64;
    Some(100.0 * busy / elapsed)
}

#[cfg(not(target_os = "linux"))]
fn finish_cpu_sample(_mark: Option<CpuMark>) -> Option<f64> {
    None
}

fn image_relay_case(repeat: usize, image: Option<(u32, usize)>, relay: bool, medium: u8) {
    let corpus_dir = tempfile::Builder::new()
        .prefix("rozi-relay-")
        .tempdir()
        .expect("private image corpus");
    let corpus = corpus_dir.path().join("frame");
    let _cleanup = SharedCorpusCleanup(corpus.clone());
    let height = image.map(|(format, mib)| image_corpus(&corpus, mib, format));
    let helper = match image {
        Some((format, _)) => vec![
            IMAGE_HELPER_ARG.to_string(),
            corpus.to_string_lossy().into_owned(),
            format.to_string(),
            height.unwrap().to_string(),
            medium.to_string(),
        ],
        None => vec![IDLE_HELPER_ARG.to_string()],
    };
    let mut fixture =
        FairnessFixture::with_helpers(vec![vec![IMAGE_TEXT_HELPER_ARG.to_string()], helper]);
    let remote = relay.then(|| attach_relay_observer(&fixture.server));
    let client = fixture.client.as_ref().unwrap();
    wait_for_server_metrics(client, IO_TIMEOUT, |metrics| {
        metrics.client_outboxes.clients == (if relay { 2 } else { 1 })
            && metrics.attach_seed.active_clients == 0
    });
    if image.is_some() {
        // Take the first image's acquisition, decoding and relay outside the timed interval.
        client.send_input(2, GENERATION, false, b"WARM\n".to_vec());
        fixture.wait_for_pane_ack(2, "WARM");
        let warmed = unix_ms();
        wait_for_server_metrics(client, IO_TIMEOUT, |metrics| {
            metrics.sampled_at_unix_ms > warmed
                && metrics.client_outboxes.bytes.current_bytes == 0
                && metrics.pty_ingress.bytes.current_bytes == 0
        });
        fixture.image_output_bytes.store(0, Ordering::Relaxed);
    }
    client.send_input(1, GENERATION, false, b"GO\n".to_vec());
    let (samples, images, cpu, elapsed) = sample_image_delays(&fixture, image.is_some());
    let sampled = unix_ms().saturating_sub(1000);
    let metrics = wait_for_server_metrics(client, IO_TIMEOUT, |metrics| {
        metrics.sampled_at_unix_ms >= sampled
    });
    assert_eq!(
        metrics.client_outboxes.clients,
        if relay { 2 } else { 1 },
        "an observer disconnected during the sample"
    );
    let image_output_bytes = fixture.image_output_bytes.load(Ordering::Relaxed);
    if let Some((format, _)) = image {
        // Local raw media names the server's immutable snapshot. Other local re-readable
        // payloads keep the producer file; remote readers and consumed PNG receive pixels.
        let inline = relay || (medium != b'f' && format == 100);
        let minimum = if inline {
            std::fs::metadata(&corpus).unwrap().len()
        } else {
            100
        };
        assert!(
            image_output_bytes > minimum,
            "image output did not reach the observer"
        );
    }
    eprintln!(
        "image_relay_probe repeat={repeat} format={} mib={} file_bytes={} relay={relay} samples={} images={images} p50_us={} p95_us={} max_us={} server_cpu_percent={cpu:?} image_output_bytes={image_output_bytes} medium={} elapsed_ms={}",
        image.map_or(0, |x| x.0),
        image.map_or(0, |x| x.1),
        image.map_or(0, |_| std::fs::metadata(&corpus).unwrap().len()),
        samples.len(),
        percentile(&samples, 50).as_micros(),
        percentile(&samples, 95).as_micros(),
        samples.last().unwrap().as_micros(),
        char::from(medium),
        elapsed.as_millis()
    );
    fixture.server.stop(fixture.client.as_ref());
    if let Some(remote) = remote {
        remote
            .join()
            .expect("join remote observer")
            .expect("drain remote observer");
    }
    if image.is_some() {
        std::fs::remove_file(corpus).unwrap();
    }
}

fn server_fairness(c: &mut Criterion) {
    let mut group = c.benchmark_group("server_fairness");
    group.throughput(Throughput::Elements(1));
    let mut fairness_fixture = None;
    group.bench_function("key_round_trip/continuous_pty_ingress", |b| {
        let fixture = fairness_fixture.get_or_insert_with(|| FairnessFixture::new(1, 1));
        b.iter_custom(|iterations| {
            let started = Instant::now();
            for sequence in 0..iterations {
                let key = format!("key-{sequence:016x}");
                fixture
                    .client
                    .as_ref()
                    .expect("fairness client available")
                    .send_input(
                        PANE_ID,
                        GENERATION,
                        false,
                        black_box(format!("{key}\n").into_bytes()),
                    );
                fixture.wait_for_ack(&key);
            }
            started.elapsed()
        });
    });
    group.finish();

    let mut group = c.benchmark_group("resurrection_snapshot");
    group
        .sample_size(10)
        .sampling_mode(SamplingMode::Flat)
        .warm_up_time(Duration::from_secs(1))
        .measurement_time(Duration::from_secs(2));
    for pane_count in bench_support::SNAPSHOT_PANE_COUNTS {
        for history_rows in bench_support::SNAPSHOT_HISTORY_ROWS {
            let mut snapshot_fixture = None;
            group.bench_with_input(
                BenchmarkId::new(
                    format!("panes_{pane_count}"),
                    format!("history_{history_rows}"),
                ),
                &(pane_count, history_rows),
                |b, &(pane_count, history_rows)| {
                    let fixture = snapshot_fixture
                        .get_or_insert_with(|| SnapshotFixture::new(pane_count, history_rows));
                    let mut max_blocking_us = 0;
                    b.iter_custom(|iterations| {
                        let mut measured = Duration::ZERO;
                        for sequence in 0..iterations {
                            measured += fixture.measure_snapshot(sequence);
                            max_blocking_us = max_blocking_us.max(fixture.last_blocking_us);
                        }
                        measured
                    });
                    // Criterion times the whole attempt. The figure that bounds input latency is
                    // how long the server loop itself was held, so report it explicitly rather
                    // than leaving the total to imply it.
                    eprintln!(
                        "resurrection_snapshot/panes_{pane_count}/history_{history_rows} \
                         max_server_loop_blocking_us={max_blocking_us}"
                    );
                },
            );
        }
    }
    group.finish();
}

fn run_helper(pace_millis: u64) -> io::Result<()> {
    let mut stdout = io::stdout();
    stdout.write_all(READY)?;
    stdout.write_all(b"\r\n")?;
    stdout.flush()?;

    let (ack_tx, ack_rx) = mpsc::sync_channel::<String>(1);
    std::thread::spawn(move || {
        for line in io::stdin().lock().lines() {
            let Ok(line) = line else {
                return;
            };
            if ack_tx.send(line).is_err() {
                return;
            }
        }
    });
    let start = ack_rx.recv().map_err(|_| {
        io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "fairness helper lost its start command",
        )
    })?;
    if start != "GO" {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "fairness helper expected GO",
        ));
    }

    let mut chunk = Vec::with_capacity(8 * 1024);
    while chunk.len() < 8 * 1024 {
        chunk.extend_from_slice(
            b"server-fairness-continuous-pty-ingress-0123456789abcdef0123456789abcdef\r\n",
        );
    }
    let mut paused = false;
    loop {
        if paused {
            let Ok(line) = ack_rx.recv() else {
                return Ok(());
            };
            stdout.write_all(format!("\r\n__ROZI_ACK_{line}__\r\n").as_bytes())?;
            stdout.flush()?;
            continue;
        }
        while let Ok(line) = ack_rx.try_recv() {
            if line == "PAUSE" {
                paused = true;
            }
            stdout.write_all(format!("\r\n__ROZI_ACK_{line}__\r\n").as_bytes())?;
        }
        if paused {
            stdout.flush()?;
            continue;
        }
        stdout.write_all(&chunk)?;
        if pace_millis > 0 {
            std::thread::sleep(Duration::from_millis(pace_millis));
        }
    }
}

fn run_idle_helper() -> io::Result<()> {
    disable_stdin_echo()?;
    let mut stdout = io::stdout();
    stdout.write_all(READY)?;
    stdout.write_all(b"\r\n")?;
    stdout.flush()?;

    let mut lines = io::stdin().lock().lines();
    if lines.next().transpose()?.as_deref() != Some("GO") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "idle helper expected GO",
        ));
    }
    for line in lines {
        stdout.write_all(format!("\r\n__ROZI_ACK_{}__\r\n", line?).as_bytes())?;
        stdout.flush()?;
    }
    Ok(())
}

fn run_snapshot_helper(pane_id: u32, history_rows: usize) -> io::Result<()> {
    disable_stdin_echo()?;
    let mut stdout = io::stdout();
    stdout.write_all(&bench_support::resurrection_snapshot_corpus(
        pane_id,
        history_rows,
    ))?;
    stdout.write_all(format!("\x1b]2;__ROZI_SNAPSHOT_READY_{pane_id:08x}__\x07").as_bytes())?;
    stdout.flush()?;

    for line in io::stdin().lock().lines() {
        let line = line?;
        let cell = b'a' + line.bytes().fold(0_u8, u8::wrapping_add) % 26;
        stdout.write_all(
            format!(
                "\x1b[{};1H{}\x1b[{};1H",
                bench_support::SNAPSHOT_ROWS,
                char::from(cell),
                bench_support::SNAPSHOT_ROWS
            )
            .as_bytes(),
        )?;
        stdout.flush()?;
    }
    Ok(())
}

#[cfg(unix)]
fn disable_stdin_echo() -> io::Result<()> {
    let mut termios = std::mem::MaybeUninit::<libc::termios>::uninit();
    // SAFETY: stdin is a live PTY in this helper mode and `termios` points to writable storage.
    if unsafe { libc::tcgetattr(libc::STDIN_FILENO, termios.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `tcgetattr` initialized `termios` after the successful return above.
    let mut termios = unsafe { termios.assume_init() };
    termios.c_lflag &= !(libc::ECHO | libc::ECHONL);
    // SAFETY: the initialized termios value belongs to this helper's stdin PTY.
    if unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &termios) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(windows)]
fn disable_stdin_echo() -> io::Result<()> {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Console::{
        ENABLE_ECHO_INPUT, GetConsoleMode, GetStdHandle, STD_INPUT_HANDLE, SetConsoleMode,
    };

    // SAFETY: these calls only query and update this helper process's standard-input console mode.
    unsafe {
        let handle = GetStdHandle(STD_INPUT_HANDLE);
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let mut mode = 0;
        if GetConsoleMode(handle, &mut mode) == 0
            || SetConsoleMode(handle, mode & !ENABLE_ECHO_INPUT) == 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

fn run_server(
    root: PathBuf,
    session: String,
    resurrect: bool,
    scrollback: usize,
) -> io::Result<()> {
    if let Err(error) = rozi::platform::server_lifecycle::contain_children() {
        eprintln!("server fairness containment unavailable: {error}");
    }
    if let Err(error) = rozi::platform::server_lifecycle::install_shutdown_handler() {
        eprintln!("server fairness shutdown handler unavailable: {error}");
    }
    let endpoint = EndpointRegistry::session_endpoint(&root, &session);
    let listener = endpoint.bind()?.into_listener();
    let settings = ServerSettings {
        resurrect,
        // The corpus measures terminal snapshots, not asynchronously discovered foreground
        // commands. A late process-inspector update would create another dirty generation.
        resurrect_foreground: rozi::config::RestoreMode::Never,
        snapshot_dir: resurrect.then(|| root.join("snapshots")),
        snapshot_interval: if resurrect {
            Duration::ZERO
        } else {
            ServerSettings::default().snapshot_interval
        },
        scrollback,
        ..ServerSettings::default()
    };
    let result = SessionServer::new_named_with_settings(session, settings).run_listener(listener);
    endpoint.remove_stale();
    result
}

fn main() {
    let mut args = std::env::args().skip(1);
    let mode = args.next();
    if mode.as_deref() == Some(IMAGE_PROBE_ARG) {
        image_relay_probe();
        return;
    }
    if mode.as_deref() == Some(IMAGE_TEXT_HELPER_ARG) {
        image_text_helper().expect("text helper");
        return;
    }
    if mode.as_deref() == Some(IMAGE_HELPER_ARG) {
        let path = args.next().expect("image path");
        let format = args.next().expect("image format").parse().unwrap();
        let height = args.next().expect("image height").parse().unwrap();
        let medium = args.next().expect("image medium").parse().unwrap();
        image_relay_helper(&path, format, height, medium).expect("image helper");
        return;
    }
    if mode.as_deref() == Some(IDLE_LATENCY_PROBE_ARG) {
        idle_latency_probe();
        return;
    }
    if mode.as_deref() == Some(SATURATION_PROBE_ARG) {
        saturation_probe();
        return;
    }
    if mode.as_deref() == Some(HELPER_ARG) {
        let pace_millis = args
            .next()
            .expect("server fairness helper requires pace")
            .parse()
            .expect("server fairness helper pace");
        run_helper(pace_millis).expect("server fairness helper failed");
        return;
    }
    if mode.as_deref() == Some(IDLE_HELPER_ARG) {
        run_idle_helper().expect("idle latency helper failed");
        return;
    }
    if mode.as_deref() == Some(SNAPSHOT_HELPER_ARG) {
        let pane_id = args
            .next()
            .expect("snapshot helper requires pane id")
            .parse()
            .expect("snapshot helper pane id");
        let history_rows = args
            .next()
            .expect("snapshot helper requires retained history")
            .parse()
            .expect("snapshot helper retained history");
        run_snapshot_helper(pane_id, history_rows).expect("resurrection snapshot helper failed");
        return;
    }
    if mode.as_deref() == Some(SERVER_ARG) {
        let root = PathBuf::from(args.next().expect("server helper requires endpoint root"));
        let session = args.next().expect("server helper requires session name");
        let resurrect = args.next().expect("server helper requires resurrect flag") == "1";
        let scrollback = args
            .next()
            .expect("server helper requires scrollback")
            .parse()
            .expect("server helper scrollback");
        run_server(root, session, resurrect, scrollback).expect("server fairness server failed");
        return;
    }
    let mut criterion = Criterion::default().configure_from_args();
    server_fairness(&mut criterion);
    criterion.final_summary();
}
