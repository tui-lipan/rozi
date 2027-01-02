use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::fs;
use std::io::{self, BufWriter, Cursor, Read, Seek, Write};
use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use tui_lipan::prelude::*;

use crate::control;
use crate::layout::shared::{ClientId, SharedLayout};
use crate::pane::id::PaneId;
use crate::platform::ipc::{
    EndpointRegistry, IpcConnection, IpcEndpoint, IpcListener, ReadinessSet, ReadinessWatcher,
};
use crate::runtime_metrics::{
    ByteBufferMetrics, QueueMetrics, ResurrectionMetrics, ServerOutboxMetrics,
    ServerRuntimeMetrics, unix_time_millis,
};
use crate::session::origin::SessionOrigin;
use crate::session::protocol::{
    self, ClientInfo, ClientMessage, ControllerChangeReason, Frame, PROTOCOL_VERSION, PaneMeta,
    ServerMessage, WirePalette,
};
use crate::session::queue::{ByteQueue, PushError, ReplacementKey};

mod acquisition;
mod agent_answers;
mod agent_history;
mod agent_launch;
mod agent_requests;
mod agent_summary;
mod attachments;
mod automation;
mod browse;
mod capture_waits;
mod connection;
mod controller_relay;
mod create;
mod deployment_worker;
mod deployments;
mod drag_and_drop;
mod events;
mod graphics;
mod graphics_pacer;
mod handoff;
mod headless;
mod invocations;
mod media;
mod notifications;
pub use headless::{attached_control_refusal, session_control_unsupported};
mod command;
pub(crate) mod launch_id;
mod lease;
mod pane_fit;
mod pane_log;
mod panes;
mod power;
mod program_resume;
mod program_status;
mod project_summary;
mod prompt_input;
mod pty_transport;
use pty_transport::ServerPty;
mod recordings;
mod resurrect;
pub use pane_log::PaneLog;
#[cfg(test)]
pub(crate) use resurrect::write_empty_snapshot_for_test;
pub use resurrect::{SnapshotSummary, list_snapshot_summaries_by_recency};
pub(crate) use resurrect::{
    Unrestorable, discard_snapshot_for_restart, has_snapshot, list_snapshot_names_by_recency,
    unrestorable_snapshot, unrestorable_snapshot_error,
};
mod responses;
mod runtime;
mod session_publishers;
mod sharing;
mod shutdown;
mod subscriptions;
mod waits;
mod wake;
mod windows;
mod worktree;
pub(crate) use create::{
    create_detached_session, report_startup_error, restart_named_session, start_detached_session,
    upgrade_named_session,
};
pub(crate) use deployments::DEPLOY_CHUNK_BYTES;
pub(crate) use shutdown::{
    StoppedForRestart, shutdown_named_session, shutdown_named_session_if_present,
    stop_named_session_for_restart, stop_named_session_for_upgrade,
};
use worktree::{WorktreeJob, WorktreeWorker};

/// What a stopping server leaves behind under its session's name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShutdownDisposition {
    /// The server stopped and the session did not: its snapshot and deployments stay, so it can
    /// be restored.
    Stop,
    /// The session starts again with fresh panes: its snapshot goes and its deployments stay.
    Restart,
    /// The session is gone: its snapshot and deployments go.
    Delete,
}

const DEFAULT_COLS: u16 = 120;
const DEFAULT_ROWS: u16 = 32;
const DEFAULT_SCROLLBACK: usize = 5000;
/// How long an *ephemeral* session server survives with no client attached before it self-reaps,
/// regardless of pane state. This is only a crash/abnormal-exit backstop: a clean quit or normal
/// transition tears an ephemeral server down client-side (`ClientMessage::Shutdown`). A *named*
/// session never self-reaps from client absence - it is durable until explicitly killed.
const EPHEMERAL_NO_CLIENT_GRACE: Duration = Duration::from_secs(45);
/// How often the server pings each attached client.
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(5);
/// Default time a client may go without a pong before it is disconnected (and its lease released).
/// A wedged UI loses control deliberately; a merely busy one has ample slack.
const DEFAULT_HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(15);
/// Server work below this duration is ordinary scheduling overhead. Longer pauses are excluded from
/// client heartbeat deadlines because the server itself could not exchange heartbeat frames.
const HEARTBEAT_STALL_THRESHOLD: Duration = Duration::from_millis(100);
/// Preserve the old active-loop cadence while work is flowing.
const SERVER_ACTIVE_WAIT: Duration = Duration::from_millis(1);
/// The longest idle wait while something the loop serves cannot wake it: client connections no
/// [`ReadinessWatcher`] covers (Windows named pipes), or work that finishes without a wake. This
/// bounds the extra latency of noticing it.
const SERVER_ATTACHED_IDLE_WAIT_MAX: Duration = Duration::from_millis(4);
/// A server with no connected clients already used this cadence before adaptive waiting.
const SERVER_UNATTACHED_WAIT: Duration = Duration::from_millis(20);
/// The longest idle wait when everything the loop serves can wake it. Every timer that needs finer
/// timing contributes its own deadline (see `wake.rs`); this matches the pane runtime poll, so a
/// timer of a second or more keeps the precision it already had.
const SERVER_WOKEN_IDLE_WAIT_MAX: Duration = Duration::from_millis(250);
/// Stay at the active cadence briefly so bursts do not repeatedly ramp the loop up and down.
const SERVER_QUIET_ROUNDS_PER_STEP: u8 = 4;
const MAX_PTY_EVENTS_PER_TICK: usize = 256;
const MAX_PTY_INGRESS_BYTES: usize = 4 * 1024 * 1024;
const MAX_COALESCED_PANE_BYTES: usize = 64 * 1024;
/// One reusable worker owns at most this many queued browse jobs, in addition to its active job.
const BROWSE_QUEUE_CAPACITY: usize = 4;
/// Total distinct browse keys retained across the worker queue, result queue, and pending map.
const MAX_BROWSE_PENDING: usize = 128;
/// A single follower cannot consume the whole global browse admission budget.
const MAX_BROWSE_PENDING_PER_CLIENT: usize = 64;
/// Keep fallback listing responses small enough to remain encodable even when a peer sends a very
/// large path/root string.
const MAX_BROWSE_PATH_BYTES: usize = 16 * 1024;
/// Minimum spacing between control-request notifications to the controller from the same requester,
/// so a held `request-control` key raises one toast rather than a stream (the roster badge is sticky
/// regardless).
const REQUEST_NOTIFY_COOLDOWN: Duration = Duration::from_secs(4);
/// Default per-client outbox cap; a client backed up past this is disconnected so it can never
/// stall the broadcast to everyone else.
const DEFAULT_MAX_BACKLOG: usize = 8 * 1024 * 1024;
/// Maximum encoded replay retained in a seeding client's socket outbox.
///
/// This is a transport window, not a limit on total replay size. A replay of any size advances as
/// the socket drains.
const SEED_SEND_WINDOW: usize = 4 * 1024 * 1024;
/// Post-snapshot pane output and control changes retained while a client's baseline is still being
/// replayed. A client which cannot catch up inside this bound is disconnected without affecting
/// other clients.
const SEED_CATCH_UP_LIMIT: usize = 8 * 1024 * 1024;
/// A client whose live pane output was shed starts replaying those panes once its outbox has
/// drained to this. Starting sooner would queue replay behind the backlog that caused the shed.
const RESYNC_START_BACKLOG: usize = SEED_SEND_WINDOW;
/// Seed encoding work admitted during one server iteration. Socket writes happen separately, so a
/// fast local reader cannot make one attach monopolize the session pump.
const SEED_PUMP_BYTES_PER_TICK: usize = 1024 * 1024;
const SEED_CHUNK: usize = 256 * 1024;
/// Chunk size for Phase 2 history frames over remote/unshared-filesystem links, paced by
/// `Ping`/`Pong` so interactive echo never queues behind megabytes of history on the link.
const HISTORY_PACE_CHUNK: usize = 64 * 1024;
/// Initial unacknowledged Phase 2 history payload bytes allowed on a remote link before the first
/// pacing `Pong` arrives, keeping the first post-attach keystroke free of link queuing delay.
const HISTORY_PACE_INITIAL_WINDOW: usize = 128 * 1024;
/// Steady-state unacknowledged Phase 2 history payload bytes allowed on a remote link once pacing
/// `Pong`s are flowing (sustains ~50 Mbit/s × 40 ms RTT while bounding live-echo queuing delay).
const HISTORY_PACE_WINDOW: usize = 320 * 1024;
/// Conservative wire-byte reserve for one pacing `ServerMessage::Ping` JSON frame (~46 bytes).
const HISTORY_PACE_PING_RESERVE: usize = 64;
/// Small replays stay in memory; crossing this threshold spills the stream into a private,
/// unnamed cache file. This keeps the common empty-pane path off disk while bounding the complete
/// replay allocation.
const SEED_MEMORY_SPOOL_LIMIT: usize = SEED_CHUNK;

/// What can end the loop's idle wait besides its own timeout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IdleWake {
    /// Some client input or finished work only shows up when the loop looks: poll for it.
    Polled,
    /// Everything wakes the loop, so it may sleep until `until`, the earliest timer deadline.
    Woken { until: Duration },
}

#[derive(Default)]
struct ServerIdleWait {
    quiet_rounds: u8,
}

impl ServerIdleWait {
    fn next_timeout(&mut self, has_clients: bool, activity: bool, wake: IdleWake) -> Duration {
        let ceiling = match wake {
            IdleWake::Polled if !has_clients => {
                self.quiet_rounds = 0;
                return SERVER_UNATTACHED_WAIT;
            }
            IdleWake::Polled => SERVER_ATTACHED_IDLE_WAIT_MAX,
            // Nothing needs a gradual backoff when everything wakes the loop: a burst that is
            // still arriving ends the wait itself. The floor keeps a deadline that stays in the
            // past from spinning the loop.
            IdleWake::Woken { until } if !activity => {
                self.quiet_rounds = 0;
                return until.clamp(SERVER_ACTIVE_WAIT, SERVER_WOKEN_IDLE_WAIT_MAX);
            }
            IdleWake::Woken { .. } => SERVER_ACTIVE_WAIT,
        };
        if activity {
            self.quiet_rounds = 0;
            return SERVER_ACTIVE_WAIT.min(ceiling);
        }

        self.quiet_rounds = self.quiet_rounds.saturating_add(1);
        let steps = self.quiet_rounds / SERVER_QUIET_ROUNDS_PER_STEP;
        SERVER_ACTIVE_WAIT
            .saturating_mul(1_u32.checked_shl(u32::from(steps)).unwrap_or(u32::MAX))
            .min(ceiling)
    }
}

/// Lets a worker thread end the session loop's idle wait once it has posted a result.
#[derive(Clone)]
pub(super) struct LoopWake(Arc<ByteQueue<ServerEvent>>);

impl LoopWake {
    pub(super) fn wake(&self) {
        self.0.wake();
    }

    /// A wake no loop waits on, for a worker built outside a server.
    #[cfg(all(test, unix))]
    pub(super) fn unobserved() -> Self {
        Self(Arc::new(ByteQueue::new(1)))
    }
}

pub struct SessionServer {
    /// The agents someone looked at while they waited, and when the pane had last changed then.
    looked_at: HashMap<protocol::AgentRef, u64>,
    retired_media: VecDeque<acquisition::RetiredMedia>,
    acquisition_reaper_cursor: usize,
    /// Fencing token for this running server. Never persisted or restored.
    instance_id: protocol::SessionInstanceId,
    panes: HashMap<PaneId, ServerPane>,
    recent_pane_exits: crate::pane::id::RecentPaneExits,
    /// Owner-scoped transient panes (scratch workspaces and popups). Kept out of attach seeds,
    /// layout/resurrection state, and every other client's address space.
    local_panes: HashMap<(ClientId, PaneId), ServerPane>,
    next_generation: u64,
    layout: Option<SharedLayout>,
    layout_rev: u64,
    /// Who last changed each part of `layout`; see [`windows`].
    layout_authorship: windows::LayoutAuthorship,
    /// Desktop windows given workspaces that are not attached, and since when.
    absent_windows: HashMap<crate::layout::shared::WindowToken, Instant>,
    /// Immutable provenance claimed by the client that first seeds an empty session.
    origin: SessionOrigin,
    origin_seed_client: Option<ClientId>,
    controller: Option<ClientId>,
    /// The controller that parked and left the lease free for its return. When it leaves for good
    /// with the lease still free, the lease goes to a client in front of the session instead.
    stepped_away: Option<ClientId>,
    /// Slots held for clients being replaced by a relaunched process. While one is in transit,
    /// `controller` may name a client that is no longer connected.
    handoffs: handoff::Reservations,
    input_locked: bool,
    allow_takeover: bool,
    clients: Vec<ClientConn>,
    agent_waits: HashMap<waits::WaitKey, waits::PendingAgentWait>,
    agent_responses: responses::AgentResponseStore,
    agent_history: HashMap<PaneId, agent_history::PendingHistoryRead>,
    /// The answer being given at each pane's dialog.
    agent_answers: HashMap<PaneId, agent_answers::PendingAnswer>,
    agent_requests: agent_requests::AgentRequestStore,
    /// The numbers behind the session's agent handles, such as `codex-2`.
    agent_handles: AgentHandles,
    /// The Enter of each prompt typed into a pane, until the program has taken the paste.
    held_submits: HashMap<PaneId, prompt_input::HeldSubmit>,
    /// How long a held Enter waits for its paste to be drawn before it is sent anyway.
    submit_max_delay: Duration,
    capture_waits: HashMap<ClientId, capture_waits::PendingCaptureWait>,
    input_replies: HashMap<ClientId, headless::ReplyTo>,
    /// Layout writes handed to the client holding layout control, waiting for its answer.
    controller_relays: controller_relay::ControllerRelays,
    attachments: attachments::Attachments,
    /// Pane recordings running now, by id.
    recordings: recordings::Recordings,
    /// `record-stop` requests waiting for the files of the recordings they stopped.
    recording_stops: Vec<recordings::PendingStop>,
    next_recording_id: u64,
    /// Counts from recordings this server has started and finished, for `metrics`.
    recording_totals: crate::runtime_metrics::RecordingMetrics,
    next_client_id: ClientId,
    max_backlog: usize,
    events: Arc<ByteQueue<ServerEvent>>,
    session_events: events::SessionEventBuffer,
    /// Aggregate high-water across every client outbox for this server process's lifetime.
    outbox_high_water_bytes: usize,
    departed_coalesced_frames: u64,
    departed_coalesced_bytes: u64,
    graphics_metrics: crate::runtime_metrics::GraphicsSessionMetrics,
    attach_seed_totals: AttachSeedTotals,
    /// Rotating starting point for bounded seed work, so concurrent attachers share the pump.
    attach_seed_cursor: usize,
    resync_totals: ResyncTotals,
    resurrection_metrics: ResurrectionMetrics,
    shutdown: bool,
    shutdown_disposition: ShutdownDisposition,
    /// Bumped by every change a snapshot must capture. Compared against `snapshot_generation`
    /// rather than cleared, so output arriving while a snapshot is being written cannot be
    /// mistaken for output the snapshot already contains.
    dirty_generation: u64,
    /// The generation the last *successful* snapshot persisted.
    snapshot_generation: u64,
    snapshot_worker: Option<resurrect::SnapshotWorker>,
    /// Per-pane `content_generation` captured by the last *successful* snapshot, and therefore the
    /// generation whose replay file the live snapshot directory currently holds. Cleared whenever
    /// a snapshot fails, so a broken or externally removed directory self-heals into a full export.
    persisted_replays: HashMap<PaneSeedKey, u64>,
    /// Commands restored panes were observed running, waiting for their new shell to reach a
    /// prompt before being typed into it. See
    /// [`SessionServer::flush_pending_foreground`](resurrect).
    pending_foreground: Vec<resurrect::PendingForeground>,
    /// Filesystem listings currently being computed off the session pump. Each entry owns at most
    /// one latest rerun, so repeated polling cannot queue unbounded duplicate work.
    browse_in_flight: HashMap<BrowseRequestKey, BrowseState>,
    browse_worker: Option<BrowseWorker>,
    worktree_worker: Option<WorktreeWorker>,
    media: media::MediaPipeline,
    last_snapshot: Instant,
    last_runtime_poll: Instant,
    pending_process_scan: Option<mpsc::Receiver<crate::platform::process::LazyProcessScan>>,
    last_attached_count: u32,
    session_name: String,
    /// The endpoint this server currently listens on. Set by [`run_named_session`]; a rename
    /// replaces it (see [`SessionServer::rename_session`]).
    endpoint: Option<IpcEndpoint>,
    /// A listener bound to a *new* endpoint by a rename, plus the old endpoint it displaces, waiting
    /// for the accept loop to swap them in one step (see [`SessionServer::rename_session`]). The old
    /// endpoint is retired only at the swap, so it keeps answering right up until the moment the
    /// listener behind it is dropped.
    pending_listener: Option<(IpcListener, Option<IpcEndpoint>)>,
    settings: ServerSettings,
    sleep_policy: power::AgentSleepPolicy,
    session_subscribers: HashMap<ClientId, subscriptions::SessionSubscriber>,
    /// Extensions this session was asked to run itself. Kept across restarts and removed only when
    /// the session is explicitly deleted.
    deployments: deployments::SessionDeployments,
    deployment_worker: Option<deployment_worker::DeploymentWorker>,
    agent_launches: agent_launch::AgentLaunches,
    automation: Option<automation::Automation>,
    notifications: VecDeque<crate::control::SessionNotification>,
    /// Events recorded but not yet sent to attached UIs. See [`Self::flush_session_events`].
    undelivered_ui_events: VecDeque<events::SessionEvent>,
    /// The pane mid-spawn, which raises no runtime events until it has been announced.
    spawning_pane: Option<PaneId>,
    shares: sharing::Shares,
    /// Shared by reference only, for the lifetime of this server instance.
    linked_workspaces: std::collections::BTreeMap<String, Vec<control::LinkedPaneRef>>,
    session_publishers: session_publishers::SessionPublishers,
}

#[derive(Clone, Debug)]
pub struct ServerSettings {
    /// One-time identity proof supplied by the process that spawned this server. Only the matching
    /// creator sends it back on attach; ordinary later clients omit it.
    pub startup_nonce: Option<String>,
    pub log_dir: Option<PathBuf>,
    /// Ceiling on one pane log file, mirroring
    /// [`crate::config::LoggingConfig::max_bytes`] including its `0` (unlimited) escape.
    pub log_max_bytes: u64,
    pub resurrect: bool,
    pub keep_awake_while_agents_work: bool,
    /// What a snapshot does with a command a pane was observed running at its prompt. Mirrors
    /// [`crate::config::SessionConfig::resurrect_foreground`], and is read at both ends: capture
    /// declines to write the command down under
    /// [`Never`](crate::config::RestoreMode::Never), and restore decides between running the
    /// captured command and leaving it pending at the prompt.
    pub resurrect_foreground: crate::config::RestoreMode,
    /// What a snapshot does with an agent conversation a pane reported. Mirrors
    /// [`crate::config::SessionConfig::resurrect_agents`] and, like `resurrect_foreground`, is read
    /// at both ends.
    pub resurrect_agents: crate::config::RestoreMode,
    /// What a snapshot does with a command a program reported through OSC 7577. Mirrors
    /// [`crate::config::SessionConfig::resurrect_programs`]. Read when a pane spawns, since
    /// `Never` withholds the token, and at both ends of a resurrection.
    pub resurrect_programs: crate::config::RestoreMode,
    pub snapshot_dir: Option<PathBuf>,
    pub snapshot_interval: Duration,
    /// Maximum time an attached client may go without a heartbeat pong.
    pub heartbeat_timeout: Duration,
    /// Whether a writable follower's control request immediately transfers the lease. Mirrors
    /// [`crate::config::SessionConfig::allow_takeover`], including its `true` default, so a
    /// server started without a config behaves like one started from the default config.
    pub allow_takeover: bool,
    /// Scrollback retained by each server-side terminal parser.
    pub scrollback: usize,
    /// Resolved interactive-shell/command-runner argv for panes no client prepares: snapshot
    /// restore ([`resurrect::restore`]), a guest's pane, and a headless split. The server's own
    /// config load is the only launch-policy source available then. Empty (the default) falls
    /// through to `pty_config`'s own `/bin/sh` fallback.
    ///
    /// Not yet persisted in the snapshot itself; the cross-platform plan calls for bumping the
    /// snapshot format only if resolved launch policy must be persisted, which restoring against
    /// the server's current config (rather than whatever was resolved when the pane was
    /// originally spawned) does not yet require.
    pub shell: Vec<String>,
    /// Shell integration for panes no client prepares, as for [`Self::shell`].
    pub shell_integration: crate::config::ShellIntegrationMode,
    /// `login_shell`, for a pane whose spawn request names no shell, as a remote client's does.
    pub login_shell: crate::platform::command::LoginShell,
    pub command_shell: Vec<String>,
    /// `[[rules]]` placement, for a pane this server opens itself.
    ///
    /// A client applies these from its own config before asking for a spawn, so this is not a
    /// second opinion about a client's pane: it is the only copy available when the request
    /// arrives headlessly and no client was involved. Both paths run it through
    /// `pane::spawn_policy::resolve_placement`, so a rule cannot mean one thing to a keypress and
    /// another to a script.
    pub rules: Vec<crate::config::RuleConfig>,
    /// `[layout] split_width_multiplier`: how a split this server opens itself weighs a tile's
    /// width against its height to choose a direction, the same weighing a client's split uses.
    pub split_width_multiplier: f32,
    /// Agent definitions this session detects with: the built-in catalog merged with whatever
    /// `config.toml` and installed extensions declared.
    ///
    /// Server-owned because detection is: the server holds the PTYs and every attached client
    /// reads the same `detected_agent` off the shared runtime state. A follower with different
    /// `[[agents]]` in its own config does not get a different answer - see
    /// [`ClientMessage::SetAgentDefinitions`](crate::session::protocol::ClientMessage), which is
    /// how the controller keeps this in step with a config reload.
    pub agents: std::sync::Arc<crate::agent_detection::AgentCatalog>,
    /// `[worktrees] directory`, expanded on this host: where a new checkout goes when a client
    /// names no path.
    pub worktree_directory: Option<PathBuf>,
    /// `[recording]`: what a recording uses when its request leaves something out. Re-read when
    /// each recording starts; see [`SessionServer::reload_recording_defaults`].
    pub recording: crate::config::RecordingConfig,
    /// `[remote] identity`: this machine's declared peer identity, used to reject self-addressed
    /// remote write-back claims. Re-read when a remote `AgentAsk` carries a peer address.
    pub remote_identity: Option<String>,
    /// `[remote.peers.*]`: locally trusted peers this machine can reach back to via `--peer`.
    /// Re-read when a remote `AgentAsk` carries a peer address.
    pub remote_peers: std::collections::BTreeMap<String, crate::config::RemotePeerConfig>,
}

impl Default for ServerSettings {
    fn default() -> Self {
        Self {
            startup_nonce: None,
            log_dir: None,
            log_max_bytes: crate::config::DEFAULT_LOG_MAX_BYTES,
            resurrect: false,
            keep_awake_while_agents_work: false,
            resurrect_foreground: crate::config::RestoreMode::Hold,
            resurrect_agents: crate::config::RestoreMode::Auto,
            resurrect_programs: crate::config::RestoreMode::Hold,
            snapshot_dir: None,
            snapshot_interval: Duration::from_secs(30),
            heartbeat_timeout: DEFAULT_HEARTBEAT_TIMEOUT,
            allow_takeover: true,
            scrollback: DEFAULT_SCROLLBACK,
            shell: Vec::new(),
            shell_integration: crate::config::ShellIntegrationMode::default(),
            login_shell: crate::platform::command::LoginShell::default(),
            command_shell: Vec::new(),
            rules: Vec::new(),
            split_width_multiplier: crate::config::LayoutConfig::default().split_width_multiplier,
            agents: crate::agent_detection::AgentCatalog::shared_builtin(),
            worktree_directory: None,
            recording: crate::config::RecordingConfig::default(),
            remote_identity: None,
            remote_peers: std::collections::BTreeMap::new(),
        }
    }
}

pub struct ServerPane {
    /// This process tree's identity follows the PTY between servers. A transferred
    /// pane retires its discovery record when it exits or is removed.
    launch_id: String,
    launch_route: Option<launch_id::Route>,
    pub scrollback: usize,
    graphics_pacer: graphics_pacer::GraphicsPacer,
    output_sequence: u64,
    output_coalesce_epoch: u64,
    output_times: VecDeque<(u64, Instant)>,
    /// Bytes sent so far as of each recent output sequence, for what a viewer has not acknowledged.
    output_ledger: VecDeque<(u64, u64)>,
    output_bytes_sent: u64,
    pub generation: u64,
    pub title: Option<String>,
    /// What this pane's `bell` and `pane-title-changed` events compare against.
    event_watch: events::PaneEventWatch,
    /// Launch-time working directory (tier 3 of [`protocol::PaneCwdSource`]'s precedence order) -
    /// what the pane was spawned with, before any live OSC report or process-inspector fallback.
    pub cwd: Option<String>,
    pub launch: Option<crate::pane::launch::PaneLaunch>,
    /// The agent whose conversation resurrection relaunched this pane into, while that process is
    /// still the one running.
    ///
    /// Deliberately *not* folded into `launch`. A resume command is a recipe resolved from the
    /// agent definition this Rozi has loaded, not a fact about how the pane was created, so it
    /// must never be written back into a snapshot as launch intent. It is cleared the moment the
    /// resumed process exits, after which the pane is an ordinary shell again.
    pub agent_resume: Option<PaneResume>,
    pub keep_open: bool,
    /// Set once a `keep_open` pane's command has finished and its PTY has been replaced by the
    /// interactive shell (see [`SessionServer::replace_with_keep_open_shell`]). Without it, the
    /// *shell's* eventual exit would be mistaken for the command's and trigger a second
    /// replacement - a pane you could never close.
    pub command_completed: bool,
    pub palette: WirePalette,
    pub pty: Option<ServerPty>,
    /// The canonical screen geometry has not yet been successfully applied to the PTY.
    /// An identical resize request retries only the PTY call while this remains set.
    pty_resize_pending: bool,
    /// Reached through [`ServerPane::screen_mut`] / [`ServerPane::screen_without_change`] rather
    /// than directly, so a content change cannot silently skip `content_generation`.
    ///
    /// **Invariant:** any operation that changes replay-visible terminal state must advance
    /// `content_generation`. Operations that temporarily transform the screen and fully restore it
    /// must not. Getting this wrong in the first direction persists a stale replay - restored
    /// scrollback silently missing output - so when a new terminal feature makes the distinction
    /// unclear, take [`ServerPane::screen_mut`].
    terminal: TerminalScreen,
    /// Bumped by every change to what this pane's replay bytes would contain.
    ///
    /// A snapshot reuses the replay file already on disk when this still matches the generation
    /// that file was written from, which is what lets a session with one busy pane and a dozen
    /// idle ones avoid re-exporting all thirteen.
    content_generation: u64,
    pub cols: u16,
    pub rows: u16,
    /// Host cell size in pixels, as reported by the controller and handed to the PTY.
    ///
    /// The child reads it out of `TIOCGWINSZ` to size images in cells; the client rendering those
    /// images measures against the same value, so what the child reserved and what the pane draws
    /// agree.
    pub cell: tui_lipan::TerminalCellSize,
    /// Set while one client borrows this pane's grid, when `cols`, `rows` and `cell` are what it
    /// asked for. See [`pane_fit`].
    fit: Option<pane_fit::PaneFit>,
    pub exited: Option<i32>,
    pub log: Option<PaneLog>,
    /// The resolved interactive shell and spawn environment this pane was launched with, kept so a
    /// `keep_open` replacement can start the same shell the client asked for - resolved from the
    /// client's live config, with shell integration already injected - rather than re-deriving it
    /// from the detached server's own stale environment.
    pub shell: Vec<String>,
    pub env: Vec<(String, String)>,
    /// Cached result of the last [`SessionServer::sync_pane_runtime`] call; kept
    /// per-pane so `pane_meta()` can hand it out without re-deriving it from scratch on every call,
    /// and so change detection has a "previous value" to diff against.
    pub runtime: protocol::PaneRuntimeState,
    program_status_sync: program_status::ProgramStatusSync,
    /// The command running here, for the Activity tab.
    command: command::CommandWatch,
    /// Who this pane's drag belongs to; see [`drag_and_drop`].
    drag_and_drop: drag_and_drop::PaneDragAndDrop,
    /// Agent-detection scratch: never persisted, never on the wire, and reset as a unit whenever
    /// the program behind this pane is replaced.
    pub agent: AgentScratch,
    /// The last `PATH` lookup for a foreground program name, and its answer. A miss stats every
    /// `PATH` entry, and the pane's foreground program rarely changes between polls.
    pub program_on_path: Option<(String, bool)>,
    /// The directory the current foreground job was started in, keyed by its process group: read
    /// once when the job first holds the terminal, and kept while it does. The job's own directory
    /// later is where it moved to, not where its command line runs from.
    pub foreground_launch_cwd: Option<(u32, String)>,
    /// The last foreground `argv[0]` and executable checked for a wrapper's borrowed name, and
    /// whether it was one. Resolving the name stats every `PATH` entry.
    pub borrowed_program_name: Option<(String, std::path::PathBuf, bool)>,
    /// When this pane's project root and branch were last read from disk. A checkout changes the
    /// branch without the working directory moving, so unlike the rest of the runtime state this
    /// cannot be driven by a cwd change alone; see
    /// [`GIT_REFRESH`](super::runtime::GIT_REFRESH).
    pub last_git_read: Option<std::time::Instant>,
    /// The random [`PANE_RUNTIME_ID_ENV`](crate::platform::process::PANE_RUNTIME_ID_ENV) this
    /// spawn of the pane carries, where the platform marks panes. It finds an agent that left the
    /// pane's process tree.
    pub runtime_marker: Option<String>,
    /// Commands this pane's programs reported to bring themselves back (OSC 7577).
    pub program_resume: program_resume::PaneProgramResume,
    /// The label of a reported command a restore started in place of the pane's launch intent,
    /// while it runs. Like an agent resume, it is held when it exits, so the pane keeps a shell.
    pub resumed_program: Option<String>,
}

/// Cheap foreground fingerprint used to decide whether agent detection can be skipped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentProbe {
    pub foreground_program: Option<String>,
    pub command_phase: protocol::PaneCommandPhase,
}

/// Per-pane agent-detection state that outlives a single poll.
///
/// Grouped so the places that must forget everything about the program behind a pane - a respawn,
/// a `keep_open` shell swap - can do it in one assignment instead of remembering a list of fields.
#[derive(Debug, Default)]
pub struct AgentScratch {
    pub summary_changed_at: u64,
    /// Exact semantic occupants currently present in this pane. Separate from detection caches so
    /// a state transition does not change identity and a departed occupant cannot reuse its ref.
    references: HashMap<Option<protocol::RowKey>, TrackedAgentReference>,
    /// Moves of the detected agent's reference the last sync made, for `replace_pane_rows`.
    carried: Vec<runtime::RowHandoff>,
    response_sequences: HashMap<protocol::AgentRef, (u64, u64)>,
    next_incarnation: u64,
    /// Launch whose screen-detected reference was last synchronized.
    reference_launch: u64,
    /// Integration ownership tokens that have already relinquished this pane. Retained for the
    /// pane lifetime so a delayed hook from an old process cannot reclaim authority.
    retired_integrations: HashSet<String>,
    /// Hook reports from processes other than the pane's own agent, by integration token. Each
    /// speaks for the published row whose reporting session it names, such as a conversation a
    /// client sent to the background; see [`runtime::RowReport`].
    row_reports: HashMap<String, runtime::RowReport>,
    /// The latest rows of each agent publisher waiting for another client's copy of it to stop
    /// speaking for the pane, by qualified publisher. One takes over when that copy goes away.
    standby_rows: HashMap<String, runtime::StandbyPublisher>,
    /// Stream epoch of each live agent publisher currently in `runtime.rows`, by qualified
    /// publisher. Distinguishes a lingering stream from a restarted incarnation reusing the same
    /// publisher ID without withdrawing first.
    publisher_epochs: HashMap<String, u64>,
    /// The rows a publisher last withdrew, by qualified publisher, until the pane's program changes.
    /// A service closes its stream when its window moves to another session, and the agent runs on:
    /// reporting the same rows on return continues their runs rather than starting new ones.
    withdrawn_rows: HashMap<String, Vec<protocol::PublishedRow>>,
    /// Foreground identity at the last sweep, so an unchanged pane can skip the next one.
    ///
    /// Naming the agent sweeps every process on the host to find this pane's process-group
    /// members, which at the 250 ms poll rate cost ~2% of a core per pane while nothing was
    /// happening. The foreground program and command phase are both already computed cheaply, so
    /// an unchanged pair means the sweep would rediscover exactly what is cached. See
    /// [`AGENT_DETECT_REFRESH`](super::runtime::AGENT_DETECT_REFRESH) for the safety net that
    /// still catches a wrapped process appearing without either changing.
    pub probe: Option<AgentProbe>,
    /// When the process sweep last actually ran, for the periodic refresh.
    pub detected_at: Option<std::time::Instant>,
    /// The process the sweep named as this pane's agent, so a restart under the same name is still
    /// recognized as a launch.
    pub process: Option<AgentProcess>,
    /// Set from a launch until the agent is ready: until then, working is not a run. See
    /// [`AgentLaunch`].
    pub launch: Option<AgentLaunch>,
    /// Set from any launch - including one given a command-line prompt, where [`Self::launch`] is
    /// `None` - until startup settles or a run starts on its own evidence. While set, input checks
    /// the live screen for a startup prompt detection has not polled yet.
    startup_prompt: Option<AgentLaunch>,
    /// The screen a line already answered a dialog on, so the next line, typed before the agent
    /// redraws, goes to whatever came after the dialog.
    pub answered: Option<std::sync::Arc<str>>,
    /// Rozi is scrolling this pane to read its history, so the screen shows pages Rozi caused
    /// rather than what the agent is doing. Screen detection keeps its last answer meanwhile;
    /// integration reports still apply.
    pub history_frozen: bool,
    /// The next agent named here was already running: the definitions changed under it, so naming
    /// it is not a launch and starts no [`Self::launch`].
    pub adopting: bool,
    /// How many agent launches this pane has seen, published as
    /// [`protocol::PaneRuntimeState::agent_launch`]. Survives
    /// [`Self::reset_detection`](super::AgentScratch::reset_detection): a count that went back to
    /// an earlier value would let a client mistake a new process for one it has already seen.
    pub launches: u64,
    /// Last sampled foreground process group, shared by split-aware navigation and agent identity.
    /// Keeping it across fast polls avoids re-walking the host process table every 250 ms.
    pub foreground_job: Option<crate::platform::process::ForegroundJob>,
    /// The agent that sweep named, held so the pane's *state* can be re-read on every poll without
    /// repeating the walk that found it. Only the identity is expensive; see
    /// [`read_agent_state`](super::runtime::read_agent_state).
    pub identity: Option<String>,
    /// What the last state read looked at, and what it made of it. Text that has not moved cannot
    /// say anything new, so a quiet pane costs a pointer comparison instead of a rule pass - and
    /// the held state's age keeps measuring from real evidence.
    pub read: Option<AgentRead>,
    /// Cached screen blocker observation while published rows own the pane's state.
    pub blocker_read: Option<AgentBlockerRead>,
    /// The usage-limit notice the last screen read found, and when it first appeared. A reset
    /// time without a date is read against that moment.
    pub(crate) usage_limit: Option<crate::agent_detection::UsageLimitSighting>,
    /// The startup blocker on screen and when it counts as having appeared.
    /// Detection's poll is late: input that already answered this prompt on the
    /// screen supplies an earlier instant. See [`runtime::note_startup_prompt_input`].
    startup_blocker: Option<(std::sync::Arc<protocol::AgentBlocker>, Instant)>,
    /// A startup prompt read from the screen at the moment input arrived, with an
    /// instant just before that input. Applied when detection next notices the
    /// same prompt, then dropped. A poll that sees the prompt gone drops it too,
    /// so a later prompt is not answered by the keystroke before it.
    pending_startup_answer: Option<(std::sync::Arc<protocol::AgentBlocker>, Instant)>,
    /// The last state a sweep positively observed, retained while later sweeps see no evidence.
    pub hold: Option<AgentHold>,
    /// The foreground process group last checked against a shell prompt mark, the phase marked,
    /// and whether a shell leads the group. See [`runtime::witnessed_command_phase`].
    pub prompt_witness: Option<(i32, protocol::PaneCommandPhase, bool)>,
    /// The last state loud enough to hold, and when it was last positively seen, so neither a
    /// blinking attention signal nor a status line caught mid-redraw reads as a state change. See
    /// [`STATE_SETTLE_GRACE`](super::runtime::STATE_SETTLE_GRACE).
    pub settled: Option<(
        crate::session::protocol::DetectedAgentState,
        std::time::Instant,
    )>,
    /// The conversation this pane would resume, kept when the published rows that named it were
    /// withdrawn because their window left the session. See [`RetainedResume`].
    pub retained_resume: Option<RetainedResume>,
    /// Which agent owns the pane's current published agent rows for session restore. See
    /// [`RowResumeOwner`].
    pub row_resume: RowResumeOwner,
    /// Which OSC 7501 reports the agent running now made, rather than one launched here before it.
    /// Survives [`Self::reset_detection`](super::AgentScratch::reset_detection) with
    /// [`Self::launches`], since the screen and its records outlive the program behind them.
    pub program_fence: runtime::ProgramFence,
    /// The Claude report, by its order, whose turn is known to be over although it says `working`:
    /// only a background shell still runs. See [`runtime::claude_turn_is_over`].
    pub finished_claude_report: Option<u64>,
}

/// Which agent identity owns the pane's current published agent rows for session restore.
///
/// Rows can arrive before the first process sweep identifies the agent, so [`Self::Unbound`] lets
/// that sweep claim them. Once an agent exits, relaunches, or is replaced while those rows linger,
/// the active/standby publisher incarnations `(publisher, epoch)` become [`Self::Stale`] so a
/// stale `native_session` cannot be paired with a different agent's resume command until those
/// incarnations withdraw or are replaced by a newer stream epoch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum RowResumeOwner {
    /// No agent has owned the current agent rows yet.
    #[default]
    Unbound,
    /// The current agent rows belong to this agent id.
    Bound(String),
    /// Publisher incarnations (`publisher -> epoch`) whose agent rows lingered across an agent
    /// exit, relaunch, or replacement.
    Stale(HashMap<String, u64>),
}

impl RowResumeOwner {
    fn is_stale(&self, publisher: &str, publisher_epochs: &HashMap<String, u64>) -> bool {
        let Self::Stale(stale) = self else {
            return false;
        };
        let current = publisher_epochs.get(publisher).copied().unwrap_or(0);
        stale.get(publisher).is_some_and(|&epoch| epoch == current)
    }

    /// The first active agent row whose publisher incarnation has not been marked stale by an
    /// agent exit, relaunch, or replacement.
    fn active_agent_row<'a>(
        &self,
        rows: &'a [protocol::PublishedRow],
        publisher_epochs: &HashMap<String, u64>,
    ) -> Option<&'a protocol::PublishedRow> {
        rows.iter().find(|row| {
            row.is_agent() && row.active && !self.is_stale(&row.publisher, publisher_epochs)
        })
    }

    fn mark_stale(&mut self, publishers: impl IntoIterator<Item = (String, u64)>) {
        match self {
            Self::Stale(stale) => stale.extend(publishers),
            owner => *owner = Self::Stale(publishers.into_iter().collect()),
        }
    }

    fn prune_stale(
        &mut self,
        rows: &[protocol::PublishedRow],
        standby: &HashMap<String, runtime::StandbyPublisher>,
        publisher_epochs: &HashMap<String, u64>,
        identity: Option<&str>,
    ) {
        let Self::Stale(stale) = self else {
            return;
        };
        stale.retain(|publisher, &mut epoch| {
            let live_same_epoch = rows
                .iter()
                .any(|row| row.is_agent() && row.publisher == *publisher)
                && publisher_epochs.get(publisher).copied().unwrap_or(0) == epoch;
            let standby_same_epoch = standby
                .get(publisher)
                .is_some_and(|entry| entry.epoch == epoch);
            live_same_epoch || standby_same_epoch
        });
        if stale.is_empty() {
            let has_agent_rows = rows.iter().any(protocol::PublishedRow::is_agent);
            *self = if has_agent_rows {
                identity.map_or(Self::Unbound, |id| Self::Bound(id.to_string()))
            } else {
                Self::Unbound
            };
        }
    }
}

/// A native conversation a pane's agent rows named, outliving those rows.
///
/// Published rows belong to the window whose stream reported them and go when it leaves, but the
/// agent and its conversation are still running in the pane. Detaching the last window snapshots
/// the session, and that snapshot must still say which conversation to reopen. Kept only until
/// something says the conversation is no longer the pane's: live agent rows arriving again, the
/// shell returning to its prompt, a different agent appearing, or the program being replaced.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RetainedResume {
    pub agent: String,
    pub session: String,
    pub reported_at: u64,
    /// Learned from the agent's own hooks, rather than from a row another program published.
    pub reported: bool,
}

#[derive(Debug)]
struct TrackedAgentReference {
    identity: String,
    incarnation: u64,
    /// Runs this incarnation finished; see [`protocol::AgentRecord::completions`].
    completions: u64,
    /// When its state last changed, as unix milliseconds, whatever else shares its pane.
    state_changed_at: u64,
    /// Whether it has been working since its last run ended. Being blocked leaves this set.
    run_open: bool,
    /// Of `completions`, the runs another agent's request started; see
    /// [`protocol::AgentRecord::answered`].
    answered: u64,
    /// Of noticed runs (`completions - answered`), how many have been looked at; see
    /// [`protocol::AgentRecord::seen`].
    seen: u64,
    /// A request was typed into this agent, so the run it starts next answers it.
    request_run: bool,
    /// A request started its current or latest run; see [`protocol::AgentRecord::helper`].
    helper: bool,
    /// How many of its own requests it waits on; see [`protocol::AgentRecord::awaiting`].
    awaiting: u32,
    /// When it last stopped waiting on its own requests.
    awaited_until: Option<Instant>,
    /// Finished runs that are not news yet; see [`protocol::AgentRecord::held`].
    held: u64,
    request_task: Option<std::sync::Arc<protocol::AgentTask>>,
    /// When a published row last reported a new task title, superseding any earlier request task.
    task_updated_at_unix_ms: Option<u64>,
    /// The agent behind this reference was the pane's screen-detected agent, so its incarnation
    /// follows it while it runs; see `AgentScratch::carry_detected`.
    from_detected: bool,
    /// Its handle, once [`AgentHandles`] has given it one. A replacement gets a new one.
    handle: Option<String>,
}

impl TrackedAgentReference {
    fn new(identity: String, incarnation: u64) -> Self {
        Self {
            identity,
            incarnation,
            completions: 0,
            state_changed_at: crate::runtime_metrics::unix_time_millis(),
            run_open: false,
            answered: 0,
            seen: 0,
            request_run: false,
            helper: false,
            awaiting: 0,
            awaited_until: None,
            held: 0,
            request_task: None,
            task_updated_at_unix_ms: None,
            from_detected: false,
            handle: None,
        }
    }

    /// Whether it still waits for a reply, or got the last one so recently that its program may
    /// not have handed it over yet.
    fn expects_reply(&self, now: Instant, grace: Duration) -> bool {
        self.awaiting > 0
            || self
                .awaited_until
                .is_some_and(|at| now.saturating_duration_since(at) < grace)
    }
}

/// Hands out agent handles: an agent's kind and the next number for that kind in this session.
/// A number is never given out twice, so a handle written before an agent exited never names its
/// successor.
#[derive(Debug, Default)]
struct AgentHandles {
    next: std::collections::BTreeMap<String, u64>,
}

impl AgentHandles {
    /// The last number given out for each kind, as a snapshot keeps it.
    fn numbers(&self) -> &std::collections::BTreeMap<String, u64> {
        &self.next
    }

    /// Continue from a restored session's numbers.
    fn restore(&mut self, numbers: std::collections::BTreeMap<String, u64>) {
        self.next = numbers;
    }

    /// Whether `handle` is one this session has already given out, so an agent coming back from a
    /// snapshot can have it again without it ever reaching a different agent.
    fn issued(&self, handle: &str) -> bool {
        protocol::split_agent_handle(handle).is_some_and(|(kind, number)| {
            self.next
                .get(kind)
                .is_some_and(|last| u64::from(number) <= *last)
        })
    }

    fn next(&mut self, identity: &str) -> String {
        let kind = protocol::agent_handle_kind(identity);
        let number = self.next.entry(kind.clone()).or_insert(0);
        *number += 1;
        format!("{kind}-{number}")
    }
}

/// The process a detection sweep named as a pane's agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentProcess {
    /// Zero when the platform could not inspect the job and the sweep worked from a name alone.
    pub pid: u32,
    /// The process's start, where the platform reports one, so a reused `pid` is not taken for it.
    pub started: Option<u64>,
    pub name: String,
    /// Named only by a `ROZI_AGENT` hint, not by anything about the process itself: the shell the
    /// agent will be launched from, standing in for it until it is.
    pub stand_in: bool,
}

/// A launched agent that has not yet shown it is ready.
///
/// Its state is reported as observed, but its work is not a run: an agent loading its config or
/// connecting its MCP servers shows the same spinner a turn does, and the prompt coming up after
/// it would read as a finished run. So while a launch lasts, working opens no run and starts no
/// clock. A run starts on its own evidence instead: a submitted line, a prompt on the command line,
/// or a hook reporting work. The launch ends with the first of those, or at the first settled idle
/// after the loading screen.
#[derive(Clone, Copy, Debug, Default)]
pub struct AgentLaunch {
    /// The launch has been seen working: its loading screen. A quiet screen before it is a blank or
    /// splash frame, not the agent ready.
    pub loading_seen: bool,
}

/// One state read: the text it was taken from, and what the rules made of it.
///
/// The reading kept here is the one *before* the settle grace, which is what lets a pane whose
/// screen has stopped moving keep re-applying that grace rather than freezing whatever it was
/// holding. Caching the settled answer instead makes the grace permanent on the last frame a pane
/// ever draws: an agent that stops redrawing within the grace of a louder state - a dialog
/// dismissed as the turn ends - would keep reporting that state until the pane is typed into.
#[derive(Clone, Debug)]
pub struct AgentRead {
    pub screen: std::sync::Arc<str>,
    pub title: Option<String>,
    pub resolved: Option<protocol::DetectedAgent>,
    /// When a usage-limit notice on this screen lifts, which changes what the same text says.
    pub lifts_at: Option<std::time::SystemTime>,
}

#[derive(Clone, Debug)]
pub struct AgentBlockerRead {
    pub screen: std::sync::Arc<str>,
    pub title: Option<String>,
    pub blocker: Option<std::sync::Arc<protocol::AgentBlocker>>,
    /// See [`AgentRead::lifts_at`].
    pub lifts_at: Option<std::time::SystemTime>,
}

/// Whether a read of `screen` and `title` that saw a notice lifting at `lifts_at` still says
/// what it said.
fn read_still_holds(
    read_screen: &std::sync::Arc<str>,
    read_title: &Option<String>,
    lifts_at: Option<std::time::SystemTime>,
    screen: &std::sync::Arc<str>,
    title: &Option<String>,
) -> bool {
    std::sync::Arc::ptr_eq(read_screen, screen)
        && read_title == title
        && lifts_at.is_none_or(|at| crate::agent_detection::wall_now() < at)
}

impl AgentRead {
    pub fn holds_for(&self, screen: &std::sync::Arc<str>, title: &Option<String>) -> bool {
        read_still_holds(&self.screen, &self.title, self.lifts_at, screen, title)
    }
}

impl AgentBlockerRead {
    pub fn holds_for(&self, screen: &std::sync::Arc<str>, title: &Option<String>) -> bool {
        read_still_holds(&self.screen, &self.title, self.lifts_at, screen, title)
    }
}

/// A positively observed agent state, held across sweeps that observe nothing.
///
/// An agent that draws its run progress only for the view it is currently showing goes silent the
/// moment the user opens a different one inside it - OpenCode's subagent view replaces the whole
/// region the progress bar and interrupt hint live in. Treating that silence as "idle" ended the
/// run: the elapsed clock restarted and a completion alert fired for work still in flight. Holding
/// the last real observation instead keeps one run continuous across the detour.
#[derive(Clone, Copy, Debug)]
pub struct AgentHold {
    pub state: protocol::DetectedAgentState,
    /// When `state` was last positively observed. A silent sweep does not refresh this, so
    /// [`AGENT_HOLD_MAX`](super::runtime::AGENT_HOLD_MAX) measures from the last real evidence.
    pub observed_at: std::time::Instant,
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq, PartialOrd, Ord)]
struct PresentationKey {
    pane_id: PaneId,
    generation: u64,
    local: bool,
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq, PartialOrd, Ord)]
struct PaneSeedKey {
    pane_id: PaneId,
    generation: u64,
}

impl From<PaneSeedKey> for PresentationKey {
    fn from(key: PaneSeedKey) -> Self {
        Self {
            pane_id: key.pane_id,
            generation: key.generation,
            local: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PaneSeedState {
    Pending,
    Replaying,
    CatchingUp,
    Live,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OutboxClass {
    Normal,
    SeedReplay,
    /// Phase 2 binary scrollback history (`PaneHistorySnapshot`). Live output for any already-seeded
    /// pane — including the pane whose history is streaming — may preempt queued `SeedHistory`
    /// chunks so interactive echo is never stuck behind history transfer.
    SeedHistory,
    SeedCatchUp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClientFrameResult {
    Queued,
    Buffered,
    Ignored,
    Overflow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SeedDelta {
    Control,
    PaneOutput(PaneSeedKey),
    PaneResize(PaneSeedKey),
}

impl SeedDelta {
    fn pane(self) -> Option<PaneSeedKey> {
        match self {
            Self::Control => None,
            Self::PaneOutput(key) | Self::PaneResize(key) => Some(key),
        }
    }

    fn output_pane(self) -> Option<PaneSeedKey> {
        match self {
            Self::PaneOutput(key) => Some(key),
            Self::Control | Self::PaneResize(_) => None,
        }
    }
}

/// Why a client is replaying panes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SeedKind {
    /// Every pane, once, right after attach.
    Attach,
    /// Panes whose live output was shed because this client fell behind.
    Resync,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AttachSeedWork {
    ProgramStatus(PaneSeedKey),
    ReplayReset,
    FinishReplay,
    ReplayChunk,
    BeginPane(PaneSeedKey),
    FinishHistory,
    HistoryChunk,
    BeginHistory(PaneSeedKey),
    CatchUp,
    Complete,
    Done,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ViewportSeedAnchor {
    total_lines_scrolled: u64,
    history_epoch: u64,
    cols: u16,
    rows: u16,
    alt_screen: bool,
}

struct PaneHistoryReplay {
    key: PaneSeedKey,
    spool: PaneReplayStorage,
    remaining: u64,
    started: bool,
    mark_catching_up_on_finish: bool,
    /// History clear epoch and geometry captured when `write_history_snapshot` ran. If a live
    /// `CSI 3 J`, `RIS`, or any resize (cols or rows) changes them while a direct Phase 2 stream
    /// is in flight, the server aborts the stale stream and schedules a clean resync.
    anchor_epoch: u64,
    anchor_cols: u16,
    anchor_rows: u16,
}

/// Serialized output owns every immutable path it names through staging and coalescing.
#[derive(Clone, Debug, Default)]
struct EncodedOutput {
    bytes: Vec<u8>,
    media: Vec<tui_lipan::TerminalOutputMedia>,
    scope: Option<PresentationKey>,
    /// A media frame already has its acquisition sequence assigned.
    acquired: bool,
    /// The capability a client must have negotiated to be sent this frame: the send gate. Set from
    /// [`ServerMessage::required_capability`] when a control message is encoded.
    required: Option<protocol::Capability>,
}
impl std::ops::Deref for EncodedOutput {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.bytes
    }
}

struct OutboxFrame {
    replacement: Option<ReplacementKey>,
    bytes: Arc<EncodedOutput>,
    class: OutboxClass,
    /// The shared pane whose transcript this frame carries, if any. Only these frames may be shed
    /// from a lagging client; a later replay of the pane stands in for them.
    pane: Option<PaneSeedKey>,
}

/// A change retained behind replay, tagged with the pane it belongs to so shedding that pane can
/// drop it. A resize is tagged too: delivered after a newer replay, it would restore stale geometry.
struct CatchUpFrame {
    replacement: Option<ReplacementKey>,
    bytes: Arc<EncodedOutput>,
    delta: SeedDelta,
}

/// A sender takes its wait baseline at the mark. Keep exactly the
/// intervening frames with each write, even if a later one finishes inline.
struct InputMark {
    reply: InputReply,
    ready: Option<Arc<EncodedOutput>>,
    frames: VecDeque<CatchUpFrame>,
}

struct PaneSeedReplay {
    key: PaneSeedKey,
    /// [`ServerMessage::PaneReset`] at snapshot-point geometry, which must reach the client before
    /// replay. The attach manifest geometry can be stale by the time a pending pane is exported,
    /// and a resynced pane holds a screen the replay would otherwise append to.
    reset_frame: Option<Arc<EncodedOutput>>,
    spool: PaneReplayStorage,
    remaining: u64,
    /// Optional binary history snapshot captured atomically with this viewport replay (used when a
    /// Phase 1 -> Phase 2 resize/clear/scroll race triggers an atomic fallback).
    atomic_history: Option<PaneHistoryReplay>,
}

enum PaneReplayStorage {
    Memory(Cursor<Vec<u8>>),
    File(fs::File),
}

impl Read for PaneReplayStorage {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Memory(cursor) => cursor.read(bytes),
            Self::File(file) => file.read(bytes),
        }
    }
}

/// A replay sink that retains only one frame in memory before moving larger streams to an
/// automatically removed file. If creating or writing that file fails, the caller can safely
/// re-export into memory because `TerminalScreen::write_replay_bytes` repairs source state before
/// returning an error.
struct ReplaySpoolWriter {
    memory: Vec<u8>,
    file: Option<BufWriter<fs::File>>,
}

impl ReplaySpoolWriter {
    fn new() -> Self {
        Self {
            memory: Vec::new(),
            file: None,
        }
    }

    fn finish(self) -> io::Result<(PaneReplayStorage, u64)> {
        if let Some(mut writer) = self.file {
            writer.flush()?;
            let mut file = writer.into_inner().map_err(|error| error.into_error())?;
            let len = file.stream_position()?;
            file.rewind()?;
            Ok((PaneReplayStorage::File(file), len))
        } else {
            let len = self.memory.len() as u64;
            Ok((PaneReplayStorage::Memory(Cursor::new(self.memory)), len))
        }
    }
}

impl Write for ReplaySpoolWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if let Some(writer) = self.file.as_mut() {
            writer.write_all(bytes)?;
            return Ok(bytes.len());
        }
        if self.memory.len().saturating_add(bytes.len()) <= SEED_MEMORY_SPOOL_LIMIT {
            self.memory.extend_from_slice(bytes);
            return Ok(bytes.len());
        }

        let mut file = crate::platform::paths::replay_spool_file(
            &crate::platform::paths::PlatformEnv::from_process(),
        )?;
        file.write_all(&self.memory)?;
        self.memory = Vec::new();
        let mut writer = BufWriter::with_capacity(SEED_CHUNK, file);
        writer.write_all(bytes)?;
        self.file = Some(writer);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.as_mut().map_or(Ok(()), Write::flush)
    }
}

/// Per-client replay barrier, for an attach or a resync.
///
/// A `Pending` pane's output predates its baseline export and must not be forwarded separately.
/// While a pane is `Replaying`, subsequent output and resizes enter `catch_up` behind the baseline.
/// Once a pane finishes replay (`CatchingUp`), live output can bypass `catch_up` directly onto the
/// outbox as long as that pane has no queued catch-up frame or pending resync.
struct AttachSeedState {
    kind: SeedKind,
    binary_history: bool,
    /// Panes that explicitly requested a full VT fallback (`ClientMessage::RequestPaneReplay`)
    /// and must bypass two-phase binary history even when `binary_history` is enabled.
    force_full_vt: HashSet<PaneSeedKey>,
    manifest: HashMap<PaneSeedKey, PaneSeedState>,
    pending: VecDeque<PaneSeedKey>,
    /// Panes whose Phase 1 viewport replay completed and now wait for Phase 2 binary history
    /// export, paired with their Phase 1 lineage/geometry anchor.
    pending_history: VecDeque<(PaneSeedKey, ViewportSeedAnchor)>,
    /// OSC baselines use the replay send window rather than one aggregate attach frame.
    pending_program_status: VecDeque<PaneSeedKey>,
    program_status_frame: Option<Arc<EncodedOutput>>,
    replay: Option<PaneSeedReplay>,
    history_snapshot: Option<PaneHistoryReplay>,
    catch_up: VecDeque<CatchUpFrame>,
    catch_up_base: u64,
    catch_up_replacements: HashMap<ReplacementKey, u64>,
    catch_up_bytes: usize,
    baseline_queued: bool,
    /// Panes whose live output overflowed behind this barrier. Their replays still finish, so the
    /// barrier always lifts and every other pane catches up; they are replayed again after it.
    outdated: HashSet<PaneSeedKey>,
    /// All panes on this barrier share the same wait for a safe replay boundary.
    boundary_wait: Option<Instant>,
    started: Instant,
    disconnect_reason: Option<&'static str>,
}

impl AttachSeedState {
    /// Create attach-seed state preserving the caller's deterministic pane priority order.
    fn new(panes: Vec<PaneSeedKey>) -> Self {
        let manifest = panes
            .iter()
            .copied()
            .map(|pane| (pane, PaneSeedState::Pending))
            .collect();
        Self {
            kind: SeedKind::Attach,
            binary_history: false,
            force_full_vt: HashSet::new(),
            manifest,
            pending: panes.into(),
            pending_history: VecDeque::new(),
            pending_program_status: VecDeque::new(),
            program_status_frame: None,
            replay: None,
            history_snapshot: None,
            catch_up: VecDeque::new(),
            catch_up_base: 0,
            catch_up_replacements: HashMap::new(),
            catch_up_bytes: 0,
            baseline_queued: false,
            outdated: HashSet::new(),
            boundary_wait: None,
            started: Instant::now(),
            disconnect_reason: None,
        }
    }

    /// Drop any buffered `catch_up` frames belonging to `key` (used when shedding `key` or before
    /// installing an atomic Phase 1 -> Phase 2 fallback snapshot). Returns bytes freed.
    fn drop_catch_up_pane(&mut self, key: PaneSeedKey) -> usize {
        let mut freed = 0;
        self.catch_up.retain(|frame| {
            let drop_it = frame.delta.pane() == Some(key);
            if drop_it {
                freed += frame.bytes.len();
            }
            !drop_it
        });
        self.catch_up_replacements.clear();
        for (index, frame) in self.catch_up.iter().enumerate() {
            if let Some(rkey) = frame.replacement {
                self.catch_up_replacements
                    .insert(rkey, self.catch_up_base + index as u64);
            }
        }
        self.catch_up_bytes -= freed;
        freed
    }

    /// Replay only `stale`. Every other live pane is already on the client, so its changes wait
    /// behind the replay like an attach's catch-up but it is never exported.
    fn resync(live: &[PaneSeedKey], stale: Vec<PaneSeedKey>) -> Self {
        let mut seed = Self::new(stale);
        seed.kind = SeedKind::Resync;
        for key in live {
            seed.manifest
                .entry(*key)
                .or_insert(PaneSeedState::CatchingUp);
        }
        seed
    }

    fn output_precedes_snapshot(&self, key: PaneSeedKey) -> bool {
        self.manifest.get(&key) == Some(&PaneSeedState::Pending)
    }

    /// Whether `key`'s baseline replay is already queued and no earlier per-pane catch-up frame
    /// waits behind the barrier, so live output can go straight to the outbox without breaking
    /// per-pane byte or resize order.
    ///
    /// Note that a direct Phase 2 `history_snapshot` does NOT block live output for `key`: live
    /// output chronologically follows the snapshot and preempts queued `SeedHistory` chunks, while
    /// `AtomicViewportAndHistory` keeps `manifest[key] == Replaying` until its matched pair ends.
    fn pane_ready_for_live_output(&self, key: PaneSeedKey) -> bool {
        self.manifest.get(&key) == Some(&PaneSeedState::CatchingUp)
            && !self.outdated.contains(&key)
            && !self
                .catch_up
                .iter()
                .any(|frame| frame.delta.pane() == Some(key))
    }

    fn panes_remaining(&self) -> usize {
        self.manifest
            .values()
            .filter(|state| matches!(state, PaneSeedState::Pending | PaneSeedState::Replaying))
            .count()
    }
}

#[derive(Default)]
struct AttachSeedTotals {
    replay_bytes: u64,
    completed: u64,
    disconnected: u64,
    last_duration_us: u64,
    max_duration_us: u64,
    peak_queued_bytes: usize,
    peak_catch_up_bytes: usize,
    last_disconnect_reason: Option<String>,
}

#[derive(Default)]
struct ResyncTotals {
    started: u64,
    completed: u64,
    exports: u64,
    last_export_us: u64,
    max_export_us: u64,
    /// Counters of clients that have since left; live clients report their own.
    departed_shed_bytes: u64,
    departed_requeued_panes: u64,
}

/// One attached (or connecting) client. The stream is non-blocking; outbound frames are
/// pre-encoded and queued in `outbox`, flushed opportunistically so a slow reader never blocks the
/// server or the other clients.
struct ClientPresence {
    focused: Option<bool>,
    /// How long ago the person did something, as of `at`.
    idle: Duration,
    at: Instant,
}

struct ClientConn {
    id: ClientId,
    stream: IpcConnection,
    decoder: protocol::FrameDecoder,
    outbox: VecDeque<OutboxFrame>,
    /// Output racing a marked write. Only the requesting
    /// client and addressed pane wait. Bound this like the socket outbox,
    /// but do not count it as transport pressure. The child may have to
    /// drain output before it can read the gesture.
    input_marks: HashMap<PresentationKey, VecDeque<InputMark>>,
    marked_bytes: usize,
    outbox_base: u64,
    outbox_replacements: HashMap<ReplacementKey, u64>,
    coalesced_frames: u64,
    coalesced_bytes: u64,
    outbox_bytes: usize,
    seed_queued_bytes: usize,
    seed_catch_up_queued_bytes: usize,
    /// Bytes of `outbox.front()` already written (non-blocking writes can be partial).
    front_offset: usize,
    attached: bool,
    /// The transport is closed, but already-decoded controls may still be behind a media fence.
    transport_closed: bool,
    label: Option<String>,
    access: protocol::ClientAccess,
    guest: Option<crate::platform::user::UserAccount>,
    /// Whether this client's `Attach` requested `read_only: true`, preserved across live role
    /// changes so a read-only guest attach never rises above `Viewer`.
    requested_read_only: bool,
    /// Whether this client can open the paths this server's children write, which is what decides
    /// if a pane may hand out a frame by naming a file instead of pasting the pixels into the
    /// stream. False for an SSH attach, and until this client has attached at all.
    shares_filesystem: bool,
    seed: Option<AttachSeedState>,
    /// Close this connection once its outbox drains (query probes, rejected attaches).
    close_after_flush: bool,
    /// The connection came through the shared endpoint and must send its first frame by then.
    handshake_deadline: Option<Instant>,
    /// When the client's share was revoked: its eviction notice is queued and nothing more is.
    revoked_at: Option<Instant>,
    last_pong: Instant,
    last_ping: Instant,
    ping_seq: u64,
    /// Monotonic sequence counter for Phase 2 remote history pacing probes (tagged with
    /// [`protocol::HISTORY_PACE_PING_FLAG`]).
    history_pace_seq: u64,
    /// Unacknowledged Phase 2 history payload bytes currently in flight toward a remote client.
    history_in_flight_bytes: usize,
    /// FIFO of `(ping_seq, payload_bytes, sent_at)` probes awaiting `Pong` from a remote client.
    history_pace_probes: VecDeque<(u64, usize, Instant)>,
    /// True once the client has acknowledged at least one pacing probe, opening the window from
    /// [`HISTORY_PACE_INITIAL_WINDOW`] to [`HISTORY_PACE_WINDOW`].
    history_pace_acked: bool,
    /// Negotiated wire protocol for this attached client. Zero until attach succeeds.
    effective_protocol: u32,
    capabilities: protocol::Capabilities,
    /// True while this client has an unanswered request for the control lease.
    requesting_control: bool,
    /// The desktop window this client draws, which arranges the workspaces the layout gives it
    /// and never holds the lease. Set only for a client that negotiated
    /// [`protocol::Capability::WindowWorkspaces`].
    window: Option<crate::layout::shared::WindowToken>,
    /// True while this client keeps the session open in the background instead of using it. A
    /// parked client stays attached and keeps receiving output, but never holds the control lease
    /// and is skipped when the lease has to move, so it does not occupy the session (protocol 14+;
    /// always false against an older client, which cannot say it is parked).
    parked: bool,
    /// What the client last said about the person at it. `None` until it does.
    presence: Option<ClientPresence>,
    /// When the controller was last notified of this client's request, for per-requester debounce.
    last_request_notify: Option<Instant>,
    /// Shared panes whose output was shed while no replay barrier was up. They are replayed once
    /// the outbox drains to [`RESYNC_START_BACKLOG`]; until then their output is dropped.
    resync_pending: BTreeSet<PaneSeedKey>,
    /// Subset of `resync_pending` / `outdated` panes that requested an explicit full-VT fallback
    /// via `ClientMessage::RequestPaneReplay` (so resync never loops back into `TLNH`).
    force_full_vt_resync: HashSet<PaneSeedKey>,
    /// These panes still have a control string open after the attach deadline. Do not schedule
    /// another replay or forward a fragment until the parser reaches a clean boundary.
    deferred_replays: BTreeSet<PaneSeedKey>,
    /// Encoded pane output this client never received because it was shed.
    shed_bytes: u64,
    /// Panes this client fell behind again while their replay was still queued or in flight.
    requeued_panes: u64,
    acquisitions: acquisition::Acquisitions,
    presentation_interest: HashMap<PresentationKey, protocol::PanePresentationInterest>,
    presented_sequences: HashMap<PresentationKey, u64>,
    /// When each presented sequence last advanced.
    presented_at: HashMap<PresentationKey, Instant>,
}

impl ClientConn {
    fn new(id: ClientId, stream: IpcConnection) -> Self {
        let now = Instant::now();
        Self {
            id,
            stream,
            decoder: protocol::FrameDecoder::default(),
            outbox: VecDeque::new(),
            input_marks: HashMap::new(),
            marked_bytes: 0,
            outbox_base: 0,
            outbox_replacements: HashMap::new(),
            coalesced_frames: 0,
            coalesced_bytes: 0,
            outbox_bytes: 0,
            seed_queued_bytes: 0,
            seed_catch_up_queued_bytes: 0,
            front_offset: 0,
            attached: false,
            transport_closed: false,
            label: None,
            access: protocol::ClientAccess::OWNER,
            guest: None,
            requested_read_only: false,
            shares_filesystem: false,
            seed: None,
            close_after_flush: false,
            handshake_deadline: None,
            revoked_at: None,
            last_pong: now,
            last_ping: now,
            ping_seq: 0,
            history_pace_seq: 0,
            history_in_flight_bytes: 0,
            history_pace_probes: VecDeque::new(),
            history_pace_acked: false,
            effective_protocol: 0,
            capabilities: protocol::Capabilities::default(),
            requesting_control: false,
            window: None,
            parked: false,
            last_request_notify: None,
            resync_pending: BTreeSet::new(),
            force_full_vt_resync: HashSet::new(),
            deferred_replays: BTreeSet::new(),
            shed_bytes: 0,
            requeued_panes: 0,
            acquisitions: acquisition::Acquisitions::default(),
            presence: None,
            presentation_interest: HashMap::new(),
            presented_sequences: HashMap::new(),
            presented_at: HashMap::new(),
        }
    }

    fn front_started(&self) -> bool {
        self.front_offset > 0 || self.outbox.front().is_some_and(|f| f.bytes.acquired)
    }

    fn paces_history(&self) -> bool {
        !self.shares_filesystem
    }

    fn history_pace_window(&self) -> usize {
        if self.history_pace_acked {
            HISTORY_PACE_WINDOW
        } else {
            HISTORY_PACE_INITIAL_WINDOW
        }
    }

    fn history_pace_available(&self) -> usize {
        if !self.paces_history() {
            return usize::MAX;
        }
        self.history_pace_window()
            .saturating_sub(self.history_in_flight_bytes)
    }

    fn next_history_pace_seq(&mut self) -> u64 {
        self.history_pace_seq = self.history_pace_seq.wrapping_add(1);
        protocol::HISTORY_PACE_PING_FLAG
            | (self.history_pace_seq & !protocol::HISTORY_PACE_PING_FLAG)
    }

    fn acknowledge_history_pace(&mut self, seq: u64) -> bool {
        if seq & protocol::HISTORY_PACE_PING_FLAG == 0 {
            return false;
        }
        let mut matched = false;
        while let Some(&(front_seq, bytes, _)) = self.history_pace_probes.front() {
            if front_seq <= seq {
                self.history_pace_probes.pop_front();
                self.history_in_flight_bytes = self.history_in_flight_bytes.saturating_sub(bytes);
                self.history_pace_acked = true;
                matched = true;
            } else {
                break;
            }
        }
        matched
    }

    fn replace_outbox(
        &mut self,
        bytes: &Arc<EncodedOutput>,
        replacement: Option<ReplacementKey>,
        cap: usize,
    ) -> bool {
        let Some(index) = replacement
            .and_then(|key| self.outbox_replacements.get(&key).copied())
            .and_then(|position| position.checked_sub(self.outbox_base))
            .map(|position| position as usize)
        else {
            return false;
        };
        if index == 0 && self.front_started() {
            return false;
        }
        let previous = self.outbox[index].bytes.len();
        if self
            .outbox_bytes
            .saturating_sub(previous)
            .saturating_add(bytes.len())
            > cap
        {
            return false;
        }
        let frame = &mut self.outbox[index];
        match frame.class {
            OutboxClass::Normal => {}
            OutboxClass::SeedReplay | OutboxClass::SeedHistory => {
                self.seed_queued_bytes = self.seed_queued_bytes - previous + bytes.len()
            }
            OutboxClass::SeedCatchUp => {
                self.seed_catch_up_queued_bytes =
                    self.seed_catch_up_queued_bytes - previous + bytes.len()
            }
        }
        frame.bytes = Arc::clone(bytes);
        self.outbox_bytes = self.outbox_bytes - previous + bytes.len();
        self.coalesced_frames += 1;
        self.coalesced_bytes += previous as u64;
        true
    }

    fn index_outbox_back(&mut self, replacement: Option<ReplacementKey>) {
        if let Some(key) = replacement {
            self.outbox_replacements
                .insert(key, self.outbox_base + self.outbox.len() as u64 - 1);
            if let Some(frame) = self.outbox.back_mut() {
                frame.replacement = Some(key);
            }
        }
    }

    fn pop_outbox_front(&mut self) {
        if let Some(frame) = self.outbox.pop_front() {
            if let Some(key) = frame.replacement
                && self.outbox_replacements.get(&key) == Some(&self.outbox_base)
            {
                self.outbox_replacements.remove(&key);
            }
            self.outbox_base += 1;
        }
    }

    fn rebuild_outbox_replacements(&mut self) {
        self.outbox_replacements.clear();
        for (index, frame) in self.outbox.iter().enumerate() {
            if let Some(key) = frame.replacement {
                self.outbox_replacements
                    .insert(key, self.outbox_base + index as u64);
            }
        }
    }

    /// The send gate: whether this client negotiated what `frame` needs. Every frame reaches the
    /// outbox through [`Self::try_push_class`] or [`Self::push_delta_inner`], and both ask this
    /// first, so a message a client cannot read is never written to it.
    fn admits(&self, frame: &EncodedOutput) -> bool {
        frame
            .required
            .is_none_or(|capability| self.capabilities.supports(capability))
    }

    fn try_push_class(
        &mut self,
        bytes: Arc<EncodedOutput>,
        cap: usize,
        class: OutboxClass,
        pane: Option<PaneSeedKey>,
    ) -> bool {
        // A gated frame is dropped, which for the caller is as good as queued: nothing overflowed.
        if self.transport_closed || self.revoked_at.is_some() || !self.admits(&bytes) {
            return true;
        }
        if self.outbox_bytes.saturating_add(bytes.len()) > cap {
            return false;
        }
        self.outbox_bytes += bytes.len();
        match class {
            OutboxClass::Normal => {}
            OutboxClass::SeedReplay | OutboxClass::SeedHistory => {
                self.seed_queued_bytes += bytes.len()
            }
            OutboxClass::SeedCatchUp => self.seed_catch_up_queued_bytes += bytes.len(),
        }
        self.outbox.push_back(OutboxFrame {
            bytes,
            class,
            pane,
            replacement: None,
        });
        true
    }

    /// Route one post-attach frame against this client's baseline barrier.
    ///
    /// A client too far behind to take a pane's output has that pane shed rather than being
    /// disconnected: its queued transcript is dropped and the pane is replayed from the server's
    /// screen once the client catches up. Only control traffic with nothing left to shed overflows.
    fn push_delta_inner(
        &mut self,
        bytes: Arc<EncodedOutput>,
        delta: SeedDelta,
        default_cap: usize,
        replacement: Option<ReplacementKey>,
    ) -> ClientFrameResult {
        if self.transport_closed || self.revoked_at.is_some() || !self.admits(&bytes) {
            return ClientFrameResult::Ignored;
        }
        if !self.input_marks.is_empty()
            && let Some(mark) = bytes
                .scope
                .and_then(|scope| self.input_marks.get_mut(&scope))
                .and_then(|queue| queue.back_mut())
        {
            if let Some(key) = delta.pane()
                && (self.resync_pending.contains(&key)
                    || self
                        .seed
                        .as_ref()
                        .is_some_and(|s| s.outdated.contains(&key)))
            {
                self.shed_bytes += bytes.len() as u64;
                return ClientFrameResult::Ignored;
            }
            if self.marked_bytes.saturating_add(bytes.len()) > default_cap {
                if let Some(key) = delta.pane().filter(|key| self.pane_is_sheddable(*key)) {
                    self.shed_pane(key);
                    self.shed_bytes += bytes.len() as u64;
                    return ClientFrameResult::Ignored;
                }
                return ClientFrameResult::Overflow;
            }
            self.marked_bytes += bytes.len();
            mark.frames.push_back(CatchUpFrame {
                bytes,
                delta,
                replacement,
            });
            return ClientFrameResult::Queued;
        }
        self.push_after_mark(bytes, delta, default_cap, replacement)
    }

    fn push_after_mark(
        &mut self,
        bytes: Arc<EncodedOutput>,
        delta: SeedDelta,
        default_cap: usize,
        replacement: Option<ReplacementKey>,
    ) -> ClientFrameResult {
        if let SeedDelta::PaneOutput(key) = delta
            && self.deferred_replays.contains(&key)
        {
            return ClientFrameResult::Ignored;
        }
        let Some(seed) = self.seed.as_ref().filter(|seed| !seed.baseline_queued) else {
            return self.push_live(bytes, delta, default_cap, replacement);
        };
        match delta {
            SeedDelta::PaneOutput(key) if seed.output_precedes_snapshot(key) => {
                ClientFrameResult::Ignored
            }
            SeedDelta::PaneOutput(key) if seed.pane_ready_for_live_output(key) => {
                self.push_live(bytes, delta, default_cap, replacement)
            }
            SeedDelta::PaneResize(key) if seed.output_precedes_snapshot(key) => {
                self.push_live(bytes, delta, default_cap, replacement)
            }
            SeedDelta::Control | SeedDelta::PaneOutput(_) | SeedDelta::PaneResize(_) => {
                self.push_catch_up(bytes, delta, replacement)
            }
        }
    }

    /// Queue a frame straight onto the socket outbox, shedding the pane with the most queued output
    /// until it fits.
    fn push_live(
        &mut self,
        bytes: Arc<EncodedOutput>,
        delta: SeedDelta,
        cap: usize,
        replacement: Option<ReplacementKey>,
    ) -> ClientFrameResult {
        let pane = delta.output_pane();
        if let Some(key) = pane
            && self.resync_pending.contains(&key)
        {
            self.shed_bytes += bytes.len() as u64;
            return ClientFrameResult::Ignored;
        }
        if self.replace_outbox(&bytes, replacement, cap) {
            return ClientFrameResult::Queued;
        }
        while self.outbox_bytes.saturating_add(bytes.len()) > cap {
            let Some(victim) = self.largest_outbox_pane() else {
                if let Some(key) = pane {
                    if let Some(seed) = self.seed.as_mut().filter(|seed| !seed.baseline_queued) {
                        if seed.outdated.insert(key) {
                            self.requeued_panes += 1;
                        }
                    } else {
                        self.resync_pending.insert(key);
                    }
                    self.shed_bytes += bytes.len() as u64;
                    return ClientFrameResult::Ignored;
                }
                if let Some(seed) = self.seed.as_mut() {
                    seed.disconnect_reason = Some("attach-outbox-overflow");
                }
                return ClientFrameResult::Overflow;
            };
            self.shed_pane(victim);
            if pane == Some(victim) {
                self.shed_bytes += bytes.len() as u64;
                return ClientFrameResult::Ignored;
            }
        }
        self.push_live_normal_frame(bytes, cap, pane, replacement);
        ClientFrameResult::Queued
    }

    /// Push a normal live frame onto the outbox. While a replay barrier is up, live output for an
    /// already-seeded pane jumps ahead of trailing `SeedReplay` chunks belonging to other panes so
    /// interactive traffic on visible panes is not stuck behind up to [`SEED_SEND_WINDOW`] of
    /// hidden-pane replay.
    fn push_live_normal_frame(
        &mut self,
        bytes: Arc<EncodedOutput>,
        cap: usize,
        pane: Option<PaneSeedKey>,
        replacement: Option<ReplacementKey>,
    ) {
        if let Some(key) = pane
            && self.seed_queued_bytes > 0
            && bytes.media.is_empty()
        {
            let min_index = usize::from(self.front_started());
            let mut insert_at = self.outbox.len();
            while insert_at > min_index {
                let prev = &self.outbox[insert_at - 1];
                if (prev.class == OutboxClass::SeedReplay
                    && prev.pane.is_some_and(|other| other != key))
                    || prev.class == OutboxClass::SeedHistory
                {
                    insert_at -= 1;
                } else {
                    break;
                }
            }
            if insert_at < self.outbox.len() {
                if self.transport_closed
                    || self.revoked_at.is_some()
                    || !self.admits(&bytes)
                    || self.outbox_bytes.saturating_add(bytes.len()) > cap
                {
                    return;
                }
                self.outbox_bytes += bytes.len();
                self.outbox.insert(
                    insert_at,
                    OutboxFrame {
                        bytes,
                        class: OutboxClass::Normal,
                        pane,
                        replacement,
                    },
                );
                self.rebuild_outbox_replacements();
                return;
            }
        }
        self.try_push_class(bytes, cap, OutboxClass::Normal, pane);
        self.index_outbox_back(replacement);
    }

    /// Retain a change behind replay, shedding the pane holding the most catch-up until it fits.
    fn push_catch_up(
        &mut self,
        bytes: Arc<EncodedOutput>,
        delta: SeedDelta,
        replacement: Option<ReplacementKey>,
    ) -> ClientFrameResult {
        loop {
            let seed = self.seed.as_mut().expect("catch-up needs an active seed");
            if delta.pane().is_some_and(|key| seed.outdated.contains(&key)) {
                self.shed_bytes += bytes.len() as u64;
                return ClientFrameResult::Ignored;
            }
            let index = replacement
                .and_then(|key| seed.catch_up_replacements.get(&key).copied())
                .and_then(|position| position.checked_sub(seed.catch_up_base))
                .map(|position| position as usize);
            if let Some(index) = index {
                let previous = seed.catch_up[index].bytes.len();
                if seed
                    .catch_up_bytes
                    .saturating_sub(previous)
                    .saturating_add(self.seed_catch_up_queued_bytes)
                    .saturating_add(bytes.len())
                    <= SEED_CATCH_UP_LIMIT
                {
                    seed.catch_up[index] = CatchUpFrame {
                        bytes: Arc::clone(&bytes),
                        delta,
                        replacement,
                    };
                    seed.catch_up_bytes = seed.catch_up_bytes - previous + bytes.len();
                    self.coalesced_frames += 1;
                    self.coalesced_bytes += previous as u64;
                    return ClientFrameResult::Buffered;
                }
            }
            let retained = seed
                .catch_up_bytes
                .saturating_add(self.seed_catch_up_queued_bytes);
            if retained.saturating_add(bytes.len()) <= SEED_CATCH_UP_LIMIT {
                seed.catch_up_bytes += bytes.len();
                if let Some(key) = replacement {
                    seed.catch_up_replacements
                        .insert(key, seed.catch_up_base + seed.catch_up.len() as u64);
                }
                seed.catch_up.push_back(CatchUpFrame {
                    bytes,
                    delta,
                    replacement,
                });
                return ClientFrameResult::Buffered;
            }
            let victim = self
                .largest_catch_up_pane()
                .or_else(|| delta.pane().filter(|key| self.pane_is_sheddable(*key)));
            let Some(victim) = victim else {
                if let Some(seed) = self.seed.as_mut() {
                    seed.disconnect_reason = Some("attach-catch-up-overflow");
                }
                return ClientFrameResult::Overflow;
            };
            self.shed_pane(victim);
            if delta.pane() == Some(victim) {
                // Output or geometry the pane's coming replay already reflects.
                self.shed_bytes += bytes.len() as u64;
                return ClientFrameResult::Ignored;
            }
        }
    }

    /// While a replay barrier is up, only panes the barrier knows about can be shed: a pane spawned
    /// after it went up is introduced to the client by control frames still waiting behind it,
    /// so a replay of that pane would arrive before the pane does.
    fn pane_is_sheddable(&self, key: PaneSeedKey) -> bool {
        match self.seed.as_ref() {
            Some(seed) if !seed.baseline_queued => seed.manifest.contains_key(&key),
            _ => true,
        }
    }

    /// Frames in the outbox a shed may drop. A frame the socket has partially written must finish.
    fn sheddable_outbox(&self) -> impl Iterator<Item = &OutboxFrame> {
        self.outbox.iter().skip(usize::from(self.front_started()))
    }

    fn largest_outbox_pane(&self) -> Option<PaneSeedKey> {
        let keep_replay = self.replay_barrier_up();
        let mut totals: HashMap<PaneSeedKey, usize> = HashMap::new();
        for frame in self.sheddable_outbox() {
            if let Some(key) = frame.pane
                && !(keep_replay
                    && matches!(
                        frame.class,
                        OutboxClass::SeedReplay | OutboxClass::SeedHistory
                    ))
            {
                *totals.entry(key).or_default() += frame.bytes.len();
            }
        }
        self.largest_sheddable(totals)
    }

    fn largest_catch_up_pane(&self) -> Option<PaneSeedKey> {
        let seed = self.seed.as_ref()?;
        let mut totals: HashMap<PaneSeedKey, usize> = HashMap::new();
        for frame in &seed.catch_up {
            if let Some(key) = frame.delta.pane() {
                *totals.entry(key).or_default() += frame.bytes.len();
            }
        }
        for frame in self.sheddable_outbox() {
            if frame.class == OutboxClass::SeedCatchUp
                && let Some(key) = frame.pane
            {
                *totals.entry(key).or_default() += frame.bytes.len();
            }
        }
        self.largest_sheddable(totals)
    }

    fn largest_sheddable(&self, totals: HashMap<PaneSeedKey, usize>) -> Option<PaneSeedKey> {
        totals
            .into_iter()
            .filter(|(key, bytes)| *bytes > 0 && self.pane_is_sheddable(*key))
            .max_by_key(|(key, bytes)| (*bytes, std::cmp::Reverse(*key)))
            .map(|(key, _)| key)
    }

    fn replay_barrier_up(&self) -> bool {
        self.seed.as_ref().is_some_and(|seed| !seed.baseline_queued)
    }

    /// Stop delivering a pane's transcript to this client and arrange for a replay in its place.
    fn shed_pane(&mut self, key: PaneSeedKey) {
        if let Some(marks) = self.input_marks.get_mut(&PresentationKey::from(key)) {
            for mark in marks {
                mark.frames.retain(|frame| {
                    if frame.delta.pane().is_none() {
                        return true;
                    }
                    self.marked_bytes -= frame.bytes.len();
                    self.shed_bytes += frame.bytes.len() as u64;
                    false
                });
            }
        }
        let freed = self.purge_outbox_pane(key);
        self.shed_bytes += freed as u64;
        let Some(seed) = self.seed.as_mut().filter(|seed| !seed.baseline_queued) else {
            self.resync_pending.insert(key);
            return;
        };
        let freed_catch_up = seed.drop_catch_up_pane(key);
        // A pane still waiting for its export will be current without anything further. One already
        // exported finishes that replay, because restarting it under a steady flood never finishes
        // and every other pane waits behind this barrier.
        if seed.manifest.get(&key) != Some(&PaneSeedState::Pending) && seed.outdated.insert(key) {
            self.requeued_panes += 1;
        }
        self.shed_bytes += freed_catch_up as u64;
    }

    /// Drop every queued, unwritten frame of `key`'s transcript, except a replay the barrier is
    /// still sending. Returns the bytes freed.
    fn purge_outbox_pane(&mut self, key: PaneSeedKey) -> usize {
        let keep_replay = self.replay_barrier_up();
        let pinned_front = self.front_started();
        let (mut freed, mut seed_freed, mut catch_up_freed) = (0, 0, 0);
        let mut index = 0;
        self.outbox.retain(|frame| {
            let pinned = index == 0 && pinned_front;
            index += 1;
            if pinned
                || frame.pane != Some(key)
                || (keep_replay
                    && matches!(
                        frame.class,
                        OutboxClass::SeedReplay | OutboxClass::SeedHistory
                    ))
            {
                return true;
            }
            freed += frame.bytes.len();
            match frame.class {
                OutboxClass::Normal => {}
                OutboxClass::SeedReplay | OutboxClass::SeedHistory => {
                    seed_freed += frame.bytes.len()
                }
                OutboxClass::SeedCatchUp => catch_up_freed += frame.bytes.len(),
            }
            false
        });
        self.rebuild_outbox_replacements();
        self.outbox_bytes -= freed;
        self.seed_queued_bytes -= seed_freed;
        self.seed_catch_up_queued_bytes -= catch_up_freed;
        freed
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InputReply {
    Marked {
        client: ClientId,
        token: u64,
    },
    Headless(ClientId),
    Mouse {
        client: ClientId,
        request_id: u64,
        mark: bool,
    },
    Typing(ClientId),
    Prompt,
}

#[derive(Debug)]
enum ServerEvent {
    InputWritten {
        owner: Option<ClientId>,
        pane_id: PaneId,
        generation: u64,
        reply: InputReply,
        result: io::Result<()>,
    },
    MediaBarrier {
        client_id: ClientId,
        message: Box<ClientMessage>,
    },
    Pty(Option<ClientId>, PaneId, u64, TerminalPtyEvent),
    DirectoryListing {
        client_id: ClientId,
        path: String,
        show_hidden: bool,
        entries: Vec<protocol::WireDirEntry>,
        error: Option<String>,
    },
    ChangeListing {
        client_id: ClientId,
        root: String,
        changes: Vec<protocol::WireChange>,
        error: Option<String>,
    },
    GitDiff {
        client_id: ClientId,
        request_id: u64,
        result: std::result::Result<protocol::GitDiffPatches, String>,
    },
}

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
enum BrowseRequestKey {
    Directory {
        client_id: ClientId,
        path: String,
    },
    Changes {
        client_id: ClientId,
        root: String,
    },
    GitDiff {
        client_id: ClientId,
        request_id: u64,
    },
}

#[derive(Clone, Debug)]
enum BrowseRequest {
    Directory {
        client_id: ClientId,
        path: String,
        show_hidden: bool,
    },
    Changes {
        client_id: ClientId,
        root: String,
    },
    GitDiff {
        client_id: ClientId,
        request_id: u64,
        root: String,
        path: String,
        context: Option<u32>,
    },
}

impl BrowseRequest {
    fn key(&self) -> BrowseRequestKey {
        match self {
            Self::Directory {
                client_id, path, ..
            } => BrowseRequestKey::Directory {
                client_id: *client_id,
                path: path.clone(),
            },
            Self::Changes { client_id, root } => BrowseRequestKey::Changes {
                client_id: *client_id,
                root: root.clone(),
            },
            Self::GitDiff {
                client_id,
                request_id,
                ..
            } => BrowseRequestKey::GitDiff {
                client_id: *client_id,
                request_id: *request_id,
            },
        }
    }

    fn client_id(&self) -> ClientId {
        match self {
            Self::Directory { client_id, .. }
            | Self::Changes { client_id, .. }
            | Self::GitDiff { client_id, .. } => *client_id,
        }
    }

    fn path_len(&self) -> usize {
        match self {
            Self::Directory { path, .. } => path.len(),
            Self::Changes { root, .. } => root.len(),
            Self::GitDiff { root, path, .. } => root.len().max(path.len()),
        }
    }

    fn error_response(&self, error: &str) -> ServerMessage {
        match self {
            Self::Directory { path, .. } => ServerMessage::DirectoryListing {
                path: path.clone(),
                entries: Vec::new(),
                error: Some(error.to_string()),
            },
            Self::Changes { root, .. } => ServerMessage::ChangeListing {
                root: root.clone(),
                changes: Vec::new(),
                error: Some(error.to_string()),
            },
            Self::GitDiff { request_id, .. } => git_diff_reply(*request_id, Err(error.into())),
        }
    }

    fn run(self) -> ServerEvent {
        match self {
            Self::Directory {
                client_id,
                path,
                show_hidden,
            } => {
                let (entries, error) = browse::list_directory(&path, show_hidden);
                ServerEvent::DirectoryListing {
                    client_id,
                    path,
                    show_hidden,
                    entries,
                    error,
                }
            }
            Self::Changes { client_id, root } => {
                let (changes, error) = browse::list_changes(&root);
                ServerEvent::ChangeListing {
                    client_id,
                    root,
                    changes,
                    error,
                }
            }
            Self::GitDiff {
                client_id,
                request_id,
                root,
                path,
                context,
            } => ServerEvent::GitDiff {
                client_id,
                request_id,
                result: crate::git::diff::read(
                    std::path::Path::new(&root),
                    std::path::Path::new(&path),
                    context,
                ),
            },
        }
    }
}

fn git_diff_reply(
    request_id: u64,
    result: std::result::Result<protocol::GitDiffPatches, String>,
) -> ServerMessage {
    let (patches, error) = match result {
        Ok(patches) => (patches, None),
        Err(error) => (protocol::GitDiffPatches::default(), Some(error)),
    };
    ServerMessage::GitDiff {
        request_id,
        patches,
        error,
    }
}

#[derive(Debug)]
struct BrowseState {
    request: BrowseRequest,
    rerun: Option<BrowseRequest>,
    submitted: bool,
}

struct BrowseWorker {
    jobs: Option<mpsc::SyncSender<BrowseRequest>>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl BrowseWorker {
    fn new(events: Arc<ByteQueue<ServerEvent>>) -> Self {
        let (jobs, queue) = mpsc::sync_channel::<BrowseRequest>(BROWSE_QUEUE_CAPACITY);
        let handle = std::thread::Builder::new()
            .name("rozi-browse".to_string())
            .spawn(move || {
                while let Ok(request) = queue.recv() {
                    push_browse_event(&events, request.run());
                }
            })
            .ok();
        Self {
            jobs: handle.is_some().then_some(jobs),
            handle,
        }
    }

    fn try_submit(
        &self,
        request: BrowseRequest,
    ) -> std::result::Result<(), mpsc::TrySendError<BrowseRequest>> {
        let Some(jobs) = &self.jobs else {
            return Err(mpsc::TrySendError::Disconnected(request));
        };
        jobs.try_send(request)
    }

    fn finish(mut self) {
        self.jobs = None;
        if self
            .handle
            .as_ref()
            .is_some_and(std::thread::JoinHandle::is_finished)
            && let Some(handle) = self.handle.take()
        {
            let _ = handle.join();
        }
    }
}

fn push_browse_event(events: &ByteQueue<ServerEvent>, event: ServerEvent) {
    let bytes = event.payload_bytes();
    let result = events.push_blocking_with(event, bytes, ServerEvent::coalesce_output);
    match result {
        Ok(()) | Err(PushError::Closed(_)) => {}
        Err(PushError::TooLarge(event)) => {
            let fallback = event.into_error("browse result exceeded the server queue limit");
            let bytes = fallback.payload_bytes();
            let _ = events.push_blocking_with(fallback, bytes, ServerEvent::coalesce_output);
        }
        Err(PushError::Full(_)) => unreachable!("blocking browse event push cannot be full"),
    }
}

impl ServerEvent {
    fn payload_bytes(&self) -> usize {
        match self {
            Self::MediaBarrier { message, .. } => {
                serde_json::to_vec(message).map_or(MAX_PTY_INGRESS_BYTES, |bytes| bytes.len())
            }
            Self::InputWritten { .. } => 0,
            Self::Pty(_, _, _, TerminalPtyEvent::Output(bytes)) => bytes.len(),
            Self::Pty(_, _, _, TerminalPtyEvent::Exited(_) | TerminalPtyEvent::Error(_)) => 0,
            Self::DirectoryListing {
                path,
                entries,
                error,
                ..
            } => retained_directory_bytes(path, entries, error),
            Self::ChangeListing {
                root,
                changes,
                error,
                ..
            } => retained_change_bytes(root, changes, error),
            Self::GitDiff { result, .. } => match result {
                Ok(patches) => {
                    patches.staged.capacity()
                        + patches.unstaged.capacity()
                        + patches.untracked.capacity()
                }
                Err(error) => error.capacity(),
            },
        }
    }

    fn into_error(self, error: &str) -> Self {
        match self {
            Self::DirectoryListing {
                client_id,
                path,
                show_hidden,
                ..
            } => Self::DirectoryListing {
                client_id,
                path,
                show_hidden,
                entries: Vec::new(),
                error: Some(error.to_string()),
            },
            Self::ChangeListing {
                client_id, root, ..
            } => Self::ChangeListing {
                client_id,
                root,
                changes: Vec::new(),
                error: Some(error.to_string()),
            },
            Self::GitDiff {
                client_id,
                request_id,
                ..
            } => Self::GitDiff {
                client_id,
                request_id,
                result: Err(error.into()),
            },
            other => other,
        }
    }

    fn coalesce_output(&mut self, next: &Self) -> bool {
        let (
            Self::Pty(owner, id, generation, TerminalPtyEvent::Output(bytes)),
            Self::Pty(next_owner, next_id, next_generation, TerminalPtyEvent::Output(next_bytes)),
        ) = (self, next)
        else {
            return false;
        };
        if owner != next_owner
            || id != next_id
            || generation != next_generation
            || bytes.len().saturating_add(next_bytes.len()) > MAX_COALESCED_PANE_BYTES
        {
            return false;
        }
        let mut combined = Vec::with_capacity(bytes.len() + next_bytes.len());
        combined.extend_from_slice(bytes);
        combined.extend_from_slice(next_bytes);
        *bytes = Arc::from(combined);
        true
    }
}

fn retained_directory_bytes(
    path: &String,
    entries: &Vec<protocol::WireDirEntry>,
    error: &Option<String>,
) -> usize {
    std::mem::size_of::<ServerEvent>()
        .saturating_add(path.capacity())
        .saturating_add(
            entries
                .capacity()
                .saturating_mul(std::mem::size_of::<protocol::WireDirEntry>()),
        )
        .saturating_add(error.as_ref().map_or(0, String::capacity))
        .saturating_add(
            entries
                .iter()
                .map(|entry| {
                    entry
                        .name
                        .capacity()
                        .saturating_add(entry.symlink_target.as_ref().map_or(0, String::capacity))
                })
                .sum::<usize>(),
        )
}

fn retained_change_bytes(
    root: &String,
    changes: &Vec<protocol::WireChange>,
    error: &Option<String>,
) -> usize {
    std::mem::size_of::<ServerEvent>()
        .saturating_add(root.capacity())
        .saturating_add(
            changes
                .capacity()
                .saturating_mul(std::mem::size_of::<protocol::WireChange>()),
        )
        .saturating_add(error.as_ref().map_or(0, String::capacity))
        .saturating_add(
            changes
                .iter()
                .map(|change| change.path.capacity())
                .sum::<usize>(),
        )
}

enum ServerOutbound {
    /// Boxed because `PaneOutput` is the variant that actually flows in volume: an inline control
    /// message would make every byte-carrying move pay the largest control message's footprint.
    Control(Box<ServerMessage>),
    PaneOutput {
        media: Vec<tui_lipan::TerminalOutputMedia>,
        metadata: protocol::OutputMetadata,
        pane_id: PaneId,
        local: bool,
        generation: u64,
        bytes: Vec<u8>,
    },
}

impl ServerOutbound {
    fn control(message: ServerMessage) -> Self {
        Self::Control(Box::new(message))
    }
}

/// Where a response frame should go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    /// Just the client that sent the triggering message.
    Sender,
    /// A specific client by id (e.g. the controller, or a request's originator).
    Client(ClientId),
    /// Every attached client.
    Broadcast,
}

impl SessionServer {
    #[cfg(all(test, unix))]
    pub fn new_named(session_name: impl Into<String>) -> Self {
        Self::new_named_with_settings(session_name, ServerSettings::default())
    }

    pub fn new_named_with_settings(
        session_name: impl Into<String>,
        settings: ServerSettings,
    ) -> Self {
        let session_name = session_name.into();
        let events = Arc::new(ByteQueue::new(MAX_PTY_INGRESS_BYTES));
        let instance_id = protocol::SessionInstanceId::generate();
        let session_events = events::SessionEventBuffer::new(instance_id.clone());
        let deployments = deployments::SessionDeployments::new(session_name.clone(), None);
        Self {
            looked_at: HashMap::new(),
            retired_media: VecDeque::new(),
            acquisition_reaper_cursor: 0,
            instance_id,
            panes: HashMap::new(),
            recent_pane_exits: Default::default(),
            local_panes: HashMap::new(),
            next_generation: 1,
            layout: None,
            layout_rev: 0,
            layout_authorship: Default::default(),
            absent_windows: HashMap::new(),
            origin: SessionOrigin::default(),
            origin_seed_client: None,
            controller: None,
            stepped_away: None,
            handoffs: handoff::Reservations::default(),
            input_locked: false,
            allow_takeover: settings.allow_takeover,
            clients: Vec::new(),
            agent_waits: HashMap::new(),
            agent_responses: Default::default(),
            agent_history: HashMap::new(),
            agent_answers: HashMap::new(),
            agent_requests: Default::default(),
            agent_handles: AgentHandles::default(),
            held_submits: HashMap::new(),
            submit_max_delay: prompt_input::SUBMIT_MAX_DELAY,
            capture_waits: HashMap::new(),
            input_replies: HashMap::new(),
            controller_relays: Default::default(),
            attachments: attachments::Attachments::default(),
            recordings: recordings::Recordings::new(),
            recording_stops: Vec::new(),
            next_recording_id: 0,
            recording_totals: crate::runtime_metrics::RecordingMetrics::default(),
            next_client_id: 1,
            max_backlog: DEFAULT_MAX_BACKLOG,
            events,
            session_events,
            outbox_high_water_bytes: 0,
            departed_coalesced_frames: 0,
            departed_coalesced_bytes: 0,
            graphics_metrics: Default::default(),
            attach_seed_totals: AttachSeedTotals::default(),
            attach_seed_cursor: 0,
            resync_totals: ResyncTotals::default(),
            resurrection_metrics: ResurrectionMetrics::default(),
            shutdown: false,
            shutdown_disposition: ShutdownDisposition::Stop,
            dirty_generation: 0,
            snapshot_generation: 0,
            snapshot_worker: None,
            persisted_replays: HashMap::new(),
            pending_foreground: Vec::new(),
            browse_in_flight: HashMap::new(),
            browse_worker: None,
            worktree_worker: None,
            media: media::MediaPipeline::default(),
            last_snapshot: Instant::now(),
            last_runtime_poll: Instant::now(),
            pending_process_scan: None,
            last_attached_count: 0,
            session_name,
            endpoint: None,
            pending_listener: None,
            sleep_policy: power::AgentSleepPolicy::default(),
            session_subscribers: HashMap::new(),
            deployments,
            deployment_worker: None,
            agent_launches: agent_launch::AgentLaunches::default(),
            automation: None,
            notifications: VecDeque::new(),
            undelivered_ui_events: VecDeque::new(),
            spawning_pane: None,
            shares: sharing::Shares::default(),
            linked_workspaces: Default::default(),
            session_publishers: session_publishers::SessionPublishers::default(),
            settings,
        }
    }

    pub fn instance_id(&self) -> &protocol::SessionInstanceId {
        &self.instance_id
    }

    /// Point deployment storage at a scratch directory. Production resolves it from state; tests
    /// call this so a deployment case never touches the developer's own store.
    #[cfg(all(test, unix))]
    pub(crate) fn set_deployment_root(&mut self, root: PathBuf) {
        self.deployments =
            deployments::SessionDeployments::new(self.session_name.clone(), Some(root));
    }

    pub fn run_listener(&mut self, listener: IpcListener) -> io::Result<()> {
        listener.set_nonblocking(true)?;
        let mut listener = listener;
        if !crate::session::naming::is_ephemeral_session_name(&self.session_name) {
            self.ensure_deployment_worker(true)?;
        }
        // Tracks how long an ephemeral session has had no *attached* client. A named session
        // ignores this timer and is durable until explicitly shut down.
        let mut no_client_since: Option<Instant> = None;
        let mut idle_wait = ServerIdleWait::default();
        let readiness = {
            let wake = self.loop_wake();
            ReadinessWatcher::start(move || wake.wake())
        };
        let mut readiness_set = ReadinessSet::default();
        while !self.shutdown {
            // A rename binds the new endpoint before the old listener is retired, so no window
            // exists where the session is discoverable under neither name. Dropping the old
            // listener here does not disturb already-accepted connections: existing clients stay
            // attached across a rename.
            self.adopt_pending_listener(&mut listener);
            // A signal (Unix) or console control event (Windows) asking this server to stop routes
            // onto the same graceful teardown the authenticated `Shutdown` message takes, rather
            // than killing the process mid-write and stranding its PTY children.
            if crate::platform::server_lifecycle::shutdown_requested() {
                self.shutdown = true;
                break;
            }
            // Read before any work, so a wake that arrives while this iteration runs ends the
            // following wait instead of being lost behind it.
            let seen = self.events.wakes();
            let activity = self.pump_iteration(&mut listener, &mut no_client_since)?;
            if self.has_runnable_seed_work() {
                idle_wait.quiet_rounds = 0;
                continue;
            }
            let wake = self.idle_wake(readiness.as_ref(), &mut readiness_set, &listener);
            let timeout = idle_wait.next_timeout(!self.clients.is_empty(), activity, wake);
            let timeout = self.graphics_pacing_timeout(timeout);
            if self.media.pending() {
                self.events.wait_for_change(self.media.seen_wakes, timeout);
            } else {
                self.events.wait_for_item_or_wake(seen, timeout);
            }
        }
        self.shutdown_listener()
    }

    fn adopt_pending_listener(&mut self, listener: &mut IpcListener) {
        if let Some((next, retired)) = self.pending_listener.take() {
            *listener = next;
            if let Some(retired) = retired {
                retired.remove_stale();
            }
        }
    }

    #[cfg(all(test, unix))]
    fn drain_pty_events(&mut self) -> bool {
        self.drain_pty_events_phase(MAX_PTY_EVENTS_PER_TICK, true)
    }

    fn drain_pty_events_phase(&mut self, limit: usize, commit_media: bool) -> bool {
        let mut activity = false;
        if commit_media {
            self.poll_media();
        }
        for _ in 0..limit {
            let Some(event) = self.next_ready_event_phase(commit_media) else {
                break;
            };
            activity = true;
            if let Some(outbound) = self.handle_event(event) {
                self.send_outbound(None, &outbound);
            }
        }
        activity
    }

    fn update_ephemeral_lifetime(&mut self, no_client_since: &mut Option<Instant>) {
        // A client in transit is coming back; the gap while it relaunches is not an absence.
        if self.attached_count() != 0 || self.handoffs.any_in_transit() {
            *no_client_since = None;
            return;
        }
        if crate::session::naming::is_ephemeral_session_name(&self.session_name) {
            let since = no_client_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= EPHEMERAL_NO_CLIENT_GRACE {
                self.shutdown = true;
            }
        }
    }

    fn pump_iteration(
        &mut self,
        listener: &mut IpcListener,
        no_client_since: &mut Option<Instant>,
    ) -> io::Result<bool> {
        let iteration_started = Instant::now();
        let mut activity = self.accept_new(listener)?;
        activity |= self.accept_shared()?;
        // Ordinary PTY output keeps its existing precedence. Commit completed media only after
        // attachments have been handled, then begin emitting it in this same iteration. A new
        // remote reader therefore cannot slip between choosing a file reference and its emission.
        activity |= self.drain_pty_events_phase(MAX_PTY_EVENTS_PER_TICK / 2, false);
        self.retry_browse_requests();
        activity |= self.pump_clients();
        activity |= self.drain_pty_events_phase(MAX_PTY_EVENTS_PER_TICK / 2, true);
        self.retry_browse_requests();
        self.drain_worktree_results();
        self.drain_deployment_results();
        self.drain_agents_available();
        self.drain_invocation_results();
        self.poll_pane_runtime();
        self.expire_agent_waits();
        self.resolve_capture_waits();
        self.expire_controller_relays();
        self.pump_agent_history();
        self.pump_agent_answers();
        activity |= self.settle_pane_fits();
        self.pump_agent_requests();
        self.broadcast_agent_request_changes();
        self.pump_recordings();
        self.flush_pending_foreground();
        self.reap_program_resume_records();
        self.adopt_pending_listener(listener);
        if let Err(err) = self.drain_snapshot_results() {
            eprintln!("rozi: session snapshot failed: {err}");
        }
        if let Err(err) = self.maybe_snapshot() {
            eprintln!("rozi: session snapshot failed: {err}");
        }
        self.credit_server_stall(iteration_started.elapsed());
        self.heartbeat();
        activity |= self.pump_attach_seeds();
        activity |= self.pump_media_output();
        activity |= self.flush_clients();
        self.update_graphics_pacing();
        self.update_ephemeral_lifetime(no_client_since);
        Ok(activity)
    }

    fn shutdown_listener(&mut self) -> io::Result<()> {
        self.deployment_worker.take();
        self.automation.take();
        self.finish_pending_media();
        // A signal-driven stop must capture the final screen generation before killing PTYs. A
        // restart or deletion only waits for an already-started write, then removes it.
        match self.shutdown_disposition {
            ShutdownDisposition::Stop => {
                if let Err(err) = self.snapshot_before_shutdown() {
                    eprintln!("rozi: final session snapshot failed: {err}");
                }
            }
            ShutdownDisposition::Restart | ShutdownDisposition::Delete => {
                self.finish_snapshots();
                if let Err(err) = self.delete_snapshot() {
                    eprintln!("rozi: could not delete session snapshot: {err}");
                }
            }
        }
        if self.shutdown_disposition == ShutdownDisposition::Delete
            && let Err(err) = self.deployments.remove_all()
        {
            eprintln!("rozi: could not delete session deployments: {err}");
        }
        // Before the PTYs are killed, so a recording ends on the session's last screen rather than
        // on every pane exiting.
        self.finish_recordings_for_shutdown(match self.shutdown_disposition {
            ShutdownDisposition::Stop => crate::recording::EndReason::ServerShutdown,
            ShutdownDisposition::Restart | ShutdownDisposition::Delete => {
                crate::recording::EndReason::SessionEnded
            }
        });
        for pane in self.panes.values() {
            if let Some(pty) = &pane.pty {
                let _ = pty.kill();
            }
        }
        for pane in self.local_panes.values() {
            if let Some(pty) = &pane.pty {
                let _ = pty.kill();
            }
        }
        self.sleep_policy = power::AgentSleepPolicy::default();
        self.discard_ephemeral_logs();
        self.shares.close_listener();
        // Retire the discovery entry while this server still owns the listener/pipe instances. A
        // replacement can then claim the name without a later post-loop unlink being able to remove
        // that replacement's endpoint.
        if let Some(endpoint) = &self.endpoint {
            endpoint.remove_stale();
        }
        self.end_session_subscribers();
        Ok(())
    }

    pub(crate) fn runtime_metrics(&self) -> ServerRuntimeMetrics {
        let ingress = self.events.stats();
        // Clients, not connections. A discovery probe and a headless control request each open a
        // socket, answer one message and hang up without ever attaching; counting those would have
        // a detached session report occupants it does not have - and `rozi --session dev metrics`
        // would always count the request asking the question. Their outboxes hold one reply frame
        // between accept and close, which is not the backlog pressure this measures.
        let attached = || self.clients.iter().filter(|client| client.attached);
        let current_outbox = attached().map(|client| client.outbox_bytes).sum::<usize>();
        let outbox_capacity = attached().count() * self.max_backlog;
        let seed_queued = attached()
            .map(|client| client.seed_queued_bytes)
            .sum::<usize>();
        let seed_catch_up = attached()
            .map(|client| {
                client.seed_catch_up_queued_bytes
                    + client.seed.as_ref().map_or(0, |seed| seed.catch_up_bytes)
            })
            .sum::<usize>();
        let seed_panes_remaining = attached()
            .filter_map(|client| client.seed.as_ref())
            .map(AttachSeedState::panes_remaining)
            .sum::<usize>();
        let seeding = |kind| {
            attached()
                .filter(|client| client.seed.as_ref().is_some_and(|seed| seed.kind == kind))
                .count() as u64
        };
        let active_seed_clients = seeding(SeedKind::Attach);
        let client_resync = crate::runtime_metrics::ClientResyncMetrics {
            active_clients: seeding(SeedKind::Resync),
            started: self.resync_totals.started,
            completed: self.resync_totals.completed,
            exports: self.resync_totals.exports,
            requeued_panes: self.resync_totals.departed_requeued_panes
                + self
                    .clients
                    .iter()
                    .map(|client| client.requeued_panes)
                    .sum::<u64>(),
            last_export_us: self.resync_totals.last_export_us,
            max_export_us: self.resync_totals.max_export_us,
            shed_bytes: self.resync_totals.departed_shed_bytes
                + self
                    .clients
                    .iter()
                    .map(|client| client.shed_bytes)
                    .sum::<u64>(),
        };
        ServerRuntimeMetrics {
            terminal_graphics: tui_lipan::terminal_graphics_metrics(),
            sampled_at_unix_ms: unix_time_millis(),
            graphics: self.graphics_pacing_metrics(),
            pty_ingress: QueueMetrics {
                bytes: ByteBufferMetrics::new(
                    ingress.bytes,
                    ingress.high_water_bytes,
                    ingress.capacity,
                ),
                queued_items: ingress.len as u64,
                coalesced_frames: ingress.coalesced_frames,
                coalesced_bytes: ingress.coalesced_bytes,
            },
            client_outboxes: ServerOutboxMetrics {
                bytes: ByteBufferMetrics::new(
                    current_outbox,
                    self.outbox_high_water_bytes,
                    outbox_capacity,
                ),
                clients: attached().count() as u64,
                coalesced_frames: self.departed_coalesced_frames
                    + self
                        .clients
                        .iter()
                        .map(|client| client.coalesced_frames)
                        .sum::<u64>(),
                coalesced_bytes: self.departed_coalesced_bytes
                    + self
                        .clients
                        .iter()
                        .map(|client| client.coalesced_bytes)
                        .sum::<u64>(),
            },
            attach_seed: crate::runtime_metrics::AttachSeedMetrics {
                active_clients: active_seed_clients,
                queued_bytes: seed_queued as u64,
                peak_queued_bytes: self.attach_seed_totals.peak_queued_bytes as u64,
                send_window_bytes: SEED_SEND_WINDOW as u64,
                live_catch_up_bytes: seed_catch_up as u64,
                peak_live_catch_up_bytes: self.attach_seed_totals.peak_catch_up_bytes as u64,
                live_catch_up_limit_bytes: SEED_CATCH_UP_LIMIT as u64,
                panes_remaining: seed_panes_remaining as u64,
                replay_bytes_total: self.attach_seed_totals.replay_bytes,
                completed: self.attach_seed_totals.completed,
                disconnected: self.attach_seed_totals.disconnected,
                last_duration_us: self.attach_seed_totals.last_duration_us,
                max_duration_us: self.attach_seed_totals.max_duration_us,
                last_disconnect_reason: self.attach_seed_totals.last_disconnect_reason.clone(),
            },
            client_resync,
            resurrection: self.resurrection_metrics,
            recordings: self.recording_metrics(),
        }
    }

    /// Track the peak over the same set [`Self::runtime_metrics`] reports as current: attached
    /// clients. A peak that counted one-shot probe and control connections too would sit above a
    /// capacity those connections were never measured against.
    fn note_outbox_high_water(&mut self) {
        let current = self
            .clients
            .iter()
            .filter(|client| client.attached)
            .map(|client| client.outbox_bytes)
            .sum::<usize>();
        self.outbox_high_water_bytes = self.outbox_high_water_bytes.max(current);
    }
}

impl Drop for SessionServer {
    fn drop(&mut self) {
        self.events.close();
        if let Some(worker) = self.browse_worker.take() {
            worker.finish();
        }
        if let Some(worker) = self.worktree_worker.take() {
            worker.finish();
        }
    }
}

/// Encode a control message, tagged with the capability a client needs to be sent it.
fn encode_control(message: &ServerMessage) -> Option<Arc<EncodedOutput>> {
    let mut buf = Vec::new();
    protocol::write_frame(&mut buf, message).ok().map(|()| {
        Arc::new(EncodedOutput {
            bytes: buf,
            required: message.required_capability(),
            scope: match message {
                ServerMessage::Exited {
                    pane_id,
                    generation,
                    local,
                    ..
                }
                | ServerMessage::Resized {
                    pane_id,
                    generation,
                    local,
                    ..
                } => Some(PresentationKey {
                    pane_id: *pane_id,
                    generation: *generation,
                    local: *local,
                }),
                _ => None,
            },
            ..Default::default()
        })
    })
}

/// What a client is told instead of a reply it did not negotiate: the request failed, the
/// connection did not.
fn unsupported_reply(capability: protocol::Capability) -> ServerMessage {
    ServerMessage::Error {
        code: protocol::UNSUPPORTED_MESSAGE_ERROR_CODE.to_string(),
        message: format!(
            "this client did not negotiate {}, which the reply needs",
            capability.as_str()
        ),
        peer: None,
    }
}

fn encode_pane_output(
    pane_id: PaneId,
    generation: u64,
    local: bool,
    metadata: protocol::OutputMetadata,
    bytes: &[u8],
) -> Option<Arc<EncodedOutput>> {
    let mut buf = Vec::new();
    protocol::write_pane_output_frame(&mut buf, pane_id, generation, local, metadata, bytes)
        .ok()
        .map(|()| {
            Arc::new(EncodedOutput {
                bytes: buf,
                scope: Some(PresentationKey {
                    pane_id,
                    generation,
                    local,
                }),
                ..Default::default()
            })
        })
}

fn encode_pane_history_snapshot(
    pane_id: PaneId,
    generation: u64,
    flags: u8,
    bytes: &[u8],
) -> Option<Arc<EncodedOutput>> {
    let mut buf = Vec::new();
    protocol::write_pane_history_snapshot_frame(&mut buf, pane_id, generation, flags, bytes)
        .ok()
        .map(|()| {
            Arc::new(EncodedOutput {
                bytes: buf,
                required: Some(protocol::Capability::NativePaneSnapshot1),
                ..Default::default()
            })
        })
}

fn wire_local(owner: Option<ClientId>) -> bool {
    owner.is_some()
}

/// A native agent resume a pane is running, kept until the process exits.
pub struct PaneResume {
    /// The agent's display label, for the notice shown if the resume fails.
    pub label: String,
    /// The conversation being reopened. A snapshot names it until the agent says which
    /// conversation it is in, so a pane whose agent has not reported yet still restores into it.
    pub conversation: RetainedResume,
    /// What reaches the conversation when the resume is refused because it is still running
    /// elsewhere. Spent once tried.
    pub attach: Option<Vec<String>>,
    /// Whether the process now running is that attach rather than the resume itself. An attach
    /// that ends in a shell, however it ends, has given up the conversation: it can be detached
    /// from normally, and the pane's launch intent must not stand in for it afterwards.
    pub attached: bool,
    pub started: Instant,
    /// See [`AgentResumeLaunch::handle`]. Taken when the agent is given it.
    pub handle: Option<String>,
}

/// A native agent conversation a pane is being relaunched into, instead of whatever its `launch`
/// would have started.
///
/// The conversation reference occupies one whole element of `launch`'s argv, so it reaches the
/// agent as a single process argument and no shell ever parses it.
pub(super) struct AgentResumeLaunch {
    /// The agent's display label, for the notice shown if the resume command fails.
    pub(super) label: String,
    /// The conversation `launch` reopens.
    pub(super) conversation: RetainedResume,
    pub(super) launch: crate::pane::launch::PaneLaunch,
    /// What reaches the conversation when `launch` is refused because it is still running
    /// elsewhere. A held line chains it behind `launch` with `||`; a launched pane runs it when
    /// `launch` fails quickly.
    pub(super) attach: Option<Vec<String>>,
    /// The handle the agent had before the session restarted, given back to it when it shows up
    /// in the pane. `None` outside a restore.
    pub(super) handle: Option<String>,
}

struct SpawnRequest {
    pane_id: PaneId,
    owner: Option<ClientId>,
    generation: u64,
    launch: Option<crate::pane::launch::PaneLaunch>,
    /// Runs in place of `launch` without replacing it, for resurrection or a client reopening a
    /// conversation; see [`AgentResumeLaunch`].
    agent_resume: Option<AgentResumeLaunch>,
    /// A command a program reported (OSC 7577), run in place of `launch` the same way.
    program_resume: Option<program_resume::ProgramResumeLaunch>,
    cwd: Option<String>,
    title: Option<String>,
    cols: u16,
    rows: u16,
    keep_open: bool,
    env: Vec<(String, String)>,
    palette: WirePalette,
    shell: Vec<String>,
    command_shell: Vec<String>,
    /// Host cell size, when the client reported one.
    cell: Option<tui_lipan::TerminalCellSize>,
}

impl ServerPane {
    /// The pane's terminal, for reading.
    pub(super) fn screen(&self) -> &TerminalScreen {
        &self.terminal
    }

    /// The pane's terminal, for an operation that changes what a snapshot would persist.
    ///
    /// Every content change goes through here. `content_generation` is the only thing telling a
    /// snapshot that the replay file already on disk is stale, so a change that bypassed it would
    /// be persisted-scrollback loss on the next resurrect.
    pub(super) fn screen_mut(&mut self) -> &mut TerminalScreen {
        self.content_generation = self.content_generation.saturating_add(1);
        &mut self.terminal
    }

    /// The pane's terminal, for an operation that needs `&mut` but leaves persisted content
    /// identical: rendering a snapshot, draining queued responses or semantic events, and
    /// exporting replay bytes - which swaps the alt grid out and back but restores it.
    ///
    /// Prefer [`Self::screen_mut`] whenever there is any doubt; over-exporting a pane costs time,
    /// while under-exporting one loses its scrollback.
    pub(super) fn screen_without_change(&mut self) -> &mut TerminalScreen {
        &mut self.terminal
    }

    fn effective_title(&self) -> Option<String> {
        self.program_title().or_else(|| self.title.clone())
    }

    pub(super) fn program_title(&self) -> Option<String> {
        self.terminal
            .title()
            .and_then(crate::pane::sanitize_terminal_title)
    }

    /// Note what a chunk of output did to this pane's watched state. `true` means it rang a bell
    /// worth an event.
    fn watch_output(&mut self) -> bool {
        let now = Instant::now();
        let bell_count = self.screen_without_change().bell_count();
        let title = self.effective_title();
        self.event_watch.title.observe(title, now);
        self.event_watch.ring(bell_count, now)
    }

    /// The best *local* cwd known for this pane, suitable for `Command::current_dir` on a
    /// respawn (session resurrection, keep-open restart): the live-tracked runtime cwd when it
    /// does not name a remote host, else the pane's original launch directory. Never returns a
    /// remote `OSC 7` path - see [`protocol::PaneRuntimeState`]'s doc comment.
    pub(super) fn spawnable_cwd(&self) -> Option<String> {
        if self.runtime.cwd_host.is_none() {
            self.runtime.cwd.clone().or_else(|| self.cwd.clone())
        } else {
            self.cwd.clone()
        }
    }
}

/// Build the PTY spawn config from the client-resolved `shell`/`command_shell` argv (see
/// [`crate::platform::command`]). Empty argv falls back to the current platform's resolved policy.
///
/// A shell launch runs through the deterministic `command_shell` runner; a direct launch uses its
/// executable and arguments verbatim. A pane without a launch runs the resolved interactive shell.
///
/// `keep_open` is deliberately *not* handled here, and must not be: interpolating the shell into the
/// command line (`command; exec <shell>`) would bind this to POSIX shell syntax - `exec` does not
/// exist in cmd.exe or PowerShell, and `;` does not separate commands in cmd - and would swallow the
/// command's exit status into the `exec`, leaving nothing to report. Keep-open is a server-driven
/// PTY replacement after the command exits instead; see
/// [`SessionServer::replace_with_keep_open_shell`].
/// Resolve loaded `[[agents]]` and extension contributions into the catalog detection reads.
///
/// A session with no contributions shares the process-wide built-in catalog rather than parsing
/// its own copy, which is the common case.
fn agent_catalog(
    definitions: Vec<crate::agent_detection::AgentDefinition>,
) -> Arc<crate::agent_detection::AgentCatalog> {
    if definitions.is_empty() {
        crate::agent_detection::AgentCatalog::shared_builtin()
    } else {
        Arc::new(crate::agent_detection::AgentCatalog::with_definitions(
            definitions,
        ))
    }
}

/// Environment a pane must not inherit from the server process itself.
///
/// A server started from inside a pane carries that pane's identity, its UI's socket and binary,
/// and any extension context it ran in. None of it describes the new pane: the spawn policy sets
/// whatever does, and a headless pane must have no UI socket at all rather than a stranger's.
const INHERITED_ENV_REMOVED: &[&str] = &[
    "ROZI_PANE",
    crate::pane::LAUNCH_ID_ENV,
    crate::session::protocol::SESSION_INSTANCE_ENV,
    "ROZI_SOCKET",
    "ROZI_BIN",
    "ROZI_EXTENSION",
    "ROZI_EXTENSION_DIR",
    "ROZI_EXTENSION_GENERATION",
    "ROZI_EXTENSION_CONFIG",
    crate::config::STATE_DIR_ENV,
    crate::config::SESSION_NAME_ENV,
    crate::state::CREDENTIAL_ENV,
    "ROZI_SERVICE",
    crate::platform::process::PANE_RUNTIME_ID_ENV,
    // Fish and PowerShell export this guard. Each new shell must install its own hooks.
    "ROZI_SHELL_INTEGRATION_LOADED",
    // A previous pane's login shim must not change the next server's PATH policy.
    crate::platform::shell_integration::RESTORE_DESKTOP_CLI_PATH_ENV,
    // The connection that started this server may be long gone. The client opening a pane supplies
    // its own, so a pane never pairs a current connection with a stale client address or terminal.
    "SSH_CONNECTION",
    "SSH_CLIENT",
    "SSH_TTY",
];

/// Suppress profile/AutoRun scripts for Windows interactive shells under isolated tests:
/// - PowerShell (`pwsh`/`powershell`) loads `$PROFILE` from the registry-backed Documents folder
///   even when `USERPROFILE` is redirected, so insert `-NoProfile`.
/// - `cmd.exe` executes `Command Processor\AutoRun` registry commands unless `/D` is passed.
fn suppress_windows_shell_profiles(
    mut shell: crate::platform::command::ShellCommand,
) -> crate::platform::command::ShellCommand {
    let basename = shell
        .program
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(&shell.program)
        .to_ascii_lowercase();
    match basename.as_str() {
        "pwsh" | "pwsh.exe" | "powershell" | "powershell.exe" => {
            let already_has = shell.args.iter().any(|arg| {
                let lower = arg.to_ascii_lowercase();
                lower.starts_with("-nop") && "-noprofile".starts_with(&lower)
            });
            if !already_has {
                let insert_at = usize::from(shell.args.first().is_some_and(|arg| {
                    let lower = arg.to_ascii_lowercase();
                    lower.starts_with("-l") && "-login".starts_with(&lower)
                }));
                shell.args.insert(insert_at, "-NoProfile".to_string());
            }
        }
        "cmd" | "cmd.exe" => {
            let already_has = shell.args.iter().any(|arg| arg.eq_ignore_ascii_case("/d"));
            if !already_has {
                shell.args.insert(0, "/D".to_string());
            }
        }
        _ => {}
    }
    shell
}

fn pty_config(
    launch: Option<&crate::pane::launch::PaneLaunch>,
    shell: &[String],
    command_shell: &[String],
    login: crate::platform::command::LoginShell,
) -> TerminalPtyConfig {
    use crate::platform::command::ShellCommand;

    let env = crate::platform::command::ShellEnv::from_process();
    let isolated = crate::platform::paths::user_dirs_are_isolated();

    let config = match launch {
        Some(crate::pane::launch::PaneLaunch::Shell { command }) if !command.trim().is_empty() => {
            let runner = ShellCommand::from_argv(command_shell)
                .unwrap_or_else(|| crate::platform::command::resolve_command_shell(None, &env));
            let mut config = TerminalPtyConfig::new(runner.program).term("xterm-256color");
            for arg in runner.args {
                config = config.arg(arg);
            }
            config.arg(command.clone())
        }
        Some(crate::pane::launch::PaneLaunch::Direct { argv }) if !argv.is_empty() => {
            let mut config = TerminalPtyConfig::new(argv[0].clone()).term("xterm-256color");
            for arg in &argv[1..] {
                config = config.arg(arg.clone());
            }
            config
        }
        _ => {
            let shell = ShellCommand::from_argv(shell).unwrap_or_else(|| {
                crate::platform::command::resolve_interactive_shell(None, &env, login)
            });
            let shell = if isolated {
                suppress_windows_shell_profiles(shell)
            } else {
                shell
            };
            let mut config = TerminalPtyConfig::new(shell.program).term("xterm-256color");
            for arg in shell.args {
                config = config.arg(arg);
            }
            config
        }
    };
    // The server owns the pane's terminal, so it names it, in its own version. Whatever started
    // the server would otherwise show through. A pane's own environment is applied after this, so
    // a per-spawn value still wins, including over a removal.
    let mut config = INHERITED_ENV_REMOVED
        .iter()
        .chain(crate::platform::environment::DESKTOP_SESSION_VARIABLES)
        .chain(crate::platform::environment::agent_tool_call_variables())
        .fold(config, |config, key| config.env_remove(*key))
        .env("TERM_PROGRAM", crate::pane::TERMINAL_PROGRAM)
        .env("TERM_PROGRAM_VERSION", env!("CARGO_PKG_VERSION"))
        .env("TERM_FEATURES", crate::pane::TERMINAL_FEATURES)
        .env(crate::pane::TERMINAL_MARKER_ENV, "1")
        // XON/XOFF would let a stray `Ctrl+S` - or `Ctrl+Shift+S`, which the legacy key encoding
        // sends as the same byte - pause the pane's output until `Ctrl+Q`, leaving it looking
        // frozen. Hand the byte to the child instead, where readline uses it for forward search.
        .flow_control(false);

    // An in-process test overrides `PlatformEnv` without mutating process globals, so a child
    // shell spawned here would otherwise inherit the developer's real `HOME`, `XDG_*`, shell
    // startup variables, and `HISTFILE` and execute their dotfiles or append to their history.
    if isolated {
        let isolated_env = crate::platform::paths::PlatformEnv::from_process();
        for (key, value) in [
            ("HOME", isolated_env.home.as_ref()),
            ("XDG_CONFIG_HOME", isolated_env.xdg_config_home.as_ref()),
            ("XDG_STATE_HOME", isolated_env.xdg_state_home.as_ref()),
            ("XDG_CACHE_HOME", isolated_env.xdg_cache_home.as_ref()),
            ("XDG_DATA_HOME", isolated_env.xdg_data_home.as_ref()),
            ("XDG_RUNTIME_DIR", isolated_env.xdg_runtime_dir.as_ref()),
            ("APPDATA", isolated_env.appdata.as_ref()),
            ("LOCALAPPDATA", isolated_env.local_appdata.as_ref()),
        ] {
            if let Some(path) = value {
                config = config.env(key, path.display().to_string());
            }
        }
        #[cfg(windows)]
        if let Some(home) = isolated_env.home.as_ref() {
            config = config.env("USERPROFILE", home.display().to_string());
        }
        config = config
            .env("HISTFILE", "")
            .env_remove("ROZI_RUNTIME_DIR")
            .env_remove("ZDOTDIR")
            .env_remove("ROZI_ORIG_ZDOTDIR")
            .env_remove("ENV")
            .env_remove("BASH_ENV")
            .env_remove("XDG_DATA_DIRS");
    }

    config
}

pub fn session_socket_path(name: &str) -> io::Result<PathBuf> {
    Ok(session_endpoint(name)?.path().to_path_buf())
}

pub fn session_endpoint(name: &str) -> io::Result<IpcEndpoint> {
    if !crate::session::discovery::valid_attach_target(name) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid session name",
        ));
    }
    Ok(EndpointRegistry::session_endpoint(
        &control::runtime_dir()?,
        name,
    ))
}

/// Resolve an attach target (`name` or `owner/name`) to its IPC endpoint.
///
/// Bare targets route to the owner's private runtime directory through [`session_endpoint`].
/// Qualified `owner/name` targets resolve the owner account and verify its shared directory before
/// deriving the socket path.
pub fn attach_endpoint(target: &str) -> io::Result<IpcEndpoint> {
    let address = crate::session::naming::SessionAddress::parse(target)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid session name"))?;
    let Some(owner) = address.owner.as_deref() else {
        return session_endpoint(&address.name);
    };
    let account = crate::platform::user::lookup_user(owner)?.ok_or_else(|| {
        io::Error::new(io::ErrorKind::NotFound, format!("unknown user `{owner}`"))
    })?;
    if account.id == crate::platform::user::current_user_id() {
        // The session's server knows its owner only by the bare name.
        return Err(io::Error::other(format!(
            "this is your own session; attach to `{}`",
            address.name
        )));
    }
    let shared_dir = crate::platform::paths::verified_shared_dir(account.id).map_err(|err| {
        if err.kind() == io::ErrorKind::NotFound {
            // The owner shares nothing right now.
            io::Error::new(
                io::ErrorKind::NotFound,
                "the session is not running or not shared with you",
            )
        } else {
            err
        }
    })?;
    Ok(EndpointRegistry::shared_session_endpoint(
        &shared_dir,
        &address.name,
    ))
}

pub fn bind_session_socket(name: &str) -> io::Result<(IpcListener, IpcEndpoint)> {
    let endpoint = session_endpoint(name)?;
    let bound = endpoint.bind()?;
    Ok((bound.into_listener(), endpoint))
}

pub fn run_named_session(name: &str) -> io::Result<()> {
    run_named_session_mode(name, false)
}

pub fn run_named_session_mode(name: &str, fresh: bool) -> io::Result<()> {
    run_named_session_mode_with_nonce(name, fresh, None, true, None)
}

/// `resurrect: false` keeps this server from ever writing a snapshot, overriding
/// `[session] resurrect`.
pub fn run_named_session_mode_with_nonce(
    name: &str,
    fresh: bool,
    startup_nonce: Option<String>,
    resurrect: bool,
    cwd: Option<&str>,
) -> io::Result<()> {
    if !crate::session::discovery::valid_attach_target(name) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid session name",
        ));
    }
    // Before anything can spawn a PTY: contain this process's children so a crashed or forcibly
    // terminated server cannot strand them (Windows Job Object; no-op on Unix), and route a stop
    // signal / console control event onto the same graceful teardown the protocol `Shutdown`
    // message takes (cross-platform plan Phase 5b).
    if let Err(err) = crate::platform::server_lifecycle::contain_children() {
        eprintln!("rozi: could not contain server child processes: {err}");
    }
    if let Err(err) = crate::platform::server_lifecycle::install_shutdown_handler() {
        eprintln!("rozi: could not install server shutdown handler: {err}");
    }

    let (listener, endpoint) = bind_session_socket(name)
        .map_err(|err| resurrect::not_started(name, "its socket could not be bound", &err))?;
    let loaded = crate::config::load_config();
    crate::config::log_config_warnings(&loaded.warnings);
    let (shell, command_shell) = crate::platform::command::resolve_launch_argv(
        loaded.config.shell.as_deref(),
        loaded.config.command_shell.as_deref(),
        &crate::platform::command::ShellEnv::from_process(),
        loaded.config.login_shell,
    );
    let client_scratch = crate::scratchpad::runtime::is_client_scratch_session(name);
    let mut server = SessionServer::new_named_with_settings(
        name,
        ServerSettings {
            startup_nonce,
            log_dir: loaded.config.logging.dir,
            log_max_bytes: loaded.config.logging.max_bytes,
            resurrect: resurrect && !client_scratch && loaded.config.session.resurrect,
            resurrect_foreground: loaded.config.session.resurrect_foreground,
            resurrect_agents: loaded.config.session.resurrect_agents,
            resurrect_programs: loaded.config.session.resurrect_programs,
            keep_awake_while_agents_work: loaded.config.session.keep_awake_while_agents_work,
            allow_takeover: !client_scratch && loaded.config.session.allow_takeover,
            scrollback: loaded.config.scrollback,
            shell,
            shell_integration: loaded.config.shell_integration.mode,
            login_shell: loaded.config.login_shell,
            command_shell,
            rules: loaded.config.rules,
            split_width_multiplier: loaded.config.layout.split_width_multiplier,
            agents: agent_catalog(loaded.config.agents),
            worktree_directory: loaded
                .config
                .worktrees
                .directory
                .map(crate::config::expand_path),
            recording: loaded.config.recording,
            remote_identity: loaded.config.remote.identity,
            remote_peers: loaded.config.remote.peers,
            ..ServerSettings::default()
        },
    );
    server.endpoint = Some(endpoint);
    let recovered = if fresh {
        // Only the snapshot: starting again is not deleting the session, so its deployments stay.
        server.delete_snapshot().map_err(|err| {
            resurrect::not_started(name, "its saved session could not be cleared", &err)
        })
    } else if server.settings.resurrect {
        match server.restore() {
            // An unreadable snapshot must survive for a build that can restore it.
            Err(err) if err.kind() != io::ErrorKind::NotFound => {
                Err(resurrect::restore_refusal(name, &err))
            }
            _ => Ok(()),
        }
    } else {
        Ok(())
    };
    let started =
        recovered.and_then(|()| cwd.map_or(Ok(()), |cwd| server.start_detached_shell(cwd)));
    if let Err(err) = started {
        if let Some(endpoint) = &server.endpoint {
            endpoint.remove_stale();
        }
        return Err(err);
    }
    let result = server.run_listener(listener);
    server.shares.close_listener();
    // A rename replaces the endpoint, so retire the current one rather than the original. Claim the
    // stale name first: a same-name replacement that won the race must not have its endpoint removed.
    if let Some(endpoint) = &server.endpoint
        && let Ok(_claim) = endpoint.bind()
    {
        endpoint.remove_stale();
    }
    drop(server);
    pty_transport::wait_for_relays();
    result
}

pub fn delete_snapshot(name: &str) -> io::Result<()> {
    resurrect::delete_snapshot_for(name)
}

#[cfg(all(test, unix))]
mod tests;

#[cfg(test)]
mod pty_isolation_tests {
    use super::suppress_windows_shell_profiles;

    #[test]
    fn windows_shell_profile_flags_cover_powershell_and_cmd() {
        use crate::platform::command::ShellCommand;

        assert_eq!(
            suppress_windows_shell_profiles(ShellCommand::new("pwsh.exe").arg("-NoLogo")).as_argv(),
            vec!["pwsh.exe", "-NoProfile", "-NoLogo"]
        );
        assert_eq!(
            suppress_windows_shell_profiles(
                ShellCommand::new(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe")
                    .arg("-NoLogo"),
            )
            .as_argv(),
            vec![
                r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe",
                "-NoProfile",
                "-NoLogo",
            ]
        );
        assert_eq!(
            suppress_windows_shell_profiles(ShellCommand::new("pwsh").arg("-Login").arg("-NoLogo"))
                .as_argv(),
            vec!["pwsh", "-Login", "-NoProfile", "-NoLogo"]
        );
        assert_eq!(
            suppress_windows_shell_profiles(
                ShellCommand::new("pwsh.exe").arg("-NoP").arg("-NoLogo")
            )
            .as_argv(),
            vec!["pwsh.exe", "-NoP", "-NoLogo"]
        );
        assert_eq!(
            suppress_windows_shell_profiles(ShellCommand::new("cmd.exe")).as_argv(),
            vec!["cmd.exe", "/D"]
        );
        assert_eq!(
            suppress_windows_shell_profiles(
                ShellCommand::new(r"C:\Windows\System32\cmd.exe")
                    .arg("/K")
                    .arg("echo hi"),
            )
            .as_argv(),
            vec![r"C:\Windows\System32\cmd.exe", "/D", "/K", "echo hi"]
        );
        assert_eq!(
            suppress_windows_shell_profiles(ShellCommand::new("cmd.exe").arg("/d")).as_argv(),
            vec!["cmd.exe", "/d"]
        );
        assert_eq!(
            suppress_windows_shell_profiles(ShellCommand::new("/bin/bash").arg("-l")).as_argv(),
            vec!["/bin/bash", "-l"]
        );
    }

    #[cfg(windows)]
    #[test]
    fn isolated_test_panes_override_contaminated_windows_user_dirs() {
        let contaminated = tempfile::tempdir().expect("create contaminated env dir");
        let root = contaminated.path();
        let fake_profile = root.join("userprofile");
        let fake_roaming = root.join("roaming");
        let fake_local = root.join("local");
        for dir in [&fake_profile, &fake_roaming, &fake_local] {
            std::fs::create_dir_all(dir).expect("create contaminated dir");
        }
        let script = root.join("probe.cmd");
        std::fs::write(
            &script,
            "@echo off\r\n\
             echo USER=%USERPROFILE%\r\n\
             echo APP=%APPDATA%\r\n\
             echo LOCAL=%LOCALAPPDATA%\r\n\
             if defined HISTFILE (echo HIST=LEAKED) else (echo HIST=CLEAN)\r\n\
             echo DONE\r\n",
        )
        .expect("write probe script");

        let stdout_path = root.join("child.stdout");
        let stderr_path = root.join("child.stderr");
        let stdout_file = std::fs::File::create(&stdout_path).expect("create child stdout");
        let stderr_file = std::fs::File::create(&stderr_path).expect("create child stderr");
        let mut child = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args([
                "--exact",
                "session::server::pty_isolation_tests::isolated_test_panes_override_contaminated_windows_user_dirs_child",
                "--nocapture",
            ])
            .env("ROZI_ISOLATION_WIN_SCRIPT", &script)
            .env("USERPROFILE", &fake_profile)
            .env("APPDATA", &fake_roaming)
            .env("LOCALAPPDATA", &fake_local)
            .env("HISTFILE", root.join("history"))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::from(stdout_file))
            .stderr(std::process::Stdio::from(stderr_file))
            .spawn()
            .expect("spawn contaminated windows isolation child");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let status = loop {
            if let Some(status) = child.try_wait().expect("poll windows isolation child") {
                break status;
            }
            if std::time::Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!(
                    "windows isolation child timed out\nstdout:\n{}\nstderr:\n{}",
                    std::fs::read_to_string(&stdout_path).unwrap_or_default(),
                    std::fs::read_to_string(&stderr_path).unwrap_or_default(),
                );
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        assert!(
            status.success(),
            "windows isolation child failed ({status}):\nstdout:\n{}\nstderr:\n{}",
            std::fs::read_to_string(&stdout_path).unwrap_or_default(),
            std::fs::read_to_string(&stderr_path).unwrap_or_default(),
        );
    }

    #[cfg(windows)]
    #[test]
    fn isolated_test_panes_override_contaminated_windows_user_dirs_child() {
        use std::io::{self, Read as _, Write as _};
        use std::time::{Duration, Instant};

        use super::{ServerSettings, SessionServer, bind_session_socket};
        use crate::control::{CaptureRender, ControlCommand, ControlRequest, PaneSize};
        use crate::platform::ipc::IpcConnection;
        use crate::session::headless::run_session_control;
        use crate::session::protocol::{
            ClientMessage, Frame, FrameDecoder, MIN_SUPPORTED_PROTOCOL, PROTOCOL_VERSION,
            ServerMessage, write_control_frame,
        };

        let Some(script) = std::env::var_os("ROZI_ISOLATION_WIN_SCRIPT") else {
            return;
        };
        let isolated = crate::platform::paths::PlatformEnv::from_process();
        let expected_home = isolated.home.expect("isolated home").display().to_string();
        let expected_appdata = isolated
            .appdata
            .expect("isolated appdata")
            .display()
            .to_string();
        let expected_local = isolated
            .local_appdata
            .expect("isolated local_appdata")
            .display()
            .to_string();

        let timeout = Duration::from_secs(30);
        let session = format!("isolated-win-pty-{}", std::process::id());
        let (listener, endpoint) =
            bind_session_socket(&session).expect("bind windows isolation server");
        let server_session = session.clone();
        let thread = std::thread::spawn(move || {
            SessionServer::new_named_with_settings(server_session, ServerSettings::default())
                .run_listener(listener)
        });

        let request = |command| ControlRequest {
            command,
            source_pane: None,
            source_session: None,
            extension: None,
            caller_context: None,
            credential: None,
        };
        let spawned = run_session_control(
            &session,
            request(ControlCommand::NewPane {
                command: None,
                argv: Some(vec![
                    "cmd.exe".to_string(),
                    "/D".to_string(),
                    "/C".to_string(),
                    std::path::PathBuf::from(script).display().to_string(),
                ]),
                local_cwd: None,
                cwd: None,
                title: None,
                keep_open: true,
                focus: false,
                workspace: None,
                size: Some(PaneSize {
                    cols: 240,
                    rows: 10,
                }),
                target: None,
                split_ratio: None,
                direction: None,
            }),
        )
        .expect("spawn windows isolation pane");
        assert!(spawned.ok, "{spawned:?}");
        let pane = spawned.data.expect("spawn data")["id"]
            .as_u64()
            .expect("pane id") as u32;

        let deadline = Instant::now() + timeout;
        let mut last_text = String::new();
        while Instant::now() < deadline {
            let capture = run_session_control(
                &session,
                request(ControlCommand::CapturePane {
                    target: Some(pane),
                    scrollback: None,
                    render: CaptureRender::Text,
                    scale: None,
                    wait: None,
                    image_pixels: false,
                }),
            )
            .expect("capture windows isolation pane");
            if let Some(text) = capture.data.as_ref().and_then(|data| data["text"].as_str()) {
                last_text = text.to_string();
                if last_text.contains("DONE") {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }

        // Mirror `tests/common::ListenerGuard::stop`: retry connect, wait for an authoritative
        // `Attached` reply, send `Shutdown`, keep draining outbound frames until the listener
        // exits within the deadline, and propagate any server error.
        let shutdown_deadline = Instant::now() + timeout;
        let mut shutdown_stream: Option<IpcConnection> = None;
        while Instant::now() < shutdown_deadline && shutdown_stream.is_none() {
            if let Ok(mut stream) = IpcConnection::connect(&endpoint) {
                let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
                let _ = stream.set_write_timeout(Some(timeout));
                if write_control_frame(
                    &mut stream,
                    &ClientMessage::Attach {
                        capabilities: None,
                        session: session.clone(),
                        protocol_version: PROTOCOL_VERSION,
                        min_protocol_version: MIN_SUPPORTED_PROTOCOL,
                        label: "win-isolation-shutdown".to_string(),
                        read_only: false,
                        shares_filesystem: true,
                        expected_server_nonce: None,
                        handoff_token: None,
                        window: None,
                    },
                )
                .is_ok()
                    && stream.flush().is_ok()
                {
                    let mut decoder = FrameDecoder::default();
                    let mut owns_control = false;
                    let mut attached = false;
                    while Instant::now() < shutdown_deadline && !attached {
                        while let Ok(Some(frame)) = decoder.next_frame::<ServerMessage>() {
                            if let Frame::Control(ServerMessage::Attached {
                                client_id,
                                controller,
                                ..
                            }) = frame
                            {
                                owns_control = controller == Some(client_id);
                                attached = true;
                                break;
                            }
                        }
                        if attached {
                            break;
                        }
                        match decoder.read_from_status(&mut stream) {
                            Ok(_) => {}
                            Err(err)
                                if matches!(
                                    err.kind(),
                                    io::ErrorKind::WouldBlock
                                        | io::ErrorKind::TimedOut
                                        | io::ErrorKind::Interrupted
                                ) => {}
                            Err(_) => break,
                        }
                    }
                    if owns_control
                        && write_control_frame(&mut stream, &ClientMessage::Shutdown).is_ok()
                        && stream.flush().is_ok()
                    {
                        shutdown_stream = Some(stream);
                    }
                }
            }
            if shutdown_stream.is_none() {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        let mut shutdown_stream =
            shutdown_stream.expect("could not acquire control to stop windows isolation server");
        let _ = shutdown_stream.set_read_timeout(Some(Duration::from_millis(5)));
        let join_deadline = Instant::now() + timeout;
        let mut scratch = [0u8; 16 * 1024];
        while !thread.is_finished() {
            assert!(
                Instant::now() < join_deadline,
                "windows isolation session listener did not exit after shutdown"
            );
            for _ in 0..64 {
                match shutdown_stream.read(&mut scratch) {
                    Ok(0) => break,
                    Ok(_) => continue,
                    Err(_) => break,
                }
            }
        }
        drop(shutdown_stream);
        thread
            .join()
            .expect("windows isolation listener thread panicked")
            .expect("windows isolation listener failed");
        endpoint.remove_stale();

        for expected in [
            format!("USER={expected_home}"),
            format!("APP={expected_appdata}"),
            format!("LOCAL={expected_local}"),
            "HIST=CLEAN".to_string(),
        ] {
            assert!(
                last_text.contains(&expected),
                "expected `{expected}` in Windows pane output:\n{last_text}"
            );
        }
    }
}
