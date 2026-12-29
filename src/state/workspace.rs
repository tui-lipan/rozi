use crate::layout::tiling::DwindleTree;

use super::{MoveSwapHint, Pane};
use crate::layout::model::{Direction, LayoutKind, ScrollableRevealEdge, SplitAxis};
use crate::pane::id::PaneId;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DirectionalFocusHint {
    pub pane: PaneId,
    pub entry_direction: Direction,
    pub target: PaneId,
}

/// A workspace's identity on this client, which travels with its content when workspaces reorder or
/// swap slots. Local only: it is never persisted or sent, so it means nothing to another client.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WorkspaceId(u64);

impl WorkspaceId {
    fn next() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Self(NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
    }
}

#[derive(Clone, Copy)]
pub(crate) struct SpatialBookmark {
    pub view: crate::layout::spatial::SpatialView,
    pub focus: Option<(PaneId, u64)>,
}

pub struct Workspace {
    pub id: WorkspaceId,
    pub panes: Vec<Pane>,
    pub tile_tree: Option<DwindleTree>,
    pub focused_pane: Option<PaneId>,
    pub synchronized: bool,
    pub layout_kind: LayoutKind,
    /// Client-local camera. Never included in the layout document.
    pub spatial: crate::layout::spatial::SpatialView,
    pub(crate) bookmarks: std::collections::BTreeMap<String, SpatialBookmark>,
    pub(crate) minimap: bool,
    pub start_axis: SplitAxis,
    pub split_ratios: Vec<f32>,
    pub last_move_swap: Option<MoveSwapHint>,
    pub last_directional_focus: Option<DirectionalFocusHint>,
    /// Last live tiled pane that held focus. Scrollable layout uses this as the strip anchor when
    /// focus is on a floating pane so the underlying columns do not jump. Local view state only —
    /// never persisted in profiles or SharedLayout.
    pub scrollable_anchor: Option<PaneId>,
    /// How the Scrollable allocator aligns [`Self::scrollable_anchor`] into the visible interval.
    /// Local view state only — never persisted in profiles or SharedLayout.
    pub scrollable_reveal_edge: ScrollableRevealEdge,
    /// Optional free-pan horizontal scroll offset in fractional cells (driven by trackpad
    /// horizontal scrolling). Cleared whenever keyboard focus or layout commands snap back to an
    /// anchor pane. Local view state only — never persisted in profiles or SharedLayout.
    pub scrollable_pan_offset: Option<f32>,
    /// Last pane of this workspace's own that held focus, as opposed to a pinned pane passing
    /// through. Focus returns here when a focused pinned pane is carried away. Local view state
    /// only — never persisted in profiles or SharedLayout.
    pub unpinned_focus: Option<PaneId>,
    /// User-assigned label shown in the workbar in place of (or alongside) the workspace
    /// number. `None` keeps the default numeric display.
    pub name: Option<String>,
    /// The desktop window that owns this workspace in the shared layout, or `None` for the main
    /// view. Only the owner shows and arranges it.
    pub window: Option<crate::layout::shared::WindowToken>,
    /// See [`crate::layout::shared::SharedWorkspace::reopen`].
    pub reopen: Option<crate::layout::shared::WindowToken>,
    /// The pane canvas `(cols, rows)` the owning window gave this workspace, when it has its own.
    pub canvas: Option<(u16, u16)>,
}

impl Workspace {
    pub fn new(index: usize) -> Self {
        Self {
            id: WorkspaceId::next(),
            panes: Vec::new(),
            tile_tree: None,
            focused_pane: None,
            synchronized: false,
            layout_kind: LayoutKind::DEFAULT,
            spatial: Default::default(),
            bookmarks: Default::default(),
            minimap: false,
            start_axis: SplitAxis::start_for_workspace(index),
            split_ratios: LayoutKind::default_split_ratios(),
            last_move_swap: None,
            last_directional_focus: None,
            scrollable_anchor: None,
            scrollable_reveal_edge: ScrollableRevealEdge::Left,
            scrollable_pan_offset: None,
            unpinned_focus: None,
            name: None,
            window: None,
            reopen: None,
            canvas: None,
        }
    }

    /// Set or clear the local Scrollable viewport anchor and its reveal edge together.
    pub fn set_scrollable_viewport(&mut self, anchor: Option<PaneId>, edge: ScrollableRevealEdge) {
        self.scrollable_anchor = anchor;
        self.scrollable_reveal_edge = if anchor.is_some() {
            edge
        } else {
            ScrollableRevealEdge::Left
        };
        self.scrollable_pan_offset = None;
    }

    pub(crate) fn spatial_canvas_visible(&self) -> bool {
        self.layout_kind == LayoutKind::Spatial
            && !self
                .panes
                .iter()
                .any(|pane| pane.fullscreen && !pane.closing)
    }

    pub fn visible_count(&self) -> usize {
        self.panes.iter().filter(|pane| !pane.closing).count()
    }

    pub fn tiled_ids(&self) -> Vec<PaneId> {
        crate::layout::ordered_tiled_ids(self)
    }

    pub fn active_tiled_ids_by_pane_order(&self) -> Vec<PaneId> {
        self.panes
            .iter()
            .filter(|pane| !pane.floating && !pane.closing)
            .map(|pane| pane.id)
            .collect()
    }
}

impl Workspace {
    pub fn ensure_places(&mut self, anchor: Option<PaneId>, size: (u16, u16)) {
        self.ensure_sized_places(anchor, size, None);
    }

    pub(crate) fn ensure_sized_places(
        &mut self,
        anchor: Option<PaneId>,
        canvas: (u16, u16),
        requested: Option<(u16, u16)>,
    ) {
        if self.layout_kind != LayoutKind::Spatial {
            return;
        }
        crate::layout::spatial::fill_places(
            self.panes
                .iter_mut()
                .filter(|p| !p.floating && !p.closing)
                .map(|p| (p.id, &mut p.place)),
            anchor,
            Some(canvas),
            requested,
        );
    }

    pub(crate) fn other_places(&self, id: PaneId) -> Vec<crate::layout::spatial::Place> {
        self.panes
            .iter()
            .filter(|p| p.id != id && !p.closing && !p.floating)
            .filter_map(|p| p.place)
            .collect()
    }

    /// The free place nearest to one at `(x, y)`, sized `size` or else like tile `like`, or like
    /// the whole `canvas` without one.
    pub(crate) fn free_place_at(
        &self,
        (x, y): (i32, i32),
        size: Option<(u16, u16)>,
        like: Option<PaneId>,
        canvas: (u16, u16),
    ) -> crate::layout::spatial::Place {
        let (cols, rows) = size
            .or_else(|| {
                let place = crate::layout::TileSource::place(self, like?)?;
                Some((place.cols, place.rows))
            })
            .unwrap_or(canvas);
        let wanted = crate::layout::spatial::Place::from_rect(tui_lipan::FloatRect {
            x: x as f32,
            y: y as f32,
            w: cols.into(),
            h: rows.into(),
        });
        let taken: Vec<_> = self
            .panes
            .iter()
            .filter(|p| !p.closing && !p.floating)
            .filter_map(|p| p.place)
            .collect();
        crate::layout::spatial::free_place(wanted, &taken)
    }

    /// Resize a tile by whole cells, and return the fractions left over on the edges that are free
    /// to follow the pointer.
    pub(crate) fn resize_spatial(
        &mut self,
        id: PaneId,
        corner: crate::layout::model::ResizeCorner,
        dx: f32,
        dy: f32,
    ) -> tui_lipan::FloatRect {
        use crate::layout::model::ResizeCorner::{LowerLeft, UpperLeft, UpperRight};
        let mut rest = tui_lipan::FloatRect::default();
        let others = self.other_places(id);
        if let Some(pane) = self.panes.iter_mut().find(|p| p.id == id && !p.floating)
            && let Some(start) = pane.place
        {
            let next = start.resized(corner, dx.round() as i32, dy.round() as i32, &others);
            if next.valid() {
                pane.place = Some(next);
                // An edge stopped by a neighbour or a size limit holds still.
                let left = matches!(corner, UpperLeft | LowerLeft);
                let top = matches!(corner, UpperLeft | UpperRight);
                let reached = |start: u16, next: u16, back: bool, delta: f32| {
                    let grown = i32::from(next) - i32::from(start);
                    grown == if back { -delta.round() } else { delta.round() } as i32
                };
                if reached(start.cols, next.cols, left, dx) {
                    let part = dx - dx.round();
                    (rest.x, rest.w) = if left { (part, -part) } else { (0., part) };
                }
                if reached(start.rows, next.rows, top, dy) {
                    let part = dy - dy.round();
                    (rest.y, rest.h) = if top { (part, -part) } else { (0., part) };
                }
            }
        }
        rest
    }
}
