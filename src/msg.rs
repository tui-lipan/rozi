use tui_lipan::prelude::*;
use tui_lipan::{
    FileTreeExplorerFocusOrigin, FloatRect, ForwardedMouseEvent, TerminalLinkKind,
    TerminalPasteEvent,
};

use crate::input::Action;
use crate::layout::model::ResizeCorner;
use crate::layout::shared::{ClientId, SharedLayout};
use crate::pane::id::PaneId;
use crate::{control, session};

pub use crate::extension_installation::{ExtensionInstallOutcome, ExtensionUpdateOutcome};

/// Remote hosts in the Sessions picker: opening and managing them, and the connections doing so
/// starts.
#[derive(Clone, Debug)]
pub enum HostMsg {
    /// Show the picker's **Hosts** tab, opening the picker first if needed.
    Browse,
    /// Highlight a host row. The host rather than its position, because the list is rebuilt as
    /// connections settle.
    Select(crate::session::remote::RemoteTarget),
    /// Open a host's sessions, connecting it first unless it is connected already.
    Open(crate::session::remote::RemoteTarget),
    /// Open the *Add host* form.
    Add,
    /// Edit, contact again, forget, or disconnect the host the picker is on.
    Edit,
    Reconnect,
    Forget,
    Disconnect,
    /// A keystroke in one line of the host form, named rather than inferred so a stale render
    /// cannot route it into the line the cursor has already left.
    FormChanged(crate::state::HostFormField, InputEvent),
    FormClicked(crate::state::HostFormField),
    SubmitForm,
    CloseForm,
    /// Connection attempt `epoch` got further.
    Advanced {
        epoch: u64,
        stage: crate::state::ConnectStage,
    },
    /// Connection attempt `epoch` was answered.
    Answered {
        epoch: u64,
        rows: std::result::Result<Vec<crate::session::discovery::DiscoveredSession>, String>,
    },
    /// The hosts `~/.ssh/config` names, read when the picker opens.
    SshConfigRead(Vec<crate::session::remote::RemoteTarget>),
    /// What the user agreed to in question `session` reached its step number `step`.
    TaskAdvanced {
        session: String,
        step: usize,
    },
    /// That step is `done` bytes of `total` through.
    TaskProgressed {
        session: String,
        done: u64,
        total: u64,
    },
    /// Its card has shown long enough that it worked.
    TaskSettled {
        session: String,
    },
    TaskClose,
    /// Rozi was installed on a host, or was not, for the connection `connect_epoch` if there is one.
    Installed {
        session: String,
        target: crate::session::remote::RemoteTarget,
        connect_epoch: Option<u64>,
        result: std::result::Result<(), String>,
    },
    /// A key login the user agreed to was set up, or was not.
    KeyLogin {
        session: String,
        target: crate::session::remote::RemoteTarget,
        outcome: crate::session::remote::KeyLoginOutcome,
    },
}

#[derive(Clone)]
pub enum LinkedMsg {
    CancelPick,
    /// Capture the action shown on the row. A refresh cannot reverse a queued choice.
    Pick {
        epoch: crate::state::AttachmentId,
        workspace: usize,
        link: control::LinkedPaneRef,
        unlink: Option<PaneId>,
    },
}

#[derive(Clone)]
pub enum Msg {
    DesktopFontApplied(tui_lipan::host::ServiceResult<Vec<String>>),
    WindowPlaced(String),
    WindowOpened(tui_lipan::host::ServiceResult<tui_lipan::host::HostWindowId>),
    /// Another desktop window of this process chose a pane or workspace that this window shows.
    RevealFromWindow(crate::ops::window_registry::Reveal),
    /// A workspace tab drag has the pointer outside the window: the slot of the dragged tab.
    WorkspaceTabOutside(usize),
    /// A workspace tab drag ended in the window.
    WorkspaceTabDragEnded,
    GitDiff(crate::ops::git_diff::Message),
    #[cfg(all(unix, feature = "native-pane"))]
    NativePaneUpdated,
    #[cfg(all(unix, feature = "native-pane"))]
    NativePaneActivity(
        crate::session::protocol::PaneRef,
        crate::ops::native_panes::Activity,
    ),
    CommandLinkReady(CommandLink<Msg>),
    /// Capture the UI after the invoking picker has finished closing.
    UiScreenshotFrameReady,
    /// A public release newer than this build was found, by the check a client runs shortly after
    /// it starts or by one of the periodic re-checks that follow.
    ///
    /// Every client that finds one is told, so its Commands can offer the update; `announce` is set
    /// for the one client per release that also raises the toast.
    UpdateAvailable {
        update: crate::ops::update_check::AvailableUpdate,
        announce: bool,
    },
    /// The binary a relaunch would run was found and described itself, or was not found. Fenced by
    /// the dialog's generation.
    RelaunchCandidate {
        generation: u64,
        result: std::result::Result<crate::relaunch::candidate::Candidate, String>,
    },
    /// Restart rozi: run the relaunch the dialog planned. A plan that ends programs arms first.
    RelaunchConfirm,
    /// Close the Restart rozi dialog without relaunching.
    RelaunchCancel,
    /// Stop waiting for servers that have not answered a reservation or a commit.
    RelaunchAnswerTimeout {
        attempt: u64,
    },
    /// Take the next step of bringing a relaunched client's sessions back.
    RelaunchRestoreNext,
    /// A session a relaunched client had to upgrade was restarted on this build, or was not.
    RelaunchUpgraded {
        attempt: u64,
        result: std::result::Result<(), String>,
    },
    /// **Update rozi**'s worker reports progress. Fenced by the run's generation.
    SelfUpdateProgress {
        generation: u64,
        event: crate::state::SelfUpdateEvent,
    },
    /// **Update rozi**'s worker is done: the release it proved it installed, or why it did not.
    SelfUpdateFinished {
        generation: u64,
        result: std::result::Result<semver::Version, String>,
    },
    /// The installed release has been on the card long enough; turn the card into Restart rozi.
    SelfUpdateSettled {
        generation: u64,
    },
    /// Put the update card away while the update keeps going.
    SelfUpdateHide,
    /// The toast for a release installed in the background was clicked: offer the restart onto it.
    SelfUpdateRestart {
        version: semver::Version,
        /// That release's own release-wide note, if it has one.
        note: Option<String>,
    },
    /// Run a failed update again.
    SelfUpdateRetry,
    /// This install is about to join the anonymous weekly usage count for the first time, and this
    /// client is the one that tells the user. The client records the notice as shown once it has
    /// raised it; until then another launch may be told to show it again.
    UsageCountNotice,
    /// Time to look for a newer release again. Rescheduled from its own handler for as long as
    /// `[updates] check` stays on.
    UpdateCheckTick,
    /// Framework widget focus entered a pane, or left command-entered sidebar modality without
    /// entering one. Produced by the root focus-transition hook.
    FrameworkFocusEnteredPane(Option<PaneId>),
    /// The controlling terminal or console asked this client to go away (Unix `SIGHUP`/`SIGTERM`,
    /// Windows console close/logoff/shutdown). Delivered from
    /// [`crate::platform::server_lifecycle::on_hangup`]'s worker thread so the clean detach path
    /// runs instead of the process dying where it stands.
    DesktopActivate(Option<tui_lipan::host::ActivationToken>),
    Hangup,
    RunAction(Action),
    /// A pill in the minimized-pane tray was clicked: restore that pane and focus it.
    RestoreMinimizedPane(PaneId),
    /// One handoff or completion paint for a node-owned visual fade, never a frame ticker.
    RefreshPaintLayers,
    SchedulePaintRefresh(std::time::Duration),
    ClosePalette,
    CommandPaletteHandoffFinished {
        epoch: u64,
    },
    /// The handed-off command is still running a moment after it started.
    CommandPaletteHandoffRunning {
        epoch: u64,
    },
    CommandPaletteQueryChanged(String),
    CloseWelcome,
    OpenWelcomeGuide,
    Tutorial(crate::ops::welcome::TutorialMsg),
    CloseReleaseNotes,
    OpenReleaseNotesPage,
    ReleaseNotesTab(usize),
    CloseHelp,
    HelpQueryChanged(InputEvent),
    HelpTabSelected(usize),
    KeybindingSelect(String),
    KeybindingCapture(String),
    KeybindingCaptured(tui_lipan::KeyBinding),
    KeybindingSaveCaptured,
    KeybindingRetryCapture,
    KeybindingCancelCapture,
    KeybindingUnbind(String),
    KeybindingReset(String),
    KeybindingResetPrefix,
    KeybindingResetModifier,
    KeybindingResetAll,
    KeybindingResolveConflict(bool),
    KeybindingConfirmResetAll(bool),
    KeybindingCapturePrefix,
    KeybindingToggleConversion,
    KeybindingEditModifier,
    KeybindingStepModifier(isize),
    KeybindingSaveModifier,
    CloseSettings,
    SettingsEscape,
    SettingsQueryChanged(InputEvent),
    SettingsTabSelected(crate::state::SettingsTab),
    SettingsSelect(crate::state::SettingsAction),
    SettingsActivate(crate::state::SettingsAction),
    SettingsCycleChoice(crate::state::SettingsAction),
    SettingsChoiceSelect(usize),
    SettingsChoiceClearPreview,
    SettingsChoicePick(usize),
    SettingsChoiceSave,
    SettingsChoiceCancel,
    CloseExtensions,
    ExtensionsQueryChanged(InputEvent),
    ExtensionsTabSelected(usize),
    ExtensionsSelect(crate::state::ExtensionPickerRow),
    ExtensionsToggleSelected,
    ExtensionsOpenDetail,
    ExtensionsReload,
    ExtensionsOpenManifest,
    ExtensionsCopyReport,
    ExtensionsOpenLink,
    ExtensionsRemoveSelected,
    ExtensionsOpenInstall,
    ExtensionsInstallSourceChanged(InputEvent),
    ExtensionsInstallErrorScrollBy(isize),
    ExtensionsInstallErrorScrolled {
        offset: usize,
        max_offset: usize,
    },
    ExtensionsCloseInstall,
    ExtensionsSubmitInstall,
    ExtensionsInstallFinished(std::result::Result<ExtensionInstallOutcome, String>),
    ExtensionsCatalogLoaded {
        epoch: u64,
        result: std::result::Result<Vec<crate::extension_catalog::CatalogEntry>, String>,
    },
    /// Open Extensions on the report of one catalog extension, by manifest id.
    ExtensionsOpenReport(&'static str),
    ExtensionsSubmitCatalogInstall,
    ExtensionsManageCatalogEntry,
    ExtensionsCatalogInstallFinished {
        repository: String,
        result: std::result::Result<ExtensionInstallOutcome, String>,
    },
    ExtensionsUpdateSelected,
    ExtensionsUpdateAll,
    /// One extension of update run `run` finished, with its change and notification outcome.
    /// A result whose `run` is not the active one is ignored.
    ExtensionsUpdateFinished {
        run: u64,
        id: String,
        result: std::result::Result<ExtensionUpdateOutcome, String>,
    },
    /// Every extension of update run `run` finished, with each one's result in order.
    /// A result whose `run` is not the active one is ignored.
    ExtensionsUpdatesFinished {
        run: u64,
        results: Vec<(String, std::result::Result<ExtensionUpdateOutcome, String>)>,
    },
    ExtensionUpdateChecked {
        epoch: u64,
        id: String,
        check: crate::state::ExtensionUpdateCheck,
    },
    CloseExtensionDetail,
    CloseSettingsNumberEditor,
    DesktopSettingsSaved,
    /// The zoom keys last changed the font size at this instant, a save delay ago.
    FontSizeRested(std::time::Instant),
    /// The font size editor last changed at this instant, a preview delay ago.
    FontSizePreviewRested(std::time::Instant),
    /// An edit to the Settings number editor's field at this index.
    SettingsNumberChanged(usize, InputEvent),
    SettingsNumberStep {
        field: usize,
        direction: i8,
        select_value: bool,
    },
    /// Index of the numeric field to focus.
    SettingsNumberFocus(usize),
    SettingsPercentChanged(u16),
    SettingsPercentType(char),
    SettingsNumberApply,
    CloseThemePicker,
    /// Index into [`crate::config::theme_choices`]: preview the highlighted theme.
    PreviewTheme(Option<usize>),
    /// Index into [`crate::config::theme_choices`]: commit the chosen theme.
    SelectTheme(usize),
    ThemeTick,
    WorkbarTick,
    /// Advance the Agents sidebar's elapsed-time column. Self-rescheduling while the tab is showing
    /// a duration; see [`crate::update::sidebar::arm_agent_tick`].
    AgentTick,
    /// Scroll the Scrollable strip one more column while a dragged pane rests at its edge.
    DragEdgeScrollTick,
    /// Advance the shared alert-border/workspace-marker breathe phase.
    AlertPulseTick,
    /// Forward a pane's newest held pointer position when its next frame interval begins.
    /// See [`crate::pane::pty_events::pointer_flow`].
    PointerFlowTick(crate::pane::id::PaneId),
    PredictiveEchoTimeout(u64),
    /// The config watcher saw `config.toml` change on disk; reload it if the content differs.
    ConfigFileChanged,
    /// The installed extension set changed, from this client, another one, or the CLI; reload
    /// extensions unless this client's last scan already saw the change.
    ExtensionStoreChanged,
    /// Run one scheduled `WorkbarSegment::Command` refresh for the current configuration epoch.
    WorkbarCommandPoll {
        epoch: u64,
        command: crate::config::WorkbarCommand,
    },
    /// A scheduled workbar command produced its first output line (or blank on failure).
    WorkbarCommandOutput {
        epoch: u64,
        command: crate::config::WorkbarCommand,
        output: String,
    },
    SidebarTabSelected {
        panel: usize,
        index: usize,
    },
    SidebarTabReordered {
        panel: usize,
        event: DraggableTabReorderEvent,
    },
    SidebarTabTransferred(DraggableTabTransferEvent),
    SidebarTabDragStarted(tui_lipan::DraggableTabDragStartEvent),
    SidebarTabDragEnded(tui_lipan::DraggableTabDragEndEvent),
    SidebarDropZoneHover {
        side: crate::config::SidebarPosition,
        hovered: bool,
    },
    SidebarDropZoneDropped {
        side: crate::config::SidebarPosition,
        bar_id: Option<String>,
        index: usize,
    },
    SidebarUiEvent {
        epoch: u64,
        event: Box<Msg>,
    },
    SidebarManagerBack,
    SidebarManagerActivate(String),
    SidebarManagerQueryChanged(String),
    SidebarManagerSelect(String),
    /// Open the highlighted tab's settings from Sidebar tabs.
    SidebarManagerSettings,
    TabSettingsBack,
    TabSettingsQueryChanged(String),
    TabSettingsSelect(String),
    /// Edit a setting: flip a toggle, list a choice's values, or ask for a typed value.
    TabSettingsActivate(String),
    /// Put the highlighted setting back to its default.
    TabSettingsReset,
    /// Apply a value from an open choice list.
    TabSettingsChoose(String),
    /// Highlight a value in an open choice list.
    TabSettingsChoiceSelect(String),
    TabSettingPromptChanged(InputEvent),
    TabSettingPromptClose,
    TabSettingPromptSubmit,
    SidebarDockPanelsResized {
        side: crate::config::SidebarPosition,
        event: SplitterResizeEvent,
    },
    SidebarPanelsResized(SplitterResizeEvent),
    SidebarWidthResizing(SplitterResizeEvent),
    SidebarWidthResized(SplitterResizeEvent),
    SidebarPointerMoved(usize),
    /// A row in the sidebar's list was activated by Enter or by a click — `List` routes both
    /// through `on_activate`, so the two gestures cannot drift apart. The index is resolved
    /// against a freshly rebuilt row list, which is a pure function of `State`.
    SidebarRowActivate {
        panel: usize,
        index: usize,
    },
    /// Ctrl+click or Ctrl+Enter on a Worktrees row, which opens what a plain activation does not.
    /// Every other row treats it as a plain activation.
    SidebarRowCtrlActivate {
        panel: usize,
        index: usize,
    },
    /// The pointer entered or left a sidebar row, which is what reveals the ✕. Nested regions keep
    /// their parent hovered, so the row is the sole owner of this state.
    SidebarRowHover {
        panel: usize,
        index: usize,
        hovered: bool,
    },
    /// The pointer entered or left a sidebar row's ✕.
    SidebarCloseHover {
        panel: usize,
        index: usize,
        hovered: bool,
    },
    /// The ✕ on a sidebar row was clicked: arm a confirmation, or commit one already armed.
    SidebarRowClose {
        panel: usize,
        index: usize,
    },
    MenuStream(crate::ops::menu_streams::MenuStreamMsg),
    /// A `sidebar-publish` stream asks to join a stream tab. `ack` answers with the tab and
    /// producer it was admitted as, or the refusal to send back.
    SidebarStreamOpen {
        open: Box<crate::ops::sidebar_streams::StreamOpen>,
        sender: std::sync::mpsc::SyncSender<String>,
        ack: std::sync::mpsc::Sender<
            std::result::Result<
                (crate::config::SidebarTabId, String),
                crate::control::ControlResponse,
            >,
        >,
    },
    /// A stream producer's new snapshot of its rows.
    SidebarStreamSnapshot {
        stream_id: u64,
        tab: crate::config::SidebarTabId,
        producer: String,
        snapshot: crate::state::SidebarSnapshot,
    },
    /// A stream producer went away; its rows go with it, unless a newer stream replaced it.
    SidebarStreamClosed {
        stream_id: u64,
        tab: crate::config::SidebarTabId,
        producer: String,
    },
    /// The disclosure toggle on a hierarchical sidebar row was clicked: show or hide its children.
    SidebarRowExpanded {
        panel: usize,
        index: usize,
        expanded: bool,
    },
    SidebarRowSelected {
        panel: usize,
        index: usize,
    },
    /// The shared arm-then-confirm window lapsed for the arming identified by this token; whatever
    /// is still armed under it is dropped. See [`crate::ops::confirm`].
    ConfirmationExpired(u64),
    /// Escape while the sidebar or a pointer-focused explorer has focus: hand the keyboard back to
    /// the pane.
    SidebarBlur,
    /// The file tree regained focus after leaving its explorer input.
    SidebarTreeFocused,
    /// Periodic file/Git refresh while at least one tree tab is visible.
    SidebarTreeRefresh {
        epoch: u64,
    },
    SidebarExplorerFocus(Option<FileTreeExplorerFocusOrigin>),
    /// Tab / Shift-Tab while the row list has focus.
    SidebarCycleTab(bool),
    SidebarFocusPane(PaneId),
    SidebarLauncherActivate {
        config_epoch: u64,
        tab_id: crate::config::SidebarTabId,
        entry_index: usize,
    },
    SidebarTreeActivate {
        config_epoch: u64,
        tab_id: crate::config::SidebarTabId,
        path: String,
        /// Directories only expand; their activation must not run the tab's action.
        is_dir: bool,
    },
    /// Ctrl-activation inserts a file or directory path independently of the tab's click action.
    SidebarTreeInsertPath {
        config_epoch: u64,
        tab_id: crate::config::SidebarTabId,
        path: String,
    },
    /// A directory was expanded or collapsed, so the tab's remembered expansion can follow it.
    SidebarTreeToggle {
        tab_id: crate::config::SidebarTabId,
        path: String,
        expanded: bool,
    },
    SidebarCommandPoll {
        epoch: u64,
        tab_id: crate::config::SidebarTabId,
    },
    SidebarCommandOutput {
        epoch: u64,
        tab_id: crate::config::SidebarTabId,
        rows: Vec<crate::state::SidebarCommandRow>,
        /// A JSON command tab's rows, when its output parsed. `rows` then holds nothing.
        tree: Option<Vec<crate::state::SidebarRowSpec>>,
    },
    SidebarCommandRowActivate {
        config_epoch: u64,
        tab_id: crate::config::SidebarTabId,
        output_epoch: u64,
        line: String,
    },
    SidebarSessionsRefresh {
        epoch: u64,
    },
    SidebarSessionsDiscovered {
        epoch: u64,
        rows: std::result::Result<Vec<crate::session::discovery::DiscoveredSession>, String>,
        /// Per-probed-host outcome: `None` cleared the host's error, `Some(msg)` records why the
        /// probe failed. Empty when no remote host was probed (every group collapsed).
        host_status: Vec<(crate::session::remote::RemoteTarget, Option<String>)>,
    },
    SidebarSessionActivate(crate::session::discovery::DiscoveredSession),
    ThemeError(String),
    /// A failure on a worker thread, shown as an error toast. Worker threads must not write to
    /// stderr: it is the terminal the TUI is drawing on.
    BackgroundError {
        title: &'static str,
        message: String,
    },
    CloseSearch,
    SearchQueryChanged(String),
    SearchScanChunk {
        epoch: u64,
    },
    SearchNext(bool),
    SearchSelect(usize),
    SearchActivate(usize),
    SearchCycleScope,
    CloseRenamePane,
    RenamePaneChanged(InputEvent),
    SubmitRenamePane,
    CloseRenameSession,
    RenameSessionChanged(InputEvent),
    SubmitRenameSession,
    CloseSaveProfile,
    SaveProfileNameChanged(InputEvent),
    /// Capture the profile, naming the current session after it when that session is still
    /// temporary.
    SubmitSaveProfile,
    CloseProfilePicker,
    ProfilePickerQueryChanged(String),
    ProfilePickerSelect(usize),
    ProfilePickerSetDefault,
    ProfilePickerDelete,
    ProfilePickerApply,
    ProfilePickerOpenAs,
    ProfilePickerNew,
    SelectProfile(usize),
    CloseWorktrees,
    WorktreeQueryChanged(String),
    WorktreeSelect(usize),
    WorktreeActivate(usize),
    WorktreeOpenSelected,
    WorktreeOpenPane,
    WorktreeOpenLauncher,
    WorktreeRefresh,
    WorktreeTick,
    WorktreeCopyPath,
    WorktreeNew,
    WorktreeRemoveSelected,
    WorktreeUnlockSelected,
    WorktreeFormChanged(crate::state::WorktreeFormField, InputEvent),
    WorktreeFormClicked(crate::state::WorktreeFormField),
    WorktreeFormCycle(bool),
    WorktreeFormClose,
    WorktreeFormSubmit,
    WorktreeBranchesOpen,
    WorktreeBranchesClose,
    WorktreeBranchQuery(String),
    WorktreeBranchSelect(usize),
    WorktreeBranchActivate(usize),
    /// Add the directory the new-worktree form warned about to `.git/info/exclude`.
    WorktreeExclude,
    WorktreePreviewTick {
        epoch: u64,
        revision: u64,
    },
    SpatialMapClick(crate::state::WorkspaceId, Option<PaneId>, (i32, i32)),
    Saved(crate::ops::saved::Msg),
    CloseLayoutPicker,
    /// Highlight moved to a different layout row (keeps `set default` acting on the visible row).
    LayoutPickerSelect(Option<usize>),
    /// Enter: switch the active workspace to the highlighted layout and close the picker.
    SelectLayout(usize),
    /// Ctrl+F: persist the highlighted layout as the configured default.
    LayoutPickerSetDefault,
    ProfileSessionsDiscovered {
        epoch: u64,
        rows: Vec<crate::session::discovery::DiscoveredSession>,
    },
    HostMetadata {
        agents: Vec<crate::session::protocol::AgentSummary>,
        projects: Vec<crate::session::protocol::ProjectSummary>,
        target: crate::session::remote::RemoteTarget,
        generation: u64,
        rows: std::result::Result<Vec<crate::session::discovery::DiscoveredSession>, String>,
    },
    /// What a host's pull request lookups found, by the repository path each was asked about:
    /// this machine's with no target, another's from its monitor of `generation`.
    PullRequests {
        target: Option<crate::session::remote::RemoteTarget>,
        generation: Option<u64>,
        repositories:
            std::collections::BTreeMap<String, crate::git::pull_requests::WorktreeStatuses>,
    },
    /// Re-reads which repositories' pull requests the open agent views need.
    PullRequestTick,
    /// A changed read-only sweep of this machine's running session servers.
    LocalAgentMetadata(Option<crate::session::discovery::LocalAgentSnapshot>),
    CloseSessionPicker,
    /// Off-thread auto-refresh results for the open session picker, tagged with the opening's epoch.
    SessionsDiscovered {
        epoch: u64,
        rows: Vec<crate::session::discovery::DiscoveredSession>,
        host_status: crate::ops::session::HostProbeStatus,
    },
    SessionPickerQueryChanged(String),
    SessionPickerSelect(usize),
    SessionPickerActivate(usize),
    /// Open the Sessions picker row at this index in a new desktop window.
    SessionPickerActivateInNewWindow(usize),
    /// Show the Sessions picker tab at this index of [`crate::ops::session::session_picker_tabs`].
    SessionPickerTab(usize),
    /// Go to this client's scratch session from the picker (`Ctrl+T`, or `Enter` with nothing to
    /// pick): start it when there is none, switch to it when there already is.
    SessionPickerEphemeral,
    SessionPickerCreateFromQuery,
    SessionPickerKillSelected,
    RemoteSessionKilled {
        entry: crate::session::discovery::DiscoveredSession,
        result: std::result::Result<(), String>,
    },
    SessionPickerRestartSelected,
    SessionPickerDisconnectAttachment,
    SessionPickerNameCurrent,
    Host(HostMsg),
    CloseAgentPicker,
    PreviewPane(crate::state::AgentLocation),
    Linked(LinkedMsg),
    ClosePanePreview,
    CloseAgentConversations,
    AgentConversationsQueryChanged(String),
    /// Highlight a conversation, by id.
    AgentConversationsSelect(String),
    /// Read a conversation, by id, as a transcript.
    AgentConversationsOpen(String),
    /// Highlight one message of the open transcript.
    AgentConversationsMessage(crate::state::TranscriptMessage),
    /// Show all of a long transcript message, or only its first lines again.
    AgentConversationsToggle(crate::state::TranscriptMessage),
    /// From a transcript back to the list.
    AgentConversationsBack,
    /// Focus an agent's pane and close the view.
    AgentConversationsGoTo(crate::pane::id::PaneId),
    AgentPickerCycleFilter,
    AgentPickerTab(usize),
    AgentPickerQueryChanged(String),
    /// Move the Agents view's cursor. Carries the row's location rather than its index: the list is
    /// rebuilt from live panes and host-monitor polls that land on their own schedule, so an index
    /// can point at a different agent by the time it is used.
    AgentPickerSelect(crate::state::AgentLocation),
    AgentPickerActivate(crate::state::AgentLocation),
    /// The user clicked a desktop notification about `pane` of the session `session` was then.
    NotificationClicked {
        session: Option<crate::session::protocol::SessionInstanceId>,
        pane: crate::pane::id::PaneId,
    },
    /// Ctrl+Enter in the Agents view: switch to a background conversation, or reopen it in a new
    /// pane, whichever Enter does not.
    AgentPickerActivateOther(crate::state::AgentLocation),
    /// Rozi started or finished copying itself onto a host, after the user accepted the install
    /// offer. Drives the host's "installing…" status while the copy runs.
    RemoteInstallProgress {
        target: crate::session::remote::RemoteTarget,
        installing: bool,
    },
    /// OpenSSH asked for a password, a key passphrase, or a host-key confirmation on a connection
    /// this client owns. Raised from the askpass broker's worker thread, which blocks on the
    /// answer — see [`session::remote::askpass`].
    RemoteAskpassPrompt {
        id: u64,
        /// Which ssh invocation is asking, so its three retries read as one conversation and the
        /// next connection starts a fresh one.
        session: String,
        /// Reconnect attachment that owns this prompt. A stale epoch is refused automatically.
        attach_epoch: Option<u64>,
        /// The connection the user asked for that raised this prompt. One that was called off
        /// since is refused automatically.
        connect_epoch: Option<u64>,
        kind: session::remote::AskpassKind,
        prompt: String,
    },
    /// The prompt went unanswered long enough that the helper gave up on it; take its modal down
    /// rather than leaving a dialog whose ssh has already failed.
    RemoteAskpassExpired {
        id: u64,
    },
    RemoteAskpassChanged(InputEvent),
    SubmitRemoteAskpass,
    /// Answer a prompt that is chosen rather than typed with `yes` or `no`. Distinct from
    /// [`Msg::CancelRemoteAskpass`]: a refusal is an answer this ssh gets, while cancelling gives
    /// up on the connection that raised it and silences the retries it would ask for.
    AnswerRemoteAskpass(bool),
    /// Turn down key login on this host for good.
    NeverOfferKeyLogin,
    CancelRemoteAskpass,
    CloseCollaboration,
    CollaborationQueryChanged(String),
    CollaborationSelect(usize),
    CollaborationGrant(usize),
    CollaborationDecline(usize),
    /// Remove the roster's `index`-th client from the session; the first one arms, the second sends.
    CollaborationKick(usize),
    /// Move the highlight in the follow prompt raised by attaching to a session someone else is
    /// driving.
    FollowPromptSelect(usize),
    /// Commit the highlighted choice from that prompt.
    FollowPromptChoose(usize),
    FocusPane(PaneId),
    PanSpatial(f32, f32),
    EndPanSpatial,
    ClosePopup,
    /// A `[keys]` `exec` command finished badly. It runs with no pane to print into, so the toast
    /// is the only thing standing between a broken binding and silence.
    UserCommandFailed {
        message: String,
    },
    /// A Screenshot pane or Screenshot UI action wrote `path`, off the UI thread.
    ScreenshotSaved {
        target: crate::state::ScreenshotTarget,
        path: std::path::PathBuf,
    },
    OpenScreenshot(std::path::PathBuf),
    /// A file a link named on the session host was copied here to open, off the UI thread.
    RemoteFileFetched(std::result::Result<std::path::PathBuf, String>),
    ScreenshotFailed {
        error: String,
    },
    CloseRecordingMark,
    RecordingMarkChanged(InputEvent),
    SubmitRecordingMark,
    /// A mark's blink on the recording dot is over, unless a later mark restarted it.
    AgentHandoffEnded {
        target: crate::state::HandoffTarget,
        revision: u64,
    },
    RecordingMarkBlinkEnded {
        revision: u64,
    },
    /// The framework painted a frame while this UI records itself.
    UiRecordingFrame(tui_lipan::PaintedFrame),
    /// The frame-rate ceiling of UI recording `id` allows its waiting frame now, if `revision` is
    /// still the timer it armed.
    UiRecordingFlush {
        id: u64,
        revision: u64,
    },
    /// Look at UI recording `id`'s deadline and writer between frames.
    UiRecordingPoll {
        id: u64,
    },
    /// A UI recording's file is complete. `notify` shows it as a toast.
    UiRecordingFinished {
        stopped: control::UiRecordingStopped,
        notify: bool,
    },
    HoverPane(PaneId, KeyMods),
    /// The pointer moved over a pane, told about once a second for [`crate::ops::presence`].
    PersonActed,
    BeginMove(PaneId, FloatRect, u16, u16, u16, u16, bool),
    /// Move a dragged pane by fractional cell deltas `(dx, dy)` and report whether the pointer is
    /// currently outside the host window bounds.
    MovePane(PaneId, f32, f32, bool),
    /// Finish a pane drag at `(x, y)` and report whether the release occurred outside the window.
    EndMove(PaneId, u16, u16, bool),
    BeginResize(PaneId, ResizeCorner, u16, u16, bool),
    ResizePane(PaneId, ResizeCorner, u16, u16, f32, f32),
    EndResize(PaneId),
    BeginResizeSplit(PaneId, bool, u16, u16),
    /// Drag a tiled split boundary: (left/top pane, horizontal_split, from_x, from_y, exact_x, exact_y).
    ResizeSplit(PaneId, bool, u16, u16, f32, f32),
    /// Grab a tiled split junction: pane representatives for horizontal/vertical tree splits,
    /// followed by the drag origin (x, y).
    BeginResizeSplitJunction(Vec<PaneId>, Vec<PaneId>, u16, u16),
    /// Drag a tiled split junction: (from_x, from_y, exact_x, exact_y).
    ResizeSplitJunction(u16, u16, f32, f32),
    EndResizeSplit,
    /// Grab the scratchpad's top edge to resize its height: drag origin y (root coordinates).
    BeginScratchResize(u16),
    /// Drag the scratchpad's top edge: (from_y, y) in root coordinates.
    ScratchResize(u16, u16),
    EndScratchResize,
    FinishOpen(u64, PaneId, u64),
    ActivatePane(u64, PaneId, u64),
    PruneClosed(u64, PaneId, u64),
    CopyFeedbackExpired(u64, PaneId, u64),
    PanePaste(PaneId, TerminalPasteEvent),
    MouseCopyFinished(tui_lipan::host::ServiceResult<tui_lipan::host::ClipboardSelection>),
    PaneClipboardRead {
        id: PaneId,
        local: bool,
        generation: u64,
        epoch: u64,
        ticket: u64,
        content: tui_lipan::host::ServiceResult<Option<tui_lipan::ClipboardContent>>,
    },
    PaneUrlOpened(tui_lipan::host::ServiceResult),
    AttachmentUploadFinished(std::result::Result<(), String>),
    PaneInput(PaneId, TerminalInputEvent),
    PaneKey(PaneId, KeyEvent),
    PaneLinkActivate(PaneId, TerminalLinkKind, std::sync::Arc<str>),
    PaneLinkHover(PaneId, Option<(TerminalLinkKind, std::sync::Arc<str>)>),
    OpenAgentRequest(String),
    /// Forward one configured prefix key after the hidden `<prefix> <prefix>` chord matches.
    ForwardPrefix(KeyEvent),
    PaneMouse(PaneId, ForwardedMouseEvent),
    /// A mouse press or drag over the copy-mode pane's terminal.
    PaneSelection(PaneId, TerminalSelectionEvent),
    PaneResize(PaneId, u16, u16),
    PaneScroll(PaneId, usize),
    ControlRequest(control::ControlEnvelope),
    /// Control-listener authorization for a request carrying extension provenance, a worker
    /// credential, or arriving over a remote runtime's extension bridge.
    AuthorizeExtensionControl {
        provenance: Option<crate::control::ExtensionProvenance>,
        credential: Option<String>,
        origin: control::RequestOrigin,
        reply: std::sync::mpsc::Sender<
            std::result::Result<Option<control::ExtensionGrant>, control::ControlResponse>,
        >,
    },
    /// An extension process opened a `subscribe` stream. A placed worker's reply carries its
    /// binding, which filters the events it hears.
    ExtensionSubscriptionOpen {
        id: u64,
        provenance: crate::control::ExtensionProvenance,
        worker: Option<crate::control::WorkerId>,
        cancel: std::sync::mpsc::SyncSender<()>,
        reply: std::sync::mpsc::Sender<
            std::result::Result<Option<crate::state::WorkerBinding>, control::ControlResponse>,
        >,
    },
    ExtensionSubscriptionClosed {
        id: u64,
    },
    /// Something an extension runtime connection learned: it is ready, it failed, it ended, or the
    /// runtime sent a message. Ignored unless `epoch` is that host's current connection.
    ExtensionRuntime {
        host: crate::state::HostKey,
        epoch: u64,
        event: crate::extension_runtime::client::RuntimeEvent,
    },
    /// A placed service's restart or a runtime's reconnect is due.
    PlacementTick,
    /// A pane's program opened a `publish` stream. The sender carries activations back to it.
    PublishStreamOpen {
        stream_id: u64,
        requested_pane: Option<crate::pane::id::PaneId>,
        source_session: Option<crate::session::protocol::SessionInstanceId>,
        kind: crate::session::protocol::PublisherKind,
        name: Option<String>,
        extension: Option<crate::control::ExtensionProvenance>,
        worker: Option<crate::control::WorkerId>,
        sender: std::sync::mpsc::SyncSender<String>,
        ack: std::sync::mpsc::Sender<
            std::result::Result<crate::pane::id::PaneId, control::ControlResponse>,
        >,
    },
    /// One row list from an open stream, replacing whatever that pane published before.
    PublishedRowsReported {
        responses: Vec<control::PublishedAgentResponse>,
        stream_id: u64,
        pane_id: crate::pane::id::PaneId,
        rows: Vec<crate::session::protocol::PublishedRow>,
    },
    /// A `publish` stream ended, withdrawing the pane's rows.
    PublishStreamClosed {
        stream_id: u64,
        pane_id: crate::pane::id::PaneId,
    },
    /// An external program opened a `pick` stream.
    PickStreamOpen {
        id: u64,
        title: Option<String>,
        placeholder: Option<String>,
        empty: Option<String>,
        width: Option<u16>,
        actions: Vec<crate::control::pick::PickAction>,
        tabs: Vec<crate::control::pick::PickTab>,
        tab: Option<String>,
        report_query: bool,
        preview: bool,
        multi: bool,
        extension: Option<crate::control::ExtensionProvenance>,
        worker: Option<crate::control::WorkerId>,
        sender: crate::state::PickReply,
        ack: std::sync::mpsc::Sender<control::ControlResponse>,
    },
    /// A `prompt` stream asks for one line of text. It shares the picker's state and reply
    /// stream, opening straight onto the prompt.
    PromptStreamOpen {
        id: u64,
        prompt: crate::control::pick::PickPromptFields,
        extension: Option<crate::control::ExtensionProvenance>,
        worker: Option<crate::control::WorkerId>,
        sender: crate::state::PickReply,
        ack: std::sync::mpsc::Sender<control::ControlResponse>,
    },
    /// The picker's filter text changed; mirrored so a rebuild can restore it.
    PickQueryChanged(String),
    /// An action chord fired in the picker; the index is into `PickState::actions`.
    PickActionKey(usize),
    /// Editing the text prompt an action raised.
    PickPromptChanged(tui_lipan::InputEvent),
    /// Accepting that prompt, reporting its text to the caller.
    PickPromptSubmit,
    /// Dismissing it, which returns to the picker without reporting anything.
    PickPromptCancel,
    /// A row list from an open `pick` stream, for the named tab when the picker has tabs.
    PickRowsReported {
        id: u64,
        tab: Option<String>,
        rows: Vec<crate::control::pick::PickRow>,
        /// The search text these rows answer, by the number it was reported with.
        query_seq: Option<u64>,
    },
    PickPreviewReported {
        id: u64,
        tab: Option<String>,
        preview: crate::control::pick::PickPreview,
    },
    PickPreviewDue(u64, u64),
    PickPreviewScroll(usize),
    /// A tab of the picker was chosen; the index is into `PickState::pages`.
    PickTabSelected(usize),
    /// A `pick` stream closed.
    PickStreamClosed {
        id: u64,
    },
    ClosePick,
    PickSelect(usize),
    PickMark(Option<usize>),
    PickSubmitMarks,
    PickActivate(usize),
    ServicesTick {
        epoch: u64,
    },
    ServiceRestartDue {
        epoch: u64,
        name: String,
    },
    SessionConnected {
        epoch: u64,
        name: String,
        client: session::client::SessionClient,
    },
    /// The private client-owned scratchpad PTY host stopped unexpectedly.
    ScratchRuntimeFailed(String),
    SessionDisconnected {
        epoch: u64,
        name: String,
    },
    /// Retry an in-place reconnect for the current remote session after the automatic window
    /// ended in `Unreachable`. The retained panes stay on screen.
    RetrySessionReconnect,
    /// The original remote server is confirmed gone; explicitly seed a replacement from the
    /// retained client state.
    RecreateLostRemoteSession,
    /// Cancel an in-flight reconnect, leave the session offline, and open Sessions.
    AbandonSessionReconnect,
    DrainSessionFrames {
        epoch: u64,
        mailbox: std::sync::Arc<session::client::InboundMailbox>,
    },
    SessionAttachFailed {
        epoch: u64,
        message: String,
    },
    /// The grace period for attach `epoch` ran out: stop holding the previous session's picture
    /// and show the Connecting scene. See [`crate::state::ConnectHold`].
    ConnectHoldElapsed(u64),
    SessionLost {
        epoch: u64,
        message: String,
    },
    SessionAttached {
        epoch: u64,
        session_instance: session::protocol::SessionInstanceId,
        session: String,
        client_id: ClientId,
        panes: Vec<session::protocol::PaneMeta>,
        layout_rev: u64,
        layout: Option<SharedLayout>,
        controller: Option<ClientId>,
        clients: Vec<session::protocol::ClientInfo>,
        input_locked: bool,
        allow_takeover: bool,
        read_only: bool,
        origin: session::origin::SessionOrigin,
        /// Whether a handoff token the attach presented claimed its reserved slot; `None` when it
        /// presented none.
        handoff_claimed: Option<bool>,
    },
    SessionOriginSet {
        epoch: u64,
        origin: session::origin::SessionOrigin,
    },
    SessionPaneMetadata {
        epoch: u64,
        local: bool,
        meta: crate::session::protocol::PaneMeta,
        cell_width: u16,
        cell_height: u16,
    },
    SessionLayoutCommitted {
        epoch: u64,
        rev: u64,
        author: ClientId,
        layout: SharedLayout,
        /// See [`crate::session::protocol::ServerMessage::LayoutCommitted`].
        live: bool,
    },
    SessionLayoutRejected {
        epoch: u64,
        current_rev: u64,
        layout: Option<SharedLayout>,
    },
    SessionDragChanged {
        epoch: u64,
        author: ClientId,
        drag: Option<crate::layout::shared::RemoteDrag>,
    },
    SessionControllerChanged {
        epoch: u64,
        controller: Option<ClientId>,
        reason: session::protocol::ControllerChangeReason,
    },
    SessionClientsChanged {
        epoch: u64,
        clients: Vec<session::protocol::ClientInfo>,
        input_locked: bool,
        allow_takeover: bool,
    },
    /// A client borrowed a shared pane's size, or the pane got its own back.
    SessionPaneFitChanged {
        epoch: u64,
        pane_id: PaneId,
        generation: u64,
        fit: Option<session::protocol::PaneFit>,
    },
    /// Another client asked this (controller) client for the layout-control lease.
    SessionControlRequested {
        epoch: u64,
        from: ClientId,
    },
    /// This client's pending control request was declined by the controller.
    SessionControlDeclined {
        epoch: u64,
    },
    /// The server reserved this client's slot for the process that replaces it (see
    /// [`crate::ops::relaunch`]). `error` is set when it refused.
    SessionHandoffPrepared {
        epoch: u64,
        request_id: u64,
        token: String,
        /// How long the server holds the slot once this client has gone.
        hold: std::time::Duration,
        error: Option<String>,
    },
    /// The server discarded a reservation this client took back.
    SessionHandoffAborted {
        epoch: u64,
        request_id: u64,
    },
    /// The server committed this client's reserved slot, or refused to (`error`).
    SessionHandoffCommitted {
        epoch: u64,
        request_id: u64,
        error: Option<String>,
    },

    SessionPing {
        epoch: u64,
        seq: u64,
    },
    /// The server's answer to a mark sent behind a control send's input (see
    /// [`crate::ops::capture_wait`]).
    SessionInputMarked {
        epoch: u64,
        token: u64,
    },
    /// Look again at every pending pane wait.
    CaptureWaitTick,
    SessionNotifications {
        epoch: u64,
        session_instance: session::protocol::SessionInstanceId,
        session: String,
        notifications: Vec<crate::control::SessionNotification>,
    },
    SessionEvent {
        epoch: u64,
        event: crate::session::protocol::SessionEvent,
    },
    /// The session's agent requests, without their text.
    AgentRequestsChanged {
        epoch: u64,
        requests: Vec<crate::control::AgentRequestSummary>,
        server_now_unix_ms: u64,
    },
    /// The deployed actions a session offers for the palette.
    SessionActions {
        epoch: u64,
        actions: Vec<crate::control::PaletteAction>,
    },
    /// The control-socket caller of an envelope that named one has hung up.
    ControlCallerGone {
        caller: u64,
    },
    /// A person chose a deployed action from the palette.
    RunPaletteAction(String),
    /// The session server answered a runtime metrics request.
    SessionRuntimeMetrics {
        epoch: u64,
    },
    /// Republish the DevTools App tab while DevTools is open, so its rows keep moving when pane
    /// output is all that happens and no app view runs.
    DevtoolsMetricsTick,
    /// A server message this build does not know. The session stays attached and nothing changes.
    SessionIgnored,
    /// Trailing-edge flush of debounced controller pane resizes (see `pty_events::handle_pane_resize`).
    FlushPaneResizes {
        epoch: u64,
        generation: u64,
    },
    /// Trailing-edge flush of the controller's shared layout.
    FlushLayoutCommit {
        epoch: u64,
    },
    SessionSpawnResult {
        epoch: u64,
        pane_id: PaneId,
        local: bool,
        generation: u64,
        pid: Option<u32>,
        ok: bool,
        error: Option<String>,
    },
    /// Fallback deadline for a queued replay input (see
    /// [`crate::state::State::pending_replay_inputs`]): if the pane's shell has not reported its
    /// first prompt by now (no OSC 133 integration), write the command as plain type-ahead.
    ReplayInputDeadline {
        epoch: u64,
        pane_id: PaneId,
        generation: u64,
    },
    /// Fallback deadline for a held `new-pane` control reply (see
    /// [`crate::state::State::pending_spawn_replies`]): the spawn result has not arrived, so answer
    /// with the readiness the pane actually reached rather than leaving the caller to time out.
    SpawnReplyDeadline {
        epoch: u64,
        pane_id: PaneId,
        local: bool,
        generation: u64,
    },
    TerminalPresented(Vec<tui_lipan::PresentedTerminal>),
    SessionOutput {
        media: Option<crate::session::protocol::OutputMedia>,
        metadata: crate::session::protocol::OutputMetadata,
        epoch: u64,
        pane_id: PaneId,
        local: bool,
        generation: u64,
        bytes: Vec<u8>,
    },
    SessionResized {
        epoch: u64,
        pane_id: PaneId,
        local: bool,
        generation: u64,
        cols: u16,
        rows: u16,
        /// The pane's cell size, which its images are laid out against. `None` when the server
        /// has none.
        cell: Option<tui_lipan::TerminalCellSize>,
    },
    SessionPaneReset {
        epoch: u64,
        pane_id: PaneId,
        generation: u64,
        cols: u16,
        rows: u16,
        /// See [`Msg::SessionResized`]'s `cell`.
        cell: Option<tui_lipan::TerminalCellSize>,
        /// True when Phase 2 binary scrollback history will follow this viewport-only reset.
        history_pending: bool,
    },
    /// Validated binary scrollback history snapshot decoded off the UI thread.
    SessionPaneHistorySnapshot {
        epoch: u64,
        pane_id: PaneId,
        generation: u64,
        snapshot: std::sync::Arc<std::sync::Mutex<Option<tui_lipan::TerminalHistorySnapshot>>>,
    },
    /// Binary history snapshot reassembly or decode failed; ask the server for a per-pane VT replay.
    SessionPaneHistoryFallback {
        epoch: u64,
        pane_id: PaneId,
        generation: u64,
    },
    /// Hydrate one bounded slice of pending binary scrollback history on `epoch`.
    HistoryHydrationTick {
        epoch: u64,
    },
    SessionExited {
        epoch: u64,
        pane_id: PaneId,
        local: bool,
        generation: u64,
        code: i32,
    },
    SessionPaneLoggingChanged {
        epoch: u64,
        pane_id: PaneId,
        local: bool,
        generation: u64,
        enabled: bool,
        path: Option<String>,
        error: Option<String>,
    },
    /// Drag and drop with the host terminal and the programs in panes.
    DragAndDrop(crate::update::drag_and_drop::Msg),
    SessionProgramStatusChanged {
        epoch: u64,
        pane_id: crate::pane::id::PaneId,
        local: bool,
        generation: u64,
        /// Initial attach baseline, applied without attention or historical notifications.
        initial: bool,
        snapshot: tui_lipan::ProgramStatusSnapshot,
    },
    SessionPaneRuntimeChanged {
        epoch: u64,
        pane_id: PaneId,
        local: bool,
        generation: u64,
        agents: Vec<crate::session::protocol::AgentRecord>,
        state: crate::session::protocol::PaneRuntimeState,
    },
    SessionAgentReportResult {
        epoch: u64,
        request_id: u64,
        response: crate::control::ControlResponse,
    },
    SessionSendMouseResult {
        epoch: u64,
        request_id: u64,
        response: crate::control::ControlResponse,
    },
    /// A session server answered a control request this UI forwarded to it.
    SessionAttachedControlResult {
        epoch: u64,
        request_id: u64,
        response: crate::control::ControlResponse,
    },
    /// The session server handed this UI a layout write because it holds layout control.
    SessionRelayedControl {
        epoch: u64,
        relay_id: u64,
        request: crate::control::ControlRequest,
    },
    /// This UI finished a relayed layout write; the answer goes back to the server.
    RelayedControlAnswered {
        epoch: u64,
        relay_id: u64,
        response: crate::control::ControlResponse,
    },
    /// A remote directory listing arrived; feeds the sidebar file tree's provided entry source.
    SessionDirectoryListing {
        epoch: u64,
        path: String,
        entries: Vec<crate::session::protocol::WireDirEntry>,
        error: Option<String>,
    },
    /// A remote repository change scan arrived; feeds the file tree's `Changes` projection.
    SessionChangeListing {
        epoch: u64,
        root: String,
        changes: Vec<crate::session::protocol::WireChange>,
        error: Option<String>,
    },
    SessionWorktreeResult {
        epoch: u64,
        request_id: u64,
        result: crate::session::protocol::WorktreeResult,
    },
    /// The file tree needs a directory it does not have yet (emitted by the widget).
    SidebarTreeEntryRequest {
        epoch: u64,
        path: String,
    },
    SessionError {
        epoch: u64,
        message: String,
    },
    /// The session's controller removed this client. The server closes the connection right after,
    /// so this leaves the session deliberately instead of treating the drop as a fault to reconnect.
    SessionEvicted {
        epoch: u64,
        message: String,
    },
    SessionRenamed {
        epoch: u64,
        session: String,
    },
    /// A pane recording in a session ended on its own.
    SessionRecordingEnded {
        epoch: u64,
        stopped: crate::control::RecordingStopped,
    },
    /// Client-owned SSH port-forwarding events and overlay actions.
    Ports(crate::ops::ports::PortMsg),
    Peers(crate::ops::peers::PeerMsg),
    /// Open, act on, or close the right-click menu.
    ContextMenu(crate::ops::context_menu::ContextMenuMsg),
    Transfer(crate::update::transfer::Msg),
    /// In-app session sharing picker actions.
    Sharing(crate::update::sharing::Msg),
    /// The dialog that lets a phone in.
    PhonePairing(crate::update::phone_pairing::Msg),
}
