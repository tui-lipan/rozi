use tui_lipan::FloatRect;

use crate::layout::model::{
    DEFAULT_RATIO, DEFAULT_SCROLLABLE_WIDTH, EVEN_SPLIT_RATIO, MAX_SPLIT_RATIO, MIN_SPLIT_RATIO,
    ScrollableRevealEdge, SplitAxis, TileGap,
};
use crate::pane::id::PaneId;
use crate::state::Workspace;

#[derive(Clone, Debug, PartialEq)]
pub enum DwindleTree {
    Leaf(PaneId),
    Split {
        axis: SplitAxis,
        ratio: f32,
        first: Box<DwindleTree>,
        second: Box<DwindleTree>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PanePlacement {
    pub id: PaneId,
    pub rect: FloatRect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SplitEdge {
    Leading,
    Trailing,
}

pub fn append_tiled_window(workspace: &mut Workspace, id: PaneId) {
    if workspace
        .tile_tree
        .as_ref()
        .is_some_and(|tree| tree_contains(tree, id))
    {
        return;
    }
    workspace.tile_tree = Some(append_tiled_leaf(
        workspace.tile_tree.take(),
        id,
        workspace.start_axis,
    ));
    workspace.last_move_swap = None;
    workspace.last_directional_focus = None;
}

pub fn remove_tiled_window(workspace: &mut Workspace, id: PaneId) {
    let Some(tree) = workspace.tile_tree.take() else {
        return;
    };
    let (tree, removed) = remove_tree_leaf(tree, id);
    workspace.tile_tree = tree;
    if removed {
        workspace.last_move_swap = None;
        workspace.last_directional_focus = None;
    }
}

pub fn build_dwindle_tree(
    ids: &[PaneId],
    start_axis: SplitAxis,
    ratios: &[f32],
) -> Option<DwindleTree> {
    build_dwindle_tree_at(ids, start_axis, ratios, 0)
}

fn build_dwindle_tree_at(
    ids: &[PaneId],
    start_axis: SplitAxis,
    ratios: &[f32],
    depth: usize,
) -> Option<DwindleTree> {
    match ids {
        [] => None,
        [id] => Some(DwindleTree::Leaf(*id)),
        [first, rest @ ..] => Some(DwindleTree::Split {
            axis: start_axis.at_depth(depth),
            ratio: ratio_at(ratios, depth),
            first: Box::new(DwindleTree::Leaf(*first)),
            second: Box::new(build_dwindle_tree_at(rest, start_axis, ratios, depth + 1)?),
        }),
    }
}

pub fn collect_tree_leaves(tree: &DwindleTree, out: &mut Vec<PaneId>) {
    match tree {
        DwindleTree::Leaf(id) => out.push(*id),
        DwindleTree::Split { first, second, .. } => {
            collect_tree_leaves(first, out);
            collect_tree_leaves(second, out);
        }
    }
}

/// Leaves of the subtree that shares a split with `id`'s leaf: the panes that inherit its space
/// when it leaves the tree. `None` when `id` is absent or is the whole tree.
pub fn sibling_leaves(tree: &DwindleTree, id: PaneId) -> Option<Vec<PaneId>> {
    let DwindleTree::Split { first, second, .. } = tree else {
        return None;
    };
    let (own, sibling) = if tree_contains(first, id) {
        (first, second)
    } else if tree_contains(second, id) {
        (second, first)
    } else {
        return None;
    };
    if matches!(own.as_ref(), DwindleTree::Leaf(_)) {
        let mut leaves = Vec::new();
        collect_tree_leaves(sibling, &mut leaves);
        return Some(leaves);
    }
    sibling_leaves(own, id)
}

/// Exchange the screen positions of two tiled leaves by swapping their pane ids in place.
/// The split structure (axes and ratios) is untouched - only the leaf payloads move - so
/// the two panes trade slots. Returns `true` only when both ids were present.
pub fn swap_tree_leaves(tree: &mut DwindleTree, a: PaneId, b: PaneId) -> bool {
    // Only mutate when both leaves are present, so a missing id leaves the tree untouched.
    if a == b || !tree_contains(tree, a) || !tree_contains(tree, b) {
        return false;
    }
    swap_tree_leaves_inner(tree, a, b);
    true
}

fn swap_tree_leaves_inner(tree: &mut DwindleTree, a: PaneId, b: PaneId) {
    match tree {
        DwindleTree::Leaf(id) => {
            if *id == a {
                *id = b;
            } else if *id == b {
                *id = a;
            }
        }
        DwindleTree::Split { first, second, .. } => {
            swap_tree_leaves_inner(first, a, b);
            swap_tree_leaves_inner(second, a, b);
        }
    }
}

/// Pane `id`'s share of the split that directly holds its leaf: the stored ratio when it is the
/// first child, its complement when it is the second. `None` for a lone leaf or an absent pane.
pub fn leaf_share(tree: &DwindleTree, id: PaneId) -> Option<f32> {
    let DwindleTree::Split {
        ratio,
        first,
        second,
        ..
    } = tree
    else {
        return None;
    };
    match (first.as_ref(), second.as_ref()) {
        (DwindleTree::Leaf(leaf), _) if *leaf == id => Some(*ratio),
        (_, DwindleTree::Leaf(leaf)) if *leaf == id => Some(1.0 - *ratio),
        _ if tree_contains(first, id) => leaf_share(first, id),
        _ => leaf_share(second, id),
    }
}

/// Set pane `id`'s share of the split that directly holds its leaf; the inverse of [`leaf_share`].
/// Returns whether the tree changed.
pub fn set_leaf_share(tree: &mut DwindleTree, id: PaneId, share: f32) -> bool {
    let DwindleTree::Split {
        ratio,
        first,
        second,
        ..
    } = tree
    else {
        return false;
    };
    let wanted = match (first.as_ref(), second.as_ref()) {
        (DwindleTree::Leaf(leaf), _) if *leaf == id => share,
        (_, DwindleTree::Leaf(leaf)) if *leaf == id => 1.0 - share,
        _ if tree_contains(first, id) => return set_leaf_share(first, id, share),
        _ => return set_leaf_share(second, id, share),
    };
    let changed = *ratio != wanted;
    *ratio = wanted;
    changed
}

pub fn tree_contains(tree: &DwindleTree, id: PaneId) -> bool {
    match tree {
        DwindleTree::Leaf(leaf) => *leaf == id,
        DwindleTree::Split { first, second, .. } => {
            tree_contains(first, id) || tree_contains(second, id)
        }
    }
}

pub fn append_tiled_leaf(
    tree: Option<DwindleTree>,
    id: PaneId,
    start_axis: SplitAxis,
) -> DwindleTree {
    match tree {
        Some(tree) => append_tiled_leaf_at(tree, id, start_axis, 0),
        None => DwindleTree::Leaf(id),
    }
}

fn append_tiled_leaf_at(
    tree: DwindleTree,
    id: PaneId,
    start_axis: SplitAxis,
    depth: usize,
) -> DwindleTree {
    match tree {
        DwindleTree::Leaf(existing) => DwindleTree::Split {
            axis: start_axis.at_depth(depth),
            ratio: DEFAULT_RATIO,
            first: Box::new(DwindleTree::Leaf(existing)),
            second: Box::new(DwindleTree::Leaf(id)),
        },
        DwindleTree::Split {
            axis,
            ratio,
            first,
            second,
        } => DwindleTree::Split {
            axis,
            ratio,
            first,
            second: Box::new(append_tiled_leaf_at(*second, id, start_axis, depth + 1)),
        },
    }
}

pub fn prune_tree_to_ids(tree: DwindleTree, active_ids: &[PaneId]) -> Option<DwindleTree> {
    match tree {
        DwindleTree::Leaf(id) => active_ids.contains(&id).then_some(DwindleTree::Leaf(id)),
        DwindleTree::Split {
            axis,
            ratio,
            first,
            second,
        } => match (
            prune_tree_to_ids(*first, active_ids),
            prune_tree_to_ids(*second, active_ids),
        ) {
            (Some(first), Some(second)) => Some(DwindleTree::Split {
                axis,
                ratio,
                first: Box::new(first),
                second: Box::new(second),
            }),
            (Some(only), None) | (None, Some(only)) => Some(only),
            (None, None) => None,
        },
    }
}

pub fn remove_tree_leaf(tree: DwindleTree, id: PaneId) -> (Option<DwindleTree>, bool) {
    match tree {
        DwindleTree::Leaf(leaf) if leaf == id => (None, true),
        DwindleTree::Leaf(leaf) => (Some(DwindleTree::Leaf(leaf)), false),
        DwindleTree::Split {
            axis,
            ratio,
            first,
            second,
        } => {
            let (first, removed_first) = remove_tree_leaf(*first, id);
            let (second, removed_second) = remove_tree_leaf(*second, id);
            let removed = removed_first || removed_second;
            let tree = match (first, second) {
                (Some(first), Some(second)) => Some(DwindleTree::Split {
                    axis,
                    ratio,
                    first: Box::new(first),
                    second: Box::new(second),
                }),
                (Some(only), None) | (None, Some(only)) => Some(only),
                (None, None) => None,
            };
            (tree, removed)
        }
    }
}

/// Replace `target`'s leaf with a split of `axis` holding `target` and `moving`, divided by
/// `ratio` (the leading side's share).
pub fn insert_leaf_around_target(
    tree: DwindleTree,
    target: PaneId,
    moving: PaneId,
    axis: SplitAxis,
    moving_first: bool,
    ratio: f32,
) -> Option<DwindleTree> {
    match tree {
        DwindleTree::Leaf(id) if id == target => {
            let moving = DwindleTree::Leaf(moving);
            let target = DwindleTree::Leaf(target);
            let (first, second) = if moving_first {
                (moving, target)
            } else {
                (target, moving)
            };
            Some(DwindleTree::Split {
                axis,
                ratio: clamp_split_ratio(ratio),
                first: Box::new(first),
                second: Box::new(second),
            })
        }
        DwindleTree::Leaf(_) => None,
        DwindleTree::Split {
            axis: split_axis,
            // Named apart from the `ratio` parameter: this one belongs to the split being
            // descended through and stays on it, while `ratio` travels down to the new split.
            ratio: split_ratio,
            first,
            second,
        } => {
            let first = *first;
            let second = *second;
            if tree_contains(&first, target) {
                insert_leaf_around_target(first, target, moving, axis, moving_first, ratio).map(
                    |inserted| DwindleTree::Split {
                        axis: split_axis,
                        ratio: split_ratio,
                        first: Box::new(inserted),
                        second: Box::new(second),
                    },
                )
            } else if tree_contains(&second, target) {
                insert_leaf_around_target(second, target, moving, axis, moving_first, ratio).map(
                    |inserted| DwindleTree::Split {
                        axis: split_axis,
                        ratio: split_ratio,
                        first: Box::new(first),
                        second: Box::new(inserted),
                    },
                )
            } else {
                None
            }
        }
    }
}

pub fn effective_tile_tree<W: crate::layout::TileSource + ?Sized>(
    workspace: &W,
    exclude_tiled: Option<PaneId>,
) -> Option<DwindleTree> {
    let active_ids: Vec<PaneId> = workspace
        .tiled_ids_by_pane_order()
        .into_iter()
        .filter(|id| Some(*id) != exclude_tiled)
        .collect();
    if active_ids.is_empty() {
        return None;
    }

    let start_axis = workspace.start_axis();
    let mut tree = workspace
        .stored_tile_tree()
        .cloned()
        .and_then(|tree| prune_tree_to_ids(tree, &active_ids))
        .or_else(|| build_dwindle_tree(&active_ids, start_axis, workspace.split_ratios()));

    for id in active_ids {
        if !tree.as_ref().is_some_and(|tree| tree_contains(tree, id)) {
            tree = Some(append_tiled_leaf(tree, id, start_axis));
        }
    }

    tree
}

/// Ratio for a re-dock split that leaves the moving pane the extent it already had.
///
/// A move lifts a pane out of the tree and puts it back down beside a neighbor, so it brings its
/// own size along rather than halving whatever it lands on - a deliberate 70/30 survives the trip.
///
/// `target_slot` is the target's rect *after* the moving pane has been lifted out, because that is
/// the region the new split actually divides. Reading the target's pre-move rect instead only
/// agrees when the two are siblings; anywhere else the slot has grown by more than the moving
/// pane's share, and applying the stale fraction to it shrinks the moving pane a little more on
/// every hop. When the moving pane can no longer fit alongside the target at a sane proportion the
/// slot is simply halved, which is the honest answer for a pane that has outgrown where it landed.
pub fn redock_split_ratio(
    moving: FloatRect,
    target_slot: FloatRect,
    axis: SplitAxis,
    moving_first: bool,
    gap: TileGap,
) -> f32 {
    let extent = |rect: FloatRect| {
        match axis {
            SplitAxis::Horizontal => rect.w,
            SplitAxis::Vertical => rect.h,
        }
        .max(0.0)
    };
    let moving = extent(moving);
    let slot = usable_axis_extent(extent(target_slot), axis, gap);
    if moving <= 0.0 || slot <= 0.0 {
        return EVEN_SPLIT_RATIO;
    }
    let moving_share = moving / slot;
    if !(MIN_SPLIT_RATIO..=MAX_SPLIT_RATIO).contains(&moving_share) {
        return EVEN_SPLIT_RATIO;
    }
    if moving_first {
        moving_share
    } else {
        1.0 - moving_share
    }
}

/// Lift `moving` out of the tree and re-insert it beside `target`, splitting `target`'s slot along
/// `axis` at `ratio`. See `redock_split_ratio` for what callers pass.
pub fn move_tiled_window_around_target(
    workspace: &mut Workspace,
    moving: PaneId,
    target: PaneId,
    axis: SplitAxis,
    moving_first: bool,
    ratio: f32,
) -> bool {
    if moving == target {
        return false;
    }
    if workspace.tile_tree.is_none() {
        workspace.tile_tree = effective_tile_tree(workspace, None);
    }
    let Some(tree) = workspace.tile_tree.take() else {
        return false;
    };
    let original = tree.clone();
    let (Some(without_moving), true) = remove_tree_leaf(tree, moving) else {
        workspace.tile_tree = Some(original);
        return false;
    };
    let Some(inserted) =
        insert_leaf_around_target(without_moving, target, moving, axis, moving_first, ratio)
    else {
        workspace.tile_tree = Some(original);
        return false;
    };
    workspace.tile_tree = Some(inserted);
    workspace.last_move_swap = None;
    workspace.last_directional_focus = None;
    true
}

pub fn adjust_tree_split_for_focused(
    tree: &mut DwindleTree,
    focused: PaneId,
    delta: f32,
    depth: usize,
) -> Option<usize> {
    match tree {
        DwindleTree::Leaf(_) => None,
        DwindleTree::Split {
            ratio,
            first,
            second,
            ..
        } => {
            if tree_contains(first.as_ref(), focused) {
                if let Some(index) = adjust_tree_split_for_focused(first, focused, delta, depth + 1)
                {
                    return Some(index);
                }
                *ratio = adjust_ratio_value(*ratio, delta);
                Some(depth)
            } else if tree_contains(second.as_ref(), focused) {
                if let Some(index) =
                    adjust_tree_split_for_focused(second, focused, delta, depth + 1)
                {
                    return Some(index);
                }
                *ratio = adjust_ratio_value(*ratio, -delta);
                Some(depth)
            } else {
                None
            }
        }
    }
}

pub fn flip_tree_split_for_focused(
    tree: &mut DwindleTree,
    focused: PaneId,
    depth: usize,
) -> Option<(usize, SplitAxis)> {
    match tree {
        DwindleTree::Leaf(_) => None,
        DwindleTree::Split {
            axis,
            first,
            second,
            ..
        } => {
            if tree_contains(first.as_ref(), focused) {
                if let Some(result) = flip_tree_split_for_focused(first, focused, depth + 1) {
                    return Some(result);
                }
            } else if tree_contains(second.as_ref(), focused) {
                if let Some(result) = flip_tree_split_for_focused(second, focused, depth + 1) {
                    return Some(result);
                }
            } else {
                return None;
            }

            *axis = axis.flipped();
            Some((depth, *axis))
        }
    }
}

pub fn allocate_dwindle(
    tree: &DwindleTree,
    rect: FloatRect,
    gap: TileGap,
    placements: &mut Vec<PanePlacement>,
) {
    match tree {
        DwindleTree::Leaf(id) => placements.push(PanePlacement { id: *id, rect }),
        DwindleTree::Split {
            axis,
            ratio,
            first,
            second,
        } => {
            let (first_rect, second_rect) = split_float_rect(rect, *axis, *ratio, gap);
            allocate_dwindle(first, first_rect, gap, placements);
            allocate_dwindle(second, second_rect, gap, placements);
        }
    }
}

pub fn allocate_master(
    ids: &[PaneId],
    rect: FloatRect,
    gap: TileGap,
    ratio: f32,
    placements: &mut Vec<PanePlacement>,
) {
    match ids {
        [] => {}
        [id] => placements.push(PanePlacement { id: *id, rect }),
        [master, stack @ ..] => {
            let (master_rect, stack_rect) =
                split_float_rect(rect, SplitAxis::Horizontal, ratio, gap);
            placements.push(PanePlacement {
                id: *master,
                rect: master_rect,
            });
            allocate_master_stack(stack, stack_rect, gap, placements);
        }
    }
}

/// The shortest a stack pane gets, in rows including its chrome, before the stack adds a column.
pub const MASTER_STACK_MIN_ROWS: f32 = 16.0;
/// The narrowest a stack column gets, in cells including its chrome. The stack never adds a column
/// that would make its columns narrower than this.
pub const MASTER_STACK_MIN_COLS: f32 = 40.0;

/// How many columns the master stack uses for `count` panes in `rect`.
///
/// One column while every pane keeps at least [`MASTER_STACK_MIN_ROWS`]; past that, just enough
/// columns to keep panes that tall, capped so no column drops below [`MASTER_STACK_MIN_COLS`].
/// Height decides and width only caps, so dragging the master divider (which changes the width
/// alone) changes the count only where the cap binds.
pub fn master_stack_columns(count: usize, rect: FloatRect, gap: TileGap) -> usize {
    if count <= 1 {
        return 1;
    }
    let fit = |extent: f32, min: f32, gap: f32| ((extent + gap) / (min + gap)).floor().max(1.0);
    let rows_per_column = fit(rect.h, MASTER_STACK_MIN_ROWS, gap.vertical) as usize;
    let max_columns = fit(rect.w, MASTER_STACK_MIN_COLS, gap.horizontal) as usize;
    count.div_ceil(rows_per_column).clamp(1, max_columns)
}

/// Lay the stack out in [`master_stack_columns`] columns, filled top to bottom starting from the
/// one beside the master. Columns nearer the master hold the extra pane when the count does not
/// divide evenly.
fn allocate_master_stack(
    ids: &[PaneId],
    rect: FloatRect,
    gap: TileGap,
    placements: &mut Vec<PanePlacement>,
) {
    let columns = master_stack_columns(ids.len(), rect, gap);
    let column_rects = split_balanced(rect, SplitAxis::Horizontal, columns, gap);
    let (base, extra) = (ids.len() / columns, ids.len() % columns);
    let mut rest = ids;
    for (index, column_rect) in column_rects.into_iter().enumerate() {
        let take = base + usize::from(index < extra);
        let (column, tail) = rest.split_at(take);
        allocate_stack_column(column, column_rect, gap, placements);
        rest = tail;
    }
}

fn allocate_stack_column(
    ids: &[PaneId],
    rect: FloatRect,
    gap: TileGap,
    placements: &mut Vec<PanePlacement>,
) {
    if ids.is_empty() {
        return;
    }
    let gap = gap.for_axis(SplitAxis::Vertical);
    let usable_gap = if rect.h > gap { gap } else { 0.0 };
    let available = (rect.h - usable_gap * ids.len().saturating_sub(1) as f32).max(0.0);
    let base_h = (available / ids.len() as f32).floor();
    let mut y = rect.y;
    let mut remaining_h = available;
    for (index, id) in ids.iter().enumerate() {
        let last = index + 1 == ids.len();
        let h = if last {
            remaining_h
        } else {
            base_h.min(remaining_h)
        };
        placements.push(PanePlacement {
            id: *id,
            rect: FloatRect {
                x: rect.x,
                y,
                w: rect.w,
                h,
            },
        });
        y += h + usable_gap;
        remaining_h = (remaining_h - h).max(0.0);
    }
}

/// Monocle: every tiled pane fills the whole tile bounds. `ordered_panes` paints the
/// focused pane last, so it lands on top of the stacked siblings.
pub fn allocate_monocle(ids: &[PaneId], rect: FloatRect, placements: &mut Vec<PanePlacement>) {
    for id in ids {
        placements.push(PanePlacement { id: *id, rect });
    }
}

/// Grid: a near-square `ceil(sqrt(N))`-column arrangement, row-major over `ids`. The last
/// row holds the remainder and stretches its (possibly fewer) cells to fill the width.
pub fn allocate_grid(
    ids: &[PaneId],
    rect: FloatRect,
    gap: TileGap,
    placements: &mut Vec<PanePlacement>,
) {
    let n = ids.len();
    if n == 0 {
        return;
    }
    if n == 1 {
        placements.push(PanePlacement { id: ids[0], rect });
        return;
    }

    let cols = (n as f32).sqrt().ceil() as usize;
    let rows = n.div_ceil(cols);
    let row_rects = split_evenly(rect, SplitAxis::Vertical, rows, gap);

    let mut placed = 0;
    for (row_index, row_rect) in row_rects.iter().enumerate() {
        let remaining = n - placed;
        let cells_in_row = if row_index + 1 == rows {
            remaining
        } else {
            cols.min(remaining)
        };
        if cells_in_row == 0 {
            continue;
        }
        let cell_rects = split_evenly(*row_rect, SplitAxis::Horizontal, cells_in_row, gap);
        for cell_rect in cell_rects {
            if placed >= n {
                break;
            }
            placements.push(PanePlacement {
                id: ids[placed],
                rect: cell_rect,
            });
            placed += 1;
        }
    }
}

/// Columns: every tiled pane is a full-height column of equal width filling `rect`.
/// Whole-cell remainder is spread so widths differ by at most one cell (unlike
/// [`split_evenly`], which dumps the remainder into the last segment).
pub fn allocate_columns(
    ids: &[PaneId],
    rect: FloatRect,
    gap: TileGap,
    placements: &mut Vec<PanePlacement>,
) {
    allocate_strips(ids, rect, SplitAxis::Horizontal, gap, placements);
}

/// Rows: the transpose of [`allocate_columns`] - every tiled pane is a full-width row of equal
/// height, in the same order-driven sequence.
pub fn allocate_rows(
    ids: &[PaneId],
    rect: FloatRect,
    gap: TileGap,
    placements: &mut Vec<PanePlacement>,
) {
    allocate_strips(ids, rect, SplitAxis::Vertical, gap, placements);
}

fn allocate_strips(
    ids: &[PaneId],
    rect: FloatRect,
    axis: SplitAxis,
    gap: TileGap,
    placements: &mut Vec<PanePlacement>,
) {
    if ids.is_empty() {
        return;
    }
    let rects = split_balanced(rect, axis, ids.len(), gap);
    for (id, strip) in ids.iter().zip(rects) {
        placements.push(PanePlacement {
            id: *id,
            rect: strip,
        });
    }
}

/// Split `rect` into `count` gapped segments along `axis` with whole-cell sizes that differ by at
/// most one. The first `remainder` segments receive the extra cell so the union still spans
/// `rect` exactly.
fn split_balanced(rect: FloatRect, axis: SplitAxis, count: usize, gap: TileGap) -> Vec<FloatRect> {
    if count == 0 {
        return Vec::new();
    }
    if count == 1 {
        return vec![rect];
    }

    let gap = gap.for_axis(axis);
    let extent = match axis {
        SplitAxis::Horizontal => rect.w,
        SplitAxis::Vertical => rect.h,
    };
    let usable_gap = if extent > gap { gap } else { 0.0 };
    let available = (extent - usable_gap * (count - 1) as f32).max(0.0);
    let base = (available / count as f32).floor();
    let mut extras = (available - base * count as f32).round().max(0.0) as usize;

    let mut rects = Vec::with_capacity(count);
    let mut start = match axis {
        SplitAxis::Horizontal => rect.x,
        SplitAxis::Vertical => rect.y,
    };
    for _ in 0..count {
        let size = base
            + if extras > 0 {
                extras -= 1;
                1.0
            } else {
                0.0
            };
        rects.push(match axis {
            SplitAxis::Horizontal => FloatRect {
                x: start,
                y: rect.y,
                w: size,
                h: rect.h,
            },
            SplitAxis::Vertical => FloatRect {
                x: rect.x,
                y: start,
                w: rect.w,
                h: size,
            },
        });
        start += size + usable_gap;
    }
    rects
}

/// Sanitize a Scrollable width fraction: non-finite → default, else clamp to split bounds.
pub fn sanitize_scrollable_width(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(MIN_SPLIT_RATIO, MAX_SPLIT_RATIO)
    } else {
        DEFAULT_SCROLLABLE_WIDTH
    }
}

/// Whole-cell column width for a Scrollable pane from its viewport fraction.
pub fn scrollable_column_width(viewport_w: f32, width_frac: f32) -> f32 {
    let viewport_w = viewport_w.max(1.0);
    let ratio = sanitize_scrollable_width(width_frac);
    let lowest = (MIN_SPLIT_RATIO * viewport_w).ceil().max(1.0);
    let highest = (MAX_SPLIT_RATIO * viewport_w).floor().max(lowest);
    (viewport_w * ratio).round().clamp(lowest, highest)
}

/// Scrollable: ordered full-height columns with per-pane widths on a horizontal strip.
/// `panes` is `(id, width_fraction)` in tiled order. `anchor` is the pane the viewport follows;
/// placements may extend outside `rect` (Canvas clips overflow).
///
/// Widths are fractions of `rect.w`. Scrolling is clamped to keep the strip aligned within `rect`
/// itself (local/controller). Prefer [`allocate_scrollable_with_visible`] when the actually visible
/// interval differs from the layout rect (follower letterbox).
pub fn allocate_scrollable(
    panes: &[(PaneId, f32)],
    rect: FloatRect,
    gap: TileGap,
    anchor: Option<PaneId>,
    reveal_edge: ScrollableRevealEdge,
    placements: &mut Vec<PanePlacement>,
) {
    allocate_scrollable_with_visible(panes, rect, rect, gap, anchor, reveal_edge, placements);
}

/// Compute the anchor-derived scroll offset and valid `[scroll_min, scroll_max]` clamp range for
/// a Scrollable strip, returning `None` when the strip already fits inside `visible`.
pub fn scrollable_scroll_state(
    panes: &[(PaneId, f32)],
    layout: FloatRect,
    visible: FloatRect,
    gap: TileGap,
    anchor: Option<PaneId>,
    reveal_edge: ScrollableRevealEdge,
) -> Option<(f32, f32, f32)> {
    let n = panes.len();
    if n == 0 {
        return None;
    }
    let gap = gap.for_axis(SplitAxis::Horizontal);
    let usable_gap = if layout.w > gap { gap } else { 0.0 };
    let widths = scrollable_allocated_widths(panes, layout.w, usable_gap);
    let mut prefix = Vec::with_capacity(n + 1);
    prefix.push(0.0);
    for (index, width) in widths.iter().enumerate() {
        prefix.push(prefix[index] + width + if index + 1 < n { usable_gap } else { 0.0 });
    }
    let strip_w = prefix[n];
    let vis_left = visible.x;
    let vis_right = visible.x + visible.w.max(1.0);
    let vis_w = (vis_right - vis_left).max(1.0);
    if strip_w <= vis_w + 0.5 {
        return None;
    }
    let scroll_min = layout.x - vis_left;
    let scroll_max = layout.x + strip_w - vis_right;
    let lo = scroll_min.min(scroll_max);
    let hi = scroll_max.max(scroll_min);
    let anchor_index = anchor
        .and_then(|id| panes.iter().position(|(pane, _)| *pane == id))
        .unwrap_or(0);
    let desired = match reveal_edge {
        ScrollableRevealEdge::Left => layout.x + prefix[anchor_index] - vis_left,
        ScrollableRevealEdge::Right => {
            let focused_right = prefix[anchor_index] + widths[anchor_index];
            layout.x + focused_right - vis_right
        }
        ScrollableRevealEdge::LeftOffset(cells) => {
            layout.x + prefix[anchor_index] - vis_left - cells as f32
        }
    };
    Some((desired.clamp(lo, hi), lo, hi))
}

/// Like [`allocate_scrollable`], but clamps scrolling against `visible` while deriving column
/// widths from canonical `layout.w`.
///
/// `visible` is the horizontal interval that is actually on screen (local tile bounds for a
/// follower; normally equal to `layout`). `reveal_edge` left-aligns the anchor pane to
/// `visible.x`, right-aligns it to `visible.right`, or holds it at a fixed offset from `visible.x`,
/// then clamps to the valid scroll range.
/// When the strip fits inside `visible`, scroll is stable (no anchor-dependent drift).
///
/// Stored fractions are flex bases: one pane fills `layout.w`; two panes whose bases plus gap fit
/// share free cells evenly (order-balanced remainder) so they exactly span `layout`; three or more
/// (or an overflowing pair) keep independent preferred widths.
pub fn allocate_scrollable_with_visible(
    panes: &[(PaneId, f32)],
    layout: FloatRect,
    visible: FloatRect,
    gap: TileGap,
    anchor: Option<PaneId>,
    reveal_edge: ScrollableRevealEdge,
    placements: &mut Vec<PanePlacement>,
) {
    allocate_scrollable_with_visible_and_pan(
        panes,
        layout,
        visible,
        gap,
        anchor,
        reveal_edge,
        None,
        placements,
    );
}

/// Like [`allocate_scrollable_with_visible`], with an optional fractional-cell `pan_override`
/// driven by free horizontal trackpad panning.
#[allow(clippy::too_many_arguments)]
pub fn allocate_scrollable_with_visible_and_pan(
    panes: &[(PaneId, f32)],
    layout: FloatRect,
    visible: FloatRect,
    gap: TileGap,
    anchor: Option<PaneId>,
    reveal_edge: ScrollableRevealEdge,
    pan_override: Option<f32>,
    placements: &mut Vec<PanePlacement>,
) {
    let n = panes.len();
    if n == 0 {
        return;
    }
    let gap = gap.for_axis(SplitAxis::Horizontal);
    let usable_gap = if layout.w > gap { gap } else { 0.0 };
    let widths = scrollable_allocated_widths(panes, layout.w, usable_gap);
    let mut prefix = Vec::with_capacity(n + 1);
    prefix.push(0.0);
    for (index, width) in widths.iter().enumerate() {
        prefix.push(prefix[index] + width + if index + 1 < n { usable_gap } else { 0.0 });
    }
    let strip_w = prefix[n];
    let vis_left = visible.x;
    let vis_right = visible.x + visible.w.max(1.0);
    let vis_w = (vis_right - vis_left).max(1.0);

    let scroll = if strip_w <= vis_w + 0.5 {
        // Strip fits: one stable origin (left-align into visible). Equals 0 when layout==visible.
        layout.x - vis_left
    } else {
        // May be negative when layout overhangs left of the local viewport (follower letterbox).
        let scroll_min = layout.x - vis_left;
        let scroll_max = layout.x + strip_w - vis_right;
        let lo = scroll_min.min(scroll_max);
        let hi = scroll_max.max(scroll_min);
        let desired = if let Some(pan) = pan_override.filter(|value| value.is_finite()) {
            pan
        } else {
            let anchor_index = anchor
                .and_then(|id| panes.iter().position(|(pane, _)| *pane == id))
                .unwrap_or(0);
            match reveal_edge {
                ScrollableRevealEdge::Left => layout.x + prefix[anchor_index] - vis_left,
                ScrollableRevealEdge::Right => {
                    let focused_right = prefix[anchor_index] + widths[anchor_index];
                    layout.x + focused_right - vis_right
                }
                ScrollableRevealEdge::LeftOffset(cells) => {
                    layout.x + prefix[anchor_index] - vis_left - cells as f32
                }
            }
        };
        desired.clamp(lo, hi)
    };

    for (index, (id, _)) in panes.iter().enumerate() {
        placements.push(PanePlacement {
            id: *id,
            rect: FloatRect {
                x: layout.x + prefix[index] - scroll,
                y: layout.y,
                w: widths[index],
                h: layout.h,
            },
        });
    }
}

/// Whole-cell column widths from preferred fractions of canonical `viewport_w`.
///
/// One pane fills the viewport. Two panes whose bases plus `usable_gap` fit share free cells
/// evenly (first gets `floor(free/2)`, second the remainder) so widths + gap equal `viewport_w`.
/// Overflowing pairs and 3+ panes keep independent preferred widths.
fn scrollable_allocated_widths(
    panes: &[(PaneId, f32)],
    viewport_w: f32,
    usable_gap: f32,
) -> Vec<f32> {
    let viewport_w = viewport_w.max(1.0);
    let bases: Vec<f32> = panes
        .iter()
        .map(|(_, frac)| scrollable_column_width(viewport_w, *frac))
        .collect();
    match bases.as_slice() {
        [_] => vec![viewport_w],
        [a, b] if a + b + usable_gap <= viewport_w + 0.5 => {
            let free = (viewport_w - usable_gap - a - b).max(0.0);
            let extra0 = (free / 2.0).floor();
            let extra1 = free - extra0;
            vec![a + extra0, b + extra1]
        }
        _ => bases,
    }
}

/// Split `rect` into `count` flush, gapped segments along `axis`, keeping boundaries on
/// whole cells the way [`split_float_rect`] does. The last segment absorbs the rounding
/// remainder so the segments exactly tile `rect`.
pub(crate) fn split_evenly(
    rect: FloatRect,
    axis: SplitAxis,
    count: usize,
    gap: TileGap,
) -> Vec<FloatRect> {
    if count == 0 {
        return Vec::new();
    }
    if count == 1 {
        return vec![rect];
    }

    let gap = gap.for_axis(axis);
    let extent = match axis {
        SplitAxis::Horizontal => rect.w,
        SplitAxis::Vertical => rect.h,
    };
    let usable_gap = if extent > gap { gap } else { 0.0 };
    let total_gap = usable_gap * (count - 1) as f32;
    let available = (extent - total_gap).max(0.0);
    let base = (available / count as f32).floor();

    let mut rects = Vec::with_capacity(count);
    let mut start = match axis {
        SplitAxis::Horizontal => rect.x,
        SplitAxis::Vertical => rect.y,
    };
    let mut remaining = available;
    for index in 0..count {
        let last = index + 1 == count;
        let size = if last { remaining } else { base.min(remaining) };
        rects.push(match axis {
            SplitAxis::Horizontal => FloatRect {
                x: start,
                y: rect.y,
                w: size,
                h: rect.h,
            },
            SplitAxis::Vertical => FloatRect {
                x: rect.x,
                y: start,
                w: rect.w,
                h: size,
            },
        });
        start += size + usable_gap;
        remaining = (remaining - size).max(0.0);
    }
    rects
}

pub fn split_float_rect(
    rect: FloatRect,
    axis: SplitAxis,
    ratio: f32,
    gap: TileGap,
) -> (FloatRect, FloatRect) {
    let ratio = clamp_split_ratio(ratio);
    match axis {
        SplitAxis::Horizontal => {
            let gap = gap.for_axis(axis);
            let gap = if rect.w > gap { gap } else { 0.0 };
            let available = (rect.w - gap).max(0.0);
            let first_w = (available * ratio).round();
            let second_w = available - first_w;
            (
                FloatRect {
                    x: rect.x,
                    y: rect.y,
                    w: first_w,
                    h: rect.h,
                },
                FloatRect {
                    x: rect.x + first_w + gap,
                    y: rect.y,
                    w: second_w,
                    h: rect.h,
                },
            )
        }
        SplitAxis::Vertical => {
            let gap = gap.for_axis(axis);
            let gap = if rect.h > gap { gap } else { 0.0 };
            let available = (rect.h - gap).max(0.0);
            let first_h = (available * ratio).round();
            let second_h = available - first_h;
            (
                FloatRect {
                    x: rect.x,
                    y: rect.y,
                    w: rect.w,
                    h: first_h,
                },
                FloatRect {
                    x: rect.x,
                    y: rect.y + first_h + gap,
                    w: rect.w,
                    h: second_h,
                },
            )
        }
    }
}

pub fn ratio_at(ratios: &[f32], index: usize) -> f32 {
    ratios
        .get(index)
        .copied()
        .map(clamp_split_ratio)
        .unwrap_or(DEFAULT_RATIO)
}

pub fn clamp_split_ratio(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(MIN_SPLIT_RATIO, MAX_SPLIT_RATIO)
    } else {
        DEFAULT_RATIO
    }
}

pub fn adjust_ratio_value(value: f32, delta: f32) -> f32 {
    clamp_split_ratio(value + delta)
}

pub fn nearest_split_available(
    tree: &DwindleTree,
    rect: FloatRect,
    gap: TileGap,
    focused: PaneId,
    target_axis: SplitAxis,
) -> Option<f32> {
    let DwindleTree::Split {
        axis,
        ratio,
        first,
        second,
    } = tree
    else {
        return None;
    };

    let (first_rect, second_rect) = split_float_rect(rect, *axis, *ratio, gap);
    let (child, child_rect) = if tree_contains(first, focused) {
        (first.as_ref(), first_rect)
    } else if tree_contains(second, focused) {
        (second.as_ref(), second_rect)
    } else {
        return None;
    };

    if let Some(deeper) = nearest_split_available(child, child_rect, gap, focused, target_axis) {
        return Some(deeper);
    }

    if *axis != target_axis {
        return None;
    }
    let gap = gap.for_axis(target_axis);
    let extent = match target_axis {
        SplitAxis::Horizontal => rect.w,
        SplitAxis::Vertical => rect.h,
    };
    let usable_gap = if extent > gap { gap } else { 0.0 };
    Some((extent - usable_gap).max(1.0))
}

pub fn split_available_for_edge(
    tree: &DwindleTree,
    rect: FloatRect,
    gap: TileGap,
    focused: PaneId,
    target_axis: SplitAxis,
    edge: SplitEdge,
) -> Option<f32> {
    split_at_edge(tree, rect, gap, focused, target_axis, edge).map(|(_, rect)| {
        usable_axis_extent(axis_extent(rect, target_axis), target_axis, gap).max(1.0)
    })
}

/// How far a trailing divider can move while keeping its nested dividers in place.
pub(crate) fn trailing_split_delta(
    tree: &DwindleTree,
    rect: FloatRect,
    gap: TileGap,
    pane: PaneId,
    axis: SplitAxis,
    pixels: f32,
) -> Option<f32> {
    let (split, rect) = split_at_edge(tree, rect, gap, pane, axis, SplitEdge::Trailing)?;
    let DwindleTree::Split {
        ratio,
        first,
        second,
        ..
    } = split
    else {
        return None;
    };
    let (first_rect, _) = split_float_rect(rect, axis, *ratio, gap);
    let before = axis_extent(first_rect, axis);
    let usable = usable_axis_extent(axis_extent(rect, axis), axis, gap);
    let ratio = cell_split_ratio(before + pixels, usable);
    let direction = pixels.signum();
    let limit = (((usable * ratio).round() - before) * direction).clamp(0.0, pixels.abs()) as u32;
    if limit == 0
        || matches!(
            (&**first, &**second),
            (DwindleTree::Leaf(_), DwindleTree::Leaf(_))
        )
    {
        return Some(limit as f32 * direction);
    }

    let can_move = |cells| {
        let delta = cells as f32 * direction;
        // Use the real resize so the preview includes the same gap and cell rounding rules.
        let mut preview = split.clone();
        resize_split_in_tree(
            &mut preview,
            rect,
            gap,
            pane,
            axis,
            Some(SplitEdge::Trailing),
            delta,
        ) && divider_positions_match((split, rect), (&preview, rect), gap, axis, delta)
    };
    if can_move(limit) {
        return Some(limit as f32 * direction);
    }
    // Holding a nested divider gets harder as the grabbed divider moves farther in one direction.
    // Search whole cells between the original position and the rejected limit.
    let (mut accepted, mut rejected) = (0, limit);
    while rejected - accepted > 1 {
        let candidate = accepted + (rejected - accepted) / 2;
        if can_move(candidate) {
            accepted = candidate;
        } else {
            rejected = candidate;
        }
    }
    Some(accepted as f32 * direction)
}

fn split_at_edge(
    tree: &DwindleTree,
    rect: FloatRect,
    gap: TileGap,
    focused: PaneId,
    target_axis: SplitAxis,
    edge: SplitEdge,
) -> Option<(&DwindleTree, FloatRect)> {
    let DwindleTree::Split {
        axis,
        ratio,
        first,
        second,
    } = tree
    else {
        return None;
    };

    let (first_rect, second_rect) = split_float_rect(rect, *axis, *ratio, gap);
    let (child, child_rect, focused_is_first) = if tree_contains(first, focused) {
        (first.as_ref(), first_rect, true)
    } else if tree_contains(second, focused) {
        (second.as_ref(), second_rect, false)
    } else {
        return None;
    };

    if let Some(deeper) = split_at_edge(child, child_rect, gap, focused, target_axis, edge) {
        return Some(deeper);
    }

    if *axis != target_axis || !split_edge_matches_focused_side(edge, focused_is_first) {
        return None;
    }
    Some((tree, rect))
}

/// Compare the same divider in two arrangements of the same tree. Only the grabbed divider
/// at the root may move. Check the absolute cell where each of its two panes meets it.
fn divider_positions_match(
    (original, before): (&DwindleTree, FloatRect),
    (resized, after): (&DwindleTree, FloatRect),
    gap: TileGap,
    axis: SplitAxis,
    delta: f32,
) -> bool {
    let (
        DwindleTree::Split {
            axis: split_axis,
            ratio: before_ratio,
            first,
            second,
        },
        DwindleTree::Split {
            ratio: after_ratio,
            first: resized_first,
            second: resized_second,
            ..
        },
    ) = (original, resized)
    else {
        return true;
    };
    let (before_first, before_second) = split_float_rect(before, *split_axis, *before_ratio, gap);
    let (after_first, after_second) = split_float_rect(after, *split_axis, *after_ratio, gap);
    if *split_axis == axis {
        let edges = |first: FloatRect, second: FloatRect| match axis {
            SplitAxis::Horizontal => ((first.x + first.w).round(), second.x.round()),
            SplitAxis::Vertical => ((first.y + first.h).round(), second.y.round()),
        };
        let (old_near, old_far) = edges(before_first, before_second);
        let (new_near, new_far) = edges(after_first, after_second);
        if new_near - old_near != delta || new_far - old_far != delta {
            return false;
        }
    }
    divider_positions_match(
        (first, before_first),
        (resized_first, after_first),
        gap,
        axis,
        0.0,
    ) && divider_positions_match(
        (second, before_second),
        (resized_second, after_second),
        gap,
        axis,
        0.0,
    )
}

/// Axis, divided extent, and side of the innermost split holding `focused` - the divider between
/// it and its immediate sibling, whichever way that one happens to be split.
pub fn innermost_split_for(
    tree: &DwindleTree,
    rect: FloatRect,
    gap: TileGap,
    focused: PaneId,
) -> Option<(SplitAxis, f32, bool)> {
    let DwindleTree::Split {
        axis,
        ratio,
        first,
        second,
    } = tree
    else {
        return None;
    };

    let (first_rect, second_rect) = split_float_rect(rect, *axis, *ratio, gap);
    let (child, child_rect, focused_is_first) = if tree_contains(first, focused) {
        (first.as_ref(), first_rect, true)
    } else if tree_contains(second, focused) {
        (second.as_ref(), second_rect, false)
    } else {
        return None;
    };

    if let Some(deeper) = innermost_split_for(child, child_rect, gap, focused) {
        return Some(deeper);
    }
    let usable = usable_axis_extent(axis_extent(rect, *axis), *axis, gap).max(1.0);
    Some((*axis, usable, focused_is_first))
}

pub fn focused_is_first_in_nearest_axis_split(
    tree: &DwindleTree,
    focused: PaneId,
    target_axis: SplitAxis,
) -> Option<bool> {
    let DwindleTree::Split {
        axis,
        first,
        second,
        ..
    } = tree
    else {
        return None;
    };

    if tree_contains(first, focused) {
        focused_is_first_in_nearest_axis_split(first, focused, target_axis)
            .or((*axis == target_axis).then_some(true))
    } else if tree_contains(second, focused) {
        focused_is_first_in_nearest_axis_split(second, focused, target_axis)
            .or((*axis == target_axis).then_some(false))
    } else {
        None
    }
}

/// Tree path to the nearest split on `target_axis` that faces the requested pane edge.
/// Equal paths identify the same grabbed divider at a geometric junction.
pub fn axis_split_path_for_edge(
    tree: &DwindleTree,
    focused: PaneId,
    target_axis: SplitAxis,
    edge: SplitEdge,
) -> Option<Vec<bool>> {
    axis_split_path(tree, focused, target_axis, Some(edge))
}

fn axis_split_path(
    tree: &DwindleTree,
    focused: PaneId,
    target_axis: SplitAxis,
    edge: Option<SplitEdge>,
) -> Option<Vec<bool>> {
    fn visit(
        tree: &DwindleTree,
        focused: PaneId,
        target_axis: SplitAxis,
        edge: Option<SplitEdge>,
        path: &mut Vec<bool>,
    ) -> Option<Vec<bool>> {
        let DwindleTree::Split {
            axis,
            first,
            second,
            ..
        } = tree
        else {
            return None;
        };
        let (child, second_side) = if tree_contains(first, focused) {
            (first.as_ref(), false)
        } else if tree_contains(second, focused) {
            (second.as_ref(), true)
        } else {
            return None;
        };

        path.push(second_side);
        if let Some(deeper) = visit(child, focused, target_axis, edge, path) {
            return Some(deeper);
        }
        path.pop();
        (*axis == target_axis
            && edge.is_none_or(|edge| split_edge_matches_focused_side(edge, !second_side)))
        .then(|| path.clone())
    }

    visit(tree, focused, target_axis, edge, &mut Vec::new())
}

/// Move the divider between `focused`'s split neighbours by `pixels` along `target_axis`.
///
/// `rect` is the tile area the tree is laid out in. `pixels` is signed toward the *first* side of
/// the split, so a caller that grabs a boundary from its trailing side passes the raw pointer
/// delta while one working from the leading side flips it.
pub fn resize_tiled_split(
    workspace: &mut Workspace,
    rect: FloatRect,
    gap: TileGap,
    focused: PaneId,
    target_axis: SplitAxis,
    pixels: f32,
) -> bool {
    resize_workspace_split(workspace, rect, gap, focused, target_axis, None, pixels)
}

/// As `resize_tiled_split`, but only the split facing the requested pane edge qualifies, so a pane
/// with splits on both sides of the same axis resizes the one that was actually grabbed.
pub fn resize_tiled_split_for_edge(
    workspace: &mut Workspace,
    rect: FloatRect,
    gap: TileGap,
    focused: PaneId,
    target_axis: SplitAxis,
    edge: SplitEdge,
    pixels: f32,
) -> bool {
    resize_workspace_split(
        workspace,
        rect,
        gap,
        focused,
        target_axis,
        Some(edge),
        pixels,
    )
}

fn resize_workspace_split(
    workspace: &mut Workspace,
    rect: FloatRect,
    gap: TileGap,
    focused: PaneId,
    target_axis: SplitAxis,
    edge: Option<SplitEdge>,
    pixels: f32,
) -> bool {
    if workspace.tile_tree.is_none() {
        workspace.tile_tree = effective_tile_tree(workspace, None);
    }
    let Some(tree) = workspace.tile_tree.as_mut() else {
        return false;
    };
    resize_split_in_tree(tree, rect, gap, focused, target_axis, edge, pixels)
}

fn resize_split_in_tree(
    tree: &mut DwindleTree,
    rect: FloatRect,
    gap: TileGap,
    focused: PaneId,
    target_axis: SplitAxis,
    edge: Option<SplitEdge>,
    pixels: f32,
) -> bool {
    let DwindleTree::Split {
        axis,
        ratio,
        first,
        second,
    } = tree
    else {
        return false;
    };
    let axis = *axis;
    let (first_rect, second_rect) = split_float_rect(rect, axis, *ratio, gap);
    let focused_is_first = if tree_contains(first, focused) {
        true
    } else if tree_contains(second, focused) {
        false
    } else {
        return false;
    };

    let (child, child_rect) = if focused_is_first {
        (first.as_mut(), first_rect)
    } else {
        (second.as_mut(), second_rect)
    };
    if resize_split_in_tree(child, child_rect, gap, focused, target_axis, edge, pixels) {
        return true;
    }
    if axis != target_axis
        || !edge.is_none_or(|edge| split_edge_matches_focused_side(edge, focused_is_first))
    {
        return false;
    }

    let usable = usable_axis_extent(axis_extent(rect, axis), axis, gap);
    let before = axis_extent(first_rect, axis);
    let signed = if focused_is_first { pixels } else { -pixels };
    *ratio = cell_split_ratio(before + signed, usable);
    let (moved_first, moved_second) = split_float_rect(rect, axis, *ratio, gap);
    // Ratios are proportional, so the regions on either side of this divider would carry their own
    // nested dividers along as they grow and shrink - dragging one boundary would visibly move
    // several. Rewrite those nested ratios to pin each nested divider where it already is, leaving
    // the two panes that actually touch this boundary to absorb the whole change.
    let moved = axis_extent(moved_first, axis) - before;
    hold_trailing_dividers(first, moved_first, gap, axis, moved);
    hold_leading_dividers(second, moved_second, gap, axis, -moved);
    true
}

fn axis_extent(rect: FloatRect, axis: SplitAxis) -> f32 {
    match axis {
        SplitAxis::Horizontal => rect.w,
        SplitAxis::Vertical => rect.h,
    }
}

/// The ratio that puts a divider exactly `cells` into a `usable`-cell region.
///
/// A ratio is how a split is stored, but the cell is what it means: `split_float_rect` renders a
/// divider by rounding `usable * ratio`, so a ratio landing mid-cell leaves the boundary on a
/// rounding tie. With an odd `usable` and a ratio near 0.5 *every* whole-cell offset lands on one,
/// and f32 representation error alone decides whether a one-cell nudge moves the divider by 0, 1,
/// or 2. Committing the cell count and deriving the ratio from it keeps that product whole, so
/// `round(usable * ratio) == cells` for anything a resize produces.
///
/// The ratio clamp is applied in cells for the same reason: clamping afterwards would put the
/// divider back on a fraction at the two extremes.
pub fn cell_split_ratio(cells: f32, usable: f32) -> f32 {
    let usable = usable.max(1.0);
    let lowest = (MIN_SPLIT_RATIO * usable).ceil();
    let highest = (MAX_SPLIT_RATIO * usable).floor().max(lowest);
    clamp_split_ratio(cells.round().clamp(lowest, highest) / usable)
}

/// The part of `extent` that a split actually divides: the gap between the two sides is taken off
/// the top, exactly as `split_float_rect` does.
pub fn usable_axis_extent(extent: f32, axis: SplitAxis, gap: TileGap) -> f32 {
    let gap = gap.for_axis(axis);
    let usable_gap = if extent > gap { gap } else { 0.0 };
    (extent - usable_gap).max(0.0)
}

/// `rect` is a region whose extent along `axis` just changed by `delta` at its *trailing* edge; its
/// leading edge did not move. Rewrite the ratios of the splits touching that edge so their own
/// dividers keep their absolute position.
fn hold_trailing_dividers(
    tree: &mut DwindleTree,
    rect: FloatRect,
    gap: TileGap,
    axis: SplitAxis,
    delta: f32,
) {
    if delta == 0.0 {
        return;
    }
    let DwindleTree::Split {
        axis: split_axis,
        ratio,
        first,
        second,
    } = tree
    else {
        return;
    };
    let split_axis = *split_axis;
    let (first_rect, second_rect) = split_float_rect(rect, split_axis, *ratio, gap);
    if split_axis != axis {
        // A perpendicular split does not divide `axis`: both children span the whole extent, so
        // the edge that moved belongs to both of them.
        hold_trailing_dividers(first, first_rect, gap, axis, delta);
        hold_trailing_dividers(second, second_rect, gap, axis, delta);
        return;
    }

    let extent = axis_extent(rect, axis);
    let usable = usable_axis_extent(extent, axis, gap);
    let before =
        (usable_axis_extent(extent - delta, axis, gap) * clamp_split_ratio(*ratio)).round();
    *ratio = clamp_split_ratio(before / usable.max(1.0));
    let (first_rect, second_rect) = split_float_rect(rect, split_axis, *ratio, gap);
    // Non-zero only when the rewritten ratio hit its clamp and the first side had to move after
    // all; whatever it could not hold is passed on to the side beyond it.
    let held = axis_extent(first_rect, axis) - before;
    hold_trailing_dividers(first, first_rect, gap, axis, held);
    hold_trailing_dividers(second, second_rect, gap, axis, delta - held);
}

/// Mirror of `hold_trailing_dividers` for a region whose *leading* edge moved while its trailing
/// edge stayed put. `delta` is the change in extent, so the region's start moved by `-delta`.
fn hold_leading_dividers(
    tree: &mut DwindleTree,
    rect: FloatRect,
    gap: TileGap,
    axis: SplitAxis,
    delta: f32,
) {
    if delta == 0.0 {
        return;
    }
    let DwindleTree::Split {
        axis: split_axis,
        ratio,
        first,
        second,
    } = tree
    else {
        return;
    };
    let split_axis = *split_axis;
    let (first_rect, second_rect) = split_float_rect(rect, split_axis, *ratio, gap);
    if split_axis != axis {
        hold_leading_dividers(first, first_rect, gap, axis, delta);
        hold_leading_dividers(second, second_rect, gap, axis, delta);
        return;
    }

    let extent = axis_extent(rect, axis);
    let usable = usable_axis_extent(extent, axis, gap);
    let before =
        (usable_axis_extent(extent - delta, axis, gap) * clamp_split_ratio(*ratio)).round();
    // The start moved by `-delta`, so the first side has to take `delta` more to leave this
    // divider where it was.
    *ratio = clamp_split_ratio((before + delta) / usable.max(1.0));
    let (first_rect, second_rect) = split_float_rect(rect, split_axis, *ratio, gap);
    let held = axis_extent(first_rect, axis) - (before + delta);
    hold_leading_dividers(first, first_rect, gap, axis, delta + held);
    hold_leading_dividers(second, second_rect, gap, axis, -held);
}

fn split_edge_matches_focused_side(edge: SplitEdge, focused_is_first: bool) -> bool {
    matches!(
        (edge, focused_is_first),
        (SplitEdge::Leading, false) | (SplitEdge::Trailing, true)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const EPSILON: f32 = 0.001;

    fn assert_close(actual: f32, expected: f32) {
        assert!(
            (actual - expected).abs() < EPSILON,
            "{actual} != {expected}"
        );
    }

    #[test]
    fn sibling_leaves_name_the_subtree_that_inherits_a_leaf() {
        let tree =
            build_dwindle_tree(&[1, 2, 3], SplitAxis::Horizontal, &[0.5, 0.5]).expect("tree");
        assert_eq!(sibling_leaves(&tree, 1), Some(vec![2, 3]));
        assert_eq!(sibling_leaves(&tree, 3), Some(vec![2]));
        assert_eq!(sibling_leaves(&tree, 9), None);
        assert_eq!(sibling_leaves(&DwindleTree::Leaf(1), 1), None);
    }

    #[test]
    fn split_float_rect_keeps_whole_cell_boundary_flush() {
        let rect = FloatRect {
            x: 0.0,
            y: 0.0,
            w: 101.0,
            h: 20.0,
        };
        let (first, second) = split_float_rect(rect, SplitAxis::Horizontal, 0.5, TileGap::DEFAULT);
        assert_close(first.x + first.w + 1.0, second.x);
        assert_close(second.x + second.w, 101.0);

        // Vertical splits carry no row gap.
        let rect = FloatRect {
            x: 0.0,
            y: 0.0,
            w: 80.0,
            h: 41.0,
        };
        let (first, second) = split_float_rect(rect, SplitAxis::Vertical, 0.5, TileGap::DEFAULT);
        assert_close(first.y + first.h, second.y);
        assert_close(second.y + second.h, 41.0);
    }

    /// The requested ratio survives the descent to a nested target, and the splits passed through
    /// keep their own. A spawn asks for an even split; reading the enclosing split's ratio instead
    /// handed every new pane whatever proportion its neighbor had been resized to.
    #[test]
    fn insert_around_nested_target_splits_at_the_requested_ratio() {
        let tree = DwindleTree::Split {
            axis: SplitAxis::Horizontal,
            ratio: 0.8,
            first: Box::new(DwindleTree::Leaf(1)),
            second: Box::new(DwindleTree::Leaf(2)),
        };
        let inserted =
            insert_leaf_around_target(tree, 2, 3, SplitAxis::Vertical, false, EVEN_SPLIT_RATIO)
                .expect("target 2 is in the tree");

        let DwindleTree::Split {
            ratio: outer,
            second,
            ..
        } = inserted
        else {
            panic!("expected the root split to survive");
        };
        assert_close(outer, 0.8);
        let DwindleTree::Split { ratio: inner, .. } = *second else {
            panic!("expected pane 2's slot to become a split");
        };
        assert_close(inner, EVEN_SPLIT_RATIO);
    }

    const NO_GAP: TileGap = TileGap {
        horizontal: 0.0,
        vertical: 0.0,
    };

    fn placements_of(tree: &DwindleTree, rect: FloatRect, gap: TileGap) -> Vec<PanePlacement> {
        let mut placements = Vec::new();
        allocate_dwindle(tree, rect, gap, &mut placements);
        placements
    }

    fn rect_of(placements: &[PanePlacement], id: PaneId) -> FloatRect {
        placements
            .iter()
            .find(|placement| placement.id == id)
            .unwrap_or_else(|| panic!("pane {id} is laid out"))
            .rect
    }

    /// The whole re-dock the way `move_focused_in_direction` runs it: measure, lift the pane out,
    /// then split the slot it lands in at the ratio `redock_split_ratio` picks.
    fn redock(
        tree: DwindleTree,
        moving: PaneId,
        target: PaneId,
        axis: SplitAxis,
        moving_first: bool,
        rect: FloatRect,
        gap: TileGap,
    ) -> DwindleTree {
        let before = placements_of(&tree, rect, gap);
        let (without_moving, removed) = remove_tree_leaf(tree, moving);
        assert!(removed, "pane {moving} is in the tree");
        let without_moving = without_moving.expect("other panes remain");
        let after = placements_of(&without_moving, rect, gap);
        let ratio = redock_split_ratio(
            rect_of(&before, moving),
            rect_of(&after, target),
            axis,
            moving_first,
            gap,
        );
        insert_leaf_around_target(without_moving, target, moving, axis, moving_first, ratio)
            .expect("target stays in the tree")
    }

    /// Three panes in a row, each move hopping the middle pane's neighbor along the same axis.
    /// Reading the target's pre-move rect made the split ratio a fraction of a slot that had since
    /// grown, so the travelling pane lost width on every hop: 50 -> 33 -> 20 across two moves.
    #[test]
    fn repeated_same_axis_moves_do_not_shrink_the_moving_pane() {
        let rect = FloatRect {
            x: 0.0,
            y: 0.0,
            w: 100.0,
            h: 40.0,
        };
        // 1 | 2 | 3 at 50 | 25 | 25.
        let mut tree = DwindleTree::Split {
            axis: SplitAxis::Horizontal,
            ratio: EVEN_SPLIT_RATIO,
            first: Box::new(DwindleTree::Leaf(1)),
            second: Box::new(DwindleTree::Split {
                axis: SplitAxis::Horizontal,
                ratio: EVEN_SPLIT_RATIO,
                first: Box::new(DwindleTree::Leaf(2)),
                second: Box::new(DwindleTree::Leaf(3)),
            }),
        };

        // Pane 1 is half the canvas and lands in a 50-wide slot, which it cannot keep: halve it.
        tree = redock(tree, 1, 2, SplitAxis::Horizontal, false, rect, NO_GAP);
        assert_close(rect_of(&placements_of(&tree, rect, NO_GAP), 1).w, 25.0);

        // From here on it fits, so every further hop leaves it exactly the width it arrived with.
        for target in [3, 2, 3] {
            tree = redock(tree, 1, target, SplitAxis::Horizontal, false, rect, NO_GAP);
            assert_close(rect_of(&placements_of(&tree, rect, NO_GAP), 1).w, 25.0);
        }
    }

    /// The sibling case the ratio was originally written for: a resized pair keeps its proportion
    /// when one of the two is moved to the far side of the other.
    #[test]
    fn redock_keeps_a_resized_pair_proportion() {
        let rect = FloatRect {
            x: 0.0,
            y: 0.0,
            w: 100.0,
            h: 40.0,
        };
        let tree = DwindleTree::Split {
            axis: SplitAxis::Horizontal,
            ratio: 0.7,
            first: Box::new(DwindleTree::Leaf(1)),
            second: Box::new(DwindleTree::Leaf(2)),
        };
        assert_close(rect_of(&placements_of(&tree, rect, NO_GAP), 1).w, 70.0);

        let tree = redock(tree, 1, 2, SplitAxis::Horizontal, false, rect, NO_GAP);
        assert_close(rect_of(&placements_of(&tree, rect, NO_GAP), 1).w, 70.0);
        assert_close(rect_of(&placements_of(&tree, rect, NO_GAP), 2).w, 30.0);
    }

    /// A pane moved onto a slot it fills entirely has no proportion to carry, so the slot is halved
    /// rather than clamped down to a sliver for whichever pane already lived there.
    #[test]
    fn redock_halves_a_slot_the_moving_pane_cannot_share() {
        let rect = FloatRect {
            x: 0.0,
            y: 0.0,
            w: 100.0,
            h: 40.0,
        };
        let slot = FloatRect {
            x: 0.0,
            y: 0.0,
            w: 50.0,
            h: 40.0,
        };
        let ratio = redock_split_ratio(rect, slot, SplitAxis::Horizontal, true, NO_GAP);
        assert_close(ratio, EVEN_SPLIT_RATIO);
    }

    /// The gap between the two sides comes off the slot before the split divides it, so a pane
    /// keeping its width has to be measured against what is left.
    #[test]
    fn redock_measures_the_slot_the_split_actually_divides() {
        let moving = FloatRect {
            x: 0.0,
            y: 0.0,
            w: 30.0,
            h: 40.0,
        };
        let slot = FloatRect {
            x: 0.0,
            y: 0.0,
            w: 61.0,
            h: 40.0,
        };
        // 61 wide minus the 1-column gap leaves 60 to divide; 30 of that is exactly half.
        let ratio = redock_split_ratio(moving, slot, SplitAxis::Horizontal, true, TileGap::DEFAULT);
        assert_close(ratio, 0.5);
    }

    #[test]
    fn ratio_is_clamped() {
        assert_close(clamp_split_ratio(0.01), MIN_SPLIT_RATIO);
        assert_close(clamp_split_ratio(0.99), MAX_SPLIT_RATIO);
        assert_close(clamp_split_ratio(f32::NAN), DEFAULT_RATIO);
    }

    #[test]
    fn master_allocates_first_pane_as_left_master() {
        let ids = [1, 2, 3];
        let mut placements = Vec::new();
        allocate_master(
            &ids,
            FloatRect {
                x: 0.0,
                y: 0.0,
                w: 101.0,
                h: 41.0,
            },
            TileGap::DEFAULT,
            0.5,
            &mut placements,
        );

        assert_eq!(placements.iter().map(|p| p.id).collect::<Vec<_>>(), ids);
        assert_close(placements[0].rect.x, 0.0);
        assert_close(placements[0].rect.w, 50.0);
        assert_close(placements[1].rect.x, 51.0);
        assert_close(
            placements[1].rect.y + placements[1].rect.h,
            placements[2].rect.y,
        );
        assert_close(placements[2].rect.y + placements[2].rect.h, 41.0);
    }

    fn master_placements(count: usize, rect: FloatRect, ratio: f32) -> Vec<PanePlacement> {
        let ids: Vec<PaneId> = (1..=count as PaneId).collect();
        let mut placements = Vec::new();
        allocate_master(&ids, rect, TileGap::DEFAULT, ratio, &mut placements);
        assert_eq!(placements.iter().map(|p| p.id).collect::<Vec<_>>(), ids);
        placements
    }

    /// The stack's panes grouped by column, left to right, each top to bottom.
    fn stack_columns(placements: &[PanePlacement]) -> Vec<Vec<PanePlacement>> {
        let mut columns: Vec<Vec<PanePlacement>> = Vec::new();
        for placement in &placements[1..] {
            match columns.last_mut() {
                Some(column) if column[0].rect.x == placement.rect.x => column.push(*placement),
                _ => columns.push(vec![*placement]),
            }
        }
        columns
    }

    #[test]
    fn master_stack_stays_one_column_while_panes_keep_their_height() {
        let rect = FloatRect {
            x: 0.0,
            y: 0.0,
            w: 200.0,
            h: 50.0,
        };
        // Three 16-row panes fit a 50-row stack, so a wide stack still keeps one column.
        let placements = master_placements(4, rect, 0.5);
        let columns = stack_columns(&placements);
        assert_eq!(columns.len(), 1, "{placements:?}");
        assert!(columns[0].iter().all(|p| p.rect.h >= MASTER_STACK_MIN_ROWS));
    }

    #[test]
    fn master_stack_adds_columns_filled_from_the_master_side() {
        let rect = FloatRect {
            x: 0.0,
            y: 0.0,
            w: 200.0,
            h: 50.0,
        };
        let placements = master_placements(6, rect, 0.5);
        let master = placements[0].rect;
        let columns = stack_columns(&placements);
        let ids: Vec<Vec<PaneId>> = columns
            .iter()
            .map(|column| column.iter().map(|p| p.id).collect())
            .collect();
        // Five stack panes: the column beside the master takes the extra one.
        assert_eq!(ids, [vec![2, 3, 4], vec![5, 6]], "{placements:?}");

        let gap = TileGap::DEFAULT.horizontal;
        let first = columns[0][0].rect;
        let second = columns[1][0].rect;
        assert_close(first.x, master.x + master.w + gap);
        assert_close(second.x, first.x + first.w + gap);
        assert_close(second.x + second.w, rect.w);
        assert!((first.w - second.w).abs() <= 1.0);
        for column in &columns {
            assert_close(column[0].rect.y, 0.0);
            let last = column.last().unwrap().rect;
            assert_close(last.y + last.h, rect.h);
            assert!(column.iter().all(|p| p.rect.h >= MASTER_STACK_MIN_ROWS));
        }
    }

    #[test]
    fn master_stack_never_narrows_a_column_below_the_minimum() {
        let rect = FloatRect {
            x: 0.0,
            y: 0.0,
            w: 120.0,
            h: 50.0,
        };
        // A 50-cell stack has no room for two 40-cell columns, so short panes stay stacked.
        let placements = master_placements(9, rect, 0.58);
        assert_eq!(stack_columns(&placements).len(), 1, "{placements:?}");
    }

    #[test]
    fn master_stack_columns_follow_height_and_cap_on_width() {
        let rect = |w, h| FloatRect {
            x: 0.0,
            y: 0.0,
            w,
            h,
        };
        let gap = TileGap::DEFAULT;
        assert_eq!(master_stack_columns(0, rect(300.0, 10.0), gap), 1);
        assert_eq!(master_stack_columns(1, rect(300.0, 5.0), gap), 1);
        assert_eq!(master_stack_columns(3, rect(300.0, 50.0), gap), 1);
        assert_eq!(master_stack_columns(4, rect(300.0, 50.0), gap), 2);
        assert_eq!(master_stack_columns(7, rect(300.0, 50.0), gap), 3);
        // A stack too short for even one minimum-height pane needs a column per pane.
        assert_eq!(master_stack_columns(4, rect(300.0, 6.0), gap), 4);
        // Width only caps: 81 cells hold two 40-cell columns and a gap, 80 hold one.
        assert_eq!(master_stack_columns(11, rect(81.0, 50.0), gap), 2);
        assert_eq!(master_stack_columns(11, rect(80.0, 50.0), gap), 1);
    }

    #[test]
    fn swap_tree_leaves_exchanges_payloads_only() {
        let mut tree = build_dwindle_tree(&[1, 2, 3], SplitAxis::Horizontal, &[0.5, 0.5]).unwrap();
        let before = tree.clone();
        assert!(swap_tree_leaves(&mut tree, 1, 3));

        let mut leaves = Vec::new();
        collect_tree_leaves(&tree, &mut leaves);
        assert_eq!(leaves, [3, 2, 1]);

        // Structure (axes/ratios) is unchanged: same split shape, only leaf ids moved.
        let axes_before = split_axes(&before);
        let axes_after = split_axes(&tree);
        assert_eq!(axes_before, axes_after);

        // Swapping an absent id reports failure and leaves the tree untouched.
        let snapshot = tree.clone();
        assert!(!swap_tree_leaves(&mut tree, 1, 99));
        assert_eq!(tree, snapshot);
    }

    fn split_axes(tree: &DwindleTree) -> Vec<SplitAxis> {
        let mut out = Vec::new();
        fn walk(tree: &DwindleTree, out: &mut Vec<SplitAxis>) {
            if let DwindleTree::Split {
                axis,
                first,
                second,
                ..
            } = tree
            {
                out.push(*axis);
                walk(first, out);
                walk(second, out);
            }
        }
        walk(tree, &mut out);
        out
    }

    #[test]
    fn grid_allocates_two_by_two_for_four_panes() {
        let rect = FloatRect {
            x: 0.0,
            y: 0.0,
            w: 100.0,
            h: 40.0,
        };
        let mut placements = Vec::new();
        allocate_grid(&[1, 2, 3, 4], rect, TileGap::DEFAULT, &mut placements);

        assert_eq!(placements.len(), 4);
        assert_eq!(
            placements.iter().map(|p| p.id).collect::<Vec<_>>(),
            [1, 2, 3, 4]
        );
        // Top-left flush with the rect origin; bottom-right flush with the far edge.
        assert_close(placements[0].rect.x, 0.0);
        assert_close(placements[0].rect.y, 0.0);
        assert_close(placements[3].rect.x + placements[3].rect.w, 100.0);
        assert_close(placements[3].rect.y + placements[3].rect.h, 40.0);
        // Two rows: first row top, last row bottom.
        assert_close(
            placements[0].rect.y + placements[0].rect.h,
            placements[2].rect.y,
        );
    }

    #[test]
    fn grid_last_row_spans_when_not_full() {
        let rect = FloatRect {
            x: 0.0,
            y: 0.0,
            w: 100.0,
            h: 40.0,
        };
        let mut placements = Vec::new();
        allocate_grid(&[1, 2, 3], rect, TileGap::DEFAULT, &mut placements);

        assert_eq!(placements.len(), 3);
        // Third pane is alone on the last row and spans the full width.
        assert_close(placements[2].rect.x, 0.0);
        assert_close(placements[2].rect.w, 100.0);
    }

    #[test]
    fn monocle_gives_every_pane_the_full_rect() {
        let rect = FloatRect {
            x: 2.0,
            y: 3.0,
            w: 80.0,
            h: 24.0,
        };
        let mut placements = Vec::new();
        allocate_monocle(&[1, 2, 3], rect, &mut placements);

        assert_eq!(placements.len(), 3);
        for placement in placements {
            assert_eq!(placement.rect, rect);
        }
    }

    #[test]
    fn columns_split_full_height_equal_widths_and_span_bounds() {
        // 100 wide with two unit gaps leaves 98 cells for 3 columns. `split_evenly` would yield
        // 32/32/34; Columns must spread the remainder so widths differ by at most one cell.
        let rect = FloatRect {
            x: 0.0,
            y: 1.0,
            w: 100.0,
            h: 40.0,
        };
        let mut placements = Vec::new();
        allocate_columns(&[1, 2, 3], rect, TileGap::DEFAULT, &mut placements);

        assert_eq!(placements.len(), 3);
        for placement in &placements {
            assert_close(placement.rect.y, rect.y);
            assert_close(placement.rect.h, rect.h);
        }
        assert_close(placements[0].rect.x, 0.0);
        assert_close(placements[2].rect.x + placements[2].rect.w, rect.w);
        assert_close(
            placements[1].rect.x,
            placements[0].rect.x + placements[0].rect.w + 1.0,
        );
        assert_close(
            placements[2].rect.x,
            placements[1].rect.x + placements[1].rect.w + 1.0,
        );
        let widths: Vec<f32> = placements.iter().map(|p| p.rect.w).collect();
        let max_w = widths.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        let min_w = widths.iter().copied().fold(f32::INFINITY, f32::min);
        assert!(
            max_w - min_w <= 1.0 + f32::EPSILON,
            "column widths must differ by at most one cell, got {widths:?}"
        );
        assert_eq!(widths, vec![33.0, 33.0, 32.0]);
    }

    /// Rows are the transpose of Columns: full-width strips of near-equal height. With the default
    /// gaps they stack flush, because `TileGap::DEFAULT` carries a column gap but no row gap.
    #[test]
    fn rows_split_full_width_equal_heights_and_span_bounds() {
        let rect = FloatRect {
            x: 2.0,
            y: 1.0,
            w: 100.0,
            h: 40.0,
        };
        let mut placements = Vec::new();
        allocate_rows(&[1, 2, 3], rect, TileGap::DEFAULT, &mut placements);

        assert_eq!(placements.len(), 3);
        for placement in &placements {
            assert_close(placement.rect.x, rect.x);
            assert_close(placement.rect.w, rect.w);
        }
        assert_close(placements[0].rect.y, rect.y);
        assert_close(placements[2].rect.y + placements[2].rect.h, rect.y + rect.h);
        let heights: Vec<f32> = placements.iter().map(|p| p.rect.h).collect();
        assert_eq!(heights, vec![14.0, 13.0, 13.0]);
    }

    #[test]
    fn columns_respect_positive_and_merged_horizontal_gaps() {
        let rect = FloatRect {
            x: 0.0,
            y: 0.0,
            w: 80.0,
            h: 20.0,
        };

        let mut positive = Vec::new();
        allocate_columns(&[1, 2], rect, TileGap::DEFAULT, &mut positive);
        assert_close(
            positive[1].rect.x,
            positive[0].rect.x + positive[0].rect.w + 1.0,
        );
        assert_close(positive[1].rect.x + positive[1].rect.w, rect.w);

        let mut merged = Vec::new();
        allocate_columns(
            &[1, 2],
            rect,
            TileGap {
                horizontal: -1.0,
                vertical: 0.0,
            },
            &mut merged,
        );
        assert_close(merged[1].rect.x, merged[0].rect.x + merged[0].rect.w - 1.0);
        assert_close(merged[1].rect.x + merged[1].rect.w, rect.w);
    }

    #[test]
    fn scrollable_default_width_is_forty_five_percent() {
        assert_close(DEFAULT_SCROLLABLE_WIDTH, 0.45);
        let cells = scrollable_column_width(100.0, DEFAULT_SCROLLABLE_WIDTH);
        assert_close(cells, 45.0);
        assert_close(
            sanitize_scrollable_width(f32::NAN),
            DEFAULT_SCROLLABLE_WIDTH,
        );
        assert_close(sanitize_scrollable_width(0.05), MIN_SPLIT_RATIO);
        assert_close(sanitize_scrollable_width(0.95), MAX_SPLIT_RATIO);
    }

    #[test]
    fn scrollable_one_and_two_panes_flex_to_fill_canonical_width() {
        let rect = FloatRect {
            x: 0.0,
            y: 0.0,
            w: 100.0,
            h: 24.0,
        };
        let mut one = Vec::new();
        allocate_scrollable(
            &[(1, 0.45)],
            rect,
            TileGap::DEFAULT,
            Some(1),
            ScrollableRevealEdge::Left,
            &mut one,
        );
        assert_close(one[0].rect.w, rect.w);
        assert_close(one[0].rect.x, rect.x);

        let mut two = Vec::new();
        allocate_scrollable(
            &[(1, 0.45), (2, 0.30)],
            rect,
            TileGap::DEFAULT,
            Some(1),
            ScrollableRevealEdge::Left,
            &mut two,
        );
        let gap = TileGap::DEFAULT.for_axis(SplitAxis::Horizontal);
        assert_close(two[0].rect.w + gap + two[1].rect.w, rect.w);
        assert_close(two[0].rect.w - two[1].rect.w, 45.0 - 30.0);
        assert!(two[0].rect.w >= 45.0 - f32::EPSILON);
        assert!(two[1].rect.w >= 30.0 - f32::EPSILON);

        let mut overflow = Vec::new();
        allocate_scrollable(
            &[(1, 0.80), (2, 0.80)],
            rect,
            TileGap::DEFAULT,
            Some(1),
            ScrollableRevealEdge::Left,
            &mut overflow,
        );
        assert_close(overflow[0].rect.w, 80.0);
        assert_close(overflow[1].rect.w, 80.0);
    }

    #[test]
    fn scrollable_widths_are_heterogeneous_and_stable_across_pane_count() {
        let rect = FloatRect {
            x: 0.0,
            y: 0.0,
            w: 100.0,
            h: 24.0,
        };
        let panes = [(1, 0.45), (2, 0.30), (3, 0.60)];
        let mut before = Vec::new();
        allocate_scrollable(
            &panes,
            rect,
            TileGap::DEFAULT,
            Some(1),
            ScrollableRevealEdge::Left,
            &mut before,
        );
        assert_eq!(
            before.iter().map(|p| p.rect.w).collect::<Vec<_>>(),
            vec![45.0, 30.0, 60.0]
        );

        let mut after = Vec::new();
        let mut appended = panes.to_vec();
        appended.push((99, 0.50));
        allocate_scrollable(
            &appended,
            rect,
            TileGap::DEFAULT,
            Some(1),
            ScrollableRevealEdge::Left,
            &mut after,
        );
        for (id, frac) in panes {
            let w = after.iter().find(|p| p.id == id).expect("survivor").rect.w;
            assert_close(w, scrollable_column_width(rect.w, frac));
        }
    }

    #[test]
    fn scrollable_anchor_translation_keeps_focused_pane_visible() {
        let rect = FloatRect {
            x: 0.0,
            y: 0.0,
            w: 100.0,
            h: 24.0,
        };
        let panes = [(1, 0.45), (2, 0.45), (3, 0.45), (4, 0.45)];

        let mut first = Vec::new();
        allocate_scrollable(
            &panes,
            rect,
            TileGap::DEFAULT,
            Some(1),
            ScrollableRevealEdge::Left,
            &mut first,
        );
        assert_close(first[0].rect.x, 0.0);
        assert!(first[0].rect.x + first[0].rect.w <= rect.x + rect.w + f32::EPSILON);

        let mut middle_right = Vec::new();
        allocate_scrollable(
            &panes,
            rect,
            TileGap::DEFAULT,
            Some(3),
            ScrollableRevealEdge::Right,
            &mut middle_right,
        );
        let mid = middle_right.iter().find(|p| p.id == 3).unwrap();
        assert!(mid.rect.x >= rect.x - f32::EPSILON);
        assert_close(mid.rect.x + mid.rect.w, rect.x + rect.w);

        // Pane 2 can left-align without hitting scroll_max (pane 3 cannot).
        let mut early_left = Vec::new();
        allocate_scrollable(
            &panes,
            rect,
            TileGap::DEFAULT,
            Some(2),
            ScrollableRevealEdge::Left,
            &mut early_left,
        );
        let early = early_left.iter().find(|p| p.id == 2).unwrap();
        assert_close(early.rect.x, rect.x);
        assert!(early.rect.x + early.rect.w <= rect.x + rect.w + f32::EPSILON);

        let mut last = Vec::new();
        allocate_scrollable(
            &panes,
            rect,
            TileGap::DEFAULT,
            Some(4),
            ScrollableRevealEdge::Right,
            &mut last,
        );
        let end = last.iter().find(|p| p.id == 4).unwrap();
        assert!(end.rect.x >= rect.x - f32::EPSILON);
        assert_close(end.rect.x + end.rect.w, rect.x + rect.w);
        assert!(
            last[0].rect.x < rect.x,
            "earlier columns may leave the viewport"
        );
        assert_close(end.rect.w, 45.0);
    }

    #[test]
    fn scrollable_visible_interval_allows_negative_scroll_for_letterbox() {
        let layout = FloatRect {
            x: -25.0,
            y: 0.0,
            w: 100.0,
            h: 24.0,
        };
        let visible = FloatRect {
            x: 0.0,
            y: 0.0,
            w: 50.0,
            h: 24.0,
        };
        let panes = [(1, 0.45), (2, 0.45)];

        let mut first = Vec::new();
        allocate_scrollable_with_visible(
            &panes,
            layout,
            visible,
            TileGap::DEFAULT,
            Some(1),
            ScrollableRevealEdge::Left,
            &mut first,
        );
        assert_close(first[0].rect.x, 0.0);
        assert!(first[0].rect.x + first[0].rect.w <= visible.x + visible.w + 0.5);

        let mut second = Vec::new();
        allocate_scrollable_with_visible(
            &panes,
            layout,
            visible,
            TileGap::DEFAULT,
            Some(2),
            ScrollableRevealEdge::Right,
            &mut second,
        );
        let pane2 = second.iter().find(|p| p.id == 2).unwrap();
        assert!(pane2.rect.x >= visible.x - 0.5);
        assert_close(pane2.rect.x + pane2.rect.w, visible.x + visible.w);
        assert!(
            (pane2.rect.x - first[1].rect.x).abs() > 0.5,
            "changing anchor must move the strip when visible is narrower than canonical"
        );
    }

    #[test]
    fn nearest_axis_split_reports_focused_side() {
        let tree = build_dwindle_tree(&[1, 2, 3], SplitAxis::Horizontal, &[0.5, 0.5]).unwrap();

        assert_eq!(
            focused_is_first_in_nearest_axis_split(&tree, 1, SplitAxis::Horizontal),
            Some(true)
        );
        assert_eq!(
            focused_is_first_in_nearest_axis_split(&tree, 2, SplitAxis::Horizontal),
            Some(false)
        );
        assert_eq!(
            focused_is_first_in_nearest_axis_split(&tree, 2, SplitAxis::Vertical),
            Some(true)
        );
        assert_eq!(
            focused_is_first_in_nearest_axis_split(&tree, 3, SplitAxis::Vertical),
            Some(false)
        );
        assert_eq!(
            focused_is_first_in_nearest_axis_split(&tree, 99, SplitAxis::Horizontal),
            None
        );
    }

    /// A pane the workspace holds but the tiling tree does not mention is still placed.
    ///
    /// This is what lets the session server append a headless `split` to the shared layout's pane
    /// list and leave the workspace's tree alone (see `session/server/headless.rs`): a client
    /// reconciling that document rebuilds the tree from `SharedWorkspace::tree`, which knows
    /// nothing about the new pane, and this is the step that puts the pane on screen anyway —
    /// without disturbing the split ratio someone deliberately dragged.
    #[test]
    fn a_workspace_pane_missing_from_the_tree_is_appended_rather_than_dropped() {
        use crate::state::Pane;

        let mut workspace = Workspace::new(0);
        for id in [1, 2, 3] {
            workspace
                .panes
                .push(Pane::new(id, 100, FloatRect::default()));
        }
        // The document's tree carries only the two panes that existed when it was written.
        workspace.tile_tree = build_dwindle_tree(&[1, 2], SplitAxis::Horizontal, &[0.8]);

        let tree = effective_tile_tree(&workspace, None).expect("a populated workspace has a tree");
        for id in [1, 2, 3] {
            assert!(tree_contains(&tree, id), "pane {id} was dropped");
        }
        let rect = FloatRect {
            x: 0.0,
            y: 0.0,
            w: 100.0,
            h: 40.0,
        };
        workspace.tile_tree = Some(tree);
        let columns = dwindle_columns(&workspace, rect);
        assert_eq!(columns.len(), 3, "every pane gets a slot: {columns:?}");
        // The deliberate 80/20 boundary the first split carried is still where it was.
        assert_close(columns[0].2, 79.0);
    }

    #[test]
    fn edge_resize_targets_grabbed_left_boundary_not_deeper_right_boundary() {
        let mut workspace = Workspace::new(0);
        workspace.tile_tree =
            build_dwindle_tree(&[1, 2, 3, 4], SplitAxis::Horizontal, &[0.25, 0.5, 0.5]);
        let rect = FloatRect {
            x: 0.0,
            y: 0.0,
            w: 100.0,
            h: 40.0,
        };
        let available = split_available_for_edge(
            workspace.tile_tree.as_ref().unwrap(),
            rect,
            TileGap::DEFAULT,
            3,
            SplitAxis::Horizontal,
            SplitEdge::Leading,
        )
        .unwrap();

        assert_close(available, 99.0);
        assert!(resize_tiled_split_for_edge(
            &mut workspace,
            rect,
            TileGap::DEFAULT,
            3,
            SplitAxis::Horizontal,
            SplitEdge::Leading,
            2.475,
        ));

        // Only the grabbed root boundary moves: the nested 3|4 divider keeps its column.
        // The boundary starts on column 25 - where `0.25` of 99 columns renders - so a 2.475
        // column pull leaves it on 23, not on the 22 a purely proportional ratio would give.
        assert_eq!(
            dwindle_columns(&workspace, rect),
            vec![
                (1, 0.0, 23.0),
                (2, 24.0, 100.0),
                (3, 24.0, 63.0),
                (4, 64.0, 100.0)
            ]
        );
    }

    #[test]
    fn edge_resize_targets_grabbed_right_boundary_when_deepest() {
        let mut workspace = Workspace::new(0);
        workspace.tile_tree =
            build_dwindle_tree(&[1, 2, 3, 4], SplitAxis::Horizontal, &[0.25, 0.5, 0.5]);
        let rect = FloatRect {
            x: 0.0,
            y: 0.0,
            w: 100.0,
            h: 40.0,
        };
        let available = split_available_for_edge(
            workspace.tile_tree.as_ref().unwrap(),
            rect,
            TileGap::DEFAULT,
            3,
            SplitAxis::Horizontal,
            SplitEdge::Trailing,
        )
        .unwrap();

        assert_close(available, 73.0);
        assert!(resize_tiled_split_for_edge(
            &mut workspace,
            rect,
            TileGap::DEFAULT,
            3,
            SplitAxis::Horizontal,
            SplitEdge::Trailing,
            7.3,
        ));

        // The deepest boundary on the grabbed side moves; the root boundary stays put.
        assert_eq!(
            dwindle_columns(&workspace, rect),
            vec![
                (1, 0.0, 25.0),
                (2, 26.0, 100.0),
                (3, 26.0, 70.0),
                (4, 71.0, 100.0)
            ]
        );
    }

    fn dwindle_columns(workspace: &Workspace, rect: FloatRect) -> Vec<(PaneId, f32, f32)> {
        let mut placements = Vec::new();
        allocate_dwindle(
            workspace.tile_tree.as_ref().unwrap(),
            rect,
            TileGap::DEFAULT,
            &mut placements,
        );
        placements
            .iter()
            .map(|p| (p.id, p.rect.x, p.rect.x + p.rect.w))
            .collect()
    }

    #[test]
    fn a_leaf_share_reads_and_sets_the_split_directly_holding_the_pane() {
        let mut tree = DwindleTree::Split {
            axis: SplitAxis::Horizontal,
            ratio: 0.5,
            first: Box::new(DwindleTree::Leaf(1)),
            second: Box::new(DwindleTree::Split {
                axis: SplitAxis::Vertical,
                ratio: 0.5,
                first: Box::new(DwindleTree::Leaf(2)),
                second: Box::new(DwindleTree::Leaf(3)),
            }),
        };
        assert_eq!(leaf_share(&tree, 1), Some(0.5));
        assert!(set_leaf_share(&mut tree, 3, 0.7));
        assert!((leaf_share(&tree, 3).unwrap() - 0.7).abs() < 1e-6);
        assert!((leaf_share(&tree, 2).unwrap() - 0.3).abs() < 1e-6);
        assert!(
            !set_leaf_share(&mut tree, 3, 0.7),
            "the same share again changes nothing"
        );
        assert_eq!(
            leaf_share(&tree, 1),
            Some(0.5),
            "the outer split is untouched"
        );
        assert_eq!(leaf_share(&tree, 9), None);
        assert_eq!(
            leaf_share(&DwindleTree::Leaf(1), 1),
            None,
            "a lone tile has no split"
        );
    }
}
