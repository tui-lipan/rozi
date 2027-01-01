use std::sync::Arc;

use super::{AgentLocation, SessionIdentity, WorkspaceId};
use crate::config::{SidebarPosition, SidebarTabId};
use crate::pane::id::PaneId;

/// The one right-click menu that can be open, where it opened, and what it acts on.
///
/// The target is an identity, never a position, and an activation resolves it again: the row or
/// tab under the pointer may have moved, been filtered away, or gone by the time an entry is
/// chosen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextMenuState {
    pub target: ContextMenuTarget,
    /// Top-left of the menu, in screen cells.
    pub anchor: (u16, u16),
    /// Pane text offered by Copy. The press on a menu row can clear the widget's selection.
    pub pane_selection: Option<String>,
    /// The contributed rows it opened with. Rows published while it is open wait for the next one,
    /// so nothing moves under the pointer.
    pub contributed: Vec<ContributedMenu>,
    /// The agents it opened with, for "Launch pane".
    pub agents: Vec<crate::control::LaunchableAgent>,
}

/// The keyboard picker waits for a fresh host list and keeps that snapshot while filtering.
pub struct LauncherPicker {
    pub epoch: super::AttachmentId,
    pub agents: Option<Vec<crate::control::LaunchableAgent>>,
    pub query: String,
    pub selected: Option<usize>,
    /// Restore the edited launcher by ID once the host returns the refreshed list.
    pub reveal: Option<String>,
    /// The picker holds a fixed list until an edit refreshes it.
    pub pending_delete: Option<usize>,
    /// Keep a right-click's placement independent of the directory choice.
    pub target: Option<ContextMenuTarget>,
    pub cwd: Option<String>,
    /// The project search replaces the launcher list without disturbing its filter.
    pub project_query: Option<String>,
    pub projects: Vec<(String, Option<String>)>,
    /// The checkout chosen before opening this picker, even if a refresh moves the row.
    pub worktree: Option<Box<crate::git::worktrees::WorktreeInfo>>,
}

pub enum LauncherField {
    Arguments {
        id: String,
        original: Vec<String>,
    },
    Custom {
        name: Box<tui_lipan::TextInput>,
        original: Option<crate::config::CustomAgentLaunch>,
        name_error: Option<String>,
    },
}

pub struct LauncherEditor {
    pub epoch: super::AttachmentId,
    pub field: LauncherField,
    pub input: tui_lipan::TextInput,
    pub error: Option<String>,
}

/// A row or submenu contributed to the open menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContributedMenu {
    pub id: String,
    pub label: String,
    pub submenu: bool,
    pub rows: Vec<ContributedRow>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContributedRow {
    pub label: String,
    pub detail: Option<String>,
    pub disabled: bool,
    pub action: crate::config::LinkAction,
    /// A published row's producer and id.
    pub entry: Option<(String, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContextMenuTarget {
    /// A pane, pinned to the child it ran when the menu opened: a respawn in between is a different
    /// program the user never right-clicked.
    Pane {
        id: PaneId,
        generation: u64,
        epoch: super::AttachmentId,
        sidebar: bool,
    },
    Workspace(WorkspaceId),
    EmptyWorkspace(WorkspaceId),
    /// The Spatial canvas between tiles, and the canvas cell under the pointer: what the menu opens
    /// goes there.
    SpatialCanvas(WorkspaceId, (i32, i32)),
    Session {
        identity: SessionIdentity,
        sidebar: bool,
    },
    Agent {
        location: AgentLocation,
        sidebar: bool,
        epoch: super::AttachmentId,
    },
    Activity {
        location: AgentLocation,
        epoch: super::AttachmentId,
        generation: u64,
    },
    SidebarTab(SidebarTabId),
    /// A mounted panel by saved home, or the empty dock placeholder.
    SidebarPanel(SidebarPosition, Option<usize>),
    SidebarFile(SidebarFileMenu),
    SidebarWorktree {
        path: String,
        target: Option<crate::session::remote::RemoteTarget>,
        root: String,
        epoch: super::AttachmentId,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SidebarFileMenu {
    pub tab: SidebarTabId,
    pub root: String,
    pub path: Arc<str>,
    pub directory: bool,
    pub epoch: super::AttachmentId,
    pub config_epoch: u64,
}
