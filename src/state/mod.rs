use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;

use tui_lipan::{FloatRect, Rect, Theme, ThemeWatcher};

use crate::config::Config;
use crate::layout::anim::GeometryAnimation;
use crate::layout::model::{TileGap, WORKSPACE_COUNT};
use crate::layout::tiling::append_tiled_window;
use crate::pane::id::PaneId;

mod agent_attention;
mod appearance;
mod attachment;
mod capture;
mod context_menu;
mod drag;
mod drag_and_drop;
mod extension_runtime;
mod extension_workers;
pub(crate) mod git_diff;
mod identity;
mod keybindings;
mod linked;
mod menu_streams;
mod mode;
mod navigation;
mod pane;
mod pane_preview;
mod peers;
mod phone_pairing;
mod pickers;
mod ports;
pub(crate) mod projects;
mod pull_requests;
mod relaunch;
mod remote;
mod search;
mod self_update;
mod services;
mod session;
mod session_rows;
mod sessions_view;
mod settings;
mod sidebar;
mod sidebar_streams;
mod sidebar_tree;
mod tab_settings;
mod task_card;
mod welcome;
mod workbar;
mod workspace;

pub use agent_attention::*;
pub use appearance::*;
pub use attachment::*;
pub use capture::*;
pub use context_menu::*;
pub use drag::*;
pub use drag_and_drop::*;
pub use extension_runtime::*;
pub use extension_workers::*;
pub use identity::*;
pub use keybindings::*;
pub(crate) use linked::LinkedWorkspace;
pub use menu_streams::*;
pub use mode::*;
pub use pane::*;
pub(crate) use pane_preview::PanePreview;
pub use peers::*;
pub(crate) use phone_pairing::*;
pub use pickers::*;
pub use ports::*;
pub use pull_requests::*;
pub use relaunch::*;
pub use remote::*;
pub use search::*;
pub use self_update::*;
pub use services::*;
pub use session::*;
pub use session_rows::*;
pub use sessions_view::*;
pub use settings::*;
pub use sidebar::*;
pub use sidebar_streams::*;
pub use sidebar_tree::*;
pub use tab_settings::*;
pub use task_card::*;
pub use welcome::*;
pub use workbar::*;
pub use workspace::*;

/// Which pane tree a layout edit applies to. The scratchpad reuses [`Workspace`] as its client-local
/// content model, but its presentation is an overlay rather than an attachment workspace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayoutTarget {
    Scratch,
    Workspace(usize),
}

pub const WORKBAR_HEIGHT: u16 = 1;
pub const OUTER_GAP: f32 = 1.0;
pub const RATIO_STEP: f32 = 0.04;

/// An extension command started from Commands that has not yet finished or opened a picker.
pub struct CommandPaletteHandoff {
    pub epoch: u64,
    /// The command's label, for the palette to say what it is waiting on.
    pub label: String,
    /// Still running after [`crate::update::COMMAND_PALETTE_HANDOFF_QUIET`]: the palette says so
    /// instead of sitting on a list that no longer responds to anything.
    pub running: bool,
}

/// Who a publish stream is within its pane, and what it declared itself to be.
///
/// `id` is stable across restarts of the same publisher, so a restarted publisher replaces its own
/// stale stream and nobody else's: `<extension>` or `<extension>.<name>` for an extension process,
/// `publish:<name>` for any other caller (`publish:default` without `--name`). Extension ids cannot
/// contain `:`, so an anonymous publisher can never take an extension's place.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PublisherIdentity {
    pub id: String,
    pub kind: crate::session::protocol::PublisherKind,
}

/// Which namespace a publish stream's pane lives in.
///
/// Pane ids repeat across sessions, so a stream is bound to the session its pane belongs to when it
/// opens - the caller's `source_session`, or the session on screen for a caller that names none -
/// and its rows reach that session whether it is on screen or in the background. A scratch or
/// popup pane belongs to this client alone. An attachment that has not learned its session's
/// instance is bound by the attachment itself.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum PublishOrigin {
    Local,
    Session(crate::session::protocol::SessionInstanceId),
    Attachment(AttachmentId),
}

/// A publish stream's place: one publisher identity in one pane of one namespace.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PublishStreamKey {
    pub origin: PublishOrigin,
    pub pane: PaneId,
    pub publisher: String,
}

/// A published response and the delivery state that bounds how long it is replayed.
#[derive(Clone, Debug)]
pub struct RetainedResponse {
    pub response: crate::control::PublishedAgentResponse,
    /// The answered row's cleaned status when the response arrived. A different status means a
    /// newer turn, and replaying the response would present an old answer as a new one.
    pub status: String,
    /// The answered row's canonical native session when the response arrived. A different
    /// conversation in the same row slot must never receive an older conversation's answer.
    pub native_session: Option<String>,
    /// Whether it was handed to a reachable session connection since the last attach.
    pub delivered: bool,
}

pub struct PublishStreamState {
    pub id: u64,
    pub identity: PublisherIdentity,
    /// The publisher's latest snapshot, resent when this client attaches again: the session server
    /// withdraws a client's rows when it leaves, and a reconnect is a new client to it.
    pub last_rows: Vec<crate::session::protocol::PublishedRow>,
    /// Semantic responses the publisher sent with those rows, kept for as long as the row they
    /// answer still reports the status it had then. A response sent while the session was not
    /// reachable is delivered with the next report, and every one is sent again after a
    /// reconnect; the session server drops what it already has by `(epoch, seq)`.
    pub last_responses: Vec<RetainedResponse>,
    pub sender: std::sync::mpsc::SyncSender<String>,
    pub extension: Option<crate::control::ExtensionProvenance>,
    /// Set for a placed worker's stream: its rows are taken only while the session on screen lies
    /// within this binding.
    pub binding: Option<WorkerBinding>,
    /// Whether that worker's rows may reach its session while another is on screen.
    pub session_scope: crate::config::SessionScope,
}

pub struct ExtensionSubscriptionState {
    pub extension: crate::control::ExtensionProvenance,
    pub cancel: std::sync::mpsc::SyncSender<()>,
}

/// A fresh attach's grace period.
///
/// A local attach usually lands within a few tens of milliseconds. Showing the Connecting scene
/// for that long flashes an empty workspace between two sessions, so for a short while the view
/// keeps the outgoing session's last picture instead and only then admits the attach is slow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConnectHold {
    /// The pending attach this hold belongs to.
    pub epoch: AttachmentId,
    /// Still inside the grace period. Kept after it lapses so the same attach is never re-armed.
    pub active: bool,
}

/// A workspace switch, recorded after the update that made it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkspaceSlide {
    /// The attachment the switch happened in.
    pub epoch: u64,
    pub active: usize,
    /// The workspace sliding out, or `active` when nothing slides out.
    pub outgoing: usize,
    /// The previous switch was in the same attachment, so this one may slide instead of cutting.
    pub same_attachment: bool,
    /// The settings allowed motion at the last update, so turning it off lands a page mid-slide.
    pub motion: bool,
    /// The workspace area at the last update, so a resize lands a page mid-slide.
    pub content_viewport: Rect,
}

/// What the command palette's trimmed query asks of the list, beyond the matching the palette does
/// itself.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CommandPaletteQuery {
    /// Browsing: only the listed commands, in their groups.
    #[default]
    Empty,
    /// Searching: search-only commands join in.
    Text,
    /// Searching for exactly `sidebar`. This scopes the primary Sidebar toggle's result priority to
    /// that one broad query.
    Sidebar,
}

impl CommandPaletteQuery {
    pub fn of(query: &str) -> Self {
        let query = query.trim();
        if query.is_empty() {
            Self::Empty
        } else if query.eq_ignore_ascii_case("sidebar") {
            Self::Sidebar
        } else {
            Self::Text
        }
    }
}

pub struct State {
    pub config: Config,
    /// Runner cadence fixed when this client starts; config reloads apply on the next launch.
    runtime_frame_rate: u16,
    /// Opaque per-runtime fencing tokens keyed by stable extension id.
    pub extension_generations: HashMap<String, String>,
    /// Credentials of the placed extension processes this client has launched.
    pub extension_workers: WorkerRegistry,
    /// Extension runtimes, per host, and the placed processes running through them.
    pub extension_runtime: ExtensionRuntimeState,
    /// Whether the host terminal/window currently has focus. This is distinct from which pane the
    /// app has selected: a selected pane is only attended while the host window is focused too.
    pub window_focused: bool,
    /// The host has told of a change of focus, so [`Self::window_focused`] is more than a guess.
    pub(crate) focus_reported: bool,
    /// When the person last did something here, to the second. Shared with pointer callbacks.
    pub(crate) last_act: std::rc::Rc<std::cell::Cell<std::time::Instant>>,
    /// The waiting agents the session was last told someone looked at, and when.
    pub(crate) last_look: Option<(std::time::Instant, Vec<crate::session::protocol::AgentRef>)>,
    pub runtime_epoch: u64,
    /// Bumped whenever the session shown in the foreground actually changes: switching to a
    /// parked session, a fresh attach landing, or dropping to the launcher. Deliberately not
    /// `runtime_epoch`, which a pending attach allocates before the Connecting scene - keying the
    /// session reveal on it would animate into Connecting and snap when the session arrives.
    /// Reconnecting to the same session keeps it; the reconnect chrome already owns that moment.
    pub session_view_revision: u64,
    /// Next candidate attachment id. Allocation also checks current/background ids so restored
    /// sessions can never cause an id to be reused.
    pub(crate) next_attachment_id: AttachmentId,
    #[cfg(all(unix, feature = "native-pane"))]
    pub(crate) native_panes: crate::ops::native_panes::NativePanes,
    pub command_link: Option<tui_lipan::CommandLink<crate::Msg>>,
    pub mode: Mode,
    pub moving_pane: Option<MoveSession>,
    pub resizing_pane: Option<ResizeSession>,
    pub split_drag: Option<SplitDragSession>,
    /// Drags and drops from the host terminal, and drags programs in panes start.
    pub drag_and_drop: DragAndDropState,
    pub(crate) predictive_echo: crate::pane::predictive_echo::PredictiveEcho,
    pub animation: GeometryAnimation,
    pub pane_event_animation: Option<crate::layout::anim::PaneEventAnimationSnapshot>,
    /// Invalidates the framework-owned workspace Canvas when a pane relocates between workspace
    /// collections without a local workspace switch, so relocation is never mistaken for exit.
    pub pane_canvas_epoch: u64,
    /// Last terminal/root viewport, used by geometry helpers outside a render context.
    pub last_viewport: Cell<Option<Rect>>,
    /// Last app-content viewport, used to snap geometry when sidebar reservation changes.
    pub last_content_viewport: Cell<Option<Rect>>,
    /// The latest workspace switch, which the view slides between.
    pub workspace_slide: Option<WorkspaceSlide>,
    /// The attachment and workspace the last frame showed. A slide starts from here, so a
    /// workspace switched through before any frame showed it never sweeps across the screen.
    pub workspace_shown: Cell<Option<(u64, usize)>>,
    /// Whether the last view dimmed the workspace, and whether it dimmed for a dialog, so each dim
    /// is handed to its layer on the frame it changes. See `view::animation::layer_fade`.
    pub dim_targets: Cell<(bool, bool)>,
    /// The attachment whose session content the dim layer last wrapped (`None` while the view
    /// holds the previous picture), and that layer's last fade stage. A dim layer mounted this frame
    /// starts where the dim is rather than where it ends.
    pub session_dim_layer: Cell<(Option<u64>, crate::layout::anim::FadeStage)>,
    /// The attachment the session layer last showed, and that layer's key. The key advances on
    /// every change of attachment, so switching back to a session whose layer is still retained
    /// mounts a new layer above it instead of reviving the outgoing one beneath its successor.
    pub(crate) session_layer_key: Cell<(u64, u64)>,
    /// Last [`Self::session_view_revision`] the view rendered, so the reveal starts exactly once.
    pub session_reveal_seen: Cell<Option<u64>>,
    pub(crate) session_reveal_started: Cell<Option<std::time::Duration>>,
    /// Whether each pane was last drawn pinned, and where. Pinning moves a pane to another layer,
    /// where its wrapper mounts afresh; it starts its motion from where it was drawn.
    pub(crate) pinned_when_drawn:
        RefCell<HashMap<crate::pane::id::PaneId, (bool, tui_lipan::FloatRect)>>,
    pub(crate) dialog_dim_snapshot: Cell<Option<crate::layout::anim::DimSnapshot>>,
    pub(crate) scratch_dim_snapshot: Cell<Option<crate::layout::anim::DimSnapshot>>,
    /// Whether the frame being rendered is the first to show a new session view. Focus chrome
    /// snaps on that frame: its keyed transitions are named by pane id and workspace index, which
    /// repeat across sessions, so without the snap the incoming session's chrome would fade from
    /// whatever the outgoing session's same-numbered panes and tabs were showing.
    pub session_view_changed: Cell<bool>,
    pub screenshot: ScreenshotState,
    /// The Mark pane recording prompt, while it is open.
    pub recording_mark: Option<RecordingMarkPrompt>,
    pub recording_mark_blink: RecordingMarkBlink,
    pub agent_handoff: AgentHandoff,
    /// This UI's recording of itself, while one runs.
    pub ui_recording: Option<UiRecording>,
    /// The id the next UI recording takes.
    pub next_ui_recording: u64,
    /// Threads finishing the files of UI recordings that ended, which leaving waits for.
    pub ui_recording_finishing: Vec<std::thread::JoinHandle<()>>,
    /// Grace period of the attach in flight, during which the previous session's picture stays on
    /// screen instead of the Connecting scene.
    pub connect_hold: Option<ConnectHold>,
    /// Last box the scratchpad's panes tiled inside, in root coordinates. Compared each frame for
    /// the same reason as [`Self::last_content_viewport`]: the dropdown's box moves while it slides,
    /// and a pane transition chasing it would settle on its own curve instead. `None` while the
    /// dropdown is off screen, so its next appearance counts as a move.
    pub last_scratch_rect: Cell<Option<Rect>>,
    /// Clock text the workbar last actually rendered. The clock ticks every second, but the default
    /// `clock_format` has minute resolution, so this lets the tick skip the ~59 of 60 frames that
    /// would redraw an identical string. Recorded by the view (rather than reformatted in the
    /// handler) so the comparison is against what is really on screen, with no sampling skew.
    pub last_clock_text: RefCell<Option<String>>,
    /// Where the once-a-second ticks read the wall clock's phase from; see
    /// [`crate::app::WallAnchor`].
    pub wall_anchor: Cell<Option<crate::app::WallAnchor>>,
    /// The recording dot's off half of its blink, at the calm rate: flipped once per full urgent
    /// cycle of the tick chain. Alert borders, tints and tabs read registry pulses instead.
    pub alert_pulse_calm_phase: bool,
    /// Whether a delayed tick is queued to scroll the Scrollable strip under a pane dragged to its
    /// edge.
    pub drag_edge_scroll_armed: bool,
    /// Whether one delayed alert-pulse tick is already queued.
    pub alert_pulse_armed: bool,
    /// Where the chain's beat is anchored, on the runtime clock ([`Context::elapsed`]): the instant
    /// it armed, less any re-anchoring for a changed half period. Turn `n` falls due at
    /// `alert_pulse_armed_at + n * alert_pulse_half`, so the phase is a function of the clock and
    /// never of how promptly earlier ticks were handled.
    ///
    /// [`Context::elapsed`]: tui_lipan::Context::elapsed
    pub alert_pulse_armed_at: std::time::Duration,
    /// The half period the chain's deadlines are laid out on.
    pub alert_pulse_half: std::time::Duration,
    /// How many half periods have passed since [`Self::alert_pulse_armed_at`], as of the latest
    /// tick. The phases follow from it.
    pub alert_pulse_turns: u32,
    /// `(source_pane, target_pane)` for a modifier-hovered agent handle or request id link.
    /// While set, `target_pane` breathes via the shared alert-pulse machinery.
    pub link_hover_pane: Option<(PaneId, PaneId)>,
    /// Shared custom terminal link patterns (agent handles and request ids), cloned cheaply into
    /// each pane's `Terminal` widget.
    pub pane_link_patterns: Vec<tui_lipan::TerminalLinkPattern>,
    /// How far the sidebar has slid in: `0.0` fully retracted, `1.0` fully deployed. Recorded by the
    /// view each frame, because the transition driving it lives there.
    ///
    /// Layout reads this rather than [`Self::sidebar_shown`], so the columns the sidebar reserves
    /// grow and shrink with the animation and the pane column is genuinely resized to make room -
    /// the same way the tile beside a spawning pane is. Seeded from the config so a `State` that has
    /// never been rendered reports settled geometry.
    pub sidebar_slide: Cell<f32>,
    pub sidebar: SidebarState,
    pub workbar: WorkbarState,
    pub show_palette: bool,
    pub command_palette_query: CommandPaletteQuery,
    /// A detached extension command selected from Commands may immediately open `rozi pick`.
    /// Keep Commands visible until that picker arrives, or until the command finishes without one.
    pub command_palette_handoff: Option<CommandPaletteHandoff>,
    pub command_palette_handoff_epoch: u64,
    /// The Keybindings overlay, present while it is open.
    pub keybindings: Option<KeybindingsState>,
    pub sidebar_manager: Option<SidebarManagerState>,
    /// A sidebar tab's settings picker, opened from Sidebar tabs or the command palette.
    pub tab_settings: Option<TabSettingsState>,
    pub show_settings: bool,
    /// When the zoom keys last changed the font size, until that size is saved.
    pub font_size_unsaved: Option<std::time::Instant>,
    /// The font size this window shows in place of the configured one while its editor is open.
    pub font_size_preview: Option<f32>,
    /// When the font size editor last changed, while its preview waits for more changes.
    pub font_size_preview_due: Option<std::time::Instant>,
    /// Highlighted settings row. Drives the choice card and
    /// `initial_selected_item_index` while the overlay is open.
    pub settings_selected: Option<SettingsAction>,
    pub settings_navigation: SettingsNavigation,
    pub settings_choice: Option<SettingsChoiceEditor>,
    pub(crate) desktop_font_families: Option<std::rc::Rc<dyn Fn() -> Vec<String>>>,
    /// Workspace a secondary desktop window should show once its session attaches, and the pane
    /// to focus there; `None` opens a new one.
    pub(crate) pending_initial_window_target: Option<(usize, Option<PaneId>)>,
    pub do_not_disturb: bool,
    pub(crate) sound_cues: HashMap<crate::platform::sound::Cue, std::time::Instant>,
    pub settings_number_editor: Option<SettingsNumberEditor>,
    pub show_theme_picker: bool,
    pub theme_picker_preview: Option<ThemePickerPreview>,
    /// The theme picker's highlighted row, index into the choices for this slot. Drives the palette's
    /// `initial_selected_item_index` so filtering preserves the user's selection (or falls to the
    /// first match) instead of snapping back to the active theme. `None` when the picker is closed.
    pub theme_picker_selected: Option<usize>,
    /// Which theme config key the open picker writes. Active writes `[theme].name`.
    pub theme_picker_slot: ThemePairSlot,
    pub show_layout_picker: bool,
    pub layout_picker: Option<LayoutPickerState>,
    pub show_pick: bool,
    pub pick: Option<PickState>,
    pub extensions: Option<ExtensionsState>,
    /// The extension installation in flight. It lives outside the manager because the install
    /// commits to disk whether or not the manager or the dialog that started it is still open, and
    /// a reopened manager must not start a second one.
    pub extension_install: Option<ExtensionInstall>,
    /// The extension update run in flight. Same reason as [`Self::extension_install`]: closing
    /// the picker must not forget a worker that is still replacing installations.
    pub extension_update: Option<ExtensionUpdateRun>,
    pub next_pick_id: u64,
    pub theme: Theme,
    /// Last theme that resolved successfully, before backdrop policy overwrote its backdrop.
    /// A later backdrop or host-color update reapplies policy to this when the file no longer parses.
    pub(crate) theme_source: Theme,
    pub theme_watcher: Option<ThemeWatcher>,
    /// Global search-scan generation; never reset when the search overlay closes.
    pub search_scan_epoch: u64,
    /// Epoch of the one cooperative search chunk currently queued in the runtime.
    pub search_scan_scheduled_epoch: Option<u64>,
    pub search: Option<ScrollbackSearchState>,
    pub rename: Option<PaneRenameState>,
    pub context_menu: Option<ContextMenuState>,
    pub launcher_picker: Option<LauncherPicker>,
    pub launcher_editor: Option<LauncherEditor>,
    /// The Spatial canvas cell a menu entry opens its pane at. Set only while the entry runs.
    pub(crate) spatial_spawn_at: Option<(i32, i32)>,
    pub rename_session: Option<SessionRenameState>,
    pub save_profile_prompt: Option<SaveProfileState>,
    pub show_profile_picker: bool,
    pub profile_picker: Option<ProfilePickerState>,
    pub worktree_picker: Option<WorktreePickerState>,
    pub(crate) git_diff: Option<git_diff::GitDiff>,
    pub(crate) next_git_diff_request: u64,
    /// Started creates, removals, and unlocks, oldest first. Only the front one has been sent to
    /// its host; the rest wait their turn.
    pub worktree_operations: std::collections::VecDeque<WorktreeOperation>,
    pub(crate) worktree_warnings: HashMap<String, WorktreeRemovalWarning>,
    pub worktree_lists: WorktreeListCache,
    pub worktree_statuses: WorktreeStatusCache,
    pub next_worktree_request_id: u64,
    pub worktree_tick_armed: bool,
    pub show_session_picker: bool,
    pub session_picker: Option<SessionPickerState>,
    pub ports_overlay: Option<PortsOverlayState>,
    pub agent_peers_overlay: Option<AgentPeersOverlayState>,
    /// The global Agents view, listing every agent this client knows about across every machine it
    /// is connected to. Holds no rows of its own: they are a pure projection of live pane state and
    /// the host monitors' latest snapshots, rebuilt each frame so a poll cannot leave it stale.
    pub agent_picker: Option<AgentPickerState>,
    /// The tab grouping survives closing the picker and switching sessions.
    pub(crate) agent_picker_filter: AgentPickerFilter,
    pub(crate) agent_picker_filter_changed: bool,
    pub(crate) linked: LinkedWorkspace,
    pub(crate) pane_preview: Option<PanePreview>,
    /// The requests between the session's agents, as a list or one chain's diagram.
    pub agent_conversations: Option<AgentConversationsState>,
    /// Latest metadata from running local session servers. The current session's live panes win
    /// over their copy here; `None` means no successful local sweep has arrived.
    pub local_agent_snapshot: Option<crate::session::discovery::LocalAgentSnapshot>,
    /// The pull requests of the checkouts agents work in, while a view that shows them is open.
    pub agent_pull_requests: AgentPullRequests,
    /// Which finished agent runs this client has looked at, for every agent it knows about.
    pub agent_attention: AgentAttention,
    /// Rows programs publish to stream tabs, by tab and producer.
    pub sidebar_streams: SidebarStreams,
    pub menu_streams: MenuStreams,
    /// The pane the Agents view aimed at, waiting for the session that owns it to arrive.
    pub pending_agent_jump: Option<PendingAgentJump>,
    /// Live remote-host monitors, caches, and discovery. Overlay pickers stay on this struct.
    pub remote: RemoteRuntimeState,
    /// Client-global SSH port forwards, independent of session attachments.
    pub ports: PortForwardRuntimeState,
    pub collaboration: Option<CollaborationState>,
    pub sharing: Option<SharingState>,
    pub(crate) transfer: Option<TransferPicker>,
    pub(crate) saved_picker: Option<SavedPicker>,
    pub(crate) phone_pairing: Option<PhonePairing>,
    /// Raised when an attach lands on a session another client is actively controlling, so
    /// following is something the user chooses rather than something that happens to them.
    pub follow_prompt: Option<FollowPromptState>,
    /// An OpenSSH password, passphrase, or host-key question, answered in the UI rather than on
    /// the terminal it would otherwise write over. See [`crate::session::remote::askpass`].
    pub askpass: Option<AskpassState>,
    /// Outlives the modal, because reading the next prompt needs to know what became of the last.
    pub askpass_history: AskpassHistory,
    /// What the user agreed to in a dialog, while its card is up. An SSH prompt covers it.
    pub task_card: Option<TaskCard>,
    /// Where the open nested dialog was raised from, so cancelling or finishing it returns there
    /// rather than to the focused pane. Assigned by every child-dialog opener (to `None` when the
    /// child was raised standalone, which is what keeps it from going stale) and consumed by
    /// [`crate::ops::overlay_return::restore`].
    pub overlay_return: Option<OverlayOrigin>,
    /// Toasts still young enough to be de-duplicated against, keyed by the slot they occupy.
    /// Pruned on every notification, so it holds only what was raised in the last few seconds.
    pub(crate) replaceable_toasts:
        HashMap<crate::pane::pty_events::ToastKey, crate::pane::pty_events::TrackedToast>,
    /// The toast Rozi pushed last. Toasts stack newest at the bottom, so only this one can be
    /// replaced without the replacement landing somewhere else.
    pub(crate) newest_toast: Option<tui_lipan::OverlayId>,
    /// Incremented each time the session picker opens; tags the off-thread auto-refresh watcher so
    /// stale ticks from a previous opening (or after close) are ignored.
    pub session_picker_epoch: u64,
    pub profile_picker_epoch: u64,
    pub agent_peers_overlay_epoch: u64,
    pub copy_mode: Option<CopyModeState>,
    /// Shift currently gives desktop drags to text selection instead of the pane program.
    pub(crate) shift_select: bool,
    /// True after a keyboard `Swap` chord (`prefix + Shift+h/j/k/l` or `Shift+arrows`) while the
    /// user keeps Shift held to repeat moves/swaps without re-pressing the prefix. Cleared when
    /// Shift is released (`on_modifiers_changed`) or on any non-move key / mode change.
    pub(crate) shift_move_repeat: bool,
    /// Pane whose historical viewport is retained until range-based copy feedback finishes.
    pub copy_feedback_target: Option<(AttachmentId, PaneId)>,
    pub copy_feedback_epoch: u64,
    pub hint_mode: Option<HintModeState>,
    /// Set when a pointer press was consumed to dismiss hint mode, so the release that completes
    /// that same click is consumed too. Without it the release reaches the pane under the pointer,
    /// which forwards it to the child and - with focus-follows-mouse on - hands that pane the focus
    /// the press was denied. Cleared by the next pane pointer report, which is that release.
    pub consumed_pointer_click: bool,
    /// The last existence check for a path under a link-activating pointer.
    pub(crate) path_links: crate::ops::links::PathLinkCache,
    /// Pane-tree content for the client-local scratch overlay. It deliberately reuses `Workspace`
    /// internally while remaining outside every attachment, profile, and shared-layout commit.
    pub scratch: Workspace,
    /// Private PTY host shared by every scratch pane owned by this UI client. It is deliberately
    /// independent of `attachment` and `background`, so changing sessions cannot drop it.
    pub(crate) scratch_runtime: Option<crate::scratchpad::runtime::ScratchRuntime>,
    pub(crate) next_scratch_pane_id: PaneId,
    /// Generations for client-local panes (scratch and popup), drawn from one counter for the
    /// whole client. Their open and close timers are not fenced by a session's epoch, so a pane
    /// identity must never come round again in another session.
    pub(crate) next_local_pty_generation: u64,
    pub scratch_visible: bool,
    /// The desktop window this client draws when it owns workspaces of its session apart from the
    /// main view: a pane torn off into its own window. `None` for the main window and terminals.
    pub desktop_window: Option<crate::layout::shared::WindowToken>,
    /// Keep the unique initial title until the compositor has identified this tear-off.
    pub(crate) placing_window: bool,
    /// Whether this desktop window has put its workbar away while it holds one workspace with one
    /// pane; see [`State::sync_window_workbar`].
    pub(crate) window_workbar_hidden: bool,
    /// Whether this desktop window has shown a pane yet; one that has and shows none now closes.
    pub(crate) window_showed_panes: bool,
    /// Focus to restore when the scratchpad is hidden again.
    pub scratch_return_focus: Option<PaneId>,
    /// Runtime height override for the scratchpad as a fraction of the tile height, set by
    /// dragging its top edge. `None` falls back to `config.scratchpad.height`.
    pub scratch_height: Option<f32>,
    /// Height fraction captured at the start of a scratchpad top-edge resize drag, so each drag
    /// move recomputes from the origin (drift-free) rather than accumulating deltas.
    pub scratch_resize_start: Option<f32>,
    pub popup: Option<Pane>,
    pub popup_return_focus: Option<PaneId>,
    pub control_socket_path: Option<PathBuf>,
    /// Whether this client is allowed to contact the public release host. Set once from
    /// [`crate::AppRoot`] and never from the config file: `[updates] check` may turn checking off
    /// in a client that is allowed to check, but no config edit can turn it on in an integration
    /// app that must stay off the network.
    pub update_checks_allowed: bool,
    /// Whether a release check tick is pending. Turning checks off ends the loop at its next tick,
    /// so turning them back on arms a new tick only once that one has gone.
    pub(crate) update_check_armed: bool,
    /// The newest release a check found, kept for the rest of this client's life so **Update rozi**
    /// stays in Commands after its toast is gone.
    pub(crate) available_update: Option<crate::ops::update_check::AvailableUpdate>,
    /// Set once **Update rozi** has run for [`Self::available_update`]. The popup shows how that
    /// went, and this process keeps running the old build either way, so offering the same update
    /// again would only repeat it.
    pub(crate) update_started: bool,
    /// The releases whose notes this build carries, which **What's new** shows. `None` for a build
    /// made outside the release workflow.
    pub(crate) release_notes: Option<crate::ops::release_notes::WhatsNew>,
    /// The release **What's new** shows, as an index into [`Self::release_notes`], newest first.
    pub(crate) release_notes_tab: usize,
    /// The startup decision to show [`Self::release_notes`] once, as soon as nothing else holds the
    /// screen. Cleared when it fires.
    pub(crate) release_notes_due: bool,
    pub(crate) show_release_notes: bool,
    /// Keep startup pickers out of the overlay stack until automatic release notes close.
    pub(crate) defer_startup_picker: bool,
    /// The startup decision to welcome a first install once a session is on screen. Cleared when
    /// it fires.
    pub(crate) welcome_due: bool,
    /// Active welcome / interactive tutorial session, across both its modal steps and the floating
    /// live-practice coach HUD.
    pub tutorial: Option<TutorialState>,
    /// Virtual 3-pane workspace rendered behind Quick setup (and Theme picker opened from it) so
    /// theme, border, titlebar, nerd-icon, and workbar changes are visible across real split seams
    /// without spawning extra PTYs.
    pub tutorial_preview: Option<Workspace>,
    /// This client was told the usage count notice is due. It claims and shows the notice once a
    /// session is on screen and no dialog covers it, unless another client showed it first. Cleared
    /// when it fires.
    pub(crate) usage_count_notice_due: bool,
    /// Agents whose extension this install has not suggested yet, by definition id. One leaves the
    /// list when its suggestion fires.
    pub(crate) agent_extension_hints_due: Vec<&'static str>,
    /// Replacing this client with another build: the dialog planning it, and the restore a
    /// relaunched client works through.
    pub relaunch: RelaunchState,
    /// **Update rozi** while it runs, and its card.
    pub self_update: SelfUpdateState,
    pub event_hub: crate::events::EventHub,
    pub session_notification_cursors: HashMap<crate::session::protocol::SessionInstanceId, u64>,
    /// Open `publish` streams, keyed by the pane whose program opened one.
    ///
    /// Held so a sidebar click can ask that program to bring a row on screen. Dropping the sender
    /// closes the stream, which is also how a pane's rows are withdrawn. Each value carries a
    /// generation id so a replaced publisher's late rows/close cannot affect its successor. Keyed by
    /// session, pane, and [`PublisherIdentity::id`]: a pane may have several publishers, each owning
    /// its rows, and the same pane id in another session is another pane.
    pub publish_streams: std::collections::HashMap<PublishStreamKey, PublishStreamState>,
    /// Long-lived event subscriptions owned by extension generations.
    pub(crate) terminal_presentation_subscription:
        Option<tui_lipan::TerminalPresentationSubscription>,
    pub extension_subscriptions: HashMap<u64, ExtensionSubscriptionState>,
    /// Palette visibility extensions chose for their own commands, keyed by public command ID.
    /// See [`crate::ops::command_visibility`].
    pub command_visibility: HashMap<String, crate::ops::command_visibility::Choice>,
    pub services: ServicesState,
    /// The client's connection to the current session (client handle, identity, shared-layout
    /// lease, spawn/replay buffers, and its window-manager state). Reached through [`Self::current`]
    /// / [`Self::current_mut`].
    pub attachment: Attachment,
    /// Attachments retained in the background after switching away from them: their session client
    /// stays attached and their screens stay live (server output routes to them by epoch), so
    /// switching back is instant. Keyed by [`Attachment::epoch`]. Empty until a switch parks one.
    pub background: HashMap<AttachmentId, Attachment>,
    jump_history: navigation::JumpHistory,
    /// The attachment a launcher-state client would hand to the session it starts: the panes a
    /// launch had prepared (the initial shell, or a restored profile/autosave layout) before the
    /// startup picker took the foreground. Taken by the first "start a shell" that follows, so
    /// choosing it after dismissing the picker still lands on the layout the launch intended.
    /// `None` once consumed, and for a launcher reached by killing a session rather than at launch.
    pub launcher_seed: Option<Attachment>,
    /// The host the launcher is *scoped to*: which machine "start a shell here" means, and what the
    /// `REMOTE · <host>` badge names while nothing is attached.
    ///
    /// A launcher scope is not a connection. `rozi --remote workbox` with `startup = "picker"`
    /// lands here — scoped to `workbox`, holding no SSH link and having created no session — and so
    /// does opening a host in Sessions from a sessionless client. Only meaningful while
    /// [`State::is_launcher`]; every attach overwrites it with that session's own host, so killing
    /// a session leaves the user in the scope they were working in.
    pub launcher_scope: Option<crate::session::remote::RemoteTarget>,
    /// PTY action waiting for an ephemeral session attach (open-config, user `run`/`popup`,
    /// scratchpad, control `new-pane`). Cleared on attach success or failure.
    pub pending_session_action: Option<PendingSessionAction>,
    /// Control-socket reply held while [`Self::pending_session_action`] waits for attach, so
    /// `new-pane` / `popup` can answer with the real pane id after the session is up.
    pub pending_control_reply: Option<std::sync::mpsc::Sender<crate::control::ControlResponse>>,
    /// `capture-ui` requests waiting for the next painted frame, which one snapshot callback
    /// answers together. `None`, or already served, when no request is waiting.
    pub(crate) pending_ui_capture:
        Option<std::rc::Rc<std::cell::RefCell<crate::ops::control::UiCaptureBatch>>>,
    /// Acknowledged integration reports awaiting the owning session server's decision.
    pub pending_agent_report_replies: HashMap<u64, PendingAgentReportReply>,
    pub next_agent_report_request_id: u64,
    /// Non-waiting `send-mouse` requests awaiting the owning session server's answer.
    pub pending_send_mouse_replies: HashMap<u64, PendingAgentReportReply>,
    pub next_send_mouse_request_id: u64,
    /// Control requests forwarded to a session server over its attachment, awaiting its answer.
    /// Keyed by the request id the server echoes back.
    pub pending_attached_controls: HashMap<u64, PendingAttachedControl>,
    pub next_attached_control_request_id: u64,
    /// Start/Stop toggles awaiting the runtime flag or Stop completion, by attachment and pane.
    pub pending_recording_toggles: HashMap<(u64, PaneId), bool>,
    /// Control-socket `new-pane` replies held until the pane's PTY actually reports ready, so the
    /// answer states readiness instead of mere acceptance. Keyed by
    /// `(epoch, local, pane id, generation)` so a client-local pane and a shared pane that share a
    /// numeric id cannot steal each other's reply. The epoch keeps a parked attachment's spawn from
    /// colliding with a fresh one that restarts pane ids and generations from the same counters.
    /// Entries are resolved by the spawn result or by [`crate::Msg::SpawnReplyDeadline`], whichever
    /// lands first.
    pub pending_spawn_replies:
        HashMap<(u64, bool, PaneId, u64), std::sync::mpsc::Sender<crate::control::ControlResponse>>,
    /// Control-socket input (`send-text` / `send-keys`) accepted for a pane whose PTY is still
    /// starting, flushed as type-ahead once it is ready. Keyed by `(local, pane id, generation)` so
    /// a client-local pane and a shared pane that share a numeric id cannot steal each other's
    /// queued input. Matches [`crate::state::Attachment::pending_replay_inputs`] for the shared
    /// namespace, which it always flushes behind so a restored pane runs its own command first.
    pub pending_control_input: HashMap<(bool, PaneId, u64), Vec<u8>>,
    /// Pane waits holding a control reply until a pane's screen shows some text or settles (see
    /// [`crate::ops::capture_wait`]).
    pub(crate) capture_waits: crate::ops::capture_wait::UiCaptureWaits,
    /// A destructive action armed by its first press; the second press only fires while the arm
    /// time is within [`crate::ops::confirm::CONFIRM_WINDOW`].
    pub pending_destructive: Option<PendingDestructiveConfirmation>,
    /// Identifies the currently armed confirmation, whichever surface armed it. Advanced by every
    /// arming, so the expiry scheduled for one arming can recognize that a later one replaced it and
    /// leave that one alone. See [`crate::ops::confirm`].
    pub confirm_epoch: u64,
    /// Source of [`Attachment::parked_seq`] stamps, counting parkings so background attachments can
    /// be ordered by how recently they were used.
    next_parked_seq: u64,
    /// Set whenever something `crate::commands::sync` needs to see (shortcuts, dynamic labels,
    /// or the `commands_active` gate) may have changed. Checked once per message at the tail of
    /// `update::handle_msg` rather than resyncing unconditionally, since high-frequency messages
    /// (PTY output, keystrokes forwarded to a pane) never affect it.
    pub commands_dirty: bool,
    /// The `crate::commands::commands_active` value the registry was last built with.
    ///
    /// The dirty flag is set by hand in dozens of places, and an overlay that forgets leaves every
    /// chord live over it - the leader prefix included, which is how a picker ends up entering
    /// PREFIX mode. Recording what the registry actually believes lets the gate correct itself
    /// whichever overlay opened, including one written after this.
    pub commands_gate: bool,
    /// Whether the registry allows directional move and swap shortcuts to repeat.
    pub(crate) commands_float_movement: bool,
    pub(crate) commands_spatial: bool,
    /// Whether the registry was built while the focused pane showed its alternate screen, when
    /// the scrollback keys belong to the program.
    pub(crate) commands_alternate_screen: bool,
    pub(crate) blocked_shortcuts: Option<BlockedShortcuts>,
}

pub struct PendingAgentReportReply {
    /// `None` identifies the process-wide scratch runtime, whose inbound frames are deliberately
    /// retagged with whichever attachment epoch is current when they are drained.
    pub origin_epoch: Option<u64>,
    pub reply: std::sync::mpsc::Sender<crate::control::ControlResponse>,
}

/// A control request a session server is answering for this UI.
pub struct PendingAttachedControl {
    /// The attachment the request went out on. An answer arriving on any other is not this one's.
    pub epoch: u64,
    pub reply: AttachedReply,
    /// The control-socket caller to watch, for a request that ends with it.
    pub caller: Option<u64>,
}

/// Who is waiting on a request forwarded to a session server.
pub enum AttachedReply {
    /// A control-socket caller.
    Control(std::sync::mpsc::Sender<crate::control::ControlResponse>),
    /// Replace the set of linked panes only if it still shows the requested base.
    LoadLinks {
        reply: std::sync::mpsc::Sender<crate::control::ControlResponse>,
        workspace: usize,
        before: Vec<crate::control::LinkedPaneRef>,
    },
    /// One of this UI's own recording commands, answered on screen.
    Action(RecordingAction),
    /// A deployed action run from the palette, answered on screen.
    PaletteAction(String),
    /// A sharing-picker request, answered into the open Sharing picker.
    Sharing(SharingRequestKind),
    Transfer {
        session: String,
        follow: bool,
    },
    /// The text of an agent request, by id and requested version, for the Agent conversations view.
    AgentRequestText {
        id: String,
        updated_at: u64,
    },
    /// The session server's retained agent request summaries, for the Agent conversations view.
    AgentRequestsHistory,
    /// The agents the session's host can start, for the menu and picker.
    LaunchableAgents,
}

/// The default single-pane attachment a fresh launch, a fresh ephemeral session, or a killed
/// session hops onto. Its one pane inherits the launch directory so the shell starts where rozi
/// was invoked. Factored out so every "start a blank session" path builds the same thing without
/// rebuilding the whole [`State`].
pub fn fresh_default_attachment(config: &Config) -> Attachment {
    let mut workspaces: Vec<Workspace> = (0..WORKSPACE_COUNT).map(Workspace::new).collect();
    for workspace in &mut workspaces {
        workspace.layout_kind = config.layout.default;
    }
    let initial_id = 1;
    let initial_rect = FloatRect {
        x: 4.0,
        y: 3.0,
        w: 80.0,
        h: 24.0,
    };
    let mut initial_pane = Pane::new(initial_id, config.scrollback, initial_rect);
    // Launch the first pane in the directory rozi was started from; without this it spawns with
    // no cwd and the PTY falls back to the shell's home directory.
    initial_pane.identity.cwd = config.cwd.clone();
    workspaces[0].panes.push(initial_pane);
    workspaces[0].ensure_places(None, (initial_rect.w as u16, initial_rect.h as u16));
    append_tiled_window(&mut workspaces[0], initial_id);
    workspaces[0].focused_pane = Some(initial_id);

    let mut attachment = Attachment::new();
    attachment.workspaces = workspaces;
    attachment.focused_pane = Some(initial_id);
    attachment.next_pane_id = initial_id + 1;
    attachment
}

impl State {
    /// How long to wait before the next release check, or `None` when this client must not check.
    ///
    /// The single gate both the startup check and every re-check ask, so an integration app or a
    /// user who set `[updates] check = false` cannot be talked onto the network by a stray tick.
    pub(crate) fn update_check_interval(&self) -> Option<std::time::Duration> {
        (self.update_checks_allowed && self.config.updates.check)
            .then(|| self.config.updates.interval())
    }

    /// The interval to arm a release check tick with, when checks are on and no tick is pending.
    /// Marks the loop armed, so the caller must schedule the tick.
    pub(crate) fn arm_update_check(&mut self) -> Option<std::time::Duration> {
        if self.update_check_armed {
            return None;
        }
        let interval = self.update_check_interval()?;
        self.update_check_armed = true;
        Some(interval)
    }

    /// Whether this client's release checks also take part in the anonymous weekly usage count.
    /// Asked on every check, so a config reload takes effect at the next one.
    pub(crate) fn usage_count_enabled(&self) -> bool {
        self.update_check_interval().is_some() && self.config.updates.count_usage
    }

    pub(crate) fn begin_pane_event(&mut self, animation: GeometryAnimation) {
        self.animation = animation;
        if matches!(
            animation,
            GeometryAnimation::Spawn | GeometryAnimation::Close
        ) {
            // The tiles rearranging around the pane move on `geometry_ms` in both directions - a
            // Scale close is a short pop the fade rides on, not motion the neighbours have to keep
            // step with. Captured here so a reload mid-transition cannot retime them either.
            self.pane_event_animation = Some(crate::layout::anim::PaneEventAnimationSnapshot {
                duration: self.config.animations.geometry_duration,
                kind: self
                    .config
                    .animations
                    .selected_animation(animation == GeometryAnimation::Close)
                    .kind,
            });
        }
    }

    /// Effective frame rate of this client, independent of live config reloads.
    pub fn runtime_frame_rate(&self) -> u16 {
        self.runtime_frame_rate
    }

    pub fn new(mut config: Config, theme: Theme) -> Self {
        let (extension_generations, retired) =
            crate::config::reconcile_generations(None, &mut config, &HashMap::new());
        debug_assert!(retired.is_empty());
        let sidebar = SidebarState::new(&config.sidebar);
        let attachment = fresh_default_attachment(&config);

        Self {
            runtime_frame_rate: config.frame_rate,
            config,
            extension_generations,
            extension_workers: WorkerRegistry::default(),
            extension_runtime: ExtensionRuntimeState::default(),
            window_focused: true,
            focus_reported: false,
            last_look: None,
            last_act: std::rc::Rc::new(std::cell::Cell::new(std::time::Instant::now())),
            runtime_epoch: 0,
            session_view_revision: 0,
            next_attachment_id: 1,
            #[cfg(all(unix, feature = "native-pane"))]
            native_panes: Default::default(),
            command_link: None,
            mode: Mode::Normal,
            moving_pane: None,
            resizing_pane: None,
            split_drag: None,
            drag_and_drop: DragAndDropState::default(),
            predictive_echo: crate::pane::predictive_echo::PredictiveEcho::default(),
            animation: GeometryAnimation::None,
            pane_event_animation: None,
            pane_canvas_epoch: 0,
            last_viewport: Cell::new(None),
            last_content_viewport: Cell::new(None),
            workspace_slide: None,
            workspace_shown: Cell::new(None),
            dim_targets: Cell::new((false, false)),
            session_dim_layer: Cell::new((None, crate::layout::anim::FadeStage::Running)),
            session_layer_key: Cell::new((0, 0)),
            session_reveal_seen: Cell::new(None),
            session_reveal_started: Cell::new(None),
            pinned_when_drawn: RefCell::default(),
            dialog_dim_snapshot: Cell::new(None),
            scratch_dim_snapshot: Cell::new(None),
            session_view_changed: Cell::new(false),
            screenshot: ScreenshotState::default(),
            recording_mark: None,
            recording_mark_blink: RecordingMarkBlink::default(),
            agent_handoff: AgentHandoff::default(),
            ui_recording: None,
            next_ui_recording: 0,
            ui_recording_finishing: Vec::new(),
            connect_hold: None,
            last_scratch_rect: Cell::new(None),
            last_clock_text: RefCell::new(None),
            wall_anchor: Cell::new(None),
            alert_pulse_calm_phase: false,
            drag_edge_scroll_armed: false,
            alert_pulse_armed: false,
            alert_pulse_armed_at: std::time::Duration::ZERO,
            alert_pulse_half: std::time::Duration::ZERO,
            alert_pulse_turns: 0,
            link_hover_pane: None,
            pane_link_patterns: crate::ops::links::agent_link_patterns(),
            sidebar_slide: Cell::new(if sidebar.shown[0] { 1.0 } else { 0.0 }),
            sidebar,
            workbar: WorkbarState::default(),
            show_palette: false,
            command_palette_query: CommandPaletteQuery::Empty,
            command_palette_handoff: None,
            command_palette_handoff_epoch: 0,
            keybindings: None,
            sidebar_manager: None,
            tab_settings: None,
            show_settings: false,
            font_size_unsaved: None,
            font_size_preview: None,
            font_size_preview_due: None,
            settings_selected: None,
            settings_navigation: SettingsNavigation::default(),
            settings_choice: None,
            desktop_font_families: None,
            pending_initial_window_target: None,
            window_workbar_hidden: false,
            window_showed_panes: false,
            do_not_disturb: false,
            sound_cues: HashMap::new(),
            settings_number_editor: None,
            show_theme_picker: false,
            theme_picker_preview: None,
            theme_picker_selected: None,
            theme_picker_slot: ThemePairSlot::Active,
            show_layout_picker: false,
            layout_picker: None,
            show_pick: false,
            pick: None,
            extensions: None,
            extension_install: None,
            extension_update: None,
            next_pick_id: 1,
            theme_source: theme.clone(),
            theme,
            theme_watcher: None,
            search_scan_epoch: 0,
            search_scan_scheduled_epoch: None,
            search: None,
            rename: None,
            context_menu: None,
            launcher_picker: None,
            launcher_editor: None,
            spatial_spawn_at: None,
            rename_session: None,
            save_profile_prompt: None,
            show_profile_picker: false,
            profile_picker: None,
            worktree_picker: None,
            git_diff: None,
            next_git_diff_request: 0,
            worktree_operations: std::collections::VecDeque::new(),
            worktree_warnings: HashMap::new(),
            worktree_lists: WorktreeListCache::default(),
            worktree_statuses: WorktreeStatusCache::default(),
            next_worktree_request_id: 1,
            worktree_tick_armed: false,
            show_session_picker: false,
            session_picker: None,
            agent_picker: None,
            agent_picker_filter: AgentPickerFilter::default(),
            agent_picker_filter_changed: false,
            linked: LinkedWorkspace::default(),
            pane_preview: None,
            agent_conversations: None,
            local_agent_snapshot: None,
            agent_pull_requests: AgentPullRequests::default(),
            agent_attention: AgentAttention::default(),
            sidebar_streams: SidebarStreams::default(),
            menu_streams: MenuStreams::default(),
            pending_agent_jump: None,
            remote: RemoteRuntimeState::default(),
            ports: PortForwardRuntimeState::default(),
            ports_overlay: None,
            agent_peers_overlay: None,
            collaboration: None,
            sharing: None,
            transfer: None,
            saved_picker: None,
            phone_pairing: None,
            follow_prompt: None,
            askpass: None,
            askpass_history: AskpassHistory::default(),
            task_card: None,
            overlay_return: None,
            replaceable_toasts: HashMap::new(),
            newest_toast: None,
            session_picker_epoch: 0,
            profile_picker_epoch: 0,
            agent_peers_overlay_epoch: 0,
            copy_mode: None,
            shift_select: false,
            shift_move_repeat: false,
            copy_feedback_target: None,
            copy_feedback_epoch: 0,
            hint_mode: None,
            consumed_pointer_click: false,
            path_links: Default::default(),
            scratch: Workspace::new(0),
            scratch_runtime: None,
            next_scratch_pane_id: 1 << 31,
            next_local_pty_generation: 1,
            scratch_visible: false,
            desktop_window: None,
            placing_window: false,
            scratch_return_focus: None,
            scratch_height: None,
            scratch_resize_start: None,
            popup: None,
            popup_return_focus: None,
            control_socket_path: None,
            update_checks_allowed: false,
            update_check_armed: false,
            available_update: None,
            update_started: false,
            release_notes: None,
            release_notes_tab: 0,
            release_notes_due: false,
            show_release_notes: false,
            defer_startup_picker: false,
            welcome_due: false,
            usage_count_notice_due: false,
            agent_extension_hints_due: Vec::new(),
            tutorial: None,
            tutorial_preview: None,
            relaunch: RelaunchState::default(),
            self_update: SelfUpdateState::default(),
            event_hub: crate::events::EventHub::default(),
            session_notification_cursors: HashMap::new(),
            publish_streams: std::collections::HashMap::new(),
            terminal_presentation_subscription: None,
            extension_subscriptions: HashMap::new(),
            command_visibility: HashMap::new(),
            services: ServicesState::default(),
            attachment,
            background: HashMap::new(),
            jump_history: Default::default(),
            launcher_seed: None,
            launcher_scope: None,
            pending_session_action: None,
            pending_control_reply: None,
            pending_ui_capture: None,
            pending_agent_report_replies: HashMap::new(),
            next_agent_report_request_id: 1,
            pending_send_mouse_replies: HashMap::new(),
            next_send_mouse_request_id: 1,
            pending_attached_controls: HashMap::new(),
            next_attached_control_request_id: 1,
            pending_recording_toggles: HashMap::new(),
            pending_spawn_replies: HashMap::new(),
            pending_control_input: HashMap::new(),
            capture_waits: Default::default(),
            pending_destructive: None,
            confirm_epoch: 0,
            next_parked_seq: 0,
            commands_dirty: false,
            commands_gate: true,
            commands_float_movement: false,
            commands_spatial: false,
            commands_alternate_screen: false,
            blocked_shortcuts: None,
        }
    }

    pub fn from_profile(config: Config, theme: Theme, profile: crate::profiles::Profile) -> Self {
        crate::profiles::restore_state_from_profile(config, theme, profile)
    }

    /// The current session attachment.
    pub fn current(&self) -> &Attachment {
        &self.attachment
    }

    /// The pane currently breathing because the pointer hovers a link to it.
    pub fn hovered_link_target(&self) -> Option<PaneId> {
        self.link_hover_pane.map(|(_, target)| target)
    }

    /// Pane-backed sources for global navigation: the foreground session and connected parked
    /// sessions. Disconnected background panes may be stale, so their host snapshots take over.
    pub(crate) fn navigation_attachments(&self) -> impl Iterator<Item = &Attachment> {
        std::iter::once(self.current()).chain(
            self.background
                .values()
                .filter(|attachment| attachment.connection == ConnectionState::Connected),
        )
    }

    /// Whether the window has focus, or `None` while the host has not told.
    pub(crate) fn known_focus(&self) -> Option<bool> {
        self.focus_reported.then_some(self.window_focused)
    }

    /// Whether this client is currently attending `pane_id` in its active attachment.
    pub fn is_pane_attended(&self, pane_id: PaneId) -> bool {
        self.window_focused && self.focused_pane() == Some(pane_id)
    }

    /// The current session's name, but only while it is a *local* session.
    ///
    /// Local discovery scans this machine's runtime directory and skips this name, so the attached
    /// session is not listed twice — it is re-added from live state, which knows more about it than
    /// a probe does. Session names are per-machine, though: `dev` on a remote host and `dev` here
    /// are unrelated sessions that merely share a spelling. Excluding by bare name while attached to
    /// the remote one would hide the local one, which is a session the user can still switch to.
    pub fn local_current_session_name(&self) -> Option<&str> {
        self.current()
            .remote_target
            .is_none()
            .then(|| self.current().session_name.as_deref())
            .flatten()
    }

    /// Mutable access to the [current attachment](Self::current).
    pub fn current_mut(&mut self) -> &mut Attachment {
        &mut self.attachment
    }

    /// Whether a started worktree operation can still run and report back: the attachment that
    /// started it, foreground or background, still holds the connection its reply arrives on.
    pub fn worktree_operation_reachable(&self, operation: &WorktreeOperation) -> bool {
        self.worktree_operation_attachment(operation)
            .and_then(|attachment| attachment.session_client.as_ref())
            .is_some_and(|client| operation.connection.is(client))
    }

    pub(crate) fn worktree_operation_attachment(
        &self,
        operation: &WorktreeOperation,
    ) -> Option<&Attachment> {
        if operation.epoch == self.runtime_epoch {
            Some(&self.attachment)
        } else {
            self.background.get(&operation.epoch)
        }
    }

    pub(crate) fn worktree_needs_force(
        &self,
        cwd: &str,
        tree: &crate::git::worktrees::WorktreeInfo,
    ) -> bool {
        self.worktree_warnings
            .get(&tree.path)
            .is_some_and(|warning| {
                warning.cwd == cwd
                    && warning.branch == tree.branch
                    && self
                        .current()
                        .session_client
                        .as_ref()
                        .is_some_and(|client| warning.connection.is(client))
            })
    }

    pub(crate) fn refresh_worktree_warnings(
        &mut self,
        cwd: &str,
        trees: &[crate::git::worktrees::WorktreeInfo],
    ) {
        self.worktree_warnings.retain(|path, warning| {
            warning.cwd == cwd
                && trees
                    .iter()
                    .any(|tree| tree.path == *path && tree.branch == warning.branch)
        });
    }

    /// Whether the checkout at `path` on `target` is being removed, or is queued to be.
    pub(crate) fn worktree_removing(
        &self,
        path: &str,
        target: Option<&crate::session::remote::RemoteTarget>,
    ) -> bool {
        self.worktree_operation_on(path, target, false)
    }

    /// Whether a removal or an unlock of the checkout at `path` on `target` is running or queued.
    /// A second one would only fail once the first has finished.
    pub(crate) fn worktree_changing(
        &self,
        path: &str,
        target: Option<&crate::session::remote::RemoteTarget>,
    ) -> bool {
        self.worktree_operation_on(path, target, true)
    }

    fn worktree_operation_on(
        &self,
        path: &str,
        target: Option<&crate::session::remote::RemoteTarget>,
        unlocks: bool,
    ) -> bool {
        self.worktree_operations.iter().any(|operation| {
            let on_path = match &operation.kind {
                WorktreeOperationKind::Remove { path: subject, .. } => subject == path,
                WorktreeOperationKind::Unlock { path: subject } => unlocks && subject == path,
                WorktreeOperationKind::Create { .. } => false,
            };
            on_path
                && self.worktree_operation_reachable(operation)
                && self
                    .worktree_operation_attachment(operation)
                    .is_some_and(|attachment| attachment.remote_target.as_ref() == target)
        })
    }

    pub(crate) fn scratch_client(&self) -> Option<crate::session::client::SessionClient> {
        self.scratch_runtime
            .as_ref()
            .and_then(crate::scratchpad::runtime::ScratchRuntime::client)
    }

    /// Transport owning `pane_id`. Scratch panes use the client runtime; popups and attachment
    /// panes use the active session connection.
    pub(crate) fn pty_client_for_pane(
        &self,
        pane_id: PaneId,
    ) -> Option<crate::session::client::SessionClient> {
        self.pty_client_in_namespace(
            pane_id,
            self.scratch.panes.iter().any(|pane| pane.id == pane_id),
        )
    }

    pub(crate) fn pty_client_in_namespace(
        &self,
        pane_id: PaneId,
        local: bool,
    ) -> Option<crate::session::client::SessionClient> {
        if local && self.popup.as_ref().is_none_or(|pane| pane.id != pane_id) {
            self.scratch_client()
        } else if self.linked.may_be_tile(pane_id)
            && crate::pane::lifecycle::find_pane_in_namespace(self, pane_id, false)
                .is_some_and(|p| p.linked.is_some())
        {
            // A linked tile has no PTY here. Only a launch-checked send can reach its source.
            None
        } else {
            self.current().session_client.clone()
        }
    }

    pub fn popup_is_present(&self) -> bool {
        self.popup.is_some()
    }

    /// The live attachment a server frame at `epoch` belongs to: the current attachment when the
    /// epoch matches [`Self::runtime_epoch`], otherwise a background attachment retained under that
    /// epoch. `None` for a stale epoch (a torn-down attachment).
    pub fn attachment_for_epoch_mut(&mut self, epoch: AttachmentId) -> Option<&mut Attachment> {
        if epoch == self.runtime_epoch {
            Some(&mut self.attachment)
        } else {
            self.background.get_mut(&epoch)
        }
    }

    pub fn attachment_for_epoch(&self, epoch: AttachmentId) -> Option<&Attachment> {
        if epoch == self.runtime_epoch {
            Some(&self.attachment)
        } else {
            self.background.get(&epoch)
        }
    }

    /// Mint an id newer than every current or retained attachment id.
    pub fn mint_attachment_id(&mut self) -> AttachmentId {
        let highest_live = self
            .background
            .keys()
            .copied()
            .chain(std::iter::once(self.runtime_epoch))
            .max()
            .unwrap_or(0);
        let id = self.next_attachment_id.max(highest_live.saturating_add(1));
        self.next_attachment_id = id.saturating_add(1);
        id
    }

    /// The id of a background attachment matching `name` and its resolved remote target, if one is
    /// retained. Used to switch back instantly instead of reconnecting.
    pub fn parked_attachment_id(
        &self,
        name: &str,
        remote_target: Option<&crate::session::remote::RemoteTarget>,
    ) -> Option<AttachmentId> {
        self.background.iter().find_map(|(id, attachment)| {
            (attachment.session_name.as_deref() == Some(name)
                && attachment.remote_target.as_ref() == remote_target)
                .then_some(*id)
        })
    }

    pub fn attachment_by_identity(
        &self,
        name: &str,
        remote_target: Option<&crate::session::remote::RemoteTarget>,
    ) -> Option<&Attachment> {
        std::iter::once(&self.attachment)
            .chain(self.background.values())
            .find(|attachment| {
                attachment.session_name.as_deref() == Some(name)
                    && attachment.remote_target.as_ref() == remote_target
            })
    }

    /// The attachment waiting for the attach attempt `epoch` to land, on screen or in the
    /// background.
    pub(crate) fn attachment_awaiting_mut(&mut self, epoch: u64) -> Option<&mut Attachment> {
        std::iter::once(&mut self.attachment)
            .chain(self.background.values_mut())
            .find(|attachment| {
                attachment
                    .pending_session_attach
                    .as_ref()
                    .is_some_and(|pending| pending.epoch == epoch)
            })
    }

    /// The background attachment whose reconnect is attempt `epoch`.
    pub(crate) fn parked_reconnect(&self, epoch: u64) -> Option<AttachmentId> {
        self.background.iter().find_map(|(id, attachment)| {
            attachment
                .pending_session_attach
                .as_ref()
                .is_some_and(|pending| pending.epoch == epoch && pending.request.is_reconnect())
                .then_some(*id)
        })
    }

    /// Whether to reconnect `attachment` without being asked, now that its host answers: its
    /// connection is down, the host's current list does not say it stopped, and this outage has
    /// not had its try yet.
    ///
    /// Sessions a host never lists, temporary ones and other accounts', count too. Reconnecting
    /// only joins a running server, so it finds out about those without starting anything.
    fn is_due_for_reconnect(&self, attachment: &Attachment) -> bool {
        use crate::session::discovery::DiscoveredSessionStatus as Status;
        let (Some(name), Some(target)) = (
            attachment.session_name.as_deref(),
            attachment.remote_target.as_ref(),
        ) else {
            return false;
        };
        attachment.connection_is_down()
            && !attachment.remote_session_lost
            && attachment.auto_reconnect_at.is_none()
            && self.host_list_is_current(target)
            && !self.remote.live_sessions.iter().any(|row| {
                row.name == name
                    && row.remote_target.as_ref() == Some(target)
                    && matches!(row.status, Status::Restorable | Status::Unreadable)
            })
    }

    /// Whether the session on screen is due for a reconnect nobody asked for. Not after the user
    /// stopped one, until they start the next.
    pub(crate) fn current_is_due_for_reconnect(&self) -> bool {
        !self.attachment.reconnect_stopped && self.is_due_for_reconnect(&self.attachment)
    }

    /// The background sessions on `target` due for a reconnect nobody asked for.
    pub(crate) fn parked_sessions_to_reconnect(
        &self,
        target: &crate::session::remote::RemoteTarget,
    ) -> Vec<AttachmentId> {
        let mut ids: Vec<_> = self
            .background
            .iter()
            .filter(|(_, attachment)| {
                attachment.remote_target.as_ref() == Some(target)
                    && self.is_due_for_reconnect(attachment)
            })
            .map(|(id, _)| *id)
            .collect();
        ids.sort_unstable();
        ids
    }

    /// Move the background attachment `id` to a newly minted id, so nothing its dead connection
    /// still delivers can reach it.
    pub(crate) fn renumber_parked(&mut self, id: AttachmentId) -> Option<AttachmentId> {
        if !self.background.contains_key(&id) {
            return None;
        }
        // Minted while the old id is still taken, so it cannot be handed out again.
        let fresh = self.mint_attachment_id();
        let mut attachment = self.background.remove(&id)?;
        attachment.epoch = fresh;
        self.background.insert(fresh, attachment);
        // An attach under way goes back to this session if it fails.
        if let Some(pending) = self.attachment.pending_session_attach.as_mut()
            && pending.parked_epoch == Some(id)
        {
            pending.parked_epoch = Some(fresh);
        }
        Some(fresh)
    }

    /// Whether the host answered and the sessions listed for it are its latest answer.
    pub(crate) fn host_list_is_current(
        &self,
        target: &crate::session::remote::RemoteTarget,
    ) -> bool {
        // Each list replaces the host's agents and a failed poll drops them, so an entry there
        // means the live rows are current.
        self.host_is_reached(target) && self.remote.agents.contains_key(target)
    }

    /// Whether the last attempt to reach `target` succeeded.
    pub(crate) fn host_is_reached(&self, target: &crate::session::remote::RemoteTarget) -> bool {
        self.remote
            .hosts
            .get(target)
            .is_some_and(|host| matches!(host.probe, HostProbe::Reached))
    }

    /// Mark the sessions held on `target` whose connection is down as lost when the host's own
    /// list no longer has them, and as reconnectable again when it lists them running.
    ///
    /// Does nothing without a current list from the host. Sessions a host never lists, temporary
    /// ones and other accounts', are left alone: their absence says nothing.
    pub(crate) fn settle_lost_sessions(&mut self, target: &crate::session::remote::RemoteTarget) {
        if !self.host_list_is_current(target) {
            return;
        }
        for attachment in std::iter::once(&mut self.attachment).chain(self.background.values_mut())
        {
            let Some(name) = attachment.session_name.as_deref() else {
                continue;
            };
            if attachment.remote_target.as_ref() != Some(target)
                || !attachment.connection_is_down()
                || attachment.is_ephemeral_session()
                || crate::session::naming::is_shared_target(name)
            {
                continue;
            }
            use crate::session::discovery::DiscoveredSessionStatus as Status;
            let listed = self
                .remote
                .live_sessions
                .iter()
                .find(|row| row.name == name && row.remote_target.as_ref() == Some(target));
            match listed.map(|row| &row.status) {
                None => {
                    attachment.remote_session_lost = true;
                    attachment.connection = ConnectionState::Unreachable;
                }
                Some(Status::Restorable | Status::Unreadable) => {}
                Some(_) => attachment.remote_session_lost = false,
            }
        }
    }

    /// Whether the foreground session is already this named target. Overlay actions that would
    /// attach or switch here must stay inert: the footer does not advertise them, and repeating
    /// the same destination is not worth a toast.
    pub fn is_attached_to(
        &self,
        name: &str,
        remote_target: Option<&crate::session::remote::RemoteTarget>,
    ) -> bool {
        let current = self.current();
        current.session_attached
            && current.session_name.as_deref() == Some(name)
            && current.remote_target.as_ref() == remote_target
    }

    /// Park the current attachment into the background under `current_epoch`, installing
    /// `replacement` as the new current attachment. The parked attachment keeps its live session
    /// client and screens; it is only torn down on quit (or when explicitly closed).
    pub fn park_current(&mut self, current_epoch: AttachmentId, replacement: Attachment) {
        let mut parked = std::mem::replace(&mut self.attachment, replacement);
        parked.clear_pending_pane_input();
        parked.epoch = current_epoch;
        parked.parked_seq = self.next_parked_seq();
        self.background.insert(current_epoch, parked);
    }

    /// Bring the background attachment `id` to the foreground, parking the current one under
    /// `current_epoch`. The restored attachment's screens are already live, so the caller only needs
    /// to re-seed the view. Returns the restored attachment's epoch (the new `runtime_epoch`).
    pub fn unpark(
        &mut self,
        id: AttachmentId,
        current_epoch: AttachmentId,
    ) -> Option<AttachmentId> {
        let restored = self.background.remove(&id)?;
        let restored_epoch = restored.epoch;
        let mut parked = std::mem::replace(&mut self.attachment, restored);
        parked.clear_pending_pane_input();
        parked.epoch = current_epoch;
        parked.parked_seq = self.next_parked_seq();
        self.background.insert(current_epoch, parked);
        Some(restored_epoch)
    }

    /// Stamp the background attachments `order` names as parked in that order, the last most
    /// recently. A relaunched client attaches its sessions in an order of its own, then puts their
    /// recency back the way the previous process had it.
    pub fn restamp_parked(&mut self, order: &[AttachmentId]) {
        for epoch in order {
            let seq = self.next_parked_seq();
            if let Some(attachment) = self.background.get_mut(epoch) {
                attachment.parked_seq = seq;
            }
        }
    }

    fn next_parked_seq(&mut self) -> u64 {
        self.next_parked_seq = self.next_parked_seq.wrapping_add(1);
        self.next_parked_seq
    }

    /// Parked sessions worth returning to, most recently used first.
    ///
    /// This is the candidate order for landing the client somewhere when the current session is
    /// taken away rather than left — killed, or its host disconnected. The caller walks the list and
    /// takes the first that still switches, so an unusable candidate falls through to the next
    /// instead of stranding the user.
    ///
    /// Attachments still mid-connect are skipped outright: they have nothing on screen to come back
    /// to, so landing on one trades an empty session for another empty session — which is the whole
    /// complaint about defaulting to a fresh ephemeral. One that is reconnecting kept its panes.
    pub fn parked_by_recency(&self) -> Vec<AttachmentId> {
        let mut candidates: Vec<_> = self
            .background
            .iter()
            .filter(|(_, attachment)| {
                attachment
                    .pending_session_attach
                    .as_ref()
                    .is_none_or(|pending| pending.request.is_reconnect())
            })
            .map(|(id, attachment)| (*id, attachment.parked_seq))
            .collect();
        candidates.sort_by_key(|(_, parked_seq)| std::cmp::Reverse(*parked_seq));
        candidates.into_iter().map(|(id, _)| id).collect()
    }

    /// The session to go back to: the one left most recently that its host still has.
    pub fn previous_session(&self) -> Option<AttachmentId> {
        self.parked_by_recency().into_iter().find(|id| {
            self.background
                .get(id)
                .is_some_and(|attachment| !attachment.remote_session_lost)
        })
    }

    /// Drop queued replay inputs whose spawn can no longer complete (see
    /// [`Attachment::prune_replay_inputs_to_pending_spawns`]).
    pub fn prune_replay_inputs_to_pending_spawns(&mut self) {
        self.current_mut().prune_replay_inputs_to_pending_spawns();
    }

    /// Whether the currently attached session is an auto-managed ephemeral session.
    pub fn is_ephemeral_session(&self) -> bool {
        self.current().is_ephemeral_session()
    }

    /// The attached session's name, or `None` while detached or in a temporary session, whose
    /// generated name means nothing to the user.
    pub fn named_session(&self) -> Option<&str> {
        let current = self.current();
        if !current.session_attached || current.is_ephemeral_session() {
            return None;
        }
        current.session_name.as_deref()
    }

    /// The open session after (`forward`) or before the one on screen, going round at the ends:
    /// this machine's by name, then each host's. The order never depends on which was used last, so
    /// going on in one direction reaches them all.
    pub fn neighbour_session(&self, forward: bool) -> Option<AttachmentId> {
        let place = |attachment: &Attachment| {
            let host = attachment.remote_target.as_ref();
            (
                host.map(|target| target.display_label()),
                attachment.session_name.clone(),
            )
        };
        let current = place(self.current());
        let mut others: Vec<_> = self
            .background
            .iter()
            .filter(|(_, attachment)| {
                attachment.session_attached && attachment.session_name.is_some()
            })
            .map(|(id, attachment)| (place(attachment), *id))
            .collect();
        others.sort();
        let next = others.partition_point(|(other, _)| *other <= current);
        let index = if forward {
            next % others.len().max(1)
        } else {
            next.checked_sub(1).or(others.len().checked_sub(1))?
        };
        others.get(index).map(|(_, id)| *id)
    }

    /// Whether the client currently has no session in the foreground: nothing attached, nothing
    /// connecting, and no panes to draw. This is the launcher — a legitimate resting state, not a
    /// failure — reached by dismissing the startup picker or by killing the last session. Parked
    /// sessions may still be live in the background; a launcher only says the *foreground* is
    /// empty.
    pub fn is_launcher(&self) -> bool {
        let current = self.current();
        current.session_name.is_none()
            && current.session_client.is_none()
            && current.pending_session_attach.is_none()
            && !current
                .workspaces
                .iter()
                .any(|workspace| !workspace.panes.is_empty())
    }

    /// The host the sessionless launcher is scoped to, if it is in one.
    ///
    /// Guarded on [`Self::is_launcher`] rather than read raw, because [`Self::launcher_scope`]
    /// tracks the *attached* session's host while one is up: outside the launcher it is a record of
    /// where the user is working, not a scope anything should act on.
    pub fn active_launcher_scope(&self) -> Option<&crate::session::remote::RemoteTarget> {
        self.launcher_scope.as_ref().filter(|_| self.is_launcher())
    }

    /// Whether a new PTY spawn would have nowhere to run: no live client and no attach in flight.
    /// Mid-connect may still queue into `pending_spawns` (flushed on attach); this is the resting
    /// no-session case where those spawns would hang forever.
    pub fn needs_session_for_pty(&self) -> bool {
        self.current().session_client.is_none() && self.current().pending_session_attach.is_none()
    }

    /// Whether a pane's contents reach the screen on the next frame.
    ///
    /// `view::render` builds panes from the active workspace, scratchpad, popup and preview
    /// modal. Output for anything else — a build running on
    /// another workspace — changes state that nothing currently draws, so the frame it would cost
    /// is pure waste. Skipping the frame never loses content: the snapshot is still updated in
    /// place, and whatever makes the pane visible (workspace switch, scratchpad toggle) renders
    /// from the current snapshot.
    ///
    /// Deliberately conservative — the scratchpad counts as rendered even while hidden, because it
    /// animates in and out and a stale frame there is worse than a redundant one.
    pub fn pane_is_rendered(&self, id: PaneId) -> bool {
        if self
            .pane_preview
            .as_ref()
            .is_some_and(|preview| preview.epoch == self.runtime_epoch && preview.pane == id)
            || self.linked_source_visible(self.current(), id, None)
            || self.scratch.panes.iter().any(|pane| pane.id == id)
            || self.popup.as_ref().is_some_and(|pane| pane.id == id)
        {
            return true;
        }
        self.current()
            .active_workspace_ref()
            .panes
            .iter()
            .any(|pane| pane.id == id)
    }

    /// The active workspace of the current attachment. Single-borrow accessors so callers avoid the
    /// `workspaces[active_workspace]` double index.
    pub fn active_workspace_ref(&self) -> &Workspace {
        if self.scratch_visible {
            &self.scratch
        } else {
            self.current().active_workspace_ref()
        }
    }

    /// Mutable [active workspace](Self::active_workspace_ref).
    pub fn active_workspace_mut(&mut self) -> &mut Workspace {
        if self.scratch_visible {
            &mut self.scratch
        } else {
            self.current_mut().active_workspace_mut()
        }
    }

    pub fn focused_pane(&self) -> Option<PaneId> {
        if self.scratch_visible {
            self.scratch.focused_pane
        } else {
            self.current().focused_pane
        }
    }

    /// The focused pane with the namespace it was focused in: `true` for the local scratch
    /// workspace. Resolve it with `find_pane_in_namespace`, since a hidden scratch pane may share
    /// the focused shared pane's id.
    pub fn focused_pane_target(&self) -> Option<(PaneId, bool)> {
        self.focused_pane().map(|id| (id, self.scratch_visible))
    }

    /// Record the focused pane in whichever workspace is currently active.
    pub fn set_focused_pane(&mut self, id: Option<PaneId>) {
        if self.scratch_visible {
            self.scratch.focused_pane = id;
        } else {
            self.current_mut().focused_pane = id;
        }
    }

    /// Which pane tree layout edits apply to right now. A pointer gesture records this at its
    /// start so a mid-gesture scratchpad toggle cannot redirect it onto the other tree.
    pub fn layout_target(&self) -> LayoutTarget {
        if self.scratch_visible {
            LayoutTarget::Scratch
        } else {
            LayoutTarget::Workspace(self.current().active_workspace)
        }
    }

    pub fn workspace_for(&self, target: LayoutTarget) -> &Workspace {
        match target {
            LayoutTarget::Scratch => &self.scratch,
            LayoutTarget::Workspace(index) => &self.current().workspaces[index],
        }
    }

    pub fn workspace_for_mut(&mut self, target: LayoutTarget) -> &mut Workspace {
        match target {
            LayoutTarget::Scratch => &mut self.scratch,
            LayoutTarget::Workspace(index) => &mut self.current_mut().workspaces[index],
        }
    }

    /// Canvas-space rect the active workspace tiles inside: the scratchpad's deployed dock rect
    /// while it is up, otherwise the whole pane canvas.
    ///
    /// The *deployed* rect deliberately, not the sliding one: layout math must not follow the
    /// slide, or a drag started mid-animation would compute against a rect that is still moving.
    pub fn layout_bounds(&self, viewport: Rect) -> FloatRect {
        if self.scratch_visible {
            crate::scratchpad::deployed_rect(self, viewport)
        } else {
            self.canvas_bounds_from_terminal_viewport(viewport)
        }
    }

    /// Canvas-space rect floating panes move and resize inside.
    ///
    /// Scratch floats belong to the overlay surface, not its docked tile area, so they use the
    /// whole client canvas. Ordinary workspace floats keep using the workspace layout bounds.
    pub fn floating_bounds(&self, viewport: Rect) -> FloatRect {
        if self.scratch_visible {
            self.canvas_bounds_from_terminal_viewport(viewport)
        } else {
            self.layout_bounds(viewport)
        }
    }

    /// Workbar inset for [`Self::layout_bounds`]. Zero for the scratchpad: its rect already sits
    /// inside the tile area, so insetting again would double the gap.
    pub fn layout_top_gap(&self) -> f32 {
        if self.scratch_visible {
            0.0
        } else {
            self.workspace_top_gap()
        }
    }

    /// Whether this client may mutate the shared layout: always true when purely local (no shared
    /// session), otherwise true only while it holds the layout-control lease.
    pub fn is_controller(&self) -> bool {
        self.current().is_controller()
    }

    /// Whether this client shows workspace `index`. A workspace a desktop window owns shows in
    /// that window alone; every other one shows in the main view, which every client but a window
    /// draws.
    pub fn shows_workspace(&self, index: usize) -> bool {
        self.current()
            .workspaces
            .get(index)
            .is_some_and(|workspace| workspace.window == self.desktop_window)
    }

    /// The configuration as the user set it, without the workbar this window put away; see
    /// [`State::sync_window_workbar`]. A window opened from this one starts from it.
    pub(crate) fn configured(&self) -> crate::config::Config {
        let mut config = self.config.clone();
        if self.window_workbar_hidden {
            config.pane.show_workbar = true;
        }
        config
    }

    /// Put a desktop window's workbar away while the window holds a single workspace with a single
    /// pane, which leaves it nothing to switch between, and bring it back once there is. Returns
    /// whether the workbar changed. The main view, and a window whose workbar is turned off, keep
    /// the configured workbar.
    pub(crate) fn sync_window_workbar(&mut self) -> bool {
        if self.desktop_window.is_none() {
            return false;
        }
        let mut owned =
            (0..self.current().workspaces.len()).filter(|&index| self.shows_workspace(index));
        let single = match (owned.next(), owned.next()) {
            (Some(index), None) => self.current().workspaces[index].visible_count() <= 1,
            _ => false,
        };
        if single && !self.window_workbar_hidden && self.config.pane.show_workbar {
            self.config.pane.show_workbar = false;
            self.window_workbar_hidden = true;
            true
        } else if !single && self.window_workbar_hidden {
            self.config.pane.show_workbar = true;
            self.window_workbar_hidden = false;
            true
        } else {
            false
        }
    }

    /// Whether some workspace of the session shows in another window than this one.
    pub fn hides_workspaces(&self) -> bool {
        (0..self.current().workspaces.len()).any(|index| !self.shows_workspace(index))
    }

    /// Whether this client may go to workspace `index`: one it shows, or, for a desktop window, an
    /// empty one of the main view, which becomes the window's own.
    pub fn can_take_workspace(&self, index: usize) -> bool {
        self.shows_workspace(index)
            || self
                .current()
                .workspaces
                .get(index)
                .is_some_and(|workspace| {
                    workspace.window.is_none() && workspace.visible_count() == 0
                })
    }

    pub fn take_workspace(&mut self, index: usize) -> bool {
        if !self.can_take_workspace(index) {
            return false;
        }
        self.current_mut().workspaces[index].window = self.desktop_window;
        true
    }

    /// The number of clients attached to the shared session (1 when local/unshared).
    pub fn attached_client_count(&self) -> u32 {
        self.current().attached_client_count()
    }

    pub fn pane_input_block_reason(&self) -> Option<&'static str> {
        if self.scratch_visible {
            self.current()
                .shared
                .as_ref()
                .filter(|shared| shared.read_only)
                .map(|_| "This session is read-only")
        } else {
            self.current().pane_input_block_reason()
        }
    }

    /// The canonical pane canvas the controller publishes, if this client is a follower that
    /// should letterbox to it. `None` for the controller or a local session (renders to its own
    /// viewport).
    pub fn follower_canonical_canvas(&self) -> Option<(u16, u16)> {
        self.current().follower_canonical_canvas()
    }

    /// Whether any modal overlay (help, palette, settings, pickers, prompts) is currently open.
    pub fn has_modal_overlay(&self) -> bool {
        self.modal_overlay().is_some()
    }

    /// Whether the lowest open dialog dims the screen with its own backdrop instead of the session
    /// layer's, so it can keep a pane lit behind it: Agent conversations, which lights the agents
    /// it shows.
    pub fn dialog_owns_backdrop(&self) -> bool {
        self.modal_overlays().last() == Some("agent-conversations")
    }

    /// The name of the modal overlay drawn on top, if any, as a UI recording's `overlay` meta event
    /// reports it. Checked topmost first, in the order the view stacks them.
    pub fn modal_overlay(&self) -> Option<&'static str> {
        self.modal_overlays().next()
    }

    /// Whether a task card is on screen. It stands where its question did, so an SSH prompt
    /// takes its place rather than stacking on it.
    pub fn task_card_visible(&self) -> bool {
        self.task_card.is_some() && self.askpass.is_none()
    }

    /// How many open modal dialogs sit beneath an SSH prompt or a task card (`0` when it is
    /// over the panes or is not open), so it drops one row per dialog below the bottom dialog's top
    /// edge.
    pub fn askpass_stack_depth(&self) -> u16 {
        if self.askpass.is_none() && self.task_card.is_none() {
            return 0;
        }
        u16::try_from(
            self.modal_overlays()
                .skip_while(|&name| !matches!(name, "askpass" | "task"))
                .skip(1)
                .count(),
        )
        .unwrap_or(u16::MAX)
    }

    /// Whether an SSH prompt is stacked on another dialog rather than on the panes, so it drops
    /// below that dialog's top like every other stacked card.
    pub fn askpass_is_stacked(&self) -> bool {
        self.askpass_stack_depth() > 0
    }

    /// Whether the release notes modal is stacked on another dialog beneath it (such as the
    /// startup session picker) rather than on the panes.
    pub fn release_notes_is_stacked(&self) -> bool {
        self.show_release_notes
            && self
                .modal_overlays()
                .skip_while(|&name| name != "release-notes")
                .nth(1)
                .is_some()
    }

    /// Whether the welcome / interactive tutorial currently holds a centered modal dialog.
    /// The live-practice coach HUD is intentionally non-modal so shortcuts and panes stay active.
    pub fn tutorial_modal_open(&self) -> bool {
        !self.show_theme_picker && self.tutorial.as_ref().is_some_and(TutorialState::is_modal)
    }

    /// Whether the tutorial is in its live-preview setup step (or browsing themes from it), where
    /// the 3-pane preview workspace behind stays un-dimmed.
    pub fn tutorial_previews_workspace(&self) -> bool {
        self.tutorial_preview.is_some()
            && self
                .tutorial
                .as_ref()
                .is_some_and(TutorialState::previews_workspace)
    }

    /// Whether any stage of the tutorial (modal or floating coach HUD) is currently open.
    pub fn tutorial_active(&self) -> bool {
        self.tutorial.is_some()
    }

    /// Every open modal overlay, topmost first.
    pub(crate) fn modal_overlays(&self) -> impl Iterator<Item = &'static str> {
        [
            (self.askpass.is_some(), "askpass"),
            (self.task_card_visible(), "task"),
            (self.relaunch.dialog.is_some(), "relaunch"),
            (self.self_update.visible(), "self-update"),
            (self.show_release_notes, "release-notes"),
            (self.follow_prompt.is_some(), "follow-prompt"),
            (self.collaboration.is_some(), "collaboration"),
            (self.sharing.is_some(), "sharing"),
            (self.transfer.is_some(), "transfer"),
            (self.saved_picker.is_some(), "saved-picker"),
            (self.phone_pairing.is_some(), "phone-pairing"),
            (self.linked.picking, "link-pane"),
            (self.pane_preview.is_some(), "pane-preview"),
            (self.agent_picker.is_some(), "agent-picker"),
            (self.agent_conversations.is_some(), "agent-conversations"),
            (self.ports_overlay.is_some(), "ports"),
            (self.agent_peers_overlay.is_some(), "agent-peers"),
            (
                self.show_session_picker && !self.defer_startup_picker,
                "session-picker",
            ),
            (
                self.worktree_picker.is_some() && self.launcher_picker.is_none(),
                "worktree-picker",
            ),
            (self.git_diff.is_some(), "git-diff"),
            (self.show_profile_picker, "profile-picker"),
            (self.launcher_editor.is_some(), "launcher-editor"),
            (self.launcher_picker.is_some(), "launcher-picker"),
            (self.recording_mark.is_some(), "recording-mark"),
            (self.save_profile_prompt.is_some(), "save-profile"),
            (self.rename_session.is_some(), "rename-session"),
            (self.rename.is_some(), "rename"),
            (self.search.is_some(), "search"),
            (self.show_pick, "pick"),
            (self.show_layout_picker, "layout-picker"),
            (self.tutorial_modal_open(), "welcome"),
            (self.show_theme_picker, "theme-picker"),
            (self.keybindings.is_some(), "help"),
            (self.extensions.is_some(), "extensions"),
            (
                self.tab_settings
                    .as_ref()
                    .is_some_and(|picker| picker.prompt.is_some()),
                "tab-setting-prompt",
            ),
            (self.tab_settings.is_some(), "tab-settings"),
            (self.sidebar_manager.is_some(), "sidebar-manager"),
            (self.show_settings, "settings"),
            (self.show_palette, "palette"),
        ]
        .into_iter()
        .filter_map(|(open, name)| open.then_some(name))
    }

    /// Whether a pointer gesture is currently reshaping the layout: a pane move, a pane corner
    /// resize, a split-boundary drag, or the scratchpad's top edge. Every one of these sessions is
    /// mouse-only - the keyboard move and resize commands act in one step and hold no session - so
    /// this answers whether the mouse is dragging the layout right now.
    pub fn pointer_layout_drag_active(&self) -> bool {
        self.moving_pane.is_some()
            || self.resizing_pane.is_some()
            || self.split_drag.is_some()
            || self.scratch_resize_start.is_some()
    }

    /// Vertical space (in rows) the workbar removes from the panes area. Independent of whether
    /// the workbar sits at the top or the bottom - either way it consumes the same one row.
    pub fn top_chrome_height(&self) -> u16 {
        if self.config.pane.show_workbar {
            WORKBAR_HEIGHT
        } else {
            0
        }
    }

    /// Row offset of the panes area from the top of the viewport: the workbar height when the
    /// workbar sits above the panes, and 0 when it sits below them (the panes start at the first
    /// row and the workbar is drawn on the last row). Used to translate between root and
    /// canvas-local space.
    /// The workbar rows of the content area whose terminal sizes the panes use: the controller's
    /// for a follower, this client's own otherwise.
    pub fn canonical_workbar_rows(&self) -> u16 {
        self.follower_pane_geometry()
            .and_then(|geometry| geometry.workbar_rows)
            .unwrap_or_else(|| self.top_chrome_height())
    }

    pub fn content_top_offset(&self) -> u16 {
        if self.config.pane.show_workbar && !self.config.pane.workbar_at_bottom {
            WORKBAR_HEIGHT
        } else {
            0
        }
    }

    /// Pane presentation for the shared workspace, keeping local paint preferences.
    pub fn workspace_pane_config(&self) -> crate::config::PaneConfig {
        let mut pane = self.config.pane;
        if let Some(geometry) = self.follower_pane_geometry() {
            geometry.apply(&mut pane);
        }
        pane
    }

    /// Pane presentation for the active workspace or the local scratchpad.
    pub(crate) fn active_pane_config(&self) -> crate::config::PaneConfig {
        if self.scratch_visible {
            self.config.pane
        } else {
            self.workspace_pane_config()
        }
    }

    fn follower_pane_geometry(&self) -> Option<crate::layout::shared::SharedPaneGeometry> {
        self.follower_canonical_canvas()?;
        self.current()
            .shared
            .as_ref()?
            .last_committed_layout
            .as_ref()
            .map(|layout| layout.pane_geometry)
    }

    pub fn pane_config_for(&self, id: PaneId) -> crate::config::PaneConfig {
        if crate::pane::lifecycle::pane_is_local(self, id) {
            self.config.pane
        } else {
            self.workspace_pane_config()
        }
    }

    /// Signed inset (in cells) that keeps the panes clear of the workbar. Positive insets the top
    /// edge of the tile area (workbar above the panes); negative insets the bottom edge (workbar
    /// below the panes), so the gap always lands between the panes and the workbar. Zero when
    /// there is no gap.
    pub fn workspace_top_gap(&self) -> f32 {
        if let Some(geometry) = self.follower_pane_geometry() {
            return f32::from(geometry.top_gap);
        }
        if self.config.pane.show_workbar && self.config.pane.workbar_gap {
            if self.config.pane.workbar_at_bottom {
                -OUTER_GAP
            } else {
                OUTER_GAP
            }
        } else {
            0.0
        }
    }

    /// Per-axis gap between adjacent tiled panes for the selected border presentation.
    pub fn tile_gap(&self) -> TileGap {
        self.tile_gap_for(self.scratch_visible)
    }

    pub(crate) fn tile_gap_for(&self, local: bool) -> TileGap {
        let pane = if local {
            self.config.pane
        } else {
            self.workspace_pane_config()
        };
        crate::layout::shared::SharedPaneGeometry::from_config(pane).tile_gap()
    }

    pub fn canvas_bounds_from_terminal_viewport(&self, viewport: Rect) -> FloatRect {
        crate::layout::geometry::canvas_bounds_from_content_viewport(
            self.content_viewport(viewport),
            self.top_chrome_height(),
        )
    }

    /// App-content viewport local to the non-sidebar child of the outer HStack.
    pub fn content_viewport(&self, terminal_viewport: Rect) -> Rect {
        Rect {
            x: 0,
            y: 0,
            w: terminal_viewport
                .w
                .saturating_sub(self.effective_sidebar_width(terminal_viewport)),
            h: terminal_viewport.h,
        }
    }

    /// Layout columns currently reserved for the sidebar: its deployed width scaled by how far its
    /// slide has got.
    ///
    /// Animating the reservation is what makes the pane column *give up* the space rather than be
    /// shoved sideways out of it. Both of its edges stay where they belong the whole way - the near
    /// one travelling with the sidebar, the far one pinned to the far edge of the screen - because
    /// the column is genuinely resized, exactly like the tile beside a spawning pane.
    ///
    /// The price is the price every geometry animation in rozi pays: the panes resize as they move,
    /// so each PTY takes a `pty.resize` per debounce window for the length of the slide. Set
    /// `[animations] sidebar = false` to skip straight to the settled width.
    pub fn effective_sidebar_width(&self, viewport: Rect) -> u16 {
        self.dock_reserved_width(viewport, crate::config::SidebarPosition::Left)
            + self.dock_reserved_width(viewport, crate::config::SidebarPosition::Right)
    }

    pub fn dock_deployed_widths(&self, viewport: Rect) -> [u16; 2] {
        let layout = &self.config.sidebar.layout;
        // Include a retracting dock in the budget until its animation ends.
        let live = [
            self.sidebar.shown[0] || self.sidebar_slide.get() > 0.0,
            self.sidebar.shown[1] || self.sidebar.right_slide.get() > 0.0,
        ];
        let wanted = [
            if live[0] {
                self.sidebar.width_preview.unwrap_or(layout.left.width)
            } else {
                0
            },
            if live[1] {
                self.sidebar
                    .right_width_preview
                    .unwrap_or(layout.right.width)
            } else {
                0
            },
        ];
        let budget = if viewport.w > crate::layout::geometry::MIN_CANVAS_COLS {
            viewport.w - crate::layout::geometry::MIN_CANVAS_COLS
        } else {
            viewport.w / 2
        };
        let total = u32::from(wanted[0]) + u32::from(wanted[1]);
        if total <= u32::from(budget) {
            return wanted;
        }
        if total == 0 {
            return [0, 0];
        }
        // Satisfy the smaller request first; split the remaining budget fairly. Resizing one dock
        // never scales a smaller requested width below what the available space can honour.
        let mut left = wanted[0].min(budget / 2);
        let right = wanted[1].min(budget - left);
        left = wanted[0].min(budget - right);
        [left, right]
    }

    pub fn dock_reserved_width(&self, viewport: Rect, side: crate::config::SidebarPosition) -> u16 {
        let progress = match side {
            crate::config::SidebarPosition::Left => self.sidebar_slide.get(),
            crate::config::SidebarPosition::Right => self.sidebar.right_slide.get(),
        };
        let reserved = (f32::from(
            self.dock_deployed_widths(viewport)
                [usize::from(side == crate::config::SidebarPosition::Right)],
        ) * progress.clamp(0.0, 1.0))
        .round() as u16;
        if reserved <= 1 { 0 } else { reserved }
    }

    /// Width available to this tab in its own dock, including temporary viewport compaction.
    pub fn sidebar_tab_width(&self, id: &crate::config::SidebarTabId) -> u16 {
        let side = self
            .config
            .sidebar
            .layout
            .location(id.as_str())
            .map(|(side, _)| side)
            .unwrap_or(crate::config::SidebarPosition::Left);
        self.last_viewport
            .get()
            .map(|viewport| {
                self.dock_deployed_widths(viewport)
                    [usize::from(side == crate::config::SidebarPosition::Right)]
            })
            .unwrap_or(self.config.sidebar.layout.dock(side).width)
    }
    pub fn terminal_content_left_offset(&self, viewport: Rect) -> u16 {
        self.dock_reserved_width(viewport, crate::config::SidebarPosition::Left)
    }
    pub fn sidebar_shown(&self) -> bool {
        self.sidebar.any_shown()
    }
    pub fn sidebar_panel_visible(&self, panel: usize) -> bool {
        self.sidebar.panels.get(panel).is_some_and(|p| {
            self.sidebar.shown[usize::from(p.dock == crate::config::SidebarPosition::Right)]
        })
    }
    pub fn visible_sidebar_tabs(&self) -> impl Iterator<Item = &crate::config::SidebarTabId> {
        self.sidebar
            .panels
            .iter()
            .enumerate()
            .filter(|(i, _)| self.sidebar_panel_visible(*i))
            .filter_map(|(_, p)| p.active_tab.as_ref())
    }
}

#[cfg(test)]
mod render_visibility_tests {
    use super::*;
    use crate::config::Config;
    use crate::layout::model::LayoutKind;
    use tui_lipan::Theme;

    #[test]
    fn fresh_workspaces_adopt_the_configured_default_layout() {
        let mut config = Config::default();
        config.layout.default = LayoutKind::Master;
        let attachment = fresh_default_attachment(&config);
        assert!(
            attachment
                .workspaces
                .iter()
                .all(|workspace| workspace.layout_kind == LayoutKind::Master),
            "every fresh workspace should start in the configured default layout",
        );

        config.layout.default = LayoutKind::Spatial;
        let attachment = fresh_default_attachment(&config);
        assert!(
            attachment.workspaces[0].panes[0].place.is_some(),
            "the initial tile has a place before the first frame"
        );
    }

    fn state_with_two_workspaces() -> State {
        let mut state = State::new(Config::default(), Theme::default());
        let rect = FloatRect {
            x: 0.0,
            y: 0.0,
            w: 80.0,
            h: 24.0,
        };
        state.current_mut().workspaces[0].panes.clear();
        state.current_mut().workspaces[0]
            .panes
            .push(Pane::new(1, 100, rect));
        state.current_mut().workspaces[1].panes.clear();
        state.current_mut().workspaces[1]
            .panes
            .push(Pane::new(2, 100, rect));
        state.current_mut().active_workspace = 0;
        state
    }

    #[test]
    fn only_the_active_workspaces_panes_are_rendered() {
        let state = state_with_two_workspaces();
        assert!(state.pane_is_rendered(1));
        // A build running here still updates its screen; it just must not cost a frame.
        assert!(!state.pane_is_rendered(2));
    }

    #[test]
    fn switching_workspace_moves_which_panes_are_rendered() {
        let mut state = state_with_two_workspaces();
        state.current_mut().active_workspace = 1;
        assert!(!state.pane_is_rendered(1));
        assert!(state.pane_is_rendered(2));
    }

    #[test]
    fn scratchpad_and_popup_are_rendered_from_outside_the_workspace_lists() {
        let mut state = state_with_two_workspaces();
        let rect = FloatRect {
            x: 0.0,
            y: 0.0,
            w: 80.0,
            h: 24.0,
        };
        state.scratch.panes.push(Pane::new(7, 100, rect));
        state.popup = Some(Pane::new(8, 100, rect));
        // Both animate in and out, so they count as rendered even while hidden: a stale frame
        // there is worse than a redundant one.
        assert!(state.pane_is_rendered(7));
        assert!(state.pane_is_rendered(8));
    }

    #[test]
    fn visible_scratch_workspace_does_not_replace_attachment_workspace_state() {
        let mut state = state_with_two_workspaces();
        state
            .scratch
            .panes
            .push(Pane::new(7, 100, FloatRect::default()));
        state.scratch.focused_pane = Some(7);
        state.scratch_visible = true;

        assert_eq!(state.active_workspace_ref().focused_pane, Some(7));
        assert_eq!(state.focused_pane(), Some(7));
        assert_eq!(state.current().active_workspace, 0);
        assert_eq!(state.current().focused_pane, Some(1));
        assert_eq!(state.current().workspaces[0].panes[0].id, 1);
    }

    #[test]
    fn an_unknown_pane_is_not_rendered() {
        let state = state_with_two_workspaces();
        assert!(!state.pane_is_rendered(999));
    }

    #[test]
    fn pane_attendance_requires_focused_window_and_pane() {
        let mut state = State::new(Config::default(), Theme::default());
        let pane_id = state.current().focused_pane.expect("fresh pane focus");

        assert!(state.is_pane_attended(pane_id));

        state.current_mut().focused_pane = None;
        assert!(!state.is_pane_attended(pane_id));

        state.current_mut().focused_pane = Some(pane_id);
        state.window_focused = false;
        assert!(!state.is_pane_attended(pane_id));

        state.current_mut().focused_pane = None;
        assert!(!state.is_pane_attended(pane_id));
    }
}

#[cfg(test)]
mod retention_tests {
    use super::*;
    use crate::config::Config;
    use tui_lipan::Theme;

    fn state() -> State {
        State::new(Config::default(), Theme::default())
    }

    #[test]
    fn neighbouring_sessions_go_round_in_one_order() {
        let mut state = state();
        let held = |epoch, name: &str, host: Option<&str>| {
            let mut attachment = Attachment::new();
            attachment.epoch = epoch;
            attachment.session_attached = true;
            attachment.session_name = Some(name.into());
            attachment.remote_target =
                host.map(|host| crate::session::remote::RemoteTarget::Alias(host.into()));
            attachment
        };
        *state.current_mut() = held(1, "dev", None);
        state.runtime_epoch = 1;
        assert_eq!(state.neighbour_session(true), None);
        assert_eq!(state.neighbour_session(false), None);

        for (id, name, host) in [
            (2, "web", None),
            (3, "db", Some("workbox")),
            (4, "api", Some("attic")),
            (5, "api", None),
        ] {
            state.background.insert(id, held(id, name, host));
        }
        // One that lost its connection would have to be reached again first.
        let mut offline = held(6, "offline", None);
        offline.session_attached = false;
        state.background.insert(6, offline);
        // What the launcher leaves behind is no session.
        state.background.insert(7, Attachment::new());

        let mut walk = |forward: bool| -> Vec<String> {
            (0..5)
                .map(|_| {
                    let next = state.neighbour_session(forward).expect("another session");
                    state.runtime_epoch = state.unpark(next, state.runtime_epoch).unwrap();
                    let current = state.current();
                    let host = current
                        .remote_target
                        .as_ref()
                        .map(|host| host.display_label());
                    let name = current.session_name.clone().unwrap();
                    host.map_or(name.clone(), |host| format!("{name}@{host}"))
                })
                .collect()
        };
        assert_eq!(walk(true), ["web", "api@attic", "db@workbox", "api", "dev"]);
        assert_eq!(
            walk(false),
            ["api", "db@workbox", "api@attic", "web", "dev"]
        );
    }

    #[test]
    fn park_and_unpark_round_trips_the_current_attachment() {
        let mut state = state();
        state.current_mut().session_name = Some("dev".to_string());
        state.current_mut().session_attached = true;
        let rect = state.current().workspaces[0].panes[0].floating_rect;
        state.current_mut().workspaces[0]
            .panes
            .push(Pane::new(2, 100, rect));
        state.current_mut().workspaces[0].focused_pane = Some(2);
        state.current_mut().focused_pane = Some(2);
        state.runtime_epoch = 5;

        // Park the current session; a fresh empty attachment takes its place.
        state.park_current(state.runtime_epoch, Attachment::new());
        assert!(state.background.contains_key(&5));
        assert_eq!(state.current().session_name, None);
        assert_eq!(state.parked_attachment_id("dev", None), Some(5));

        // Switching to a new session advances the epoch.
        state.runtime_epoch = 6;

        // Switch back: the parked "dev" returns as current, the fresh one parks under epoch 6.
        assert_eq!(state.unpark(5, state.runtime_epoch), Some(5));
        assert_eq!(state.current().session_name.as_deref(), Some("dev"));
        assert_eq!(state.current().focused_pane, Some(2));
        assert_eq!(state.current().workspaces[0].focused_pane, Some(2));
        assert!(state.background.contains_key(&6));
        assert!(!state.background.contains_key(&5));
    }

    /// The local scan skips the current session so it is not listed twice, but session names are
    /// per-machine: `dev` on a remote host and `dev` here are unrelated. Attached to the remote one,
    /// the local `dev` is still a session the user can switch to and must not be filtered out.
    #[test]
    fn only_a_local_current_session_is_excluded_from_the_local_scan() {
        let mut state = state();
        state.current_mut().session_name = Some("dev".to_string());
        assert_eq!(state.local_current_session_name(), Some("dev"));

        state.current_mut().remote_target = Some(crate::session::remote::RemoteTarget::Alias(
            "winvm".to_string(),
        ));
        assert_eq!(
            state.local_current_session_name(),
            None,
            "attached to `dev` on a host, the local `dev` stays listed"
        );
    }

    /// Landing candidates are ordered by when they were last used, not by id — parking reuses an
    /// attachment's id, so ids say nothing about recency. Mid-connect attachments are skipped: they
    /// have nothing on screen, which is the very thing that makes a fresh ephemeral a bad landing.
    #[test]
    fn parked_candidates_are_ordered_by_recency_and_skip_mid_connect_ones() {
        let mut state = state();
        for (epoch, name) in [(10, "alpha"), (11, "beta"), (12, "gamma")] {
            state.current_mut().session_name = Some(name.to_string());
            state.park_current(epoch, Attachment::new());
        }
        // Most recently parked first.
        assert_eq!(state.parked_by_recency(), vec![12, 11, 10]);

        // Returning to `beta` and parking again makes it the most recent, without its id changing.
        state.runtime_epoch = 20;
        assert_eq!(state.unpark(11, state.runtime_epoch), Some(11));
        state.park_current(11, Attachment::new());
        assert_eq!(state.parked_by_recency().first(), Some(&11));

        // A candidate still mid-connect is no landing spot at all.
        state
            .background
            .get_mut(&12)
            .unwrap()
            .pending_session_attach = Some(crate::state::PendingSessionAttach::new(
            12,
            crate::state::AttachRequest::new("gamma", crate::state::AttachMode::Join),
        ));
        assert!(!state.parked_by_recency().contains(&12));
    }

    #[test]
    fn parked_lookup_distinguishes_remote_target() {
        let mut state = state();
        state.current_mut().session_name = Some("dev".to_string());
        state.current_mut().remote_host = Some("winvm".to_string());
        let target = crate::session::remote::RemoteTarget::Alias("winvm".to_string());
        state.current_mut().remote_target = Some(target.clone());
        state.park_current(state.runtime_epoch, Attachment::new());

        assert_eq!(state.parked_attachment_id("dev", Some(&target)), Some(0));
        // A local `dev` is a different session from `dev` on `winvm`.
        assert_eq!(state.parked_attachment_id("dev", None), None);
    }

    #[test]
    fn parked_lookup_does_not_confuse_same_host_with_different_credentials() {
        let mut state = state();
        state.current_mut().session_name = Some("dev".to_string());
        let alice = crate::session::remote::RemoteTarget::Url {
            user: Some("alice".to_string()),
            host: "example.com".to_string(),
            port: Some(22),
        };
        let bob = crate::session::remote::RemoteTarget::Url {
            user: Some("bob".to_string()),
            host: "example.com".to_string(),
            port: Some(2222),
        };
        state.current_mut().remote_host = Some("example.com".to_string());
        state.current_mut().remote_target = Some(alice.clone());
        state.park_current(state.runtime_epoch, Attachment::new());

        assert_eq!(state.parked_attachment_id("dev", Some(&alice)), Some(0));
        assert_eq!(state.parked_attachment_id("dev", Some(&bob)), None);
    }

    #[test]
    fn attachment_ids_remain_monotonic_after_restoring_an_old_attachment() {
        let mut state = state();
        state.runtime_epoch = 5;
        state.park_current(5, Attachment::new());
        state.runtime_epoch = 6;
        state.unpark(5, 6).expect("restore old attachment");
        state.runtime_epoch = 5;

        assert_eq!(state.mint_attachment_id(), 7);
    }

    #[test]
    fn attachment_for_epoch_routes_current_and_background() {
        let mut state = state();
        state.runtime_epoch = 9;
        state.park_current(state.runtime_epoch, Attachment::new());
        state.runtime_epoch = 10;

        assert!(state.attachment_for_epoch_mut(10).is_some(), "current");
        assert!(state.attachment_for_epoch_mut(9).is_some(), "background");
        assert!(state.attachment_for_epoch_mut(99).is_none(), "stale");
    }

    #[test]
    fn background_output_updates_only_the_parked_screen() {
        let mut state = state();
        // The initial pane (id 1) lives in the current attachment.
        let generation = state.current().active_workspace_ref().panes[0].pty_generation;
        state.runtime_epoch = 4;
        state.park_current(state.runtime_epoch, Attachment::new());
        state.runtime_epoch = 5;

        let parked = state.attachment_for_epoch_mut(4).expect("parked");
        parked.apply_background_output(1, generation, b"hi");

        assert!(
            state.background.get(&4).unwrap().workspaces[0].panes[0]
                .activity
                .has_unseen_output,
            "the parked pane records background activity"
        );
        // The fresh current attachment never had pane 1.
        assert!(state.current_mut().find_pane_mut(1).is_none());
    }

    #[test]
    fn background_attachment_applies_owned_media_after_the_server_name_is_gone() {
        use base64::Engine as _;
        let mut state = state();
        let generation = state.current().active_workspace_ref().panes[0].pty_generation;
        state.park_current(4, Attachment::new());
        let source = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(source.path(), [1, 2, 3, 255]).unwrap();
        let name = base64::engine::general_purpose::STANDARD
            .encode(source.path().to_string_lossy().as_bytes());
        let mut server = tui_lipan::TerminalScreen::new(5, 20, 100);
        server.set_image_file_storage_enabled(true);
        server.set_output_transaction_recording(true);
        server.set_image_relay_policy(tui_lipan::GraphicsRelayPolicy::NamedAsFiles);
        server.process_bytes(
            format!("\x1b_Ga=T,t=f,f=32,s=1,v=1,i=9,C=1,q=2;{name}\x1b\\").as_bytes(),
        );
        let transaction = server.take_output_transactions().remove(0);
        let original = &transaction.media[0];
        let file = tui_lipan::TerminalImmutableFile::acquire(original.file.path(), 4, 32).unwrap();
        let binding = tui_lipan::TerminalOutputMedia {
            command_range: original.command_range.clone(),
            file,
        };
        let bytes = transaction.bytes.clone();
        let server_path = original.file.path().to_owned();
        drop(transaction);
        drop(server);
        assert!(!server_path.exists());
        let parked = state.attachment_for_epoch_mut(4).unwrap();
        parked.apply_background_media_output(1, generation, &bytes, vec![binding]);
        assert!(parked.find_pane_mut(1).unwrap().terminal.has_images());
        assert!(state.current_mut().find_pane_mut(1).is_none());
    }

    #[test]
    fn background_output_keeps_a_new_generation_for_its_pending_layout() {
        let mut state = state();
        let generation = state.current().active_workspace_ref().panes[0].pty_generation;
        state.runtime_epoch = 7;
        state.park_current(state.runtime_epoch, Attachment::new());
        state.runtime_epoch = 8;

        let parked = state.attachment_for_epoch_mut(7).expect("parked");
        parked.shared = Some(SharedSessionState::new(1));
        parked.apply_background_output(1, generation + 1, b"hi");
        assert_eq!(
            parked
                .shared
                .as_mut()
                .unwrap()
                .take_orphan_output(1, generation + 1),
            Some(b"hi".to_vec())
        );

        assert!(
            !state.background.get(&7).unwrap().workspaces[0].panes[0]
                .activity
                .has_unseen_output,
            "replay for the replacement must not affect the old pane"
        );
    }
}
