//! Window-manager layout: tile trees and their geometry.
//!
//! This module owns the placement math and the plain layout vocabulary in [`model`]; `state/` owns
//! the per-workspace layout state it reads, and `view/` renders the rects it produces.

pub mod anim;
pub mod geometry;
pub mod model;
pub mod shared;
pub mod spatial;
pub mod tiling;
pub mod tree_ser;

use tui_lipan::FloatRect;

use self::anim::SlideEdge;
use self::geometry::{clamp_floating_rect, float_rect_contains_point, workspace_tile_bounds};
pub use self::tiling::effective_tile_tree;
use self::tiling::{
    DwindleTree, PanePlacement, allocate_columns, allocate_dwindle, allocate_grid, allocate_master,
    allocate_monocle, allocate_rows, allocate_scrollable_with_visible_and_pan, append_tiled_window,
    collect_tree_leaves, insert_leaf_around_target, ratio_at, scrollable_scroll_state,
};
use crate::layout::model::{
    EVEN_SPLIT_RATIO, LayoutKind, ScrollableRevealEdge, SplitAxis, TileGap,
};
use crate::pane::id::PaneId;
use crate::state::{Pane, Workspace};

/// What tiling geometry reads from one workspace.
///
/// Two things are placed by the same allocators: the client's live [`Workspace`], and a workspace
/// of the server's [`SharedLayout`](shared::SharedLayout) document, which a session server has to
/// measure when it answers `layout get` with nobody attached. Reading both through this trait
/// keeps one dispatch, so the server reports the rects a controller would draw at the same canvas
/// size rather than a second opinion that drifts from the renderer.
pub trait TileSource {
    fn layout_kind(&self) -> LayoutKind;
    fn start_axis(&self) -> SplitAxis;
    fn split_ratios(&self) -> &[f32];
    /// The stored tile tree. It may still name panes that have left or become floating;
    /// [`effective_tile_tree`] prunes it to the live set.
    fn stored_tile_tree(&self) -> Option<&DwindleTree>;
    /// Live tiled panes in pane order.
    fn tiled_ids_by_pane_order(&self) -> Vec<PaneId>;
    /// A tiled pane's Scrollable column width as a fraction of the tile viewport.
    fn scrollable_width(&self, id: PaneId) -> f32;
    fn place(&self, id: PaneId) -> Option<spatial::Place>;
    fn spatial_view(&self, _bounds: FloatRect) -> spatial::SpatialView {
        spatial::SpatialView::default()
    }
    /// The pane a Scrollable strip scrolls to show, and which edge it is aligned to.
    fn scrollable_viewport(&self, tiled_ids: &[PaneId]) -> (Option<PaneId>, ScrollableRevealEdge);
    /// Optional fractional-cell horizontal pan override for Scrollable trackpad panning.
    fn scrollable_pan_offset(&self) -> Option<f32> {
        None
    }
    /// Every live floating pane with its stored rect in canvas cells, before clamping.
    fn for_each_floating(&self, visit: &mut dyn FnMut(PaneId, FloatRect));
}

impl TileSource for Workspace {
    fn layout_kind(&self) -> LayoutKind {
        self.layout_kind
    }

    fn start_axis(&self) -> SplitAxis {
        self.start_axis
    }

    fn split_ratios(&self) -> &[f32] {
        &self.split_ratios
    }

    fn stored_tile_tree(&self) -> Option<&DwindleTree> {
        self.tile_tree.as_ref()
    }

    fn tiled_ids_by_pane_order(&self) -> Vec<PaneId> {
        self.active_tiled_ids_by_pane_order()
    }

    fn place(&self, id: PaneId) -> Option<spatial::Place> {
        self.panes
            .iter()
            .find(|p| p.id == id && !p.floating && !p.closing)?
            .place
    }

    fn spatial_view(&self, bounds: FloatRect) -> spatial::SpatialView {
        let mut view = self.spatial;
        if view.origin.is_none()
            && let Some(place) = self
                .focused_pane
                .and_then(|id| self.place(id))
                .or_else(|| self.panes.iter().find(|p| !p.floating && !p.closing)?.place)
        {
            view.reveal(place, bounds);
        }
        view
    }

    fn scrollable_width(&self, id: PaneId) -> f32 {
        self.panes
            .iter()
            .find(|pane| pane.id == id)
            .map(|pane| pane.scrollable_width)
            .unwrap_or(crate::layout::model::DEFAULT_SCROLLABLE_WIDTH)
    }

    fn scrollable_viewport(&self, tiled_ids: &[PaneId]) -> (Option<PaneId>, ScrollableRevealEdge) {
        (
            scrollable_viewport_anchor(self, tiled_ids),
            self.scrollable_reveal_edge,
        )
    }

    fn scrollable_pan_offset(&self) -> Option<f32> {
        self.scrollable_pan_offset
    }

    fn for_each_floating(&self, visit: &mut dyn FnMut(PaneId, FloatRect)) {
        for pane in self
            .panes
            .iter()
            // A minimized pane is off screen: nothing may land on, point at, or step to it.
            .filter(|pane| pane.floating && !pane.closing && !pane.minimized)
        {
            visit(pane.id, pane.floating_rect);
        }
    }
}

/// Live tiled panes in the order order-driven layouts consume them: tree-leaf order first, then
/// any live tiled pane the tree does not name yet, in pane order.
pub fn ordered_tiled_ids<W: TileSource + ?Sized>(workspace: &W) -> Vec<PaneId> {
    let active = workspace.tiled_ids_by_pane_order();
    let mut ordered = Vec::new();
    if let Some(tree) = workspace.stored_tile_tree() {
        collect_tree_leaves(tree, &mut ordered);
        ordered.retain(|id| active.contains(id));
        for id in &active {
            if !ordered.contains(id) {
                ordered.push(*id);
            }
        }
    }

    if ordered.is_empty() { active } else { ordered }
}

pub fn workspace_target_rects(
    workspace: &Workspace,
    bounds: FloatRect,
    top_gap: f32,
    tile_gap: TileGap,
) -> Vec<PanePlacement> {
    workspace_target_rects_with_float_bounds(workspace, bounds, bounds, top_gap, tile_gap)
}

/// Place tiled panes inside `bounds` and floating panes against `float_bounds`.
///
/// They differ for the scratch overlay: docked content keeps its remembered height while floating
/// content uses the whole client canvas.
pub fn workspace_target_rects_with_float_bounds(
    workspace: &Workspace,
    bounds: FloatRect,
    float_bounds: FloatRect,
    top_gap: f32,
    tile_gap: TileGap,
) -> Vec<PanePlacement> {
    workspace_target_rects_excluding_with_visible_and_float_bounds(
        workspace,
        bounds,
        float_bounds,
        None,
        None,
        top_gap,
        tile_gap,
    )
}

/// Like [`workspace_target_rects`], but Scrollable scrolling is clamped to `visible_bounds`
/// (local canvas) while column widths still use canonical `bounds`. Non-Scrollable layouts ignore
/// `visible_bounds`.
pub fn workspace_target_rects_with_visible_bounds(
    workspace: &Workspace,
    bounds: FloatRect,
    visible_bounds: FloatRect,
    top_gap: f32,
    tile_gap: TileGap,
) -> Vec<PanePlacement> {
    workspace_target_rects_excluding_with_visible(
        workspace,
        bounds,
        Some(visible_bounds),
        None,
        top_gap,
        tile_gap,
    )
}

pub fn workspace_target_rects_excluding(
    workspace: &Workspace,
    bounds: FloatRect,
    exclude_tiled: Option<PaneId>,
    top_gap: f32,
    tile_gap: TileGap,
) -> Vec<PanePlacement> {
    workspace_target_rects_excluding_with_visible(
        workspace,
        bounds,
        None,
        exclude_tiled,
        top_gap,
        tile_gap,
    )
}

/// `visible_bounds` is the actually on-screen canvas (follower local viewport). When `None`,
/// Scrollable scrolling uses `bounds` alone — the historical local/controller path.
pub fn workspace_target_rects_excluding_with_visible(
    workspace: &Workspace,
    bounds: FloatRect,
    visible_bounds: Option<FloatRect>,
    exclude_tiled: Option<PaneId>,
    top_gap: f32,
    tile_gap: TileGap,
) -> Vec<PanePlacement> {
    workspace_target_rects_excluding_with_visible_and_float_bounds(
        workspace,
        bounds,
        bounds,
        visible_bounds,
        exclude_tiled,
        top_gap,
        tile_gap,
    )
}

/// Variant of [`workspace_target_rects_excluding_with_visible`] with independent float bounds.
#[allow(clippy::too_many_arguments)]
pub fn workspace_target_rects_excluding_with_visible_and_float_bounds<W: TileSource + ?Sized>(
    workspace: &W,
    bounds: FloatRect,
    float_bounds: FloatRect,
    visible_bounds: Option<FloatRect>,
    exclude_tiled: Option<PaneId>,
    top_gap: f32,
    tile_gap: TileGap,
) -> Vec<PanePlacement> {
    let mut placements = Vec::new();
    let tile_bounds = workspace_tile_bounds(bounds, top_gap);
    match workspace.layout_kind() {
        LayoutKind::Dwindle => {
            if let Some(tree) = effective_tile_tree(workspace, exclude_tiled) {
                allocate_dwindle(&tree, tile_bounds, tile_gap, &mut placements);
            }
        }
        LayoutKind::Master => {
            let ids = order_driven_ids(workspace, exclude_tiled);
            allocate_master(
                &ids,
                tile_bounds,
                tile_gap,
                ratio_at(workspace.split_ratios(), 0),
                &mut placements,
            );
        }
        LayoutKind::Grid => {
            let ids = order_driven_ids(workspace, exclude_tiled);
            allocate_grid(&ids, tile_bounds, tile_gap, &mut placements);
        }
        LayoutKind::Columns => {
            let ids = order_driven_ids(workspace, exclude_tiled);
            allocate_columns(&ids, tile_bounds, tile_gap, &mut placements);
        }
        LayoutKind::Rows => {
            let ids = order_driven_ids(workspace, exclude_tiled);
            allocate_rows(&ids, tile_bounds, tile_gap, &mut placements);
        }
        LayoutKind::Scrollable => {
            let ids = order_driven_ids(workspace, exclude_tiled);
            let panes: Vec<(PaneId, f32)> = ids
                .iter()
                .map(|id| (*id, workspace.scrollable_width(*id)))
                .collect();
            let (anchor, reveal_edge) = workspace.scrollable_viewport(&ids);
            // Scroll against the on-screen intersection of canonical and local tiles — not the
            // whole local tile — so a wider follower viewport keeps letterbox centering.
            let visible_tile = visible_bounds.map_or(tile_bounds, |visible| {
                horizontal_tile_intersection(tile_bounds, workspace_tile_bounds(visible, top_gap))
                    .unwrap_or(tile_bounds)
            });
            allocate_scrollable_with_visible_and_pan(
                &panes,
                tile_bounds,
                visible_tile,
                tile_gap,
                anchor,
                reveal_edge,
                workspace.scrollable_pan_offset(),
                &mut placements,
            );
        }
        LayoutKind::Spatial => {
            let viewport =
                visible_bounds.map_or(tile_bounds, |b| workspace_tile_bounds(b, top_gap));
            let tiles: Vec<_> = workspace
                .tiled_ids_by_pane_order()
                .into_iter()
                .filter_map(|id| Some((id, workspace.place(id)?)))
                .collect();
            let (x, y, scale) = workspace.spatial_view(viewport).project(&tiles, viewport);
            for (id, p) in tiles {
                if Some(id) == exclude_tiled {
                    continue;
                }
                let left = (x + p.x as f32 * scale).round();
                let top = (y + p.y as f32 * scale).round();
                let rect = FloatRect {
                    x: left,
                    y: top,
                    w: ((x + (p.x as f32 + f32::from(p.cols)) * scale).round() - left).max(1.),
                    h: ((y + (p.y as f32 + f32::from(p.rows)) * scale).round() - top).max(1.),
                };
                placements.push(PanePlacement { id, rect });
            }
        }
        LayoutKind::Monocle => {
            let ids = order_driven_ids(workspace, exclude_tiled);
            allocate_monocle(&ids, tile_bounds, &mut placements);
        }
    }

    workspace.for_each_floating(&mut |id, rect| {
        placements.push(PanePlacement {
            id,
            rect: clamp_floating_rect(
                FloatRect {
                    x: rect.x + float_bounds.x,
                    y: rect.y + float_bounds.y,
                    ..rect
                },
                float_bounds,
            ),
        });
    });

    placements
}

/// Anchor-derived scroll offset and `[scroll_min, scroll_max]` range for a Scrollable workspace,
/// or `None` when the workspace is not Scrollable or its strip fits inside the visible interval.
pub fn workspace_scrollable_scroll_state(
    workspace: &Workspace,
    bounds: FloatRect,
    visible_bounds: Option<FloatRect>,
    top_gap: f32,
    tile_gap: TileGap,
) -> Option<(f32, f32, f32)> {
    if workspace.layout_kind != LayoutKind::Scrollable {
        return None;
    }
    let tile_bounds = workspace_tile_bounds(bounds, top_gap);
    let ids = order_driven_ids(workspace, None);
    let panes: Vec<(PaneId, f32)> = ids
        .iter()
        .map(|id| (*id, workspace.scrollable_width(*id)))
        .collect();
    let (anchor, reveal_edge) = workspace.scrollable_viewport(&ids);
    let visible_tile = visible_bounds.map_or(tile_bounds, |visible| {
        horizontal_tile_intersection(tile_bounds, workspace_tile_bounds(visible, top_gap))
            .unwrap_or(tile_bounds)
    });
    scrollable_scroll_state(
        &panes,
        tile_bounds,
        visible_tile,
        tile_gap,
        anchor,
        reveal_edge,
    )
}

/// Horizontal intersection of canonical/layout and local tile bounds used as the Scrollable
/// visible scroll clamp. `None` when the intervals do not overlap.
fn horizontal_tile_intersection(layout: FloatRect, local: FloatRect) -> Option<FloatRect> {
    let left = layout.x.max(local.x);
    let right = (layout.x + layout.w).min(local.x + local.w);
    if !left.is_finite() || !right.is_finite() {
        return None;
    }
    let width = right - left;
    if width <= 0.0 || !width.is_finite() {
        return None;
    }
    Some(FloatRect {
        x: left,
        y: layout.y,
        w: width,
        h: layout.h,
    })
}

/// Tiled ids for order-driven layouts (master/grid/columns/rows/scrollable/monocle), in tree-leaf
/// order with the optionally moving pane excluded.
fn order_driven_ids<W: TileSource + ?Sized>(
    workspace: &W,
    exclude_tiled: Option<PaneId>,
) -> Vec<PaneId> {
    ordered_tiled_ids(workspace)
        .into_iter()
        .filter(|id| Some(*id) != exclude_tiled)
        .collect()
}

/// Scrollable strip anchor: valid local anchor first (so a non-focusing spawn that only updates
/// remembered `focused_pane` cannot steal the viewport), then focused tiled pane, then first tiled.
pub(crate) fn scrollable_viewport_anchor(
    workspace: &Workspace,
    tiled_ids: &[PaneId],
) -> Option<PaneId> {
    if let Some(anchor) = workspace
        .scrollable_anchor
        .filter(|id| tiled_ids.contains(id))
    {
        return Some(anchor);
    }
    if let Some(focused) = workspace.focused_pane.filter(|id| {
        workspace.panes.iter().any(|pane| {
            pane.id == *id && !pane.floating && !pane.closing && tiled_ids.contains(&pane.id)
        })
    }) {
        return Some(focused);
    }
    tiled_ids.first().copied()
}

pub fn placement_for(placements: &[PanePlacement], id: PaneId) -> Option<FloatRect> {
    placements
        .iter()
        .find(|placement| placement.id == id)
        .map(|placement| placement.rect)
}

/// Painter order with a caller-supplied alert predicate, keeping layout independent from view
/// policy. In merged frames the later pane owns a shared seam: quiet < alert < focused.
pub fn ordered_panes(
    workspace: &Workspace,
    focused: Option<PaneId>,
    is_alerting: impl Fn(&Pane) -> bool,
) -> Vec<&Pane> {
    let mut panes: Vec<&Pane> = workspace.panes.iter().collect();
    panes.sort_by_key(|pane| {
        (
            pane_z_group(pane),
            pane.fullscreen,
            focused == Some(pane.id),
            is_alerting(pane),
            pane.id,
        )
    });
    panes
}

fn pane_z_group(pane: &Pane) -> u8 {
    match (pane.closing, pane.floating) {
        (false, false) => 0,
        // Retained closing tiles finish their effect over the expanding layout.
        (true, false) => 1,
        (false, true) => 2,
        // Floating windows do not resize the tile layout, so keep their fade-out above it.
        (true, true) => 3,
    }
}

/// Dwindle split direction for the focused tile: split the longer side so the two halves
/// stay roughly square (Hyprland compares the node's width vs height). Width is weighted by
/// `split_width_multiplier` for terminal cell aspect. The new pane takes the second
/// (right/bottom) slot - a fixed side, not the cursor (Hyprland's `force_split = 2`).
pub fn spawn_split_for_rect(rect: FloatRect, split_width_multiplier: f32) -> (SplitAxis, bool) {
    let axis = if rect.w >= rect.h * split_width_multiplier {
        SplitAxis::Horizontal
    } else {
        SplitAxis::Vertical
    };
    (axis, false)
}

pub fn drop_split_for_target(target_rect: FloatRect, point: (f32, f32)) -> (SplitAxis, bool) {
    let local_x = ((point.0 - target_rect.x) / target_rect.w.max(1.0)).clamp(0.0, 1.0);
    let local_y = ((point.1 - target_rect.y) / target_rect.h.max(1.0)).clamp(0.0, 1.0);
    let from_center_x = local_x - 0.5;
    let from_center_y = local_y - 0.5;

    if from_center_x.abs() >= from_center_y.abs() {
        (SplitAxis::Horizontal, from_center_x < 0.0)
    } else {
        (SplitAxis::Vertical, from_center_y < 0.0)
    }
}

pub fn target_tiled_pane_for_drop(
    placements: &[PanePlacement],
    tiled_ids: &[PaneId],
    point: (f32, f32),
) -> Option<PaneId> {
    placements
        .iter()
        .rev()
        .find(|placement| float_rect_contains_point(placement.rect, point))
        .and_then(|placement| tiled_ids.contains(&placement.id).then_some(placement.id))
}

pub fn insert_tiled_pane_at_point(
    workspace: &mut Workspace,
    id: PaneId,
    point: (f32, f32),
    bounds: FloatRect,
    top_gap: f32,
    tile_gap: TileGap,
) -> Option<(PaneId, bool)> {
    let target = {
        let placements =
            workspace_target_rects_excluding(workspace, bounds, Some(id), top_gap, tile_gap);
        let tiled_ids: Vec<PaneId> = workspace
            .tiled_ids()
            .into_iter()
            .filter(|target_id| *target_id != id)
            .collect();
        target_tiled_pane_for_drop(&placements, &tiled_ids, point).and_then(|target_id| {
            placement_for(&placements, target_id).map(|rect| (target_id, rect))
        })
    };

    let (target_id, target_rect) = target?;
    let (axis, moving_first) = drop_split_for_target(target_rect, point);
    insert_tiled_pane_around_target(
        workspace,
        id,
        target_id,
        axis,
        moving_first,
        EVEN_SPLIT_RATIO,
    )
    .then_some((target_id, moving_first))
}

/// Split `target`'s slot along `axis` at `ratio` and put `id` in the new half. `id` is a pane the
/// tree has no prior extent for - newly spawned, or arriving from floating - so callers pass
/// `EVEN_SPLIT_RATIO`; a tiled pane that already has a width moves through
/// `tiling::move_tiled_window_around_target` instead.
pub fn insert_tiled_pane_around_target(
    workspace: &mut Workspace,
    id: PaneId,
    target: PaneId,
    axis: SplitAxis,
    moving_first: bool,
    ratio: f32,
) -> bool {
    if id == target {
        return false;
    }
    let Some(tree) = effective_tile_tree(workspace, Some(id)) else {
        return false;
    };
    let Some(inserted) = insert_leaf_around_target(tree, target, id, axis, moving_first, ratio)
    else {
        return false;
    };
    workspace.tile_tree = Some(inserted);
    workspace.last_move_swap = None;
    workspace.last_directional_focus = None;
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpawnPlacement {
    /// Split off the focused tile along `axis`. The new pane always takes the second slot, so a
    /// horizontal split puts it to the right of `target` and a vertical one below.
    Split { target: PaneId, axis: SplitAxis },
    /// Appended to the tree (first tiled pane, or no valid split target).
    Appended,
}

impl SpawnPlacement {
    /// The tile edge a pane placed this way slides in from under
    /// [`PaneAnimationStyle::Slide`](crate::layout::anim::PaneAnimationStyle::Slide).
    ///
    /// A split reads its own axis. Order-driven layouts have no split to read, so the edge follows
    /// where the layout grows as panes are appended.
    pub fn slide_edge(self, layout_kind: LayoutKind) -> SlideEdge {
        match self {
            Self::Split {
                axis: SplitAxis::Horizontal,
                ..
            } => SlideEdge::Right,
            Self::Split {
                axis: SplitAxis::Vertical,
                ..
            } => SlideEdge::Bottom,
            Self::Appended => match layout_kind {
                // Master keeps its master tile on one side and appends to the stack beside it.
                LayoutKind::Master | LayoutKind::Columns | LayoutKind::Scrollable => {
                    SlideEdge::Right
                }
                // Grid fills row-major, so appending extends it downward. Monocle stacks panes on
                // top of each other with no neighbour at all, and Dwindle only lands here for the
                // first pane in a workspace; both take the scratchpad's default.
                LayoutKind::Grid
                | LayoutKind::Rows
                | LayoutKind::Spatial
                | LayoutKind::Monocle
                | LayoutKind::Dwindle => SlideEdge::Bottom,
            },
        }
    }
}

/// Insert `id` by splitting the focused pane - Hyprland's dwindle behavior: a new pane
/// always splits the currently focused one, never the tile under the cursor. The split
/// axis follows the focused tile's aspect ratio. Falls back to a plain append when there is no
/// valid split target (the first pane, or a floating focus).
/// Which way a spawn splits the tile it opens beside, in Dwindle.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SplitRule {
    /// Along the tile's longer side, with width weighted by this cell-aspect multiplier.
    LongerSide(f32),
    /// Always this way, whatever the tile's shape.
    Axis(SplitAxis),
}

pub fn place_spawned_pane(
    workspace: &mut Workspace,
    id: PaneId,
    previous_focused: Option<PaneId>,
    bounds: FloatRect,
    top_gap: f32,
    tile_gap: TileGap,
    split: SplitRule,
) -> SpawnPlacement {
    if workspace.layout_kind == LayoutKind::Spatial {
        let tile = workspace_tile_bounds(bounds, top_gap);
        workspace.ensure_places(previous_focused, (tile.w as u16, tile.h as u16));
        append_tiled_window(workspace, id);
        return SpawnPlacement::Appended;
    }
    // Order-driven layouts read pane order, not split structure, so a new pane simply appends.
    // Dwindle splits the focused tile.
    if matches!(
        workspace.layout_kind,
        LayoutKind::Master
            | LayoutKind::Grid
            | LayoutKind::Columns
            | LayoutKind::Rows
            | LayoutKind::Scrollable
            | LayoutKind::Monocle
    ) {
        append_tiled_window(workspace, id);
        return SpawnPlacement::Appended;
    }

    if let Some(target) = previous_focused.filter(|target| *target != id) {
        let placements =
            workspace_target_rects_excluding(workspace, bounds, Some(id), top_gap, tile_gap);
        if let Some(rect) = placement_for(&placements, target) {
            let axis = match split {
                SplitRule::LongerSide(split_width_multiplier) => {
                    spawn_split_for_rect(rect, split_width_multiplier).0
                }
                SplitRule::Axis(axis) => axis,
            };
            let moving_first = false;
            if insert_tiled_pane_around_target(
                workspace,
                id,
                target,
                axis,
                moving_first,
                EVEN_SPLIT_RATIO,
            ) {
                return SpawnPlacement::Split { target, axis };
            }
        }
    }

    append_tiled_window(workspace, id);
    SpawnPlacement::Appended
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::tiling::DwindleTree;

    #[test]
    fn spawn_split_direction_follows_focused_tile_aspect() {
        // Wider than tall (after the cell-aspect multiplier) → split side by side.
        let wide = FloatRect {
            x: 0.0,
            y: 0.0,
            w: 80.0,
            h: 20.0,
        };
        assert_eq!(spawn_split_for_rect(wide, 2.3).0, SplitAxis::Horizontal);

        // Taller/narrow → split top/bottom.
        let tall = FloatRect {
            x: 0.0,
            y: 0.0,
            w: 20.0,
            h: 30.0,
        };
        assert_eq!(spawn_split_for_rect(tall, 2.3).0, SplitAxis::Vertical);

        let user_terminal = FloatRect {
            x: 0.0,
            y: 0.0,
            w: 120.0,
            h: 56.0,
        };
        assert_eq!(
            spawn_split_for_rect(user_terminal, 2.3).0,
            SplitAxis::Vertical
        );

        // The new pane always takes the second (right/bottom) slot - fixed, not cursor.
        assert!(!spawn_split_for_rect(wide, 2.3).1);
    }

    #[test]
    fn a_dwindle_split_slides_the_new_pane_in_from_the_slot_it_took() {
        let bounds = FloatRect {
            x: 0.0,
            y: 0.0,
            w: 120.0,
            h: 40.0,
        };
        let mut workspace = Workspace::new(0);
        workspace.panes.push(Pane::new(1, 100, bounds));
        place_spawned_pane(
            &mut workspace,
            1,
            None,
            bounds,
            0.0,
            crate::layout::model::TileGap::DEFAULT,
            crate::layout::SplitRule::LongerSide(
                crate::layout::model::DEFAULT_SPLIT_WIDTH_MULTIPLIER,
            ),
        );
        workspace.focused_pane = Some(1);

        workspace.panes.push(Pane::new(2, 100, bounds));
        let placement = place_spawned_pane(
            &mut workspace,
            2,
            Some(1),
            bounds,
            0.0,
            crate::layout::model::TileGap::DEFAULT,
            crate::layout::SplitRule::LongerSide(
                crate::layout::model::DEFAULT_SPLIT_WIDTH_MULTIPLIER,
            ),
        );
        // 120x40 splits side by side, and the new pane takes the right slot, so it arrives from the
        // right rather than from wherever the layout happens to grow.
        assert!(matches!(
            placement,
            SpawnPlacement::Split {
                target: 1,
                axis: SplitAxis::Horizontal
            }
        ));
        assert_eq!(
            placement.slide_edge(workspace.layout_kind),
            SlideEdge::Right
        );

        let stacked = SpawnPlacement::Split {
            target: 1,
            axis: SplitAxis::Vertical,
        };
        assert_eq!(stacked.slide_edge(LayoutKind::Dwindle), SlideEdge::Bottom);
    }

    #[test]
    fn an_appended_pane_slides_in_from_wherever_its_layout_grows() {
        for kind in [
            LayoutKind::Master,
            LayoutKind::Columns,
            LayoutKind::Scrollable,
        ] {
            assert_eq!(
                SpawnPlacement::Appended.slide_edge(kind),
                SlideEdge::Right,
                "{kind:?} appends beside the existing tiles"
            );
        }
        for kind in [
            LayoutKind::Grid,
            LayoutKind::Rows,
            LayoutKind::Monocle,
            LayoutKind::Dwindle,
        ] {
            assert_eq!(
                SpawnPlacement::Appended.slide_edge(kind),
                SlideEdge::Bottom,
                "{kind:?} appends below the existing tiles"
            );
        }
    }

    #[test]
    fn first_spawn_split_ignores_workspace_parity() {
        let bounds = FloatRect {
            x: 0.0,
            y: 0.0,
            w: 120.0,
            h: 40.0,
        };

        for index in [0, 1] {
            let mut workspace = Workspace::new(index);
            for id in 1..=2 {
                let previous_focused = workspace.focused_pane;
                workspace.panes.push(Pane::new(id, 100, bounds));
                place_spawned_pane(
                    &mut workspace,
                    id,
                    previous_focused,
                    bounds,
                    0.0,
                    crate::layout::model::TileGap::DEFAULT,
                    crate::layout::SplitRule::LongerSide(
                        crate::layout::model::DEFAULT_SPLIT_WIDTH_MULTIPLIER,
                    ),
                );
                workspace.focused_pane = Some(id);
            }

            let DwindleTree::Split { axis, .. } = workspace.tile_tree.as_ref().unwrap() else {
                panic!("expected split tree");
            };
            assert_eq!(*axis, SplitAxis::Horizontal);
        }
    }

    #[test]
    fn merge_gap_overlaps_adjacent_tiles_by_one_cell() {
        let bounds = FloatRect {
            x: 0.0,
            y: 0.0,
            w: 80.0,
            h: 20.0,
        };
        let mut workspace = Workspace::new(0);
        for id in 1..=2 {
            let previous_focused = workspace.focused_pane;
            workspace.panes.push(Pane::new(id, 100, bounds));
            place_spawned_pane(
                &mut workspace,
                id,
                previous_focused,
                bounds,
                0.0,
                crate::layout::model::TileGap::DEFAULT,
                crate::layout::SplitRule::LongerSide(
                    crate::layout::model::DEFAULT_SPLIT_WIDTH_MULTIPLIER,
                ),
            );
            workspace.focused_pane = Some(id);
        }

        // The wide bounds split left|right. With the border-merge overlap gap (-1) the right
        // pane's left edge lands one cell left of the left pane's right edge, so their borders
        // share a column and the union still spans the tile bounds exactly.
        let mut rects: Vec<FloatRect> = workspace_target_rects(
            &workspace,
            bounds,
            0.0,
            TileGap {
                horizontal: -1.0,
                vertical: 0.0,
            },
        )
        .into_iter()
        .map(|placement| placement.rect)
        .collect();
        rects.sort_by(|a, b| a.x.total_cmp(&b.x));
        let [left, right] = rects.as_slice() else {
            panic!("expected two tiled placements, got {}", rects.len());
        };
        assert_eq!(right.x, left.x + left.w - 1.0, "panes overlap by one cell");
        assert_eq!(left.x, 0.0);
        assert_eq!(right.x + right.w, bounds.w, "union spans the bounds");
    }

    #[test]
    fn columns_and_scrollable_spawns_append_not_split() {
        let bounds = FloatRect {
            x: 0.0,
            y: 0.0,
            w: 120.0,
            h: 40.0,
        };
        for kind in [LayoutKind::Columns, LayoutKind::Scrollable] {
            let mut workspace = Workspace::new(0);
            workspace.layout_kind = kind;
            for id in 1..=3 {
                let previous_focused = workspace.focused_pane;
                workspace.panes.push(Pane::new(id, 100, bounds));
                let placement = place_spawned_pane(
                    &mut workspace,
                    id,
                    previous_focused,
                    bounds,
                    0.0,
                    crate::layout::model::TileGap::DEFAULT,
                    crate::layout::SplitRule::LongerSide(
                        crate::layout::model::DEFAULT_SPLIT_WIDTH_MULTIPLIER,
                    ),
                );
                assert_eq!(placement, SpawnPlacement::Appended);
                workspace.focused_pane = Some(id);
            }
            assert_eq!(workspace.tiled_ids(), vec![1, 2, 3]);
        }
    }

    #[test]
    fn scrollable_anchor_fallback_uses_local_anchor_when_focus_is_floating() {
        let bounds = FloatRect {
            x: 0.0,
            y: 0.0,
            w: 100.0,
            h: 24.0,
        };
        let mut workspace = Workspace::new(0);
        workspace.layout_kind = LayoutKind::Scrollable;
        for id in 1..=3 {
            workspace.panes.push(Pane::new(id, 100, bounds));
            append_tiled_window(&mut workspace, id);
        }
        workspace.panes.push({
            let mut floating = Pane::new(4, 100, bounds);
            floating.floating = true;
            floating
        });
        workspace.focused_pane = Some(4);
        workspace.scrollable_anchor = Some(3);
        workspace.scrollable_reveal_edge = crate::layout::model::ScrollableRevealEdge::Right;

        let placements = workspace_target_rects(
            &workspace,
            bounds,
            0.0,
            crate::layout::model::TileGap::DEFAULT,
        );
        let anchored = placements.iter().find(|p| p.id == 3).unwrap();
        assert!(
            anchored.rect.x >= bounds.x - f32::EPSILON
                && anchored.rect.x + anchored.rect.w <= bounds.x + bounds.w + f32::EPSILON,
            "floating focus keeps the tiled scroll anchor fully visible"
        );
        assert!(
            (anchored.rect.x + anchored.rect.w - (bounds.x + bounds.w)).abs() < f32::EPSILON,
            "right reveal edge keeps later tiled anchors right-aligned under floating focus"
        );

        workspace.scrollable_anchor = Some(99);
        let fallback = scrollable_viewport_anchor(&workspace, &workspace.tiled_ids());
        assert_eq!(fallback, Some(1));
    }

    #[test]
    fn floating_placements_use_independent_bounds() {
        let docked = FloatRect {
            x: 0.0,
            y: 20.0,
            w: 100.0,
            h: 16.0,
        };
        let canvas = FloatRect {
            x: 0.0,
            y: 0.0,
            w: 100.0,
            h: 36.0,
        };
        let mut workspace = Workspace::new(0);
        let mut pane = Pane::new(
            1,
            100,
            FloatRect {
                x: 20.0,
                y: 4.0,
                w: 30.0,
                h: 8.0,
            },
        );
        pane.floating = true;
        workspace.panes.push(pane);

        let placement = workspace_target_rects_with_float_bounds(
            &workspace,
            docked,
            canvas,
            0.0,
            crate::layout::model::TileGap::DEFAULT,
        )[0]
        .rect;

        assert_eq!(
            placement,
            FloatRect {
                x: 20.0,
                y: 4.0,
                w: 30.0,
                h: 8.0,
            }
        );
        assert!(
            placement.y < docked.y,
            "the float must be allowed above the docked surface"
        );
        assert!(
            placement.y >= canvas.y,
            "the float still belongs to the client canvas"
        );
    }

    #[test]
    fn ordered_panes_draws_closing_tiles_above_live_tiles_below_floats() {
        fn pane(id: PaneId) -> Pane {
            Pane::new(
                id,
                100,
                FloatRect {
                    x: 0.0,
                    y: 0.0,
                    w: 80.0,
                    h: 24.0,
                },
            )
        }

        let mut closing_tiled = pane(1);
        closing_tiled.closing = true;

        let active_tiled = pane(2);

        let mut active_floating = pane(3);
        active_floating.floating = true;

        let mut closing_floating = pane(4);
        closing_floating.floating = true;
        closing_floating.closing = true;

        let mut workspace = Workspace::new(0);
        workspace.panes = vec![
            active_tiled,
            closing_floating,
            closing_tiled,
            active_floating,
        ];

        let ids: Vec<PaneId> = ordered_panes(&workspace, Some(2), |_| false)
            .into_iter()
            .map(|pane| pane.id)
            .collect();

        assert_eq!(ids, vec![2, 1, 3, 4]);
    }

    #[test]
    fn ordered_panes_paints_alerts_above_quiet_peers_below_focus() {
        let rect = FloatRect {
            x: 0.0,
            y: 0.0,
            w: 80.0,
            h: 24.0,
        };
        let mut workspace = Workspace::new(0);
        workspace.panes = vec![Pane::new(1, 100, rect), Pane::new(2, 100, rect)];

        let ids: Vec<_> = ordered_panes(&workspace, Some(1), |pane| pane.id == 2)
            .into_iter()
            .map(|pane| pane.id)
            .collect();
        assert_eq!(ids, vec![2, 1]);
    }

    #[test]
    fn scrollable_wider_local_visible_keeps_canonical_centering() {
        // Canonical letterbox centered in a wider local viewport: intersection == canonical tile.
        let canonical = FloatRect {
            x: 25.0,
            y: 0.0,
            w: 100.0,
            h: 28.0,
        };
        let local = FloatRect {
            x: 0.0,
            y: 0.0,
            w: 150.0,
            h: 28.0,
        };
        let mut workspace = Workspace::new(0);
        workspace.layout_kind = LayoutKind::Scrollable;
        for id in [1, 2] {
            let mut pane = Pane::new(id, 100, canonical);
            pane.scrollable_width = 0.20;
            workspace.panes.push(pane);
            append_tiled_window(&mut workspace, id);
        }
        workspace.scrollable_anchor = Some(1);
        workspace.focused_pane = Some(1);
        // Three panes keep preferred widths so the strip stays short of the canonical tile.
        workspace.panes.push({
            let mut pane = Pane::new(3, 100, canonical);
            pane.scrollable_width = 0.20;
            pane
        });
        append_tiled_window(&mut workspace, 3);

        let with_visible = workspace_target_rects_with_visible_bounds(
            &workspace,
            canonical,
            local,
            0.0,
            TileGap::DEFAULT,
        );
        let canonical_only = workspace_target_rects(&workspace, canonical, 0.0, TileGap::DEFAULT);
        assert_eq!(with_visible.len(), canonical_only.len());
        for (got, expected) in with_visible.iter().zip(canonical_only.iter()) {
            assert_eq!(got.id, expected.id);
            assert!(
                (got.rect.x - expected.rect.x).abs() < 1e-5,
                "wider local must not shift strip: got {} expected {}",
                got.rect.x,
                expected.rect.x
            );
            assert!(got.rect.x >= canonical.x - 0.5);
            assert!(got.rect.x + got.rect.w <= canonical.x + canonical.w + 0.5);
        }
        assert!(
            (with_visible[0].rect.x - canonical.x).abs() < 1e-5,
            "short strip stays left-aligned to canonical tile, not local edge"
        );

        assert!(
            horizontal_tile_intersection(
                FloatRect {
                    x: 0.0,
                    y: 0.0,
                    w: 10.0,
                    h: 10.0
                },
                FloatRect {
                    x: 20.0,
                    y: 0.0,
                    w: 10.0,
                    h: 10.0
                },
            )
            .is_none()
        );
    }
}
