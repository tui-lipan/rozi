//! Static built-in command catalog: ids, default keys, labels, and palette eligibility.

use crate::input::Action;
use crate::layout::model::Direction::{Down, Left, Right, Up};
use crate::layout::model::SplitAxis;

/// The sections Commands and the Keybindings dialog sort commands into, in the order they show them.
///
/// Commands an extension or `[keys]` adds belong to none of these: [`builtin_group`] tells them
/// apart, so an extension titled "Agents" gets a section of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum CommandGroup {
    Panes,
    Focus,
    Workspaces,
    Text,
    Sessions,
    Agents,
    Sharing,
    Capture,
    Sidebar,
    Settings,
    App,
}

impl CommandGroup {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Panes => "Panes",
            Self::Focus => "Focus",
            Self::Workspaces => "Workspaces",
            Self::Text => "Text and scrollback",
            Self::Sessions => "Sessions",
            Self::Agents => "Agents",
            Self::Sharing => "Sharing",
            Self::Capture => "Capture",
            Self::Sidebar => "Sidebar",
            Self::Settings => "Settings",
            Self::App => "App",
        }
    }
}

/// Heading over the user's own `[keys]` and `[[commands]]` entries, which every list puts last.
pub(crate) const CUSTOM_CATEGORY: &str = "Custom";

/// Id prefix of the actions a session's extensions deploy.
pub(super) const SESSION_ACTION_PREFIX: &str = "session-action.";

/// The built-in group a registered command belongs to. `None` for an extension's or the user's own
/// command, whatever its section is called.
pub(crate) fn builtin_group(id: &str) -> Option<CommandGroup> {
    if workspace_command_action(id).is_some() {
        return Some(CommandGroup::Workspaces);
    }
    if id.starts_with(SESSION_ACTION_PREFIX) {
        return Some(CommandGroup::Sessions);
    }
    BUILTIN_COMMANDS
        .iter()
        .find(|command| command.action.id() == Some(id))
        .map(|command| command.group)
}

/// The section a registered command is listed under.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CommandSection {
    Builtin(CommandGroup),
    /// Named after the extension that adds the commands.
    Extension(String),
    /// The user's own `[keys]` and `[[commands]]` entries.
    Custom,
}

impl CommandSection {
    pub(crate) fn of(entry: &tui_lipan::prelude::CommandEntry) -> Self {
        if let Some(group) = builtin_group(entry.id.as_str()) {
            return Self::Builtin(group);
        }
        match entry.category.as_deref() {
            None | Some(CUSTOM_CATEGORY) => Self::Custom,
            Some(title) => Self::Extension(title.to_string()),
        }
    }

    pub(crate) fn title(&self) -> &str {
        match self {
            Self::Builtin(group) => group.label(),
            Self::Extension(title) => title,
            Self::Custom => CUSTOM_CATEGORY,
        }
    }

    /// Built-in groups in their order, then extensions as they registered, then the user's own.
    pub(crate) fn rank(&self) -> (u8, u8) {
        match self {
            Self::Builtin(group) => (0, *group as u8),
            Self::Extension(_) => (1, 0),
            Self::Custom => (2, 0),
        }
    }
}

/// Where the command palette offers a command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PaletteListing {
    /// A row in the browsable list.
    Listed,
    /// A row only while the user types a query: a family too large to browse, but one whose name
    /// people search for.
    SearchOnly,
    /// Never a row. Keys and `run-action` still reach it.
    Hidden,
}

pub(crate) struct BuiltinCommand {
    pub(crate) action: Action,
    pub(super) label: &'static str,
    pub(super) group: CommandGroup,
    pub(super) default_keys: &'static [&'static str],
    pub(super) palette: PaletteListing,
}

pub(crate) const FORWARD_PREFIX_COMMAND_ID: &str = "rozi.forward-prefix";

/// Core actions an extension may target with `[[suggested_keybindings]]`. Keeping this as a small,
/// explicit allowlist prevents the action registry from becoming an accidental extension API.
const EXTENSION_BINDABLE_ACTION_IDS: &[&str] = &[
    "smart-focus-left",
    "smart-focus-down",
    "smart-focus-up",
    "smart-focus-right",
];

pub(crate) fn extension_bindable_action_ids() -> &'static [&'static str] {
    EXTENSION_BINDABLE_ACTION_IDS
}

pub(crate) fn is_extension_bindable_action(id: &str) -> bool {
    EXTENSION_BINDABLE_ACTION_IDS.contains(&id)
}

pub(crate) const BUILTIN_COMMANDS: &[BuiltinCommand] = &[
    BuiltinCommand {
        action: Action::Spawn,
        label: "New pane",
        group: CommandGroup::Panes,
        default_keys: &["enter"],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::SpawnFloat,
        label: "New floating pane",
        group: CommandGroup::Panes,
        default_keys: &["shift-enter"],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::OpenAgentPane,
        label: "Launch pane…",
        group: CommandGroup::Panes,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    // Unbound: `spawn` already splits along the longer side. These are for a fixed direction, as
    // in tmux, and need a `[keys]` binding.
    BuiltinCommand {
        action: Action::Split(SplitAxis::Horizontal),
        label: "Split right",
        group: CommandGroup::Panes,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::Split(SplitAxis::Vertical),
        label: "Split down",
        group: CommandGroup::Panes,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::Close,
        label: "Close pane",
        group: CommandGroup::Panes,
        default_keys: &["w"],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::ToggleFloat,
        label: "Floating",
        group: CommandGroup::Panes,
        default_keys: &["t"],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::TogglePin,
        label: "Pin",
        group: CommandGroup::Panes,
        // Shifted sibling of the floating toggle: pinning floats the pane first.
        default_keys: &["shift-t"],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::ToggleFullscreen,
        label: "Fullscreen",
        group: CommandGroup::Panes,
        default_keys: &["f"],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::RenamePane,
        label: "Rename pane",
        group: CommandGroup::Panes,
        // Shifted sibling of the workspace rename: a pane already derives a title from its process
        // and OSC updates, so overriding it is the rarer half of the naming pair.
        default_keys: &["shift-n"],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::MovePaneToSession,
        label: "Move pane to session…",
        group: CommandGroup::Panes,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::TearOffPane,
        label: "Move pane to new window",
        group: CommandGroup::Panes,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::MinimizePane,
        label: "Minimize",
        group: CommandGroup::Panes,
        default_keys: &["z"],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::RestoreMinimized,
        label: "Restore minimized",
        group: CommandGroup::Panes,
        // A pill or focusing the pane restores one; `Z` restores them all.
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::ToggleMinimizeAll,
        label: "Minimize all",
        group: CommandGroup::Panes,
        // Shifted sibling of minimizing: `z` is this pane, `Z` is every floating pane on screen.
        default_keys: &["shift-z"],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::ToggleScratchpad,
        label: "Scratchpad",
        group: CommandGroup::Panes,
        default_keys: &["`"],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::TogglePaneSynchronization,
        label: "Pane synchronization",
        group: CommandGroup::Panes,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::PromoteToMaster,
        label: "Promote to master",
        group: CommandGroup::Panes,
        default_keys: &["."],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::RestorePaneSize,
        label: "Restore pane size",
        group: CommandGroup::Panes,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::RespawnPane,
        label: "Respawn exited pane",
        group: CommandGroup::Panes,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::LinkPane,
        label: "Link pane from session…",
        group: CommandGroup::Panes,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::OpenLinkedWorkspace,
        label: "Show linked panes here",
        group: CommandGroup::Panes,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::GoToLinkedSource,
        label: "Go to linked pane source",
        group: CommandGroup::Panes,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::FocusNextBlockedPane,
        label: "Focus next blocked pane",
        group: CommandGroup::Panes,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::Jump(false),
        label: "Jump back",
        group: CommandGroup::Panes,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::Jump(true),
        label: "Jump forward",
        group: CommandGroup::Panes,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::Swap(Left),
        label: "Swap pane left",
        group: CommandGroup::Panes,
        default_keys: &["shift-h", "shift-left"],
        palette: PaletteListing::SearchOnly,
    },
    BuiltinCommand {
        action: Action::Swap(Down),
        label: "Swap pane down",
        group: CommandGroup::Panes,
        default_keys: &["shift-j", "shift-down"],
        palette: PaletteListing::SearchOnly,
    },
    BuiltinCommand {
        action: Action::Swap(Up),
        label: "Swap pane up",
        group: CommandGroup::Panes,
        default_keys: &["shift-k", "shift-up"],
        palette: PaletteListing::SearchOnly,
    },
    BuiltinCommand {
        action: Action::Swap(Right),
        label: "Swap pane right",
        group: CommandGroup::Panes,
        default_keys: &["shift-l", "shift-right"],
        palette: PaletteListing::SearchOnly,
    },
    BuiltinCommand {
        action: Action::Move(Left),
        label: "Move pane left",
        group: CommandGroup::Panes,
        default_keys: &["ctrl-h", "ctrl-left"],
        palette: PaletteListing::SearchOnly,
    },
    BuiltinCommand {
        action: Action::Move(Down),
        label: "Move pane down",
        group: CommandGroup::Panes,
        default_keys: &["ctrl-j", "ctrl-down"],
        palette: PaletteListing::SearchOnly,
    },
    BuiltinCommand {
        action: Action::Move(Up),
        label: "Move pane up",
        group: CommandGroup::Panes,
        default_keys: &["ctrl-k", "ctrl-up"],
        palette: PaletteListing::SearchOnly,
    },
    BuiltinCommand {
        action: Action::Move(Right),
        label: "Move pane right",
        group: CommandGroup::Panes,
        default_keys: &["ctrl-l", "ctrl-right"],
        palette: PaletteListing::SearchOnly,
    },
    BuiltinCommand {
        action: Action::OpenContextMenu,
        label: "Pane menu",
        group: CommandGroup::Panes,
        // A host terminal can keep modified right clicks for itself, so the menu needs a key too.
        default_keys: &["c"],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::Focus(Left),
        label: "Focus left",
        group: CommandGroup::Focus,
        default_keys: &["h", "left"],
        palette: PaletteListing::SearchOnly,
    },
    BuiltinCommand {
        action: Action::Focus(Down),
        label: "Focus down",
        group: CommandGroup::Focus,
        default_keys: &["j", "down"],
        palette: PaletteListing::SearchOnly,
    },
    BuiltinCommand {
        action: Action::Focus(Up),
        label: "Focus up",
        group: CommandGroup::Focus,
        default_keys: &["k", "up"],
        palette: PaletteListing::SearchOnly,
    },
    BuiltinCommand {
        action: Action::Focus(Right),
        label: "Focus right",
        group: CommandGroup::Focus,
        default_keys: &["l", "right"],
        palette: PaletteListing::SearchOnly,
    },
    BuiltinCommand {
        action: Action::FocusNoWrap(Left),
        label: "Focus left (no wrap)",
        group: CommandGroup::Focus,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::FocusNoWrap(Down),
        label: "Focus down (no wrap)",
        group: CommandGroup::Focus,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::FocusNoWrap(Up),
        label: "Focus up (no wrap)",
        group: CommandGroup::Focus,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::FocusNoWrap(Right),
        label: "Focus right (no wrap)",
        group: CommandGroup::Focus,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::SmartFocus(Left),
        label: "Smart focus left (split-aware)",
        group: CommandGroup::Focus,
        // Unbound by default: opt in with e.g. `[keys] smart-focus-left = "ctrl-h"` to wire
        // seamless editor split navigation. See docs/keybindings.md.
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::SmartFocus(Down),
        label: "Smart focus down (split-aware)",
        group: CommandGroup::Focus,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::SmartFocus(Up),
        label: "Smart focus up (split-aware)",
        group: CommandGroup::Focus,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::SmartFocus(Right),
        label: "Smart focus right (split-aware)",
        group: CommandGroup::Focus,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::CycleFocus(true),
        label: "Cycle focus next",
        group: CommandGroup::Focus,
        default_keys: &["tab"],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::CycleFocus(false),
        label: "Cycle focus previous",
        group: CommandGroup::Focus,
        default_keys: &["shift-tab"],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::FlipSplit,
        label: "Flip split axis",
        group: CommandGroup::Workspaces,
        default_keys: &["space"],
        palette: PaletteListing::SearchOnly,
    },
    BuiltinCommand {
        action: Action::AdjustRatio(true),
        label: "Grow split",
        group: CommandGroup::Workspaces,
        default_keys: &["="],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::AdjustRatio(false),
        label: "Shrink split",
        group: CommandGroup::Workspaces,
        default_keys: &["-"],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::RenameWorkspace,
        label: "Rename workspace",
        group: CommandGroup::Workspaces,
        // A workspace tab has no derived label at all - only its index - so naming it is the only
        // way to make the always-visible tab strip carry meaning.
        default_keys: &["n"],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::EnterResizeMode,
        label: "Resize mode",
        group: CommandGroup::Workspaces,
        default_keys: &["r"],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::SpatialBookmarks,
        label: "Spatial bookmarks…",
        group: CommandGroup::Workspaces,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::SpatialMinimap,
        label: "Toggle spatial minimap",
        group: CommandGroup::Workspaces,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::SpatialOverview,
        label: "Toggle spatial overview",
        group: CommandGroup::Workspaces,
        default_keys: &["i"],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::SpatialTidy,
        label: "Tidy spatial canvas",
        group: CommandGroup::Workspaces,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::SpatialZoom(true),
        label: "Zoom in on spatial canvas",
        group: CommandGroup::Workspaces,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::SpatialZoom(false),
        label: "Zoom out on spatial canvas",
        group: CommandGroup::Workspaces,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::ToggleLayout,
        label: "Switch layout",
        group: CommandGroup::Workspaces,
        default_keys: &["m"],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::OpenLayoutPicker,
        label: "Layouts…",
        group: CommandGroup::Workspaces,
        // The shifted sibling of the `m` cycle: same key, one step up from blind cycling to
        // picking a layout outright.
        default_keys: &["shift-m"],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::TearOffWorkspace,
        label: "Move workspace to new window",
        group: CommandGroup::Workspaces,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::ReturnWorkspace,
        label: "Move workspace to main window",
        group: CommandGroup::Workspaces,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::KillWorkspace,
        label: "Kill workspace",
        group: CommandGroup::Workspaces,
        // No default key: rarely used and destructive, so it ships unbound and is reached via the
        // command palette or a user `[keys]` binding.
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::EnterCopyMode,
        label: "Copy mode",
        group: CommandGroup::Text,
        default_keys: &["["],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::EnterHintMode,
        label: "Hint mode",
        group: CommandGroup::Text,
        default_keys: &["u"],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::OpenSearch,
        label: "Search scrollback",
        group: CommandGroup::Text,
        default_keys: &["/"],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::Paste,
        label: "Paste from clipboard",
        group: CommandGroup::Text,
        default_keys: &["v"],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::CopyLastOutput,
        label: "Copy last command output",
        group: CommandGroup::Text,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::EditScrollback,
        label: "Edit scrollback",
        group: CommandGroup::Text,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    // Direct chords rather than command keys: see `scroll_binding` in the registry.
    BuiltinCommand {
        action: Action::ScrollPageUp,
        label: "Scroll up one page",
        group: CommandGroup::Text,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::ScrollPageDown,
        label: "Scroll down one page",
        group: CommandGroup::Text,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::ScrollToTop,
        label: "Scroll to the top",
        group: CommandGroup::Text,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::ScrollToBottom,
        label: "Scroll to the bottom",
        group: CommandGroup::Text,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::OpenSessionPicker,
        label: "Sessions…",
        group: CommandGroup::Sessions,
        default_keys: &["s"],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::PreviousSession,
        label: "Previous session",
        group: CommandGroup::Sessions,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::CycleSession(true),
        label: "Cycle session next",
        group: CommandGroup::Sessions,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::CycleSession(false),
        label: "Cycle session previous",
        group: CommandGroup::Sessions,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::NewTemporarySession,
        label: "New temporary session",
        group: CommandGroup::Sessions,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::RenameSession,
        label: "Rename session",
        group: CommandGroup::Sessions,
        // Shifted sibling of the session picker: same key, "act on the one I am in".
        default_keys: &["shift-s"],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::OpenProfilePicker,
        label: "Profiles…",
        group: CommandGroup::Sessions,
        default_keys: &["o"],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::SaveProfile,
        label: "Save session as profile…",
        group: CommandGroup::Sessions,
        default_keys: &["shift-o"],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::ApplyProfile,
        label: "Replace session with profile…",
        group: CommandGroup::Sessions,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::OpenWorktrees,
        label: "Worktrees…",
        group: CommandGroup::Sessions,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::OpenPorts,
        label: "Ports…",
        group: CommandGroup::Sessions,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::RestartSession,
        label: "Restart session",
        group: CommandGroup::Sessions,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::UpgradeSession,
        label: "Upgrade session",
        group: CommandGroup::Sessions,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::KillSession,
        label: "Kill session",
        group: CommandGroup::Sessions,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::OpenAgentPicker,
        label: "Agents…",
        group: CommandGroup::Agents,
        default_keys: &["a"],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::FocusNextAgentNeedingAttention,
        label: "Go to next agent needing attention",
        group: CommandGroup::Agents,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::OpenAgentConversations,
        label: "Agent conversations…",
        group: CommandGroup::Agents,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::OpenAgentPeers,
        label: "Agent peers…",
        group: CommandGroup::Agents,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::OpenCollaborators,
        label: "Collaborators…",
        group: CommandGroup::Sharing,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::OpenSharing,
        label: "Share session…",
        group: CommandGroup::Sharing,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::RequestControl,
        label: "Request layout control",
        group: CommandGroup::Sharing,
        default_keys: &["g"],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::GrantControl,
        label: "Grant layout control to requester",
        group: CommandGroup::Sharing,
        default_keys: &["e"],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::ToggleInputLock,
        label: "Toggle input lock",
        group: CommandGroup::Sharing,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::ToggleControlTakeover,
        label: "Toggle immediate control takeover",
        group: CommandGroup::Sharing,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::ScreenshotPane,
        label: "Screenshot pane",
        group: CommandGroup::Capture,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::ScreenshotUi,
        label: "Screenshot UI",
        group: CommandGroup::Capture,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::TogglePaneRecording,
        label: "Start pane recording",
        group: CommandGroup::Capture,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::MarkPaneRecording,
        label: "Mark pane recording…",
        group: CommandGroup::Capture,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::ToggleUiRecording,
        label: "Start UI recording",
        group: CommandGroup::Capture,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::MarkUiRecording,
        label: "Mark UI recording…",
        group: CommandGroup::Capture,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::TogglePaneLogging,
        label: "Pane logging",
        group: CommandGroup::Capture,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::ToggleSidebar,
        label: "Sidebar",
        group: CommandGroup::Sidebar,
        // `b` for the panel itself, matching the near-universal editor chord for a side panel.
        default_keys: &["b"],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::ToggleLeftSidebar,
        label: "Left sidebar",
        group: CommandGroup::Sidebar,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::ToggleRightSidebar,
        label: "Right sidebar",
        group: CommandGroup::Sidebar,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::FocusSidebar,
        label: "Focus sidebar",
        group: CommandGroup::Sidebar,
        // Shifted sibling of the toggle: same key, "and put me in it".
        default_keys: &["shift-b"],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::OpenThemePicker,
        label: "Change theme",
        group: CommandGroup::Settings,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::OpenAppearance,
        label: "Appearance…",
        group: CommandGroup::Settings,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::OpenAlerts,
        label: "Alerts…",
        group: CommandGroup::Settings,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::ToggleTitles,
        label: "Titlebar",
        group: CommandGroup::Settings,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::CycleTitlebar,
        label: "Titlebar layout",
        group: CommandGroup::Settings,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::ToggleWorkbar,
        label: "Workbar",
        group: CommandGroup::Settings,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::ToggleWorkbarGap,
        label: "Workbar gap",
        group: CommandGroup::Settings,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::ToggleWorkbarBackground,
        label: "Workbar background",
        group: CommandGroup::Settings,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::ToggleWorkbarPosition,
        label: "Workbar position",
        group: CommandGroup::Settings,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::ToggleWorkbarPowerline,
        label: "Workbar powerline",
        group: CommandGroup::Settings,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::SidebarTabs,
        label: "Sidebar tabs…",
        group: CommandGroup::Settings,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::ToggleSidebarGap,
        label: "Sidebar gap",
        group: CommandGroup::Settings,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::ToggleSidebarBackground,
        label: "Sidebar background",
        group: CommandGroup::Settings,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::ToggleSidebarBackgroundFollowsCanvas,
        label: "Sidebar background follows canvas",
        group: CommandGroup::Settings,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::CycleSidebarTabStyle,
        label: "Sidebar tab style",
        group: CommandGroup::Settings,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::ToggleAnimations,
        label: "Animations",
        group: CommandGroup::Settings,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::ToggleNerdIcons,
        label: "Nerd icons",
        group: CommandGroup::Settings,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::ToggleFocusOnHover,
        label: "Focus on hover",
        group: CommandGroup::Settings,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::ToggleHighlightFocusedBackground,
        label: "Focused pane background",
        group: CommandGroup::Settings,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::ToggleHighlightFocusedBorder,
        label: "Focused pane border",
        group: CommandGroup::Settings,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::ToggleHighlightFocusedTitlebar,
        label: "Focused pane titlebar",
        group: CommandGroup::Settings,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::ToggleAgentNames,
        label: "Agent names in titles",
        group: CommandGroup::Settings,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::CycleBorderMode,
        label: "Border mode",
        group: CommandGroup::Settings,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::CycleAlertBorder,
        label: "Cycle alert border",
        group: CommandGroup::Settings,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::CycleWorkbarAlert,
        label: "Cycle workspace tab alert",
        group: CommandGroup::Settings,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::CycleWorkbarAlertPaint,
        label: "Cycle workspace tab alert paint",
        group: CommandGroup::Settings,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::ToggleBackgroundFollowsTerminal,
        label: "Background follows terminal",
        group: CommandGroup::Settings,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::CycleBorderStyle,
        label: "Border style",
        group: CommandGroup::Settings,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::CycleFloatBorderStyle,
        label: "Floating border style",
        group: CommandGroup::Settings,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::CycleScratchBorderStyle,
        label: "Scratchpad border style",
        group: CommandGroup::Settings,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::CycleFullscreenBorderStyle,
        label: "Fullscreen border style",
        group: CommandGroup::Settings,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::CyclePickerBorderStyle,
        label: "Picker border style",
        group: CommandGroup::Settings,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::TogglePickerTabBackground,
        label: "Picker tab strip",
        group: CommandGroup::Settings,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::CyclePickerTabStyle,
        label: "Picker tab style",
        group: CommandGroup::Settings,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::CyclePickerSelectionStyle,
        label: "Picker selection style",
        group: CommandGroup::Settings,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::CycleTitleStyle,
        label: "Titlebar style",
        group: CommandGroup::Settings,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::CycleWorkbarBadgeStyle,
        label: "Workbar badge style",
        group: CommandGroup::Settings,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::CycleWorkbarTabStyle,
        label: "Workbar tab style",
        group: CommandGroup::Settings,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::CycleWorkbarStyle,
        label: "Workbar style",
        group: CommandGroup::Settings,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::OpenSettings,
        label: "Settings…",
        group: CommandGroup::App,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::OpenExtensions,
        label: "Extensions…",
        group: CommandGroup::App,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::OpenConfigFile,
        label: "Open config file",
        group: CommandGroup::App,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::ToggleHelp,
        label: "Keybindings…",
        group: CommandGroup::App,
        default_keys: &["?", "shift-/"],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::Zoom(tui_lipan::host::WindowZoom::In),
        label: "Zoom in",
        group: CommandGroup::App,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::Zoom(tui_lipan::host::WindowZoom::Out),
        label: "Zoom out",
        group: CommandGroup::App,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::Zoom(tui_lipan::host::WindowZoom::Reset),
        label: "Reset zoom",
        group: CommandGroup::App,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::NewWindow,
        label: "New window",
        group: CommandGroup::App,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::UpdateRozi,
        label: "Update rozi",
        group: CommandGroup::App,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::RestartRozi,
        label: "Restart rozi",
        group: CommandGroup::App,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::ShowReleaseNotes,
        label: "What's new in rozi",
        group: CommandGroup::App,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::OpenTutorial,
        label: "Interactive tutorial…",
        group: CommandGroup::App,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::OpenPowerTutorial,
        label: "Power features tour…",
        group: CommandGroup::App,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::ReloadExtensions,
        label: "Reload extensions",
        group: CommandGroup::App,
        default_keys: &[],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::PairedDevices,
        label: "Paired devices…",
        group: CommandGroup::App,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::PairPhone,
        label: "Pair a phone…",
        group: CommandGroup::App,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::ToggleDoNotDisturb,
        label: "Do not disturb",
        group: CommandGroup::App,
        default_keys: &[],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::TogglePalette,
        label: "Command palette",
        group: CommandGroup::App,
        default_keys: &["p"],
        palette: PaletteListing::Hidden,
    },
    BuiltinCommand {
        action: Action::ToggleDevtools,
        label: "Toggle DevTools",
        group: CommandGroup::App,
        default_keys: &["f12"],
        palette: PaletteListing::Listed,
    },
    BuiltinCommand {
        action: Action::Quit,
        label: "Quit client",
        group: CommandGroup::App,
        // `q` yields the leader chord `<prefix> q` and the WM-modifier chord `<mod>-q` (Alt+q). `d`
        // is the key every tmux user reaches for to leave.
        default_keys: &["q", "d"],
        palette: PaletteListing::Listed,
    },
];

/// Workspace digit shifted symbols on a US layout (`shift-1` ==`!` etc.), used for the
/// move-to-workspace/relocate-workspace second chord step. Kept as literal characters (not
/// `shift-<digit>` binding syntax) because terminals report the shifted symbol itself, not a
/// separate shift modifier bit on the base digit - the same convention the rest of rozi's
/// default bindings already rely on (e.g. `shift-7` display as `&`).
pub(super) const WORKSPACE_DIGITS: [&str; 9] = ["1", "2", "3", "4", "5", "6", "7", "8", "9"];
pub(super) const WORKSPACE_SHIFT_SYMBOLS: [&str; 9] = ["!", "@", "#", "$", "%", "^", "&", "*", "("];

/// Whether the command palette offers a command id, and when.
///
/// Workspace switches and moves answer a query without filling the list. Relocating a whole
/// workspace stays on its keys.
pub(crate) fn palette_listing(id: &str) -> PaletteListing {
    if let Some(action) = workspace_command_action(id) {
        return match action {
            Action::SwitchWorkspace(_) | Action::MoveToWorkspace(_) => PaletteListing::SearchOnly,
            _ => PaletteListing::Hidden,
        };
    }
    // tui-lipan's runtime auto-registers framework commands under the `app.` id prefix
    // (`app.quit`, `app.focus-next`, `app.focus-prev`, `app.dismiss-overlay`,
    // `app.toggle-devtools`). None of them belong in rozi's palette: quit/detach have
    // dedicated commands, panes are terminal shells rather than app-focusable widgets,
    // dismissing an overlay is just `Esc`, and DevTools is exposed as rozi's own
    // `toggle-devtools` (prefix/mod+F12) instead of the framework's bare F12 binding.
    if id == FORWARD_PREFIX_COMMAND_ID || id.starts_with("app.") {
        return PaletteListing::Hidden;
    }
    BUILTIN_COMMANDS
        .iter()
        .find(|command| command.action.id() == Some(id))
        .map_or(PaletteListing::Listed, |command| command.palette)
}

/// The action behind a generated `workspace.<kind>.<1-9>` id. These have no `Action::id`, so
/// [`Action::from_id`] cannot resolve them.
pub(crate) fn workspace_command_action(id: &str) -> Option<Action> {
    let (kind, number) = id.strip_prefix("workspace.")?.split_once('.')?;
    let index = number.parse::<usize>().ok()?.checked_sub(1)?;
    match kind {
        "switch" => Some(Action::SwitchWorkspace(index)),
        "move" => Some(Action::MoveToWorkspace(index)),
        "relocate" => Some(Action::RelocateWorkspace(index)),
        _ => None,
    }
}

/// The static label for a built-in command, before the registry folds in live state.
///
/// The registry deliberately carries the resolved form ("Enable floating", "Switch layout
/// (current: dwindle)") because a palette row is read one at a time and benefits from saying what
/// pressing it will do. A dense grid is scanned rather than read, so the which-key strip wants the
/// terse noun this returns instead. `None` for anything outside [`BUILTIN_COMMANDS`], including
/// user `[keys]` commands, which have no second spelling.
pub(crate) fn builtin_label(id: &str) -> Option<&'static str> {
    BUILTIN_COMMANDS
        .iter()
        .find(|command| command.action.id() == Some(id))
        .map(|command| command.label)
}

/// The leader key reserved for extension chords.
///
/// Extensions suggest steps *inside* this space (`key = "b"` becomes `<prefix> x b`), so a
/// suggestion can never collide with a built-in and a built-in can never quietly take a suggestion
/// away in a later release. Rozi does not assign this key to anything; a test enforces that.
pub(crate) const EXTENSION_KEY_LEADER: &str = "x";
