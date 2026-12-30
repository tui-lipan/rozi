//! Input: the app-level [`Action`] vocabulary and the routing that decides whether a key runs one
//! or is forwarded to the focused pane's PTY.

pub mod copy_mode;
pub mod routing;
pub mod send_keys;
pub mod send_mouse;

use tui_lipan::host::WindowZoom;

use crate::layout::model::{Direction, SplitAxis};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    Spawn,
    /// Spawn a new pane already floating, centered on the mouse pointer.
    SpawnFloat,
    /// Choose an agent to start in a new pane on the session host.
    OpenAgentPane,
    /// Split the focused pane along this axis: `Horizontal` opens the new pane to its right,
    /// `Vertical` below it. Only Dwindle has splits to choose; elsewhere it acts as [`Self::Spawn`].
    Split(SplitAxis),
    RespawnPane,
    TogglePaneLogging,
    /// Give a pane another client borrowed its own size back.
    RestorePaneSize,
    Close,
    Focus(Direction),
    /// Directional focus that stays on the current pane when no spatial candidate exists.
    FocusNoWrap(Direction),
    /// Move focus in `Direction`, unless the focused pane runs a split-aware program from the
    /// resolved built-in, extension, or user policy, in which case forward the matching
    /// `Ctrl-h/j/k/l` to it. Lets one binding navigate rozi panes and editor-managed splits.
    SmartFocus(Direction),
    FocusNextBlockedPane,
    /// Go to the next agent that needs the user - blocked, failed, or finished unseen - in any
    /// session or on any connected host, switching sessions when it is elsewhere.
    FocusNextAgentNeedingAttention,
    Move(Direction),
    SwitchWorkspace(usize),
    MoveToWorkspace(usize),
    /// Move every pane (and the workspace name) from the active workspace into the target slot,
    /// then switch there. Triggered by `Ctrl+Shift+1`–`9` in prefix/modifier mode.
    RelocateWorkspace(usize),
    /// Move a workspace from one slot to another, shifting the slots between. Dropping a workspace
    /// tab between others.
    MoveWorkspace(usize, usize),
    ToggleFloat,
    TogglePin,
    /// Minimize the focused floating pane to the corner tray.
    MinimizePane,
    /// Restore the pane minimized most recently.
    RestoreMinimized,
    /// Minimize every floating pane on screen, or restore them all when none is on screen.
    ToggleMinimizeAll,
    ToggleFullscreen,
    RenamePane,
    MovePaneToSession,
    RenameWorkspace,
    Paste,
    Zoom(WindowZoom),
    NewWindow,
    TearOffPane,
    TearOffWorkspace,
    ReturnWorkspace,
    /// Trade slots with the directional neighbor, keeping the layout's shape. Contrast [`Self::Move`],
    /// which lifts the pane out and re-inserts it beside that neighbor, reshaping the tree.
    Swap(Direction),
    CycleFocus(bool),
    /// Go to the next (`true`) or previous session this client has open, always in the same order.
    CycleSession(bool),
    PromoteToMaster,
    FlipSplit,
    /// Grow (`true`) or shrink the focused pane against its immediate sibling.
    AdjustRatio(bool),
    EnterResizeMode,
    ToggleLayout,
    SpatialBookmarks,
    SpatialMinimap,
    SpatialOverview,
    SpatialTidy,
    SpatialZoom(bool),
    OpenLayoutPicker,
    EnterCopyMode,
    EnterHintMode,
    ToggleScratchpad,
    OpenSearch,
    /// Open the focused pane's context menu.
    OpenContextMenu,
    SaveProfile,
    OpenProfilePicker,
    OpenWorktrees,
    ApplyProfile,
    OpenSessionPicker,
    /// Go back to the session left most recently, so pressing it again returns.
    PreviousSession,
    /// Walk this client's focus history forward (true) or back.
    Jump(bool),
    OpenPorts,
    LinkPane,
    GoToLinkedSource,
    OpenLinkedWorkspace,
    /// The global Agents view: every agent this client knows about, here and on every connected
    /// host, with `Enter` landing on the one under the cursor.
    OpenAgentPicker,
    /// The requests between the session's agents, and each chain of them as a sequence diagram.
    OpenAgentConversations,
    /// Manage trusted cross-machine agent peers, local identity, and live reverse bridges.
    OpenAgentPeers,
    OpenCollaborators,
    OpenSharing,
    PairedDevices,
    PairPhone,
    RenameSession,
    NewTemporarySession,
    RequestControl,
    GrantControl,
    ToggleControlTakeover,
    ToggleInputLock,
    Quit,
    KillWorkspace,
    KillSession,
    /// Shut down the current session's server and immediately recreate it, staying attached.
    RestartSession,
    /// Restart an older attached session onto this binary from its snapshot, staying attached.
    UpgradeSession,
    OpenThemePicker,
    OpenSettings,
    OpenExtensions,
    /// Install the newer release a check found, in a popup, with this install's own updater.
    UpdateRozi,
    /// Replace this client with the installed rozi, coming back to the same sessions.
    RestartRozi,
    /// Show the notes of the release this build is.
    ShowReleaseNotes,
    /// Open the interactive quick tour and live-preview setup.
    OpenTutorial,
    OpenPowerTutorial,
    OpenAppearance,
    OpenAlerts,
    ToggleDoNotDisturb,
    TogglePalette,
    ToggleHelp,
    /// Toggle tui-lipan's built-in DevTools overlay (`ctx.toggle_devtools`).
    ToggleDevtools,
    ToggleTitles,
    CycleTitlebar,
    ToggleWorkbar,
    ToggleWorkbarGap,
    ToggleWorkbarBackground,
    ToggleWorkbarPosition,
    ToggleWorkbarPowerline,
    ToggleSidebar,
    ToggleLeftSidebar,
    ToggleRightSidebar,
    SidebarTabs,
    ToggleSidebarGap,
    ToggleSidebarBackground,
    ToggleSidebarBackgroundFollowsCanvas,
    CycleSidebarTabStyle,
    /// Move keyboard focus into the sidebar's row list. The sidebar is outside the Tab ring and
    /// click-to-focus, so this is the only way in.
    FocusSidebar,
    ToggleAnimations,
    ToggleNerdIcons,
    ToggleFocusOnHover,
    ToggleHighlightFocusedBackground,
    ToggleHighlightFocusedBorder,
    ToggleHighlightFocusedTitlebar,
    ToggleAgentNames,
    CycleBorderMode,
    CycleAlertBorder,
    CycleWorkbarAlert,
    CycleWorkbarAlertPaint,
    ToggleBackgroundFollowsTerminal,
    CycleBorderStyle,
    CycleFloatBorderStyle,
    CycleScratchBorderStyle,
    CycleFullscreenBorderStyle,
    CyclePickerBorderStyle,
    TogglePickerTabBackground,
    CyclePickerTabStyle,
    CyclePickerSelectionStyle,
    CycleTitleStyle,
    CycleWorkbarBadgeStyle,
    CycleWorkbarTabStyle,
    CycleWorkbarStyle,
    TogglePaneSynchronization,
    OpenConfigFile,
    ReloadExtensions,
    EditScrollback,
    CopyLastOutput,
    /// Scroll the focused pane's scrollback one page toward older output.
    ScrollPageUp,
    /// Scroll the focused pane's scrollback one page toward the live bottom.
    ScrollPageDown,
    /// Show the oldest retained line of the focused pane.
    ScrollToTop,
    /// Return the focused pane to its live bottom.
    ScrollToBottom,
    /// Save the focused pane's visible screen as a PNG, as `capture-pane --render png` draws it.
    ScreenshotPane,
    /// Save the whole client as drawn, without the palette that ran it, as a PNG.
    ScreenshotUi,
    /// Start recording the focused pane in its session server, or stop its recordings.
    TogglePaneRecording,
    /// Add a labelled mark to the focused pane's recordings.
    MarkPaneRecording,
    /// Start recording this whole UI as it paints, or stop that recording.
    ToggleUiRecording,
    /// Add a labelled mark to this UI's recording.
    MarkUiRecording,
    /// Runs `config.commands[index]`. The stable runtime id lives in config and is registered
    /// explicitly, so this index-bearing action remains `Copy`.
    RunNamedCommand(usize),
    /// Runs `config.user_commands[index]`. Defined only by `[keys]` table entries (see
    /// `crate::config::build_key_overrides`), so - like workspace digits - it has no static id
    /// and isn't independently rebindable or listed in `crate::commands::BUILTIN_COMMANDS`.
    RunUserCommand(usize),
}

const BINDABLE_ACTIONS: &[Action] = &[
    Action::Spawn,
    Action::SpawnFloat,
    Action::OpenAgentPane,
    Action::Split(SplitAxis::Horizontal),
    Action::Split(SplitAxis::Vertical),
    Action::RespawnPane,
    Action::TogglePaneLogging,
    Action::RestorePaneSize,
    Action::Close,
    Action::Focus(Direction::Left),
    Action::Focus(Direction::Down),
    Action::Focus(Direction::Up),
    Action::Focus(Direction::Right),
    Action::FocusNoWrap(Direction::Left),
    Action::FocusNoWrap(Direction::Down),
    Action::FocusNoWrap(Direction::Up),
    Action::FocusNoWrap(Direction::Right),
    Action::SmartFocus(Direction::Left),
    Action::SmartFocus(Direction::Down),
    Action::SmartFocus(Direction::Up),
    Action::SmartFocus(Direction::Right),
    Action::FocusNextBlockedPane,
    Action::FocusNextAgentNeedingAttention,
    Action::Move(Direction::Left),
    Action::Move(Direction::Down),
    Action::Move(Direction::Up),
    Action::Move(Direction::Right),
    Action::Swap(Direction::Left),
    Action::Swap(Direction::Down),
    Action::Swap(Direction::Up),
    Action::Swap(Direction::Right),
    Action::CycleFocus(true),
    Action::CycleFocus(false),
    Action::CycleSession(true),
    Action::CycleSession(false),
    Action::PromoteToMaster,
    Action::ToggleFloat,
    Action::TogglePin,
    Action::MinimizePane,
    Action::RestoreMinimized,
    Action::ToggleMinimizeAll,
    Action::ToggleFullscreen,
    Action::RenamePane,
    Action::MovePaneToSession,
    Action::RenameWorkspace,
    Action::Paste,
    Action::Zoom(WindowZoom::In),
    Action::Zoom(WindowZoom::Out),
    Action::Zoom(WindowZoom::Reset),
    Action::NewWindow,
    Action::TearOffPane,
    Action::TearOffWorkspace,
    Action::ReturnWorkspace,
    Action::FlipSplit,
    Action::AdjustRatio(true),
    Action::AdjustRatio(false),
    Action::EnterResizeMode,
    Action::ToggleLayout,
    Action::SpatialBookmarks,
    Action::SpatialMinimap,
    Action::SpatialOverview,
    Action::SpatialTidy,
    Action::SpatialZoom(true),
    Action::SpatialZoom(false),
    Action::OpenLayoutPicker,
    Action::EnterCopyMode,
    Action::EnterHintMode,
    Action::ToggleScratchpad,
    Action::OpenSearch,
    Action::OpenContextMenu,
    Action::SaveProfile,
    Action::OpenProfilePicker,
    Action::OpenWorktrees,
    Action::ApplyProfile,
    Action::OpenSessionPicker,
    Action::PreviousSession,
    Action::Jump(false),
    Action::Jump(true),
    Action::OpenPorts,
    Action::LinkPane,
    Action::GoToLinkedSource,
    Action::OpenLinkedWorkspace,
    Action::OpenAgentPicker,
    Action::OpenAgentConversations,
    Action::OpenAgentPeers,
    Action::OpenCollaborators,
    Action::OpenSharing,
    Action::PairedDevices,
    Action::PairPhone,
    Action::RenameSession,
    Action::NewTemporarySession,
    Action::RequestControl,
    Action::GrantControl,
    Action::ToggleControlTakeover,
    Action::ToggleInputLock,
    Action::Quit,
    Action::KillWorkspace,
    Action::KillSession,
    Action::RestartSession,
    Action::UpgradeSession,
    Action::OpenThemePicker,
    Action::OpenSettings,
    Action::OpenExtensions,
    Action::UpdateRozi,
    Action::RestartRozi,
    Action::ShowReleaseNotes,
    Action::OpenTutorial,
    Action::OpenPowerTutorial,
    Action::OpenAppearance,
    Action::OpenAlerts,
    Action::ToggleDoNotDisturb,
    Action::TogglePalette,
    Action::ToggleHelp,
    Action::ToggleDevtools,
    Action::ToggleTitles,
    Action::CycleTitlebar,
    Action::ToggleWorkbar,
    Action::ToggleWorkbarGap,
    Action::ToggleWorkbarBackground,
    Action::ToggleWorkbarPosition,
    Action::ToggleWorkbarPowerline,
    Action::ToggleSidebar,
    Action::ToggleLeftSidebar,
    Action::ToggleRightSidebar,
    Action::SidebarTabs,
    Action::ToggleSidebarGap,
    Action::ToggleSidebarBackground,
    Action::ToggleSidebarBackgroundFollowsCanvas,
    Action::CycleSidebarTabStyle,
    Action::FocusSidebar,
    Action::ToggleAnimations,
    Action::ToggleNerdIcons,
    Action::ToggleFocusOnHover,
    Action::ToggleHighlightFocusedBackground,
    Action::ToggleHighlightFocusedBorder,
    Action::ToggleHighlightFocusedTitlebar,
    Action::ToggleAgentNames,
    Action::CycleBorderMode,
    Action::CycleAlertBorder,
    Action::CycleWorkbarAlert,
    Action::CycleWorkbarAlertPaint,
    Action::ToggleBackgroundFollowsTerminal,
    Action::CycleBorderStyle,
    Action::CycleFloatBorderStyle,
    Action::CycleScratchBorderStyle,
    Action::CycleFullscreenBorderStyle,
    Action::CyclePickerBorderStyle,
    Action::TogglePickerTabBackground,
    Action::CyclePickerTabStyle,
    Action::CyclePickerSelectionStyle,
    Action::CycleTitleStyle,
    Action::CycleWorkbarBadgeStyle,
    Action::CycleWorkbarTabStyle,
    Action::CycleWorkbarStyle,
    Action::TogglePaneSynchronization,
    Action::OpenConfigFile,
    Action::ReloadExtensions,
    Action::EditScrollback,
    Action::CopyLastOutput,
    Action::ScrollPageUp,
    Action::ScrollPageDown,
    Action::ScrollToTop,
    Action::ScrollToBottom,
    Action::ScreenshotPane,
    Action::ScreenshotUi,
    Action::TogglePaneRecording,
    Action::MarkPaneRecording,
    Action::ToggleUiRecording,
    Action::MarkUiRecording,
];

impl Action {
    /// Stable kebab-case id for config binding (`[keys]`) and command registration. Returns
    /// `None` for actions that are not individually rebindable (workspace switch/move are
    /// range-generated; theme selection is opened through the picker).
    pub fn id(self) -> Option<&'static str> {
        use Direction::{Down, Left, Right, Up};
        Some(match self {
            Action::Spawn => "spawn",
            Action::SpawnFloat => "spawn-float",
            Action::OpenAgentPane => "open-agent-pane",
            Action::Split(SplitAxis::Horizontal) => "split-right",
            Action::Split(SplitAxis::Vertical) => "split-down",
            Action::RespawnPane => "respawn-pane",
            Action::TogglePaneLogging => "toggle-pane-logging",
            Action::RestorePaneSize => "restore-pane-size",
            Action::Close => "close",
            Action::Focus(Left) => "focus-left",
            Action::Focus(Down) => "focus-down",
            Action::Focus(Up) => "focus-up",
            Action::Focus(Right) => "focus-right",
            Action::FocusNoWrap(Left) => "focus-left-no-wrap",
            Action::FocusNoWrap(Down) => "focus-down-no-wrap",
            Action::FocusNoWrap(Up) => "focus-up-no-wrap",
            Action::FocusNoWrap(Right) => "focus-right-no-wrap",
            Action::SmartFocus(Left) => "smart-focus-left",
            Action::SmartFocus(Down) => "smart-focus-down",
            Action::SmartFocus(Up) => "smart-focus-up",
            Action::SmartFocus(Right) => "smart-focus-right",
            Action::FocusNextBlockedPane => "focus-next-blocked-pane",
            Action::FocusNextAgentNeedingAttention => "focus-next-agent-needing-attention",
            Action::Move(Left) => "move-left",
            Action::Move(Down) => "move-down",
            Action::Move(Up) => "move-up",
            Action::Move(Right) => "move-right",
            Action::Swap(Left) => "swap-left",
            Action::Swap(Down) => "swap-down",
            Action::Swap(Up) => "swap-up",
            Action::Swap(Right) => "swap-right",
            Action::CycleFocus(true) => "cycle-focus-next",
            Action::CycleFocus(false) => "cycle-focus-prev",
            Action::CycleSession(true) => "cycle-session-next",
            Action::CycleSession(false) => "cycle-session-prev",
            Action::PromoteToMaster => "promote-to-master",
            Action::ToggleFloat => "toggle-float",
            Action::TogglePin => "toggle-pin",
            Action::MinimizePane => "minimize-pane",
            Action::RestoreMinimized => "restore-minimized",
            Action::ToggleMinimizeAll => "toggle-minimize-all",
            Action::ToggleFullscreen => "toggle-fullscreen",
            Action::RenamePane => "rename-pane",
            Action::MovePaneToSession => "move-pane-to-session",
            Action::RenameWorkspace => "rename-workspace",
            Action::Paste => "paste",
            Action::Zoom(WindowZoom::In) => "zoom-in",
            Action::Zoom(WindowZoom::Out) => "zoom-out",
            Action::Zoom(WindowZoom::Reset) => "zoom-reset",
            Action::NewWindow => "new-window",
            Action::TearOffPane => "tear-off-pane",
            Action::TearOffWorkspace => "tear-off-workspace",
            Action::ReturnWorkspace => "return-workspace",
            Action::FlipSplit => "flip-split",
            Action::AdjustRatio(true) => "grow-split",
            Action::AdjustRatio(false) => "shrink-split",
            Action::EnterResizeMode => "resize-mode",
            Action::ToggleLayout => "toggle-layout",
            Action::SpatialBookmarks => "spatial-bookmarks",
            Action::SpatialMinimap => "spatial-minimap",
            Action::SpatialOverview => "spatial-overview",
            Action::SpatialTidy => "spatial-tidy",
            Action::SpatialZoom(true) => "spatial-zoom-in",
            Action::SpatialZoom(false) => "spatial-zoom-out",
            Action::OpenLayoutPicker => "choose-layout",
            Action::EnterCopyMode => "copy-mode",
            Action::EnterHintMode => "hint-mode",
            Action::ToggleScratchpad => "scratchpad",
            Action::OpenSearch => "search",
            Action::OpenContextMenu => "context-menu",
            Action::SaveProfile => "save-profile",
            Action::OpenProfilePicker => "open-profile",
            Action::OpenWorktrees => "worktrees",
            Action::ApplyProfile => "apply-profile",
            Action::OpenSessionPicker => "sessions",
            Action::PreviousSession => "previous-session",
            Action::Jump(false) => "jump-back",
            Action::Jump(true) => "jump-forward",
            Action::OpenPorts => "ports",
            Action::LinkPane => "link-pane",
            Action::GoToLinkedSource => "go-to-linked-source",
            Action::OpenLinkedWorkspace => "linked-workspace",
            Action::OpenAgentPicker => "agents",
            Action::OpenAgentConversations => "agent-conversations",
            Action::OpenAgentPeers => "agent-peers",
            Action::OpenCollaborators => "collaborators",
            Action::OpenSharing => "open-sharing",
            Action::PairedDevices => "paired-devices",
            Action::PairPhone => "pair-phone",
            Action::RenameSession => "rename-session",
            Action::NewTemporarySession => "new-temporary-session",
            Action::RequestControl => "request-control",
            Action::GrantControl => "grant-control",
            Action::ToggleControlTakeover => "toggle-control-takeover",
            Action::ToggleInputLock => "toggle-input-lock",
            Action::Quit => "quit",
            Action::KillWorkspace => "kill-workspace",
            Action::KillSession => "kill-session",
            Action::RestartSession => "restart-session",
            Action::UpgradeSession => "upgrade-session",
            Action::OpenThemePicker => "choose-theme",
            Action::OpenSettings => "settings",
            Action::OpenExtensions => "extensions",
            Action::UpdateRozi => "update-rozi",
            Action::RestartRozi => "restart-rozi",
            Action::ShowReleaseNotes => "release-notes",
            Action::OpenTutorial => "tutorial",
            Action::OpenPowerTutorial => "power-tutorial",
            Action::OpenAppearance => "change-appearance",
            Action::OpenAlerts => "alerts",
            Action::ToggleDoNotDisturb => "toggle-do-not-disturb",
            Action::TogglePalette => "command-palette",
            Action::ToggleHelp => "help",
            Action::ToggleDevtools => "toggle-devtools",
            Action::ToggleTitles => "toggle-titles",
            Action::CycleTitlebar => "cycle-titlebar",
            Action::ToggleWorkbar => "toggle-workbar",
            Action::ToggleWorkbarGap => "toggle-workbar-gap",
            Action::ToggleWorkbarBackground => "toggle-workbar-background",
            Action::ToggleWorkbarPosition => "toggle-workbar-position",
            Action::ToggleWorkbarPowerline => "toggle-workbar-powerline",
            Action::ToggleSidebar => "toggle-sidebar",
            Action::ToggleLeftSidebar => "toggle-left-sidebar",
            Action::ToggleRightSidebar => "toggle-right-sidebar",
            Action::SidebarTabs => "sidebar-tabs",
            Action::ToggleSidebarGap => "toggle-sidebar-gap",
            Action::ToggleSidebarBackground => "toggle-sidebar-background",
            Action::ToggleSidebarBackgroundFollowsCanvas => {
                "toggle-sidebar-background-follows-canvas"
            }
            Action::CycleSidebarTabStyle => "cycle-sidebar-tab-style",
            Action::FocusSidebar => "focus-sidebar",
            Action::ToggleAnimations => "toggle-animations",
            Action::ToggleNerdIcons => "toggle-nerd-icons",
            Action::ToggleFocusOnHover => "toggle-focus-on-hover",
            Action::ToggleHighlightFocusedBackground => "toggle-highlight-focused-background",
            Action::ToggleHighlightFocusedBorder => "toggle-highlight-focused-border",
            Action::ToggleHighlightFocusedTitlebar => "toggle-highlight-focused-titlebar",
            Action::ToggleAgentNames => "toggle-agent-names",
            Action::CycleBorderMode => "cycle-border-mode",
            Action::CycleAlertBorder => "cycle-alert-border",
            Action::CycleWorkbarAlert => "cycle-workbar-alert",
            Action::CycleWorkbarAlertPaint => "cycle-workbar-alert-paint",
            Action::ToggleBackgroundFollowsTerminal => "toggle-background-follows-terminal",
            Action::CycleBorderStyle => "cycle-border-style",
            Action::CycleFloatBorderStyle => "cycle-float-border-style",
            Action::CycleScratchBorderStyle => "cycle-scratch-border-style",
            Action::CycleFullscreenBorderStyle => "cycle-fullscreen-border-style",
            Action::CyclePickerBorderStyle => "cycle-picker-border-style",
            Action::TogglePickerTabBackground => "toggle-picker-tab-background",
            Action::CyclePickerTabStyle => "cycle-picker-tab-style",
            Action::CyclePickerSelectionStyle => "cycle-picker-selection-style",
            Action::CycleTitleStyle => "cycle-title-style",
            Action::CycleWorkbarBadgeStyle => "cycle-workbar-badge-style",
            Action::CycleWorkbarTabStyle => "cycle-workbar-tab-style",
            Action::CycleWorkbarStyle => "cycle-workbar-style",
            Action::TogglePaneSynchronization => "toggle-pane-synchronization",
            Action::OpenConfigFile => "open-config",
            Action::ReloadExtensions => "reload-extensions",
            Action::EditScrollback => "edit-scrollback",
            Action::CopyLastOutput => "copy-last-output",
            Action::ScrollPageUp => "scroll-page-up",
            Action::ScrollPageDown => "scroll-page-down",
            Action::ScrollToTop => "scroll-to-top",
            Action::ScrollToBottom => "scroll-to-bottom",
            Action::ScreenshotPane => "screenshot-pane",
            Action::ScreenshotUi => "screenshot-ui",
            Action::TogglePaneRecording => "toggle-pane-recording",
            Action::MarkPaneRecording => "mark-pane-recording",
            Action::ToggleUiRecording => "toggle-ui-recording",
            Action::MarkUiRecording => "mark-ui-recording",
            Action::SwitchWorkspace(_)
            | Action::MoveToWorkspace(_)
            | Action::RelocateWorkspace(_)
            | Action::MoveWorkspace(..)
            | Action::RunNamedCommand(_)
            | Action::RunUserCommand(_) => {
                return None;
            }
        })
    }

    /// Resolve a bindable action from its kebab-case id, or `None` for unknown ids.
    pub fn from_id(id: &str) -> Option<Action> {
        BINDABLE_ACTIONS
            .iter()
            .copied()
            .find(|action| action.id() == Some(id))
    }

    /// Optional session capability required for this action to run on the connected server.
    ///
    /// Exhaustive by design (no wildcard arm): every new action must decide whether it depends on a
    /// negotiated [`crate::session::protocol::Capability`].
    pub const fn required_capability(self) -> Option<crate::session::protocol::Capability> {
        match self {
            Action::OpenAgentPane => Some(crate::session::protocol::Capability::AgentLaunch),
            // Listed from the requests the session sends, which an older server never does.
            Action::OpenAgentConversations => {
                Some(crate::session::protocol::Capability::AgentRequestUpdates)
            }
            Action::MovePaneToSession => Some(crate::session::protocol::Capability::PaneTransfer),
            Action::OpenSharing => Some(crate::session::protocol::Capability::SessionSharing),
            // An older server drops the flag, so the pane would come straight back.
            Action::MinimizePane | Action::RestoreMinimized | Action::ToggleMinimizeAll => {
                Some(crate::session::protocol::Capability::MinimizedPanes)
            }
            Action::Spawn
            | Action::SpawnFloat
            | Action::Split(_)
            | Action::RespawnPane
            | Action::TogglePaneLogging
            | Action::RestorePaneSize
            | Action::Close
            | Action::Focus(_)
            | Action::FocusNoWrap(_)
            | Action::SmartFocus(_)
            | Action::FocusNextBlockedPane
            | Action::Move(_)
            | Action::SwitchWorkspace(_)
            | Action::MoveToWorkspace(_)
            | Action::RelocateWorkspace(_)
            | Action::MoveWorkspace(..)
            | Action::ToggleFloat
            | Action::TogglePin
            | Action::ToggleFullscreen
            | Action::RenamePane
            | Action::RenameWorkspace
            | Action::Paste
            | Action::Zoom(_)
            | Action::NewWindow
            | Action::TearOffPane
            | Action::TearOffWorkspace
            | Action::ReturnWorkspace
            | Action::Swap(_)
            | Action::CycleFocus(_)
            | Action::CycleSession(_)
            | Action::PromoteToMaster
            | Action::FlipSplit
            | Action::AdjustRatio(_)
            | Action::EnterResizeMode
            | Action::ToggleLayout
            | Action::SpatialBookmarks
            | Action::SpatialMinimap
            | Action::SpatialOverview
            | Action::SpatialTidy
            | Action::SpatialZoom(_)
            | Action::OpenLayoutPicker
            | Action::EnterCopyMode
            | Action::EnterHintMode
            | Action::ToggleScratchpad
            | Action::OpenSearch
            | Action::OpenContextMenu
            | Action::SaveProfile
            | Action::OpenProfilePicker
            | Action::OpenWorktrees
            | Action::ApplyProfile
            | Action::OpenSessionPicker
            | Action::PreviousSession
            | Action::Jump(_)
            | Action::OpenPorts
            | Action::LinkPane
            | Action::GoToLinkedSource
            | Action::OpenLinkedWorkspace
            | Action::OpenAgentPicker
            | Action::OpenAgentPeers
            | Action::FocusNextAgentNeedingAttention
            | Action::OpenCollaborators
            | Action::PairedDevices
            | Action::PairPhone
            | Action::RenameSession
            | Action::NewTemporarySession
            | Action::RequestControl
            | Action::GrantControl
            | Action::ToggleControlTakeover
            | Action::ToggleInputLock
            | Action::Quit
            | Action::KillWorkspace
            | Action::KillSession
            | Action::RestartSession
            | Action::UpgradeSession
            | Action::OpenThemePicker
            | Action::OpenSettings
            | Action::OpenExtensions
            | Action::UpdateRozi
            | Action::RestartRozi
            | Action::ShowReleaseNotes
            | Action::OpenTutorial
            | Action::OpenPowerTutorial
            | Action::OpenAppearance
            | Action::OpenAlerts
            | Action::ToggleDoNotDisturb
            | Action::TogglePalette
            | Action::ToggleHelp
            | Action::ToggleDevtools
            | Action::ToggleTitles
            | Action::CycleTitlebar
            | Action::ToggleWorkbar
            | Action::ToggleWorkbarGap
            | Action::ToggleWorkbarBackground
            | Action::ToggleWorkbarPosition
            | Action::ToggleWorkbarPowerline
            | Action::ToggleSidebar
            | Action::ToggleLeftSidebar
            | Action::ToggleRightSidebar
            | Action::SidebarTabs
            | Action::ToggleSidebarGap
            | Action::ToggleSidebarBackground
            | Action::ToggleSidebarBackgroundFollowsCanvas
            | Action::CycleSidebarTabStyle
            | Action::FocusSidebar
            | Action::ToggleAnimations
            | Action::ToggleNerdIcons
            | Action::ToggleFocusOnHover
            | Action::ToggleHighlightFocusedBackground
            | Action::ToggleHighlightFocusedBorder
            | Action::ToggleHighlightFocusedTitlebar
            | Action::ToggleAgentNames
            | Action::CycleBorderMode
            | Action::CycleAlertBorder
            | Action::CycleWorkbarAlert
            | Action::CycleWorkbarAlertPaint
            | Action::ToggleBackgroundFollowsTerminal
            | Action::CycleBorderStyle
            | Action::CycleFloatBorderStyle
            | Action::CycleScratchBorderStyle
            | Action::CycleFullscreenBorderStyle
            | Action::CyclePickerBorderStyle
            | Action::TogglePickerTabBackground
            | Action::CyclePickerTabStyle
            | Action::CyclePickerSelectionStyle
            | Action::CycleTitleStyle
            | Action::CycleWorkbarBadgeStyle
            | Action::CycleWorkbarTabStyle
            | Action::CycleWorkbarStyle
            | Action::TogglePaneSynchronization
            | Action::OpenConfigFile
            | Action::ReloadExtensions
            | Action::EditScrollback
            | Action::CopyLastOutput
            | Action::ScrollPageUp
            | Action::ScrollPageDown
            | Action::ScrollToTop
            | Action::ScrollToBottom
            | Action::ScreenshotPane
            | Action::ScreenshotUi
            | Action::TogglePaneRecording
            | Action::MarkPaneRecording
            | Action::ToggleUiRecording
            | Action::MarkUiRecording
            | Action::RunNamedCommand(_)
            | Action::RunUserCommand(_) => None,
        }
    }

    /// Why this action is disabled when the connected session negotiated `capabilities`, or `None`
    /// when it is supported (or no session is attached).
    pub fn disabled_reason_for_capabilities(
        self,
        capabilities: Option<&crate::session::protocol::Capabilities>,
    ) -> Option<String> {
        capability_disabled_reason(self.required_capability(), capabilities)
    }
}

/// Why something that needs `required` cannot run against a session that negotiated
/// `capabilities`. `None` when nothing is required, the session supports it, or no session is
/// attached.
pub fn capability_disabled_reason(
    required: Option<crate::session::protocol::Capability>,
    capabilities: Option<&crate::session::protocol::Capabilities>,
) -> Option<String> {
    let capability = required?;
    (!capabilities?.supports(capability)).then(|| {
        format!(
            "needs this session on rozi ≥ {}",
            capability.introduced_in()
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_builtin_command_action_id_round_trips() {
        for command in crate::commands::BUILTIN_COMMANDS {
            let id = command
                .action
                .id()
                .expect("every builtin command has a stable id");
            assert_eq!(
                Action::from_id(id),
                Some(command.action),
                "id `{id}` should round-trip"
            );
        }
    }

    #[test]
    fn every_bindable_action_has_exactly_one_builtin_command() {
        let action_set: std::collections::HashSet<_> = BINDABLE_ACTIONS.iter().copied().collect();
        assert_eq!(
            action_set.len(),
            BINDABLE_ACTIONS.len(),
            "BINDABLE_ACTIONS contains duplicate actions"
        );
        let command_action_set: std::collections::HashSet<_> = crate::commands::BUILTIN_COMMANDS
            .iter()
            .map(|cmd| cmd.action)
            .collect();
        assert_eq!(
            command_action_set.len(),
            crate::commands::BUILTIN_COMMANDS.len(),
            "BUILTIN_COMMANDS contains duplicate actions"
        );
        for action in BINDABLE_ACTIONS {
            let matches: Vec<_> = crate::commands::BUILTIN_COMMANDS
                .iter()
                .filter(|cmd| cmd.action == *action)
                .collect();
            assert_eq!(
                matches.len(),
                1,
                "action {action:?} should have exactly one BUILTIN_COMMANDS entry"
            );
        }
        assert_eq!(
            BINDABLE_ACTIONS.len(),
            crate::commands::BUILTIN_COMMANDS.len(),
            "BINDABLE_ACTIONS and BUILTIN_COMMANDS must have identical length"
        );
    }
}
