//! Drag and drop between the host terminal and the programs in panes.

use std::collections::HashMap;

use tui_lipan::dnd::{CommandDecoder, Router};

use crate::pane::id::PaneId;

/// A pane, as a drag addresses it: the identity the session server routes by.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DropPane {
    pub pane_id: PaneId,
    /// A client-local pane (scratchpad, popup) rather than one the session shares.
    pub local: bool,
    pub generation: u64,
    pub attachment_epoch: u64,
}

/// What this client registered with the host terminal.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct HostRegistration {
    /// Accepting drops, with these extra MIME types.
    pub accepting: Option<Vec<String>>,
    /// Offering drags on behalf of panes.
    pub offering: bool,
}

pub struct DragAndDropState {
    pub(crate) router: Router<DropPane>,
    /// Reads each pane's commands as the session server relays them.
    pub(crate) decoders: HashMap<DropPane, CommandDecoder>,
    /// The pane a drag from the host is over, which the view marks.
    pub hovered: Option<DropPane>,
    pub(crate) registered: HostRegistration,
    /// The attachment the router's panes belong to; another one starts it afresh.
    pub(crate) attachment_epoch: u64,
    /// A pane this desktop window is dragging out, to another window or to a new one.
    pub(crate) pane_out: Option<PaneOut>,
    /// A pane another desktop window is dragging over this one.
    pub(crate) pane_in: Option<PaneIn>,
    /// A pane just dropped on this window, with where the picture of it beside the pointer was,
    /// in root cells. Its first frame here starts from there.
    pub(crate) arrival: std::cell::Cell<Option<(PaneId, tui_lipan::FloatRect)>>,
    /// The picture of the pane going out, as the drag carries it: the window shrinks it from the
    /// pane into the picture beside the pointer.
    pub(crate) leaving: Option<Leaving>,
    /// A workspace tab this window is dragging out, to another window or to a new one.
    pub(crate) workspace_out: Option<WorkspaceOut>,
    /// A workspace tab another window is dragging over this one.
    pub(crate) workspace_in: Option<WorkspaceIn>,
    /// The workspace this window asked the server for after its tab was dropped here, and when:
    /// the window goes to it once it arrives.
    pub(crate) claimed: Option<(usize, std::time::Instant)>,
}

/// A workspace tab dragged out of this window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WorkspaceOut {
    pub slot: usize,
    pub started: bool,
    /// The platform would not start it: the tab drag goes on in the window.
    pub failed: bool,
}

/// A workspace tab dragged over this window from another.
#[derive(Default)]
pub(crate) struct WorkspaceIn {
    /// The one-based index of the workspace type among the types the drag offers.
    pub mime_index: u32,
    /// The payload read after the drop, until it ends.
    pub read: Option<Vec<u8>>,
}

/// A pane shrinking out of its window into the picture a drag carries.
pub(crate) struct Leaving {
    pub pane_id: PaneId,
    /// The pane's picture, as PNG.
    pub png: std::sync::Arc<[u8]>,
    /// Where the lifted pane was when the drag started, in canvas cells, as the view drew it.
    pub drag_rect: tui_lipan::FloatRect,
    pub floating: bool,
}

/// A pane dragged out of this window. The platform carries it once the drag has started.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PaneOut {
    pub pane_id: PaneId,
    pub started: bool,
    /// The pane is away with the platform: this window does not draw it until it lands.
    pub away: bool,
    /// The size of the picture beside the pointer, in pixels.
    pub picture: Option<(u32, u32)>,
    /// Where that picture first showed, in root cells: the pane shrinks into it as it leaves.
    pub leave_to: Option<tui_lipan::FloatRect>,
    /// The platform would not start it. Released with the press, like one never started.
    pub failed: bool,
}

/// A pane dragged over this window from another.
#[derive(Default)]
pub(crate) struct PaneIn {
    /// The one-based index of the pane type among the types the drag offers.
    pub mime_index: u32,
    /// The last pointer position, in window cells.
    pub x: u16,
    pub y: u16,
    /// The payload read after the drop, until it ends.
    pub read: Option<Vec<u8>>,
    /// Where the pane would land, in canvas cells, while `[pane].drop_preview` is on.
    pub drop_rect: Option<tui_lipan::FloatRect>,
    /// Stands in for the pane to measure `drop_rect`; see
    /// [`crate::ops::resize_move::incoming_drop_preview`].
    pub stand_in: Option<Box<crate::state::Pane>>,
}

impl DragAndDropState {
    /// Whether pane `id` is away in a drag to another window, so this window leaves it out.
    pub(crate) fn is_away(&self, id: PaneId) -> bool {
        self.away() == Some(id)
    }

    /// Where pane `id`, leaving in a drag, shrinks to.
    pub(crate) fn leave_to(&self, id: PaneId) -> Option<tui_lipan::FloatRect> {
        self.pane_out
            .filter(|out| out.away && out.pane_id == id)
            .and_then(|out| out.leave_to)
    }

    /// The pane away in a drag to another window, if any.
    pub(crate) fn away(&self) -> Option<PaneId> {
        self.pane_out.filter(|out| out.away).map(|out| out.pane_id)
    }
}

impl Default for DragAndDropState {
    fn default() -> Self {
        Self {
            router: Router::new(tui_lipan::dnd::MachineId::local()),
            decoders: HashMap::new(),
            hovered: None,
            registered: HostRegistration::default(),
            attachment_epoch: 0,
            pane_out: None,
            pane_in: None,
            arrival: std::cell::Cell::new(None),
            leaving: None,
            workspace_out: None,
            workspace_in: None,
            claimed: None,
        }
    }
}
