use tui_lipan::FloatRect;
use tui_lipan::prelude::*;

use crate::AppRoot;
use crate::layout::anim::GeometryAnimation;
use crate::layout::geometry::{closest_pane_to_rect, directional_score, workspace_tile_bounds};
use crate::layout::model::{Direction, LayoutKind, ScrollableRevealEdge};
use crate::layout::tiling;
use crate::layout::{
    placement_for, scrollable_viewport_anchor, workspace_target_rects_excluding_with_visible,
    workspace_target_rects_with_float_bounds,
};
use crate::pane::id::PaneId;
use crate::session::protocol::AgentState;
use crate::state::{DirectionalFocusHint, Pane, State, Workspace};

mod requests;
mod workspace;

pub(crate) use requests::*;
pub(crate) use workspace::*;

/// Reuse ordinary session and workspace switching so parking, control and focus all follow
/// exactly the same rules as an explicit visit.
pub(crate) fn jump(ctx: &mut Context<AppRoot>, forward: bool) -> Update {
    let Some(target) = ctx.state.take_jump(forward) else {
        let message = if forward {
            "Nothing to jump forward to"
        } else {
            "Nothing to jump back to"
        };
        crate::pane::pty_events::notify_info(ctx, message);
        return Update::full();
    };
    let mut update = Update::full();
    if target.epoch != ctx.state.runtime_epoch {
        update = update.merge(crate::ops::session::switch_to_parked(ctx, target.epoch));
    }
    if target.workspace != ctx.state.current().active_workspace {
        switch_workspace(&mut ctx.state, target.workspace);
    }
    if let Some(pane) = target.pane {
        focus_pane(&mut ctx.state, pane);
    }
    let workspace = ctx.state.active_workspace_mut();
    if let Some(view) = target.spatial
        && workspace.layout_kind == LayoutKind::Spatial
    {
        workspace.spatial = view;
        ctx.state.animation = GeometryAnimation::None;
    }
    request_current_pane_focus(ctx);
    update
}

pub(crate) fn split_axis_for_direction(direction: Direction) -> crate::layout::model::SplitAxis {
    match direction {
        Direction::Left | Direction::Right => crate::layout::model::SplitAxis::Horizontal,
        Direction::Up | Direction::Down => crate::layout::model::SplitAxis::Vertical,
    }
}

pub(crate) fn active_pane_is_fullscreen(state: &State, id: PaneId) -> bool {
    state
        .active_workspace_ref()
        .panes
        .iter()
        .any(|pane| pane.id == id && !pane.closing && pane.fullscreen)
}

/// Record host-window focus.
///
/// Deliberately *not* an acknowledgement: coming back to the window is looking, not doing, and a
/// finished run has to survive that return or the user never sees it. The pane's own attention
/// marks clear when input reaches it (`acknowledge_pane_if_attended` call sites), not when the
/// window regains focus around it.
pub(crate) fn window_focus_changed(ctx: &mut Context<AppRoot>, focused: bool) -> Update {
    ctx.state.window_focused = focused;
    ctx.state.focus_reported = true;
    if focused {
        crate::ops::presence::acted(&mut ctx.state);
    }
    crate::ops::presence::sync(&mut ctx.state);
    if !focused && ctx.state.shift_move_repeat {
        ctx.state.shift_move_repeat = false;
        return Update::full();
    }
    Update::none()
}

/// Acknowledge attention only when the pane is selected in a focused host window.
///
/// Callers are the places the user acts *on this pane*: focusing it, typing into it, scrolling it,
/// or pasting into it. Nothing calls this on a timer, on output, or on a redraw, so a mark stays up until it is
/// answered rather than until the next message happens to pass through.
///
/// Arriving somewhere is not acting on anything, so none of the workspace paths call this either.
/// Switching to a marked workspace, carrying a pane to one, or renumbering one is the user asking to
/// *see* what happened - and the mark is the only thing that says which pane it happened in. Clearing
/// it on arrival would delete the answer at the moment it is finally being looked for.
pub(crate) fn acknowledge_pane_if_attended(state: &mut State, pane_id: PaneId) -> bool {
    if !state.is_pane_attended(pane_id) {
        return false;
    }
    acknowledge_pane(state, pane_id)
}

/// Acknowledge a pane because input just reached it.
///
/// Input is stronger evidence than any focus flag: a key or a paste landing in this pane *is* the
/// user sitting at it, so this deliberately skips the [`State::is_pane_attended`] test that the
/// focus-driven path needs. Asking `window_focused` on top of a keystroke can only produce false
/// negatives - a host terminal that never reports focus, or a missed focus-in, would otherwise leave
/// a mark that no amount of typing could clear.
pub(crate) fn acknowledge_pane_input(state: &mut State, pane_id: PaneId) -> bool {
    acknowledge_pane(state, pane_id)
}

/// Clear attention in the namespace that received input.
pub(crate) fn acknowledge_pane_input_in_namespace(
    state: &mut State,
    id: PaneId,
    local: bool,
) -> bool {
    let Some(pane) = crate::pane::lifecycle::find_pane_in_namespace_mut(state, id, local) else {
        return false;
    };
    // The agents the pane shows have been seen; one behind another tab of the same program has not.
    let on_screen = pane.agents_on_screen();
    let waiting = on_screen
        .iter()
        .filter(|agent| !local && matches!(agent.state, AgentState::Blocked | AgentState::Error))
        .map(|agent| agent.reference.clone())
        .collect();

    // Only the rows publishers have on screen were actually looked at - one per publisher. The
    // others keep their own unread results in the sidebar.
    let active_rows: Vec<_> = pane
        .terminal
        .published_rows
        .iter()
        .filter(|row| row.active)
        .map(crate::session::protocol::PublishedRow::key)
        .collect();
    let mut row_cleared = false;
    for key in active_rows {
        if let Some(ui) = pane.terminal.published_row_ui.get_mut(&key) {
            row_cleared |= std::mem::replace(&mut ui.finished_unseen, false);
            row_cleared |= std::mem::replace(&mut ui.error_unseen, false);
        }
    }

    let changed = pane.activity.has_unseen_output
        || pane.activity.bell
        || pane.terminal.finished_unseen
        || pane.terminal.error_unseen
        || row_cleared
        || pane.terminal.program_status_attention
        || pane.terminal.command_unseen;
    pane.activity.has_unseen_output = false;
    pane.activity.bell = false;
    pane.terminal.finished_unseen = false;
    pane.terminal.error_unseen = false;
    pane.terminal.program_status_attention = false;
    pane.terminal.command_unseen = false;
    // A blocked agent stays blocked until it is answered, so its mark stays; it only stops pulsing.
    let blocked_seen = pane.see_blockers();
    let mut agent_cleared = false;
    let mut to_mark = Vec::new();
    for runtime in on_screen {
        let noticed = runtime.noticed_runs();
        let cleared =
            state
                .agent_attention
                .acknowledge_with_seen(&runtime.reference, noticed, runtime.seen);
        agent_cleared |= cleared;
        // Whatever this client cleared before: a look while the connection was down told nobody.
        if !local && runtime.seen.is_some_and(|seen| seen < noticed) {
            to_mark.push((runtime.reference, noticed));
        }
    }
    if !to_mark.is_empty() {
        send_agents_seen(state, &to_mark);
    }
    crate::ops::presence::looked_at(state, waiting);
    changed || blocked_seen || agent_cleared
}

/// Tell the session server that this client looked at these agents' finished runs, up to each
/// agent's noticed count. A read-only client keeps its own local answer and sends nothing; an
/// older server without `agent-seen` is skipped.
pub(crate) fn send_agents_seen(
    state: &State,
    agents: &[(crate::session::protocol::AgentRef, u64)],
) {
    let attachment = state.current();
    if attachment.is_read_only() {
        return;
    }
    let Some(client) = attachment
        .session_client
        .as_ref()
        .filter(|client| client.supports(crate::session::protocol::Capability::AgentSeen))
    else {
        return;
    };
    for (reference, runs) in agents {
        client.mark_agent_seen(reference.clone(), Some(*runs));
    }
}

fn acknowledge_pane(state: &mut State, pane_id: PaneId) -> bool {
    let local = crate::pane::lifecycle::pane_is_local(state, pane_id);
    acknowledge_pane_input_in_namespace(state, pane_id, local)
}

/// Whether focus is pinned to the pane currently covering the workspace.
///
/// A fullscreen pane hides every tile behind it, so moving focus by direction or cycling order
/// would land on a pane the user cannot see and send their keystrokes there. Fullscreen already
/// locks out moving, resizing, and split dragging (`ops::resize_move`, `promote_focused_to_master`);
/// this is the same lock for focus. Toggling fullscreen off unlocks it.
pub(crate) fn focus_locked_by_fullscreen(state: &State) -> bool {
    state
        .focused_pane()
        .is_some_and(|id| active_pane_is_fullscreen(state, id))
}

/// Focus a live workspace pane regardless of which workspace currently owns the view.
pub(crate) fn focus_pane_anywhere(ctx: &mut Context<AppRoot>, target: PaneId) -> bool {
    let Some(workspace_index) = ctx.state.current().workspaces.iter().position(|workspace| {
        workspace
            .panes
            .iter()
            .any(|pane| pane.id == target && !pane.closing)
    }) else {
        return false;
    };
    // A pane another desktop window shows is focused there.
    if !ctx.state.shows_workspace(workspace_index) {
        return crate::ops::window_registry::reveal_elsewhere(
            ctx,
            workspace_index,
            crate::ops::window_registry::Reveal::Pane(target),
        );
    }
    if ctx.state.scratch_visible {
        // Workspace switching is suppressed while the scratchpad owns focus.
        crate::scratchpad::hide_for_session_switch(ctx);
    }
    let cross_workspace = workspace_index != ctx.state.current().active_workspace;
    if cross_workspace {
        switch_workspace(&mut ctx.state, workspace_index);
    }
    focus_pane(&mut ctx.state, target);
    if cross_workspace {
        // Cross-workspace jumps stay instant even when focus_pane arms Scrollable AxisChange.
        ctx.state.animation = GeometryAnimation::None;
    }
    request_pane_focus(ctx, target);
    true
}

/// Find the next blocked live workspace pane in deterministic workspace/pane order. The focused
/// pane is skipped, so a sole blocked focus is a no-op; with no valid focus, the first blocked pane
/// is selected.
pub(crate) fn next_blocked_pane(state: &State) -> Option<PaneId> {
    let panes = state
        .current()
        .workspaces
        .iter()
        .flat_map(|workspace| workspace.panes.iter())
        .filter(|pane| !pane.closing && pane.id != crate::pane::id::POPUP_PANE_ID)
        .collect::<Vec<_>>();
    if panes.is_empty() {
        return None;
    }
    let start = state
        .current()
        .focused_pane
        .and_then(|focused| panes.iter().position(|pane| pane.id == focused))
        .map_or(0, |index| index + 1);
    (0..panes.len())
        .map(|offset| &panes[(start + offset) % panes.len()])
        .find(|pane| Some(pane.id) != state.current().focused_pane && pane.awaits_input())
        .map(|pane| pane.id)
}

pub(crate) fn focus_in_direction(
    state: &mut State,
    direction: Direction,
    viewport: Rect,
) -> Option<PaneId> {
    focus_in_direction_with_wrap(state, direction, viewport, true)
}

pub(crate) fn focus_in_direction_no_wrap(
    state: &mut State,
    direction: Direction,
    viewport: Rect,
) -> Option<PaneId> {
    focus_in_direction_with_wrap(state, direction, viewport, false)
}

fn focus_in_direction_with_wrap(
    state: &mut State,
    direction: Direction,
    viewport: Rect,
    wrap: bool,
) -> Option<PaneId> {
    if focus_locked_by_fullscreen(state) {
        return None;
    }
    if monocle_order_focus_applies(state) {
        return focus_in_monocle_order(state, direction, wrap);
    }
    let bounds = state.layout_bounds(viewport);
    let floating_bounds = state.floating_bounds(viewport);
    let workspace = state.active_workspace_ref();
    let placements = workspace_target_rects_with_float_bounds(
        workspace,
        bounds,
        floating_bounds,
        state.layout_top_gap(),
        state.tile_gap(),
    );
    let candidates: Vec<_> = workspace
        .panes
        .iter()
        .filter(|pane| !pane.closing)
        .filter_map(|pane| {
            placement_for(&placements, pane.id)
                .map(|rect| tiling::PanePlacement { id: pane.id, rect })
        })
        .collect();

    if candidates.is_empty() {
        if state.scratch_visible {
            state.scratch.focused_pane = None;
        } else {
            state.current_mut().focused_pane = None;
        }
        return None;
    }

    let focused = state.focused_pane().unwrap_or(candidates[0].id);
    let Some(current) = candidates.iter().find(|candidate| candidate.id == focused) else {
        let id = candidates[0].id;
        focus_pane(state, id);
        return Some(id);
    };

    let next = if workspace.layout_kind == LayoutKind::Spatial {
        candidates
            .iter()
            .filter(|p| p.id != focused)
            .filter_map(|p| Some((p.id, directional_score(current.rect, p.rect, direction)?)))
            .min_by(|a, b| a.1.total_cmp(&b.1))?
            .0
    } else {
        resolve_directional_focus_target(workspace, &candidates, current, direction, wrap)?
    };
    focus_pane(state, next);
    state.active_workspace_mut().last_directional_focus = Some(DirectionalFocusHint {
        pane: next,
        entry_direction: direction,
        target: focused,
    });
    Some(next)
}

fn resolve_directional_focus_target(
    workspace: &Workspace,
    candidates: &[tiling::PanePlacement],
    current: &tiling::PanePlacement,
    direction: Direction,
    wrap: bool,
) -> Option<PaneId> {
    // Across a strip layout's single axis every tiled pane spans the full extent, so no tile sits
    // ahead of another and `directional_score` rightly rejects them all. Wrapping there would fall
    // through to an arbitrary equally-ranked pane, which is why this bounced between two panes no
    // matter how many were open. Walking the whole order is what `cycle-focus` (Tab) already does,
    // so the key simply finds nothing among the tiles instead of lying about their arrangement. A
    // floating pane genuinely across the axis still scores normally and stays reachable.
    //
    // Scrollable never wraps along its strip either. Its ends are real edges, and wrapping would
    // pan the whole strip from one end to the other to reach a column the user cannot see.
    let tiled_focus = workspace
        .panes
        .iter()
        .any(|pane| pane.id == current.id && !pane.floating && !pane.closing);
    let wrap = wrap
        && !(tiled_focus
            && (workspace.layout_kind == LayoutKind::Scrollable
                || strip_layout_cross_axis(workspace.layout_kind, direction)));
    let continue_band = continue_focus_band(workspace, candidates, current.id, direction);
    let geometric =
        geometric_focus_target(candidates, current, direction, continue_band).or_else(|| {
            wrap.then(|| wrapped_focus_id(candidates, current, direction, continue_band))
                .flatten()
        });
    let remembered = remembered_focus_target(workspace, candidates, current.id, direction);
    prefer_aligned_focus_target(candidates, current, direction, remembered, geometric)
}

fn geometric_focus_target(
    candidates: &[tiling::PanePlacement],
    current: &tiling::PanePlacement,
    direction: Direction,
    continue_band: Option<FloatRect>,
) -> Option<PaneId> {
    candidates
        .iter()
        .filter(|candidate| candidate.id != current.id)
        .filter_map(|candidate| {
            // Require cross-axis overlap so focus stays orthogonal (2→Right wraps to 1, not
            // diagonally to 4). Swap already uses the same rule.
            (cross_axis_overlap(current.rect, candidate.rect, direction) > 0.0)
                .then(|| directional_score(current.rect, candidate.rect, direction))
                .flatten()
                .map(|score| {
                    let band_rank = continue_band.map_or((0, 0.0), |band| {
                        cross_axis_band_rank(band, candidate.rect, direction)
                    });
                    (candidate.id, band_rank, score)
                })
        })
        .min_by(|(_, band_a, score_a), (_, band_b, score_b)| {
            band_a
                .0
                .cmp(&band_b.0)
                .then_with(|| band_a.1.total_cmp(&band_b.1))
                .then_with(|| score_a.total_cmp(score_b))
        })
        .map(|(id, _, _)| id)
}

/// Whether `direction` runs across a strip layout's single axis: Columns and Scrollable lay panes
/// out left to right, so vertical movement crosses them; Rows is the transpose. Grid and Dwindle
/// arrange both axes, Master stacks beside its master tile, and Monocle has its own order walk.
fn strip_layout_cross_axis(kind: LayoutKind, direction: Direction) -> bool {
    match kind {
        LayoutKind::Columns | LayoutKind::Scrollable => {
            matches!(direction, Direction::Up | Direction::Down)
        }
        LayoutKind::Rows => matches!(direction, Direction::Left | Direction::Right),
        _ => false,
    }
}

/// Whether directional focus should walk the monocle stack instead of scoring geometry.
///
/// Monocle gives every tiled pane the same rect, so `directional_score` rejects every candidate
/// and the wrap fallback ranks them all equally — focus then bounces between the focused pane and
/// whichever pane sorts first. A floating focus keeps the geometric path, since floating panes
/// still have rects of their own to move out of.
fn monocle_order_focus_applies(state: &State) -> bool {
    let workspace = state.active_workspace_ref();
    if workspace.layout_kind != LayoutKind::Monocle {
        return false;
    }
    match state.focused_pane() {
        Some(focused) => workspace
            .panes
            .iter()
            .any(|pane| pane.id == focused && !pane.floating && !pane.closing),
        None => !workspace.tiled_ids().is_empty(),
    }
}

/// Right/Down advance through the monocle stack, Left/Up step back. The directional hint is
/// cleared because it only feeds the geometric path, where a stale entry pane recorded under
/// monocle would misdirect the first move after switching to another layout.
fn focus_in_monocle_order(state: &mut State, direction: Direction, wrap: bool) -> Option<PaneId> {
    let forward = matches!(direction, Direction::Right | Direction::Down);
    let next = step_focus_in_tiled_order(state, forward, wrap)?;
    state.active_workspace_mut().last_directional_focus = None;
    Some(next)
}

fn remembered_focus_target(
    workspace: &Workspace,
    candidates: &[tiling::PanePlacement],
    focused: PaneId,
    direction: Direction,
) -> Option<PaneId> {
    let hint = workspace.last_directional_focus?;
    // Only reverse restores the exact entry sibling. Continue uses `continue_focus_band` so wrap
    // stays in the entry row/column (4→3→1→4) instead of jumping to another band (→2) or
    // oscillating on the entry pane (1↔3).
    (hint.pane == focused
        && direction == opposite_direction(hint.entry_direction)
        && candidates
            .iter()
            .any(|candidate| candidate.id == hint.target))
    .then_some(hint.target)
}

/// When continuing in the direction that entered the current pane, remember the entry pane's
/// cross-axis band so edge wrap stays on that row/column.
fn continue_focus_band(
    workspace: &Workspace,
    candidates: &[tiling::PanePlacement],
    focused: PaneId,
    direction: Direction,
) -> Option<FloatRect> {
    let hint = workspace.last_directional_focus?;
    (hint.pane == focused && direction == hint.entry_direction)
        .then(|| {
            candidates
                .iter()
                .find(|candidate| candidate.id == hint.target)
                .map(|candidate| candidate.rect)
        })
        .flatten()
}

fn prefer_aligned_focus_target(
    candidates: &[tiling::PanePlacement],
    current: &tiling::PanePlacement,
    direction: Direction,
    remembered: Option<PaneId>,
    geometric: Option<PaneId>,
) -> Option<PaneId> {
    let Some(geometric) = geometric else {
        return remembered;
    };
    let Some(remembered) = remembered else {
        return Some(geometric);
    };
    if remembered == geometric {
        return Some(geometric);
    }
    let remembered_rect = candidates
        .iter()
        .find(|candidate| candidate.id == remembered)?
        .rect;
    let geometric_rect = candidates
        .iter()
        .find(|candidate| candidate.id == geometric)?
        .rect;
    let remembered_in_direction = is_orthogonal_neighbor(current.rect, remembered_rect, direction);
    let geometric_in_direction = is_orthogonal_neighbor(current.rect, geometric_rect, direction);
    // Reverse-sticky may point at a behind-the-back pane on a wrap; a real forward neighbor wins.
    if geometric_in_direction && !remembered_in_direction {
        return Some(geometric);
    }
    if cross_axis_gap(current.rect, remembered_rect, direction)
        <= cross_axis_gap(current.rect, geometric_rect, direction)
    {
        Some(remembered)
    } else {
        Some(geometric)
    }
}

fn wrapped_focus_id(
    candidates: &[tiling::PanePlacement],
    current: &tiling::PanePlacement,
    direction: Direction,
    band: Option<FloatRect>,
) -> Option<PaneId> {
    candidates
        .iter()
        .filter(|candidate| candidate.id != current.id)
        .min_by(|a, b| compare_wrap_candidates(current.rect, a.rect, b.rect, direction, band))
        .map(|candidate| candidate.id)
}

fn compare_wrap_candidates(
    current: FloatRect,
    a: FloatRect,
    b: FloatRect,
    direction: Direction,
    band: Option<FloatRect>,
) -> std::cmp::Ordering {
    let rank = |candidate: FloatRect| {
        let (current_start, current_end, candidate_start, candidate_end, opposite_edge) =
            match direction {
                Direction::Left => (
                    current.y,
                    current.y + current.h,
                    candidate.y,
                    candidate.y + candidate.h,
                    -(candidate.x + candidate.w),
                ),
                Direction::Right => (
                    current.y,
                    current.y + current.h,
                    candidate.y,
                    candidate.y + candidate.h,
                    candidate.x,
                ),
                Direction::Up => (
                    current.x,
                    current.x + current.w,
                    candidate.x,
                    candidate.x + candidate.w,
                    -(candidate.y + candidate.h),
                ),
                Direction::Down => (
                    current.x,
                    current.x + current.w,
                    candidate.x,
                    candidate.x + candidate.w,
                    candidate.y,
                ),
            };
        let band_rank = band.map_or((0, 0.0), |band| {
            cross_axis_band_rank(band, candidate, direction)
        });
        let cross_gap = interval_gap(current_start, current_end, candidate_start, candidate_end);
        let center_offset =
            ((candidate_start + candidate_end) - (current_start + current_end)).abs();
        (
            band_rank.0,
            band_rank.1,
            cross_gap,
            opposite_edge,
            center_offset,
        )
    };
    let a = rank(a);
    let b = rank(b);
    a.0.cmp(&b.0)
        .then_with(|| a.1.total_cmp(&b.1))
        .then_with(|| a.2.total_cmp(&b.2))
        .then_with(|| a.3.total_cmp(&b.3))
        .then_with(|| a.4.total_cmp(&b.4))
}

fn is_orthogonal_neighbor(current: FloatRect, candidate: FloatRect, direction: Direction) -> bool {
    directional_score(current, candidate, direction).is_some()
        && cross_axis_overlap(current, candidate, direction) > 0.0
}

fn opposite_direction(direction: Direction) -> Direction {
    match direction {
        Direction::Left => Direction::Right,
        Direction::Right => Direction::Left,
        Direction::Up => Direction::Down,
        Direction::Down => Direction::Up,
    }
}

fn cross_axis_gap(current: FloatRect, candidate: FloatRect, direction: Direction) -> f32 {
    match direction {
        Direction::Left | Direction::Right => interval_gap(
            current.y,
            current.y + current.h,
            candidate.y,
            candidate.y + candidate.h,
        ),
        Direction::Up | Direction::Down => interval_gap(
            current.x,
            current.x + current.w,
            candidate.x,
            candidate.x + candidate.w,
        ),
    }
}

fn cross_axis_band_rank(band: FloatRect, candidate: FloatRect, direction: Direction) -> (u8, f32) {
    if cross_axis_overlap(band, candidate, direction) > 0.0 {
        (0, 0.0)
    } else {
        (1, cross_axis_gap(band, candidate, direction))
    }
}

fn cross_axis_overlap(current: FloatRect, candidate: FloatRect, direction: Direction) -> f32 {
    match direction {
        Direction::Left | Direction::Right => interval_overlap(
            current.y,
            current.y + current.h,
            candidate.y,
            candidate.y + candidate.h,
        ),
        Direction::Up | Direction::Down => interval_overlap(
            current.x,
            current.x + current.w,
            candidate.x,
            candidate.x + candidate.w,
        ),
    }
}

fn interval_gap(a_start: f32, a_end: f32, b_start: f32, b_end: f32) -> f32 {
    if b_end < a_start {
        a_start - b_end
    } else if b_start > a_end {
        b_start - a_end
    } else {
        0.0
    }
}

fn interval_overlap(a_start: f32, a_end: f32, b_start: f32, b_end: f32) -> f32 {
    (a_end.min(b_end) - a_start.max(b_start)).max(0.0)
}

/// Choose the next/right or previous/left neighbour of a closing Scrollable tile. Call this before
/// the pane is marked closing: [`Workspace::tiled_ids`] then still describes the pre-close strip.
pub(crate) fn scrollable_close_neighbor(workspace: &Workspace, id: PaneId) -> Option<PaneId> {
    if workspace.layout_kind != LayoutKind::Scrollable {
        return None;
    }

    let tiled = workspace.tiled_ids();
    let index = tiled.iter().position(|pane_id| *pane_id == id)?;
    tiled.get(index.checked_add(1)?).copied().or_else(|| {
        index
            .checked_sub(1)
            .and_then(|index| tiled.get(index).copied())
    })
}

/// Choose the pane that inherits a closing Dwindle tile's space: its tree sibling, or the sibling
/// subtree's pane nearest the closing tile. Call this before the pane is marked closing, while the
/// tree and placements still describe the pre-close layout.
pub(crate) fn dwindle_close_neighbor(
    state: &State,
    workspace: &Workspace,
    id: PaneId,
) -> Option<PaneId> {
    if workspace.layout_kind != LayoutKind::Dwindle {
        return None;
    }
    let tree = crate::layout::effective_tile_tree(workspace, None)?;
    let leaves = tiling::sibling_leaves(&tree, id)?;
    if let [only] = leaves.as_slice() {
        return Some(*only);
    }
    let reference = reference_pane_rect(state, workspace, id, None)?;
    let candidates: Vec<_> = visible_pane_placements(state, workspace)
        .into_iter()
        .filter(|(pane, _)| leaves.contains(pane))
        .collect();
    closest_pane_to_rect(reference, &candidates)
}

/// Move focus to the next/previous tiled pane in `tiled_ids()` order, wrapping around. If
/// the current focus is floating (not part of the tiled order) it falls back to the first
/// tiled pane. Returns the newly focused id, or `None` when there are no tiled panes.
pub(crate) fn cycle_focus_in_tiled_order(state: &mut State, forward: bool) -> Option<PaneId> {
    if focus_locked_by_fullscreen(state) {
        return None;
    }
    step_focus_in_tiled_order(state, forward, true)
}

/// Step focus one pane along `tiled_ids()` order. Without `wrap`, a step past either end is a
/// no-op instead of jumping to the opposite end.
fn step_focus_in_tiled_order(state: &mut State, forward: bool, wrap: bool) -> Option<PaneId> {
    let ids = state.active_workspace_ref().tiled_ids();
    if ids.is_empty() {
        return None;
    }
    let next = match state
        .focused_pane()
        .and_then(|id| ids.iter().position(|c| *c == id))
    {
        Some(index) if forward => match index + 1 {
            next if next < ids.len() => next,
            _ if wrap => 0,
            _ => return None,
        },
        Some(index) => match index.checked_sub(1) {
            Some(previous) => previous,
            None if wrap => ids.len() - 1,
            None => return None,
        },
        None => 0,
    };
    let id = ids[next];
    focus_pane(state, id);
    Some(id)
}

/// The focused pane and the master it would swap with, or `None` when promoting cannot act:
/// nothing is focused, the focus is fullscreen or not tiled, or it already is the master.
fn promote_target(state: &State) -> Option<(PaneId, PaneId)> {
    let focused = state.focused_pane()?;
    if active_pane_is_fullscreen(state, focused) {
        return None;
    }
    let ids = state.active_workspace_ref().tiled_ids();
    let &master = ids.first()?;
    (master != focused && ids.contains(&focused)).then_some((focused, master))
}

/// Whether [`promote_focused_to_master`] would visibly move the focused pane. Monocle shows one
/// pane at a time, so a swap there only reorders the cycle.
pub(crate) fn can_promote_focused_to_master(state: &State) -> bool {
    state.active_workspace_ref().layout_kind != LayoutKind::Monocle
        && promote_target(state).is_some()
}

/// Swap the focused pane into the master slot (the first tiled pane), exchanging positions
/// with whatever pane is there. No-op for a floating/fullscreen focus, when the focused pane
/// is not tiled, or when it is already the master. Returns `true` when a swap happened.
pub(crate) fn promote_focused_to_master(state: &mut State) -> bool {
    let Some((focused, master)) = promote_target(state) else {
        return false;
    };
    let swapped = {
        let workspace = state.active_workspace_mut();
        if workspace.tile_tree.is_none() {
            workspace.tile_tree = crate::layout::effective_tile_tree(workspace, None);
        }
        let Some(tree) = workspace.tile_tree.as_mut() else {
            return false;
        };
        crate::layout::tiling::swap_tree_leaves(tree, focused, master)
    };
    if !swapped {
        return false;
    }
    if state.scratch_visible {
        state.scratch.focused_pane = Some(focused);
    } else {
        state.current_mut().focused_pane = Some(focused);
    }
    state.active_workspace_mut().focused_pane = Some(focused);
    state.active_workspace_mut().last_move_swap = None;
    state.active_workspace_mut().last_directional_focus = None;
    // Reorder can clip the focused pane under a preserved non-focus anchor.
    sync_scrollable_reveal(state, focused, false);
    true
}

/// Apply the focus-follows-mouse policy for a pane the pointer is over. Returns a full repaint
/// only when focus actually moved.
///
/// Shared by the widget-level `HoverPane` message and by forwarded pane mouse motion. The latter
/// matters because a pane running mouse tracking (an `AnyEvent` TUI) consumes pointer motion in
/// the framework before the per-pane hover callback can run, so without this path on-hover focus
/// would never fire over a full-screen TUI. Only tiled/floating panes in the active workspace
/// participate; the scratchpad keeps its own focus lifecycle and must not hijack `focused_pane`.
pub(crate) fn hover_focus_pane(ctx: &mut Context<AppRoot>, id: PaneId, mods: KeyMods) -> Update {
    if !ctx.state.config.pane.focus_on_hover
        || ctx
            .state
            .config
            .pane
            .focus_on_hover_pause_modifier
            .is_held(mods)
    {
        return Update::none();
    }
    // Hover-focus is ambient: it follows the pointer with no intent behind it. While the app owns
    // the keyboard — the sidebar, or resize/copy/hint mode — that must not override the mode the
    // user deliberately entered. Reaching the sidebar with the mouse means crossing panes, and that
    // transit would otherwise hand the keyboard back before the click arrived. Clicking a pane is
    // still a deliberate act and still leaves, so there is always a way out.
    if ctx.state.sidebar.focused || ctx.state.mode != crate::state::Mode::Normal {
        return Update::none();
    }
    if ctx.state.focused_pane() == Some(id) {
        return Update::none();
    }
    let focusable = ctx
        .state
        .active_workspace_ref()
        .panes
        .iter()
        .any(|pane| pane.id == id && !pane.closing);
    if !focusable {
        return Update::none();
    }
    // Passing over a clipped Scrollable column must not scroll the strip out from under the
    // pointer. Focus moves now; the next key or click re-affirms it through `focus_pane`, which is
    // what brings the column into view.
    focus_pane_in_place(&mut ctx.state, id);
    request_pane_focus(ctx, id);
    crate::ops::welcome::note_focus_switch(ctx, crate::state::TutorialInputKind::Mouse);
    Update::full()
}

pub(crate) fn focus_pane(state: &mut State, id: PaneId) {
    focus_pane_with_reveal(state, id, true);
}

/// Focus `id` without scrolling a Scrollable strip to reveal it. Everywhere else this is
/// [`focus_pane`].
pub(crate) fn focus_pane_in_place(state: &mut State, id: PaneId) {
    focus_pane_with_reveal(state, id, false);
}

fn focus_pane_with_reveal(state: &mut State, id: PaneId, reveal: bool) {
    // Focusing a minimized pane - from the sidebar, an agent jump, or `rozi focus` - brings it back
    // from the tray. Only a client that may change the layout can; any other leaves focus alone.
    if !state.scratch_visible
        && state
            .active_workspace_ref()
            .panes
            .iter()
            .any(|pane| pane.id == id && pane.minimized)
        && (!state.is_controller() || !crate::ops::minimize::restore_in_state(state, id))
    {
        return;
    }
    note_unpinned_focus(state);
    let previous = state.focused_pane();
    let scrollable = state.active_workspace_ref().layout_kind == LayoutKind::Scrollable;
    // Capture before mutation so same-workspace Scrollable focus-scroll can detect a real
    // anchor/viewport change (and overwrite stale None left by resize) without re-arming on
    // reaffirm or when the target is already fully visible.
    let prior_scrollable_anchor = scrollable
        .then(|| {
            let ws = state.active_workspace_ref();
            scrollable_viewport_anchor(ws, &ws.tiled_ids())
        })
        .flatten();
    let prior_reveal_edge = scrollable.then(|| state.active_workspace_ref().scrollable_reveal_edge);
    let reveal_decision = scrollable
        .then(|| {
            if reveal {
                classify_scrollable_reveal(state, id, prior_scrollable_anchor)
            } else {
                Some(ScrollableRevealDecision::Preserve)
            }
        })
        .flatten();
    // Only drop axis sticky when focus actually moves. Framework focus sync (and other
    // re-affirmations of the current pane) call this on every key and must not erase the hint
    // that keeps 4→3→1→4 on the entry row.
    if previous != Some(id) {
        state.active_workspace_mut().last_directional_focus = None;
        crate::ops::spatial::hold_view(state);
    }
    let mut anchored_tiled = false;
    if let Some(pane) = state
        .active_workspace_mut()
        .panes
        .iter_mut()
        .find(|pane| pane.id == id && !pane.closing)
    {
        anchored_tiled = !pane.floating;
        if state.scratch_visible {
            state.scratch.focused_pane = Some(id);
        } else {
            state.current_mut().focused_pane = Some(id);
        }
        state.active_workspace_mut().focused_pane = Some(id);
    }
    acknowledge_pane_if_attended(state, id);
    if anchored_tiled && reveal && crate::ops::spatial::reveal(state, id) {
        state.animation = GeometryAnimation::AxisChange;
    }
    if anchored_tiled {
        if scrollable {
            apply_scrollable_reveal_decision(
                state,
                id,
                prior_scrollable_anchor,
                prior_reveal_edge,
                reveal_decision,
                true,
            );
        } else {
            let ws = state.active_workspace_mut();
            ws.scrollable_anchor = Some(id);
            ws.scrollable_pan_offset = None;
        }
    }
    if previous != state.focused_pane() && state.focused_pane() == Some(id) {
        crate::events::emit(
            state,
            crate::events::Event::new(
                crate::events::EventKind::FocusChanged,
                vec![("pane", id.to_string())],
            ),
        );
    }
}

/// Sync Scrollable local viewport for an already-focused tiled pane (move / reconcile).
/// When `arm_axis_change` is false, animation is left alone for the caller to set.
pub(crate) fn sync_scrollable_reveal(state: &mut State, id: PaneId, arm_axis_change: bool) {
    let ws = state.active_workspace_ref();
    if ws.layout_kind != LayoutKind::Scrollable {
        return;
    }
    if !ws
        .panes
        .iter()
        .any(|pane| pane.id == id && !pane.floating && !pane.closing)
    {
        return;
    }
    let prior_scrollable_anchor = scrollable_viewport_anchor(ws, &ws.tiled_ids());
    let prior_reveal_edge = Some(ws.scrollable_reveal_edge);
    let reveal_decision = classify_scrollable_reveal(state, id, prior_scrollable_anchor);
    apply_scrollable_reveal_decision(
        state,
        id,
        prior_scrollable_anchor,
        prior_reveal_edge,
        reveal_decision,
        arm_axis_change,
    );
}

/// Scroll workspace `index`'s Scrollable strip so tiled pane `id` is in view, leaving focus where
/// it is. Returns whether the viewport moved.
///
/// On screen, the strip scrolls just far enough, as focusing a clipped column does. A workspace
/// that is not on screen has no measured strip, so `id` becomes its anchor and shows when the
/// workspace does. Any other layout, or a floating pane, already shows the pane: nothing changes.
pub(crate) fn reveal_pane(state: &mut State, index: usize, id: PaneId) -> bool {
    let on_screen = !state.scratch_visible && state.current().active_workspace == index;
    let workspace = &state.current().workspaces[index];
    let tiled = workspace.tiled_ids();
    if workspace.layout_kind == LayoutKind::Spatial
        && let Some(viewport) = state.last_viewport.get()
    {
        let bounds = crate::layout::geometry::workspace_tile_bounds(
            state.canvas_bounds_from_terminal_viewport(viewport),
            state.workspace_top_gap(),
        );
        return crate::ops::spatial::reveal_in(
            &mut state.current_mut().workspaces[index],
            id,
            bounds,
        );
    }
    if workspace.layout_kind != LayoutKind::Scrollable || !tiled.contains(&id) {
        return false;
    }
    let prior_anchor = scrollable_viewport_anchor(workspace, &tiled);
    let prior_edge = workspace.scrollable_reveal_edge;
    let prior_pan = workspace.scrollable_pan_offset;
    if on_screen {
        sync_scrollable_reveal(state, id, true);
    } else if prior_anchor != Some(id) {
        let edge = scrollable_reveal_edge_from_order(&tiled, id, prior_anchor, prior_edge);
        state.current_mut().workspaces[index].set_scrollable_viewport(Some(id), edge);
    }
    let workspace = &state.current().workspaces[index];
    scrollable_viewport_anchor(workspace, &tiled) != prior_anchor
        || workspace.scrollable_reveal_edge != prior_edge
        || workspace.scrollable_pan_offset != prior_pan
}

fn apply_scrollable_reveal_decision(
    state: &mut State,
    id: PaneId,
    prior_scrollable_anchor: Option<PaneId>,
    prior_reveal_edge: Option<ScrollableRevealEdge>,
    reveal_decision: Option<ScrollableRevealDecision>,
    arm_axis_change: bool,
) {
    match reveal_decision {
        Some(ScrollableRevealDecision::Preserve) => {
            // Keep the strip put: materialize the pre-focus effective anchor so a
            // None/stale stored value cannot flip the fallback after focus mutates.
            if let Some(anchor) = prior_scrollable_anchor
                && state.active_workspace_ref().scrollable_pan_offset.is_none()
            {
                state.active_workspace_mut().set_scrollable_viewport(
                    Some(anchor),
                    prior_reveal_edge.unwrap_or(ScrollableRevealEdge::Left),
                );
            }
        }
        Some(ScrollableRevealDecision::Align(edge)) => {
            state
                .active_workspace_mut()
                .set_scrollable_viewport(Some(id), edge);
            if arm_axis_change {
                let ws = state.active_workspace_ref();
                let new_anchor = scrollable_viewport_anchor(ws, &ws.tiled_ids());
                let edge_changed = prior_reveal_edge.is_some_and(|prior| prior != edge);
                if new_anchor != prior_scrollable_anchor || edge_changed {
                    state.animation = GeometryAnimation::AxisChange;
                }
            }
        }
        None => {
            state
                .active_workspace_mut()
                .set_scrollable_viewport(Some(id), ScrollableRevealEdge::Left);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScrollableRevealDecision {
    Preserve,
    Align(ScrollableRevealEdge),
}

/// Classify how Scrollable focus should adjust the local viewport before mutation.
///
/// Uses the current rendered visible interval when available; otherwise tiled order relative to
/// the prior effective anchor (leftward → Left, rightward → Right, same → keep current edge).
fn classify_scrollable_reveal(
    state: &State,
    target: PaneId,
    prior_anchor: Option<PaneId>,
) -> Option<ScrollableRevealDecision> {
    let ws = state.active_workspace_ref();
    if ws.layout_kind != LayoutKind::Scrollable {
        return None;
    }
    if !ws
        .panes
        .iter()
        .any(|pane| pane.id == target && !pane.floating && !pane.closing)
    {
        return None;
    }

    let current_edge = ws.scrollable_reveal_edge;
    let tiled = ws.tiled_ids();
    let order_edge =
        || scrollable_reveal_edge_from_order(&tiled, target, prior_anchor, current_edge);

    let Some(geometry) = scrollable_geometry(state, None) else {
        return Some(ScrollableRevealDecision::Align(order_edge()));
    };
    let Some(rect) = placement_for(&geometry.placements, target) else {
        return Some(ScrollableRevealDecision::Align(order_edge()));
    };

    // Cell-safe epsilon: whole-cell placement rounding must not flip containment.
    const EPS: f32 = 0.5;
    let left_clipped = rect.x < geometry.visible_left - EPS;
    let right_clipped = rect.x + rect.w > geometry.visible_right + EPS;
    match (left_clipped, right_clipped) {
        (false, false) => Some(ScrollableRevealDecision::Preserve),
        (true, false) => Some(ScrollableRevealDecision::Align(ScrollableRevealEdge::Left)),
        (false, true) => Some(ScrollableRevealDecision::Align(ScrollableRevealEdge::Right)),
        (true, true) => Some(ScrollableRevealDecision::Align(order_edge())),
    }
}

/// The active Scrollable workspace laid out the way `view::render` draws it, with the horizontal
/// interval that is actually on screen.
struct ScrollableGeometry {
    placements: Vec<crate::layout::tiling::PanePlacement>,
    /// Where the strip starts before it is scrolled: the canonical tile box's left edge.
    strip_left: f32,
    visible_left: f32,
    visible_right: f32,
}

/// Measure the active workspace's Scrollable strip, with `exclude` lifted out of it as a drag does.
/// `None` before the first render or when nothing of the strip is on screen.
fn scrollable_geometry(state: &State, exclude: Option<PaneId>) -> Option<ScrollableGeometry> {
    let viewport = state.last_viewport.get()?;
    // Same allocation path as `view::render`: canonical/letterbox layout + local visible clamp.
    // The scratchpad has no canonical/local split - it is never letterboxed to a controller - so
    // both are the dropdown's own box. Measuring it against the whole canvas instead would place
    // the pane somewhere it is not, and every focus would read as "clipped" and scroll.
    let (letterbox, local) = if state.scratch_visible {
        let dropdown = state.layout_bounds(viewport);
        (dropdown, dropdown)
    } else {
        (
            crate::view::follower_letterbox_bounds(state, viewport),
            state.canvas_bounds_from_terminal_viewport(viewport),
        )
    };
    let top_gap = state.layout_top_gap();
    let placements = workspace_target_rects_excluding_with_visible(
        state.active_workspace_ref(),
        letterbox,
        Some(local),
        exclude,
        top_gap,
        state.tile_gap(),
    );

    let tile_letterbox = workspace_tile_bounds(letterbox, top_gap);
    let tile_local = workspace_tile_bounds(local, top_gap);
    let visible_left = tile_letterbox.x.max(tile_local.x);
    let visible_right = (tile_letterbox.x + tile_letterbox.w).min(tile_local.x + tile_local.w);
    (visible_right > visible_left).then_some(ScrollableGeometry {
        placements,
        strip_left: tile_letterbox.x,
        visible_left,
        visible_right,
    })
}

/// How far the active Scrollable strip is scrolled, in cells, as drawn with `exclude` lifted out.
///
/// Recorded before panes change order so [`settle_scrollable_after_reorder`] can hold the strip
/// still. `None` outside Scrollable or before the first render.
pub(crate) fn scrollable_scroll(state: &State, exclude: Option<PaneId>) -> Option<f32> {
    let ws = state.active_workspace_ref();
    if ws.layout_kind != LayoutKind::Scrollable {
        return None;
    }
    let first = ws.tiled_ids().into_iter().find(|id| Some(*id) != exclude)?;
    let geometry = scrollable_geometry(state, exclude)?;
    let rect = placement_for(&geometry.placements, first)?;
    // The first column starts the strip, so its offset from the unscrolled origin is the scroll.
    Some(geometry.strip_left - rect.x)
}

/// Pin the active Scrollable strip at `scroll`, as laid out with `exclude` lifted out.
///
/// The first remaining column carries the pin: its left edge is the strip's origin in every order,
/// so a pinned scroll survives any reorder of the columns after it.
pub(crate) fn pin_scrollable_scroll(state: &mut State, exclude: Option<PaneId>, scroll: f32) {
    let Some(first) = state
        .active_workspace_ref()
        .tiled_ids()
        .into_iter()
        .find(|id| Some(*id) != exclude)
    else {
        return;
    };
    let Some(geometry) = scrollable_geometry(state, exclude) else {
        return;
    };
    let offset = geometry.strip_left - scroll - geometry.visible_left;
    state.active_workspace_mut().set_scrollable_viewport(
        Some(first),
        ScrollableRevealEdge::LeftOffset(offset.round() as i32),
    );
}

/// The horizontal interval of the active Scrollable strip that is on screen, in canvas cells, as
/// drawn with `exclude` lifted out. `None` outside Scrollable or before the first render.
pub(crate) fn scrollable_visible_span(
    state: &State,
    exclude: Option<PaneId>,
) -> Option<(f32, f32)> {
    if state.active_workspace_ref().layout_kind != LayoutKind::Scrollable {
        return None;
    }
    let geometry = scrollable_geometry(state, exclude)?;
    Some((geometry.visible_left, geometry.visible_right))
}

/// Scroll the active Scrollable strip, as drawn with `exclude` lifted out, just far enough to bring
/// the nearest clipped column on one side fully into view. Returns whether the strip moved; it
/// does not when nothing is clipped on that side.
pub(crate) fn step_scrollable_strip(
    state: &mut State,
    exclude: Option<PaneId>,
    rightward: bool,
) -> bool {
    // Cell-safe epsilon, as in `classify_scrollable_reveal`.
    const EPS: f32 = 0.5;
    let Some(scroll) = scrollable_scroll(state, exclude) else {
        return false;
    };
    let Some(geometry) = scrollable_geometry(state, exclude) else {
        return false;
    };
    let (left, right) = (geometry.visible_left, geometry.visible_right);
    // How far the strip has to scroll to show each clipped column on that side, signed; a column
    // wider than the visible span aligns its near edge instead.
    let mut steps: Vec<(f32, f32)> = geometry
        .placements
        .iter()
        .map(|placement| placement.rect)
        .filter_map(|rect| {
            let delta = if rightward {
                (rect.x + rect.w - right).min(rect.x - left)
            } else {
                -(left - rect.x).min(right - rect.x - rect.w)
            };
            (delta.abs() > EPS && (delta > 0.0) == rightward).then_some((delta.abs(), rect.w))
        })
        .collect();
    steps.sort_by(|a, b| a.0.total_cmp(&b.0));
    // A column that only peeks past the edge by a sliver - a gap's width - is not worth a step of
    // its own: go on to the next one, unless it is the last.
    let Some(distance) = steps
        .iter()
        .find(|(distance, width)| *distance > width / 4.0)
        .or(steps.last())
        .map(|(distance, _)| *distance)
    else {
        return false;
    };
    let delta = if rightward { distance } else { -distance };
    pin_scrollable_scroll(state, exclude, scroll + delta);
    scrollable_scroll(state, exclude).is_some_and(|moved| (moved - scroll).abs() > EPS)
}

/// Settle the Scrollable viewport after `id` moved to a new place in the strip.
///
/// When `id` lands fully visible at `prior_scroll`, the strip stays exactly where it was and only
/// the columns that traded places move. Otherwise it scrolls just far enough to reveal `id`, the
/// same way focusing a clipped column does. Without a recorded scroll this is
/// [`sync_scrollable_reveal`].
pub(crate) fn settle_scrollable_after_reorder(
    state: &mut State,
    id: PaneId,
    prior_scroll: Option<f32>,
) {
    let ws = state.active_workspace_ref();
    if ws.layout_kind != LayoutKind::Scrollable || !ws.tiled_ids().contains(&id) {
        return;
    }
    if let Some(scroll) = prior_scroll {
        pin_scrollable_scroll(state, None, scroll);
    }
    sync_scrollable_reveal(state, id, false);
    // Still pinned on the first column means `id` was visible where it landed. Hand the pin to `id`
    // itself so later changes around it - a neighbor closing, a width resize - keep it in place.
    let ws = state.active_workspace_ref();
    if ws.scrollable_anchor != Some(id)
        && matches!(
            ws.scrollable_reveal_edge,
            ScrollableRevealEdge::LeftOffset(_)
        )
        && let Some(geometry) = scrollable_geometry(state, None)
        && let Some(rect) = placement_for(&geometry.placements, id)
    {
        let offset = rect.x - geometry.visible_left;
        state.active_workspace_mut().set_scrollable_viewport(
            Some(id),
            ScrollableRevealEdge::LeftOffset(offset.round() as i32),
        );
    }
}

/// Reveal edge from tiled order when there is no usable rendered clip side (no viewport, both
/// edges clipped / wider than visible, or degenerate visible interval).
fn scrollable_reveal_edge_from_order(
    tiled: &[PaneId],
    target: PaneId,
    prior: Option<PaneId>,
    current_edge: ScrollableRevealEdge,
) -> ScrollableRevealEdge {
    let target_idx = tiled.iter().position(|id| *id == target);
    let prior_idx = prior.and_then(|id| tiled.iter().position(|pane| *pane == id));
    match (target_idx, prior_idx) {
        (Some(t), Some(p)) if t < p => ScrollableRevealEdge::Left,
        (Some(t), Some(p)) if t > p => ScrollableRevealEdge::Right,
        (Some(_), Some(_)) => current_edge,
        (Some(0), _) | (None, _) => ScrollableRevealEdge::Left,
        (Some(_), None) => ScrollableRevealEdge::Right,
    }
}

pub(crate) fn choose_fallback_focus(state: &mut State) {
    choose_fallback_focus_near(state, state.focused_pane(), None);
}

/// Re-resolve focus after the focused pane became unfocusable, landing on the pane nearest
/// `reference_id` rather than on whichever happens to be first in the list.
///
/// Reads the *active* workspace, so the scratchpad resolves through the same geometry as any
/// other. `reference_rect` is optional because a closing pane's frozen `floating_rect` already
/// records where it sat.
pub(crate) fn choose_fallback_focus_near(
    state: &mut State,
    reference_id: Option<PaneId>,
    reference_rect: Option<FloatRect>,
) {
    // Resolved under one immutable borrow, applied after it ends: the write targets differ per
    // branch, and the scratchpad aliases `focused_pane()` onto the workspace's own field.
    enum Fallback {
        MirrorToWorkspace(PaneId),
        MirrorToState(PaneId),
        Both(Option<PaneId>),
    }
    let fallback = {
        let workspace = state.active_workspace_ref();
        let live = |id: PaneId| {
            workspace
                .panes
                .iter()
                .any(|pane| pane.id == id && !pane.closing)
        };
        if let Some(focused) = state.focused_pane().filter(|id| live(*id)) {
            Fallback::MirrorToWorkspace(focused)
        } else if let Some(focused) = workspace.focused_pane.filter(|id| live(*id)) {
            Fallback::MirrorToState(focused)
        } else {
            Fallback::Both(
                reference_id
                    .and_then(|reference_id| {
                        focus_near_pane_in_workspace(state, workspace, reference_id, reference_rect)
                    })
                    .or_else(|| first_visible_pane(workspace)),
            )
        }
    };

    match fallback {
        Fallback::MirrorToWorkspace(focused) => {
            state.active_workspace_mut().focused_pane = Some(focused);
        }
        Fallback::MirrorToState(focused) => state.set_focused_pane(Some(focused)),
        Fallback::Both(focus) => {
            state.active_workspace_mut().focused_pane = focus;
            state.set_focused_pane(focus);
        }
    }
}

pub(crate) fn first_visible_pane(workspace: &Workspace) -> Option<PaneId> {
    workspace
        .panes
        .iter()
        .find(|pane| !pane.closing)
        .map(|pane| pane.id)
}

pub(crate) fn focus_near_pane_in_workspace(
    state: &State,
    workspace: &Workspace,
    reference_id: PaneId,
    reference_rect: Option<FloatRect>,
) -> Option<PaneId> {
    let reference = reference_pane_rect(state, workspace, reference_id, reference_rect)?;
    let candidates: Vec<_> = visible_pane_placements(state, workspace)
        .into_iter()
        .filter(|(id, _)| *id != reference_id)
        .collect();
    closest_pane_to_rect(reference, &candidates)
}

/// The boxes `workspace` tiles and floats inside, plus its tile top gap. Helpers here are handed a
/// workspace rather than reading the active one, so the scratchpad is recognized by identity.
fn workspace_layout_boxes(
    state: &State,
    workspace: &Workspace,
    viewport: Rect,
) -> (FloatRect, FloatRect, f32) {
    let canvas = state.canvas_bounds_from_terminal_viewport(viewport);
    if std::ptr::eq(workspace, &state.scratch) {
        (
            crate::scratchpad::deployed_rect(state, viewport),
            canvas,
            0.0,
        )
    } else {
        (canvas, canvas, state.workspace_top_gap())
    }
}

pub(crate) fn visible_pane_placements(
    state: &State,
    workspace: &Workspace,
) -> Vec<(PaneId, FloatRect)> {
    if let Some(viewport) = state.last_viewport.get() {
        let (bounds, floating_bounds, top_gap) = workspace_layout_boxes(state, workspace, viewport);
        let placements = workspace_target_rects_with_float_bounds(
            workspace,
            bounds,
            floating_bounds,
            top_gap,
            state.tile_gap(),
        );
        return workspace
            .panes
            .iter()
            .filter(|pane| !pane.closing)
            .filter_map(|pane| placement_for(&placements, pane.id).map(|rect| (pane.id, rect)))
            .collect();
    }

    workspace
        .panes
        .iter()
        .filter(|pane| !pane.closing && !pane.minimized)
        .map(|pane| (pane.id, pane.floating_rect))
        .collect()
}

pub(crate) fn reference_pane_rect(
    state: &State,
    workspace: &Workspace,
    id: PaneId,
    override_rect: Option<FloatRect>,
) -> Option<FloatRect> {
    if let Some(rect) = override_rect {
        return Some(rect);
    }
    if let Some(viewport) = state.last_viewport.get() {
        let (bounds, floating_bounds, top_gap) = workspace_layout_boxes(state, workspace, viewport);
        let placements = workspace_target_rects_with_float_bounds(
            workspace,
            bounds,
            floating_bounds,
            top_gap,
            state.tile_gap(),
        );
        if let Some(rect) = placement_for(&placements, id) {
            return Some(rect);
        }
    }
    workspace
        .panes
        .iter()
        .find(|pane| pane.id == id)
        .map(|pane| pane.floating_rect)
}

pub(crate) fn active_pane_mut(state: &mut State, id: PaneId) -> Option<&mut Pane> {
    state
        .active_workspace_mut()
        .panes
        .iter_mut()
        .find(|pane| pane.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::layout::model::LayoutKind;
    use crate::layout::tiling::{append_tiled_window, collect_tree_leaves};
    use crate::layout::workspace_target_rects_with_visible_bounds;
    use crate::state::Pane;
    use tui_lipan::Theme;

    fn state_with_tiled(ids: &[PaneId]) -> State {
        let mut state = State::new(Config::default(), Theme::default());
        // State::new seeds pane 1; clear and rebuild a deterministic tiled set.
        state.current_mut().workspaces[0].panes.clear();
        state.current_mut().workspaces[0].tile_tree = None;
        let rect = FloatRect {
            x: 0.0,
            y: 0.0,
            w: 80.0,
            h: 24.0,
        };
        for &id in ids {
            state.current_mut().workspaces[0]
                .panes
                .push(Pane::new(id, 100, rect));
            append_tiled_window(&mut state.current_mut().workspaces[0], id);
        }
        state.current_mut().next_pane_id = ids.iter().copied().max().unwrap_or(0) + 1;
        state
    }

    /// Input outranks the focus flags. A keystroke landing in a pane is the user sitting at it, so it
    /// answers the mark even when the host window never reported focus - otherwise a terminal that
    /// does not send focus events leaves a mark no amount of typing can clear.
    #[test]
    fn input_acknowledges_a_pane_the_window_focus_gate_would_refuse() {
        let mut state = state_with_tiled(&[1]);
        state.current_mut().focused_pane = Some(1);
        state.current_mut().workspaces[0].focused_pane = Some(1);
        state.window_focused = false;
        {
            let pane = &mut state.current_mut().workspaces[0].panes[0];
            pane.activity.has_unseen_output = true;
            pane.terminal.finished_unseen = true;
            pane.terminal.error_unseen = true;
        }

        assert!(!acknowledge_pane_if_attended(&mut state, 1));
        assert!(
            state.current().workspaces[0].panes[0]
                .terminal
                .finished_unseen
        );

        assert!(acknowledge_pane_input(&mut state, 1));
        let pane = &state.current().workspaces[0].panes[0];
        assert!(!pane.terminal.finished_unseen);
        assert!(!pane.terminal.error_unseen);
        assert!(!pane.activity.has_unseen_output);
    }

    /// Resolved across namespaces, so a popup or scratchpad pane answers input like any other. A
    /// lookup restricted to the active workspace refuses those panes without saying so.
    #[test]
    fn input_acknowledges_a_pane_outside_the_active_workspace() {
        let mut state = state_with_tiled(&[1]);
        let mut pane = Pane::new(
            9,
            100,
            FloatRect {
                x: 0.0,
                y: 0.0,
                w: 80.0,
                h: 24.0,
            },
        );
        pane.terminal.finished_unseen = true;
        state.scratch.panes.push(pane);

        assert!(acknowledge_pane_input(&mut state, 9));
        assert!(!state.scratch.panes[0].terminal.finished_unseen);
    }

    /// Switching to a marked workspace is the user asking which pane it was. The mark is the answer,
    /// so arriving must not consume it - only focusing the pane there does.
    #[test]
    fn switching_to_a_marked_workspace_shows_the_mark_without_answering_it() {
        let mut state = state_with_tiled(&[1]);
        let marked = 2;
        let rect = FloatRect {
            x: 0.0,
            y: 0.0,
            w: 80.0,
            h: 24.0,
        };
        let mut pane = Pane::new(marked, 100, rect);
        pane.activity.has_unseen_output = true;
        pane.activity.bell = true;
        pane.terminal.finished_unseen = true;
        state.current_mut().workspaces[1].panes.push(pane);
        append_tiled_window(&mut state.current_mut().workspaces[1], marked);
        state.current_mut().workspaces[1].focused_pane = Some(marked);

        switch_workspace(&mut state, 1);
        assert_eq!(state.focused_pane(), Some(marked));
        let pane = &state.current().workspaces[1].panes[0];
        assert!(pane.activity.has_unseen_output);
        assert!(pane.activity.bell);
        assert!(
            pane.terminal.finished_unseen,
            "arriving on the workspace must leave the mark that identifies the pane"
        );

        focus_pane(&mut state, marked);
        let pane = &state.current().workspaces[1].panes[0];
        assert!(!pane.activity.has_unseen_output);
        assert!(!pane.activity.bell);
        assert!(!pane.terminal.finished_unseen);
    }

    /// The session hears of focus as it changes, and a new connection hears of it unasked.
    #[test]
    fn the_session_is_told_whether_the_person_is_here() {
        crate::test_support::on_large_stack(|| {
            use crate::AppRoot;
            use crate::session::client::{ClientOutbound, SessionClient};
            use crate::session::protocol::ClientMessage;
            use tui_lipan::TestBackend;

            let told = |sent: &std::sync::mpsc::Receiver<ClientOutbound>| -> Vec<Option<bool>> {
                sent.try_iter()
                    .filter_map(|sent| match sent {
                        ClientOutbound::Control(ClientMessage::ReportPresence {
                            focused, ..
                        }) => Some(focused),
                        _ => None,
                    })
                    .collect()
            };
            let mut backend = TestBackend::new(AppRoot::default());
            let (client, sent) = SessionClient::test_channel();
            backend.state_mut().current_mut().session_client = Some(client);
            backend.dispatch(crate::Msg::ThemeTick).unwrap();
            assert_eq!(told(&sent), [None], "the terminal said nothing yet");
            backend.set_window_focused(false).unwrap();
            assert_eq!(told(&sent), [Some(false)]);
            backend.dispatch(crate::Msg::ThemeTick).unwrap();
            assert_eq!(told(&sent), []);

            let (client, sent) = SessionClient::test_channel();
            backend.state_mut().current_mut().session_client = Some(client);
            backend.dispatch(crate::Msg::ThemeTick).unwrap();
            assert_eq!(told(&sent), [Some(false)], "it reconnected");
        });
    }

    /// Typing into the pane of an agent that waits tells the session so, though it stays blocked.
    #[test]
    fn the_session_is_told_of_a_waiting_agent_the_person_looked_at() {
        use crate::session::client::{ClientOutbound, SessionClient};
        use crate::session::protocol::DetectedAgentState::{Blocked, Working};
        use crate::session::protocol::{
            AgentIdentity, AgentRecord, AgentRef, ClientMessage, DetectedAgent,
        };

        for (state_now, read_only, looks) in
            [(Blocked, false, 1), (Working, false, 0), (Blocked, true, 0)]
        {
            let mut state = crate::state::State::new(
                crate::config::Config::default(),
                tui_lipan::Theme::default(),
            );
            let (client, sent) = SessionClient::test_channel();
            state.current_mut().session_client = Some(client);
            state.current_mut().reconnect_read_only = read_only;
            let pane = &mut state.current_mut().workspaces[0].panes[0];
            let id = pane.id;
            pane.terminal.detected_agent = Some(DetectedAgent {
                blocker: None,
                agent: AgentIdentity::new("claude", "Claude Code").into(),
                state: state_now,
            });
            pane.agents = vec![AgentRecord {
                reference: AgentRef::for_test(id, 1, None),
                completions: 0,
                answered: 0,
                held: 0,
                awaiting: 0,
                helper: false,
                follow_ups: None,
                seen: Some(0),
                request_task: None,
                task_updated_at_unix_ms: None,
                handle: None,
            }];
            for _ in 0..3 {
                acknowledge_pane_input(&mut state, id);
            }
            let told: Vec<_> = sent
                .try_iter()
                .filter_map(|sent| match sent {
                    ClientOutbound::Control(ClientMessage::ReportPresence {
                        looked_at, ..
                    }) => Some(looked_at.len()),
                    _ => None,
                })
                .collect();
            assert_eq!(
                told,
                vec![1; looks],
                "{state_now:?}, read only: {read_only}"
            );
        }
    }

    /// Returning to the window is looking, not answering: the mark has to survive it and wait for a
    /// key, which is the whole point of showing it on the pane the user was already sitting in.
    #[test]
    fn window_focus_gain_preserves_attention_until_a_key_answers_it() {
        crate::test_support::on_large_stack(|| {
            use crate::AppRoot;
            use tui_lipan::{KeyCode, KeyEvent, KeyMods, TestBackend};

            let mut backend = TestBackend::new(AppRoot::default());
            let pane_id = backend
                .state()
                .current()
                .focused_pane
                .expect("fresh pane focus");
            let other_id = 2;
            let rect = backend.state().current().workspaces[0].panes[0].floating_rect;
            backend.state_mut().current_mut().workspaces[0]
                .panes
                .push(Pane::new(other_id, 100, rect));
            for pane in &mut backend.state_mut().current_mut().workspaces[0].panes {
                pane.activity.has_unseen_output = true;
                pane.activity.bell = true;
                pane.terminal.finished_unseen = true;
            }

            backend
                .set_window_focused(false)
                .expect("lose host-window focus");
            backend
                .set_window_focused(true)
                .expect("gain host-window focus");

            {
                let selected = backend.state().current().workspaces[0]
                    .panes
                    .iter()
                    .find(|pane| pane.id == pane_id)
                    .expect("selected pane");
                assert!(selected.activity.has_unseen_output);
                assert!(selected.activity.bell);
                assert!(selected.terminal.finished_unseen);
            }

            backend
                .dispatch(crate::Msg::PaneKey(
                    pane_id,
                    KeyEvent::new(KeyCode::Char('x'), KeyMods::NONE),
                ))
                .expect("type into the focused pane");

            let panes = &backend.state().current().workspaces[0].panes;
            let selected = panes
                .iter()
                .find(|pane| pane.id == pane_id)
                .expect("selected pane");
            assert!(!selected.activity.has_unseen_output);
            assert!(!selected.activity.bell);
            assert!(!selected.terminal.finished_unseen);
            let other = panes
                .iter()
                .find(|pane| pane.id == other_id)
                .expect("other pane");
            assert!(other.activity.has_unseen_output);
            assert!(other.activity.bell);
            assert!(other.terminal.finished_unseen);
        });
    }

    /// A focus change driven from off-screen (control socket, layout reconciliation) is not the user
    /// looking, so it acknowledges nothing while the window is away — and still nothing when the
    /// window comes back. Only focusing the pane with the window present answers it.
    #[test]
    fn background_programmatic_focus_preserves_attention_until_the_pane_is_focused_in_view() {
        crate::test_support::on_large_stack(|| {
            use crate::AppRoot;
            use tui_lipan::TestBackend;

            let mut backend = TestBackend::new(AppRoot::default());
            let target = 2;
            let rect = backend.state().current().workspaces[0].panes[0].floating_rect;
            let mut pane = Pane::new(target, 100, rect);
            pane.activity.has_unseen_output = true;
            pane.activity.bell = true;
            pane.terminal.finished_unseen = true;
            backend.state_mut().current_mut().workspaces[0]
                .panes
                .push(pane);
            let original = backend.state_mut().current_mut().workspaces[0]
                .panes
                .iter_mut()
                .find(|pane| pane.id != target)
                .expect("original pane");
            original.activity.has_unseen_output = true;
            original.activity.bell = true;
            original.terminal.finished_unseen = true;

            backend
                .set_window_focused(false)
                .expect("lose host-window focus");
            focus_pane(backend.state_mut(), target);
            let target_pane = backend.state().current().workspaces[0]
                .panes
                .iter()
                .find(|pane| pane.id == target)
                .expect("target pane");
            assert!(target_pane.activity.has_unseen_output);
            assert!(target_pane.activity.bell);
            assert!(target_pane.terminal.finished_unseen);

            backend
                .set_window_focused(true)
                .expect("gain host-window focus");
            {
                let target_pane = backend.state().current().workspaces[0]
                    .panes
                    .iter()
                    .find(|pane| pane.id == target)
                    .expect("target pane");
                assert!(target_pane.activity.has_unseen_output);
                assert!(target_pane.activity.bell);
                assert!(target_pane.terminal.finished_unseen);
            }

            // Clicking or navigating to the pane while the window is present: the deliberate
            // focus act that does answer it.
            focus_pane(backend.state_mut(), target);
            let target_pane = backend.state().current().workspaces[0]
                .panes
                .iter()
                .find(|pane| pane.id == target)
                .expect("target pane");
            assert!(!target_pane.activity.has_unseen_output);
            assert!(!target_pane.activity.bell);
            assert!(!target_pane.terminal.finished_unseen);
            let original = backend.state().current().workspaces[0]
                .panes
                .iter()
                .find(|pane| pane.id != target)
                .expect("original pane");
            assert!(original.activity.has_unseen_output);
            assert!(original.activity.bell);
            assert!(original.terminal.finished_unseen);
        });
    }

    fn state_with_floating(placements: &[(PaneId, FloatRect)]) -> State {
        let ids = placements.iter().map(|(id, _)| *id).collect::<Vec<_>>();
        let mut state = state_with_tiled(&ids);
        for pane in &mut state.current_mut().workspaces[0].panes {
            pane.floating = true;
            pane.floating_rect = placements
                .iter()
                .find_map(|(id, rect)| (*id == pane.id).then_some(*rect))
                .expect("pane placement");
        }
        state
    }

    fn assert_directional_sequence(
        placements: &[(PaneId, FloatRect)],
        start: PaneId,
        directions: &[Direction],
        expected: &[PaneId],
    ) {
        let viewport = Rect {
            x: 0,
            y: 0,
            w: 100,
            h: 30,
        };
        let mut state = state_with_floating(placements);
        state.current_mut().focused_pane = Some(start);
        for (step, (&direction, &expected)) in directions.iter().zip(expected).enumerate() {
            let from = state.current().focused_pane;
            assert_eq!(
                focus_in_direction(&mut state, direction, viewport),
                Some(expected),
                "step {step}: {direction:?} from {from:?}"
            );
        }
    }

    #[test]
    fn cycle_focus_wraps_in_both_directions() {
        let mut state = state_with_tiled(&[1, 2, 3]);
        state.current_mut().focused_pane = Some(2);
        assert_eq!(cycle_focus_in_tiled_order(&mut state, true), Some(3));
        assert_eq!(cycle_focus_in_tiled_order(&mut state, true), Some(1));
        assert_eq!(cycle_focus_in_tiled_order(&mut state, false), Some(3));
    }

    /// A strip's cross axis has no tile ahead of any other, so the key finds nothing rather than
    /// bouncing between the two panes that happened to sort first. Tab still walks the full order.
    #[test]
    fn strip_cross_axis_focus_finds_no_tile() {
        let viewport = Rect {
            x: 0,
            y: 0,
            w: 100,
            h: 30,
        };
        for (kind, cross) in [
            (LayoutKind::Columns, [Direction::Up, Direction::Down]),
            (LayoutKind::Rows, [Direction::Left, Direction::Right]),
            (LayoutKind::Scrollable, [Direction::Up, Direction::Down]),
        ] {
            let mut state = state_with_tiled(&[1, 2, 3, 4, 5]);
            state.current_mut().workspaces[0].layout_kind = kind;
            state.current_mut().focused_pane = Some(3);

            for direction in cross {
                assert_eq!(
                    focus_in_direction(&mut state, direction, viewport),
                    None,
                    "{kind:?} must not move focus {direction:?}"
                );
                assert_eq!(
                    state.current().focused_pane,
                    Some(3),
                    "{kind:?} must leave focus put on {direction:?}"
                );
            }
        }
    }

    /// Columns and Rows still reach every pane along the main axis and still wrap at the edges.
    #[test]
    fn strip_main_axis_focus_still_reaches_every_pane() {
        let viewport = Rect {
            x: 0,
            y: 0,
            w: 100,
            h: 30,
        };
        for (kind, forward) in [
            (LayoutKind::Columns, Direction::Right),
            (LayoutKind::Rows, Direction::Down),
        ] {
            let mut state = state_with_tiled(&[1, 2, 3, 4, 5]);
            state.current_mut().workspaces[0].layout_kind = kind;
            state.current_mut().focused_pane = Some(1);

            for expected in [2, 3, 4, 5, 1] {
                assert_eq!(
                    focus_in_direction(&mut state, forward, viewport),
                    Some(expected),
                    "{kind:?} main axis reaches every pane and wraps"
                );
            }
        }
    }

    /// Scrollable's strip has real ends: focus walks it but stops at the first and last column
    /// instead of panning across the whole strip to the other end.
    #[test]
    fn scrollable_main_axis_focus_stops_at_the_ends_of_the_strip() {
        let viewport = Rect {
            x: 0,
            y: 0,
            w: 100,
            h: 30,
        };
        let mut state = state_with_tiled(&[1, 2, 3]);
        state.current_mut().workspaces[0].layout_kind = LayoutKind::Scrollable;
        state.current_mut().focused_pane = Some(1);

        assert_eq!(
            focus_in_direction(&mut state, Direction::Left, viewport),
            None,
            "Left from the first column must not wrap to the last"
        );
        assert_eq!(state.current().focused_pane, Some(1));
        for expected in [2, 3] {
            assert_eq!(
                focus_in_direction(&mut state, Direction::Right, viewport),
                Some(expected)
            );
        }
        assert_eq!(
            focus_in_direction(&mut state, Direction::Right, viewport),
            None,
            "Right from the last column must not wrap to the first"
        );
        assert_eq!(state.current().focused_pane, Some(3));
    }

    /// Suppressing the wrap must not strand floating panes: one genuinely above the columns is
    /// still found, because that goes through ordinary directional scoring.
    #[test]
    fn strip_cross_axis_still_reaches_a_floating_pane_across_it() {
        let viewport = Rect {
            x: 0,
            y: 0,
            w: 100,
            h: 30,
        };
        let mut state = state_with_tiled(&[1, 2, 3]);
        state.current_mut().workspaces[0].layout_kind = LayoutKind::Columns;
        state.current_mut().focused_pane = Some(2);

        // Park pane 3 as a floating window over the top strip of the canvas.
        let floating = FloatRect {
            x: 0.0,
            y: 0.0,
            w: 100.0,
            h: 6.0,
        };
        for pane in &mut state.current_mut().workspaces[0].panes {
            if pane.id == 3 {
                pane.floating = true;
                pane.floating_rect = floating;
            }
        }

        assert_eq!(
            focus_in_direction(&mut state, Direction::Up, viewport),
            Some(3),
            "a floating pane above the columns is still reachable"
        );
    }

    /// Monocle stacks every tile on one rect, so geometric scoring cannot separate the panes and
    /// used to bounce focus between two of them. Directional keys walk the whole stack instead.
    #[test]
    fn monocle_directional_focus_reaches_every_pane() {
        let viewport = Rect {
            x: 0,
            y: 0,
            w: 100,
            h: 30,
        };
        let mut state = state_with_tiled(&[1, 2, 3, 4, 5]);
        state.current_mut().workspaces[0].layout_kind = LayoutKind::Monocle;
        state.current_mut().focused_pane = Some(1);

        for expected in [2, 3, 4, 5, 1] {
            assert_eq!(
                focus_in_direction(&mut state, Direction::Right, viewport),
                Some(expected)
            );
        }
        assert_eq!(
            focus_in_direction(&mut state, Direction::Down, viewport),
            Some(2)
        );
        for expected in [1, 5, 4] {
            assert_eq!(
                focus_in_direction(&mut state, Direction::Left, viewport),
                Some(expected)
            );
        }
        assert_eq!(
            focus_in_direction(&mut state, Direction::Up, viewport),
            Some(3)
        );
    }

    #[test]
    fn monocle_focus_without_wrap_stops_at_the_ends_of_the_stack() {
        let viewport = Rect {
            x: 0,
            y: 0,
            w: 100,
            h: 30,
        };
        let mut state = state_with_tiled(&[1, 2, 3]);
        state.current_mut().workspaces[0].layout_kind = LayoutKind::Monocle;
        state.current_mut().focused_pane = Some(3);

        assert_eq!(
            focus_in_direction_no_wrap(&mut state, Direction::Right, viewport),
            None
        );
        assert_eq!(state.current().focused_pane, Some(3));
        for expected in [2, 1] {
            assert_eq!(
                focus_in_direction_no_wrap(&mut state, Direction::Left, viewport),
                Some(expected)
            );
        }
        assert_eq!(
            focus_in_direction_no_wrap(&mut state, Direction::Left, viewport),
            None
        );
    }

    /// A fullscreen pane hides every tile behind it, so moving focus off it would put the keyboard
    /// on a pane the user cannot see. Both movement styles stay put until fullscreen is toggled off.
    #[test]
    fn fullscreen_pins_focus_to_the_pane_covering_the_workspace() {
        let viewport = Rect {
            x: 0,
            y: 0,
            w: 100,
            h: 30,
        };
        let mut state = state_with_tiled(&[1, 2, 3]);
        state.current_mut().focused_pane = Some(2);
        state.current_mut().workspaces[0].panes[1].fullscreen = true;

        assert_eq!(
            focus_in_direction(&mut state, Direction::Left, viewport),
            None
        );
        assert_eq!(
            focus_in_direction_no_wrap(&mut state, Direction::Right, viewport),
            None
        );
        assert_eq!(cycle_focus_in_tiled_order(&mut state, true), None);
        assert_eq!(state.current().focused_pane, Some(2));

        // Leaving fullscreen releases the lock.
        state.current_mut().workspaces[0].panes[1].fullscreen = false;
        assert!(cycle_focus_in_tiled_order(&mut state, true).is_some());
    }

    /// The lock follows the focused pane, not the workspace: a fullscreen pane in the background
    /// (its own workspace is not active, or the focus sits elsewhere) must not freeze navigation.
    #[test]
    fn a_fullscreen_pane_that_is_not_focused_does_not_lock_focus() {
        let mut state = state_with_tiled(&[1, 2, 3]);
        state.current_mut().focused_pane = Some(2);
        state.current_mut().workspaces[0].panes[0].fullscreen = true;

        assert_eq!(cycle_focus_in_tiled_order(&mut state, true), Some(3));
    }

    #[test]
    fn directional_focus_can_disable_edge_wrapping() {
        let viewport = Rect {
            x: 0,
            y: 0,
            w: 100,
            h: 30,
        };
        let mut state = state_with_tiled(&[1, 2]);
        state.current_mut().focused_pane = Some(2);

        assert_eq!(
            focus_in_direction_no_wrap(&mut state, Direction::Right, viewport),
            None
        );
        assert_eq!(state.current().focused_pane, Some(2));

        assert_eq!(
            focus_in_direction(&mut state, Direction::Right, viewport),
            Some(1)
        );
        assert_eq!(state.current().focused_pane, Some(1));
    }

    #[test]
    fn directional_focus_wraps_within_the_same_row_or_column() {
        let viewport = Rect {
            x: 0,
            y: 0,
            w: 100,
            h: 30,
        };
        let mut state = state_with_tiled(&[1, 2, 3, 4]);
        state.current_mut().workspaces[0].layout_kind = LayoutKind::Grid;

        state.current_mut().focused_pane = Some(2);
        assert_eq!(
            focus_in_direction(&mut state, Direction::Right, viewport),
            Some(1)
        );

        state.current_mut().focused_pane = Some(1);
        assert_eq!(
            focus_in_direction(&mut state, Direction::Left, viewport),
            Some(2)
        );

        state.current_mut().focused_pane = Some(3);
        assert_eq!(
            focus_in_direction(&mut state, Direction::Down, viewport),
            Some(1)
        );

        state.current_mut().focused_pane = Some(1);
        assert_eq!(
            focus_in_direction(&mut state, Direction::Up, viewport),
            Some(3)
        );
    }

    /// Layout shaped like:
    /// ```text
    ///   |   2
    /// 1 |-------
    ///   | 3 | 4
    /// ```
    /// Edge wrap from the spanning pane stays on the entry row: 4→3→1→4 and 3→4→1→3.
    #[test]
    fn directional_focus_escapes_peer_axis_sticky_when_neighbor_lies_ahead() {
        let viewport = Rect {
            x: 0,
            y: 0,
            w: 100,
            h: 30,
        };
        let layout = [
            (
                1,
                FloatRect {
                    x: 0.0,
                    y: 0.0,
                    w: 49.0,
                    h: 29.0,
                },
            ),
            (
                2,
                FloatRect {
                    x: 51.0,
                    y: 0.0,
                    w: 49.0,
                    h: 14.0,
                },
            ),
            (
                3,
                FloatRect {
                    x: 51.0,
                    y: 15.0,
                    w: 24.0,
                    h: 14.0,
                },
            ),
            (
                4,
                FloatRect {
                    x: 76.0,
                    y: 15.0,
                    w: 24.0,
                    h: 14.0,
                },
            ),
        ];

        assert_directional_sequence(&layout, 2, &[Direction::Right], &[1]);
        assert_directional_sequence(&layout, 4, &[Direction::Left], &[3]);
        assert_directional_sequence(
            &layout,
            4,
            &[
                Direction::Left,
                Direction::Left,
                Direction::Left,
                Direction::Left,
                Direction::Left,
            ],
            &[3, 1, 4, 3, 1],
        );
        assert_directional_sequence(
            &layout,
            3,
            &[
                Direction::Right,
                Direction::Right,
                Direction::Right,
                Direction::Right,
                Direction::Right,
            ],
            &[4, 1, 3, 4, 1],
        );
        assert_directional_sequence(&layout, 2, &[Direction::Right, Direction::Left], &[1, 2]);
        assert_directional_sequence(
            &layout,
            3,
            &[Direction::Right, Direction::Left, Direction::Left],
            &[4, 3, 1],
        );
        assert_directional_sequence(
            &layout,
            2,
            &[
                Direction::Down,
                Direction::Left,
                Direction::Right,
                Direction::Right,
            ],
            &[3, 1, 3, 4],
        );

        let mut state = state_with_floating(&layout);
        state.current_mut().focused_pane = Some(3);
        assert_eq!(
            focus_in_direction(&mut state, Direction::Left, viewport),
            Some(1)
        );

        // Framework focus sync re-affirms the current pane between keys; that must not erase the
        // entry-row band that makes the next Left wrap to 4 instead of 2.
        assert_directional_sequence(&layout, 4, &[Direction::Left, Direction::Left], &[3, 1]);
        let mut state = state_with_floating(&layout);
        state.current_mut().focused_pane = Some(4);
        assert_eq!(
            focus_in_direction(&mut state, Direction::Left, viewport),
            Some(3)
        );
        assert_eq!(
            focus_in_direction(&mut state, Direction::Left, viewport),
            Some(1)
        );
        focus_pane(&mut state, 1);
        assert!(
            state
                .active_workspace_ref()
                .last_directional_focus
                .is_some()
        );
        assert_eq!(
            focus_in_direction(&mut state, Direction::Left, viewport),
            Some(4)
        );
    }

    #[test]
    fn directional_focus_returns_to_the_pane_that_entered_a_spanning_pane() {
        let viewport = Rect {
            x: 0,
            y: 0,
            w: 100,
            h: 30,
        };
        let vertical = [
            (
                1,
                FloatRect {
                    x: 0.0,
                    y: 0.0,
                    w: 49.0,
                    h: 14.0,
                },
            ),
            (
                2,
                FloatRect {
                    x: 51.0,
                    y: 0.0,
                    w: 49.0,
                    h: 14.0,
                },
            ),
            (
                3,
                FloatRect {
                    x: 0.0,
                    y: 15.0,
                    w: 100.0,
                    h: 14.0,
                },
            ),
        ];
        for source in [1, 2] {
            let mut state = state_with_floating(&vertical);
            state.current_mut().focused_pane = Some(source);
            assert_eq!(
                focus_in_direction(&mut state, Direction::Down, viewport),
                Some(3)
            );
            assert_eq!(
                focus_in_direction(&mut state, Direction::Up, viewport),
                Some(source)
            );
        }
        let mut state = state_with_floating(&vertical);
        state.current_mut().focused_pane = Some(3);
        // Full-width spanning pane: Left has no orthogonal neighbor, so wrap hits the rightmost
        // top pane first, then steps left across that row.
        assert_eq!(
            focus_in_direction(&mut state, Direction::Left, viewport),
            Some(2)
        );
        assert_eq!(
            focus_in_direction(&mut state, Direction::Left, viewport),
            Some(1)
        );
        // Reverse returns to the entry sibling; continuing wraps within the entry band.
        assert_directional_sequence(
            &vertical,
            2,
            &[Direction::Down, Direction::Up, Direction::Down],
            &[3, 2, 3],
        );
        assert_directional_sequence(&vertical, 2, &[Direction::Down, Direction::Down], &[3, 2]);

        let horizontal = [
            (
                1,
                FloatRect {
                    x: 0.0,
                    y: 0.0,
                    w: 49.0,
                    h: 14.0,
                },
            ),
            (
                2,
                FloatRect {
                    x: 0.0,
                    y: 15.0,
                    w: 49.0,
                    h: 14.0,
                },
            ),
            (
                3,
                FloatRect {
                    x: 51.0,
                    y: 0.0,
                    w: 49.0,
                    h: 29.0,
                },
            ),
        ];
        for source in [1, 2] {
            let mut state = state_with_floating(&horizontal);
            state.current_mut().focused_pane = Some(source);
            assert_eq!(
                focus_in_direction(&mut state, Direction::Right, viewport),
                Some(3)
            );
            assert_eq!(
                focus_in_direction(&mut state, Direction::Left, viewport),
                Some(source)
            );
        }
        let mut state = state_with_floating(&horizontal);
        state.current_mut().focused_pane = Some(3);
        assert_eq!(
            focus_in_direction(&mut state, Direction::Up, viewport),
            Some(2)
        );
        assert_eq!(
            focus_in_direction(&mut state, Direction::Up, viewport),
            Some(1)
        );
        assert_directional_sequence(
            &horizontal,
            2,
            &[Direction::Right, Direction::Left, Direction::Right],
            &[3, 2, 3],
        );
        assert_directional_sequence(
            &horizontal,
            2,
            &[Direction::Right, Direction::Right],
            &[3, 2],
        );
        assert_directional_sequence(
            &horizontal,
            3,
            &[Direction::Up, Direction::Down, Direction::Up],
            &[2, 1, 2],
        );
        assert_directional_sequence(
            &horizontal,
            3,
            &[Direction::Down, Direction::Up, Direction::Down],
            &[1, 2, 1],
        );
    }

    #[test]
    fn move_focused_pane_switches_to_target_workspace() {
        let mut state = state_with_tiled(&[1, 2]);
        state.current_mut().workspaces[1].panes.push(Pane::new(
            3,
            100,
            FloatRect {
                x: 0.0,
                y: 0.0,
                w: 80.0,
                h: 24.0,
            },
        ));
        append_tiled_window(&mut state.current_mut().workspaces[1], 3);
        state.current_mut().active_workspace = 0;
        state.current_mut().focused_pane = Some(2);

        move_focused_to_workspace(&mut state, 1);

        assert_eq!(state.current().active_workspace, 1);
        assert_eq!(state.current().focused_pane, Some(2));
        assert!(
            state.current().workspaces[0]
                .panes
                .iter()
                .any(|pane| pane.id == 1)
        );
        assert!(
            !state.current().workspaces[0]
                .panes
                .iter()
                .any(|pane| pane.id == 2)
        );
        assert!(
            state.current().workspaces[1]
                .panes
                .iter()
                .any(|pane| pane.id == 2)
        );
    }

    #[test]
    fn move_focused_into_occupied_scrollable_reveals_at_right_edge() {
        crate::test_support::on_large_stack(|| {
            use crate::AppRoot;
            use tui_lipan::TestBackend;

            let mut backend = TestBackend::new(AppRoot::default());
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 100,
                h: 30,
            });
            {
                let state = backend.state_mut();
                let rect = FloatRect {
                    x: 0.0,
                    y: 0.0,
                    w: 80.0,
                    h: 24.0,
                };
                state.current_mut().workspaces[0].panes.clear();
                state.current_mut().workspaces[0]
                    .panes
                    .push(Pane::new(10, 100, rect));
                append_tiled_window(&mut state.current_mut().workspaces[0], 10);
                state.current_mut().workspaces[0].focused_pane = Some(10);

                state.current_mut().workspaces[1].layout_kind = LayoutKind::Scrollable;
                state.current_mut().workspaces[1].panes.clear();
                for id in [1, 2, 3, 4] {
                    state.current_mut().workspaces[1]
                        .panes
                        .push(Pane::new(id, 100, rect));
                    append_tiled_window(&mut state.current_mut().workspaces[1], id);
                }
                state.current_mut().active_workspace = 1;
                focus_pane(state, 4);
                state.current_mut().active_workspace = 0;
                state.current_mut().focused_pane = Some(10);
                state.animation = GeometryAnimation::None;
            }
            backend.state_mut().current_mut().active_workspace = 1;
            backend.render();
            assert_eq!(
                backend.state().current().workspaces[1].scrollable_anchor,
                Some(4)
            );
            backend.state_mut().current_mut().active_workspace = 0;
            backend.state_mut().current_mut().focused_pane = Some(10);
            backend.state_mut().animation = GeometryAnimation::None;

            move_focused_to_workspace(backend.state_mut(), 1);
            assert_eq!(backend.state().current().active_workspace, 1);
            assert_eq!(backend.state().current().focused_pane, Some(10));
            assert_eq!(
                backend.state().animation,
                GeometryAnimation::None,
                "cross-workspace move stays instant"
            );
            assert_eq!(
                backend.state().current().workspaces[1].scrollable_reveal_edge,
                ScrollableRevealEdge::Right
            );
            assert_eq!(
                backend.state().current().workspaces[1].scrollable_anchor,
                Some(10)
            );
            backend.render();
            assert_right_edge_aligned(backend.state(), 10);
        });
    }

    #[test]
    fn switching_workspaces_restores_each_workspaces_focused_pane() {
        let mut state = state_with_tiled(&[1, 2]);
        focus_pane(&mut state, 2);

        let rect = FloatRect {
            x: 0.0,
            y: 0.0,
            w: 80.0,
            h: 24.0,
        };
        for id in [3, 4] {
            state.current_mut().workspaces[1]
                .panes
                .push(Pane::new(id, 100, rect));
            append_tiled_window(&mut state.current_mut().workspaces[1], id);
        }
        state.current_mut().workspaces[1].focused_pane = Some(4);

        switch_workspace(&mut state, 1);
        assert_eq!(state.current().focused_pane, Some(4));

        focus_pane(&mut state, 3);
        switch_workspace(&mut state, 0);
        assert_eq!(state.current().focused_pane, Some(2));

        switch_workspace(&mut state, 1);
        assert_eq!(state.current().focused_pane, Some(3));
    }

    /// Workspace 0 holds tiled panes 1 and 2 plus pinned float 5; workspace 1 holds tiled 3.
    fn state_with_pinned_float() -> State {
        let mut state = state_with_tiled(&[1, 2]);
        let rect = FloatRect {
            x: 10.0,
            y: 5.0,
            w: 30.0,
            h: 10.0,
        };
        let mut pinned = Pane::new(5, 100, rect);
        pinned.floating = true;
        pinned.pinned = true;
        state.current_mut().workspaces[0].panes.push(pinned);
        state.current_mut().workspaces[1]
            .panes
            .push(Pane::new(3, 100, rect));
        append_tiled_window(&mut state.current_mut().workspaces[1], 3);
        state.current_mut().workspaces[1].focused_pane = Some(3);
        state
    }

    fn workspace_holds(state: &State, index: usize, id: PaneId) -> bool {
        state.current().workspaces[index]
            .panes
            .iter()
            .any(|pane| pane.id == id && !pane.closing)
    }

    #[test]
    fn a_pinned_pane_follows_every_workspace_switch() {
        let mut state = state_with_pinned_float();
        focus_pane(&mut state, 2);

        switch_workspace(&mut state, 1);
        assert!(workspace_holds(&state, 1, 5));
        assert!(!workspace_holds(&state, 0, 5));
        assert!(workspace_holds(&state, 0, 2), "tiled panes stay home");
        let pane = state.current().workspaces[1]
            .panes
            .iter()
            .find(|pane| pane.id == 5)
            .unwrap();
        assert!(pane.pinned && pane.floating);
        assert_eq!(pane.floating_rect.x, 10.0);
        assert!(!state.current().workspaces[1].tiled_ids().contains(&5));

        switch_workspace(&mut state, 4);
        assert!(workspace_holds(&state, 4, 5));
    }

    #[test]
    fn a_focused_pinned_pane_keeps_focus_across_switches() {
        let mut state = state_with_pinned_float();
        focus_pane(&mut state, 5);

        switch_workspace(&mut state, 1);
        assert_eq!(
            state.current().focused_pane,
            Some(5),
            "the pane the user was working in came along"
        );

        focus_pane(&mut state, 3);
        switch_workspace(&mut state, 2);
        assert_eq!(
            state.current().focused_pane,
            Some(5),
            "an empty workspace has only the pinned pane to focus"
        );
    }

    #[test]
    fn a_workspace_remembers_its_own_pane_under_a_focused_pin() {
        let mut state = state_with_pinned_float();
        focus_pane(&mut state, 2);
        focus_pane(&mut state, 5);

        switch_workspace(&mut state, 1);
        assert_eq!(state.current().focused_pane, Some(5));
        focus_pane(&mut state, 3);
        switch_workspace(&mut state, 0);
        assert_eq!(
            state.current().focused_pane,
            Some(2),
            "leaving from a tile returns to the pane this workspace last used"
        );
    }

    #[test]
    fn a_pinned_pane_left_on_another_workspace_is_gathered_back() {
        let mut state = state_with_pinned_float();
        let pinned = state.current_mut().workspaces[0].panes.pop().unwrap();
        state.current_mut().workspaces[1].panes.push(pinned);
        state.current_mut().active_workspace = 4;

        keep_pinned_panes_on_active_workspace(&mut state);
        assert!(workspace_holds(&state, 4, 5));

        let pinned = state.current_mut().workspaces[4].panes.pop().unwrap();
        state.current_mut().workspaces[2].panes.push(pinned);
        switch_workspace(&mut state, 5);
        assert!(
            workspace_holds(&state, 5, 5),
            "switching finds a pin anywhere"
        );
    }

    #[test]
    fn a_pin_gathered_onto_an_empty_workspace_takes_focus() {
        let mut state = state_with_pinned_float();
        state.current_mut().active_workspace = 6;
        state.current_mut().focused_pane = None;

        assert!(keep_pinned_panes_on_active_workspace(&mut state));
        assert!(workspace_holds(&state, 6, 5));
        assert_eq!(state.current().focused_pane, Some(5));
        assert!(!keep_pinned_panes_on_active_workspace(&mut state));
    }

    #[test]
    fn gathering_a_pin_onto_a_focused_workspace_reports_no_focus_change() {
        let mut state = state_with_pinned_float();
        let pinned = state.current_mut().workspaces[0].panes.pop().unwrap();
        state.current_mut().workspaces[1].panes.push(pinned);
        focus_pane(&mut state, 2);

        assert!(!keep_pinned_panes_on_active_workspace(&mut state));
        assert!(workspace_holds(&state, 0, 5), "the pin still moves");
        assert_eq!(state.current().focused_pane, Some(2));
    }

    #[test]
    fn relocating_a_workspace_holding_only_a_pin_just_switches() {
        let mut state = state_with_pinned_float();
        state.current_mut().workspaces[0]
            .panes
            .retain(|pane| pane.pinned);
        state.current_mut().workspaces[0].tile_tree = None;
        state.current_mut().workspaces[0].name = Some("scratch".to_string());
        state.current_mut().workspaces[1].name = Some("code".to_string());
        focus_pane(&mut state, 5);

        relocate_active_workspace(&mut state, 1);
        assert_eq!(state.current().active_workspace, 1);
        assert!(
            workspace_holds(&state, 1, 3),
            "the target keeps its own panes"
        );
        assert!(workspace_holds(&state, 1, 5));
        assert!(state.current().workspaces[0].panes.is_empty());
        assert_eq!(
            state.current().workspaces[0].name.as_deref(),
            Some("scratch")
        );
        assert_eq!(state.current().workspaces[1].name.as_deref(), Some("code"));
        assert_eq!(
            state.current().focused_pane,
            Some(5),
            "the focused pin keeps focus"
        );
    }

    #[test]
    fn relocating_with_the_pin_focused_keeps_the_workspaces_own_focus() {
        let mut state = state_with_pinned_float();
        focus_pane(&mut state, 2);
        focus_pane(&mut state, 5);

        relocate_active_workspace(&mut state, 2);
        assert!(workspace_holds(&state, 2, 2));
        assert!(workspace_holds(&state, 2, 5));
        assert_eq!(state.current().focused_pane, Some(5));

        switch_workspace(&mut state, 1);
        assert_eq!(state.current().focused_pane, Some(5), "the pin comes along");
        focus_pane(&mut state, 3);
        switch_workspace(&mut state, 2);
        assert_eq!(state.current().focused_pane, Some(2));
    }

    #[test]
    fn moving_a_pinned_pane_to_a_workspace_unpins_it_there() {
        let mut state = state_with_pinned_float();
        focus_pane(&mut state, 5);

        move_focused_to_workspace(&mut state, 1);
        assert_eq!(state.current().active_workspace, 1);
        let pane = state.current().workspaces[1]
            .panes
            .iter()
            .find(|pane| pane.id == 5)
            .unwrap();
        assert!(pane.floating && !pane.pinned);

        switch_workspace(&mut state, 0);
        assert!(workspace_holds(&state, 1, 5), "an unpinned pane stays put");
    }

    #[test]
    fn moving_another_pane_brings_the_pinned_pane_along() {
        let mut state = state_with_pinned_float();
        focus_pane(&mut state, 2);

        move_focused_to_workspace(&mut state, 1);
        assert!(workspace_holds(&state, 1, 2));
        assert!(workspace_holds(&state, 1, 5));
        assert_eq!(state.current().focused_pane, Some(2));
    }

    #[test]
    fn relocate_active_workspace_swaps_content_when_target_is_occupied() {
        let mut state = state_with_tiled(&[1, 2]);
        state.current_mut().workspaces[0].name = Some("code".to_string());
        state.current_mut().workspaces[0].split_ratios[0] = 0.71;
        state.current_mut().workspaces[1].panes.push(Pane::new(
            3,
            100,
            FloatRect {
                x: 0.0,
                y: 0.0,
                w: 80.0,
                h: 24.0,
            },
        ));
        append_tiled_window(&mut state.current_mut().workspaces[1], 3);
        state.current_mut().workspaces[1].split_ratios[0] = 0.42;
        state.current_mut().active_workspace = 0;
        state.current_mut().focused_pane = Some(2);
        state.current_mut().workspaces[0].spatial.origin = Some((-40, 18));
        state.current_mut().workspaces[1].spatial.origin = Some((56, -32));
        let code_id = state.current().workspaces[0].id;

        relocate_active_workspace(&mut state, 1);

        assert_eq!(state.current().active_workspace, 1);
        assert_eq!(state.current().focused_pane, Some(2));
        assert_eq!(
            state.current().workspaces[1].spatial.origin,
            Some((-40, 18))
        );
        assert_eq!(
            state.current().workspaces[0].spatial.origin,
            Some((56, -32))
        );
        // An open menu on the "code" tab keeps acting on it in its new slot.
        assert_eq!(state.current().workspaces[1].id, code_id);
        assert_eq!(state.current().workspaces[0].panes.len(), 1);
        assert!(
            state.current().workspaces[0]
                .panes
                .iter()
                .any(|pane| pane.id == 3)
        );
        assert_eq!(state.current().workspaces[0].split_ratios[0], 0.42);
        assert_eq!(state.current().workspaces[1].name.as_deref(), Some("code"));
        assert_eq!(state.current().workspaces[1].split_ratios[0], 0.71);
        assert_eq!(state.current().workspaces[1].panes.len(), 2);
        assert!(
            state.current().workspaces[1]
                .panes
                .iter()
                .any(|pane| pane.id == 1)
        );
        assert!(
            state.current().workspaces[1]
                .panes
                .iter()
                .any(|pane| pane.id == 2)
        );
    }

    #[test]
    fn moving_a_background_workspace_leaves_the_view_alone() {
        let mut state = state_with_tiled(&[1, 2]);
        state.current_mut().workspaces[1].name = Some("logs".to_string());
        state.current_mut().workspaces[1].layout_kind = LayoutKind::Master;
        state.current_mut().workspaces[2].name = Some("docs".to_string());
        state.current_mut().workspaces[3].name = Some("mail".to_string());
        state.current_mut().active_workspace = 0;
        state.current_mut().focused_pane = Some(2);

        move_workspace(&mut state, 1, 3);

        assert_eq!(state.current().active_workspace, 0);
        assert_eq!(state.current().focused_pane, Some(2));
        assert!(workspace_holds(&state, 0, 1));
        let names: Vec<_> = state.current().workspaces[1..=3]
            .iter()
            .map(|workspace| workspace.name.as_deref())
            .collect();
        assert_eq!(
            names,
            [Some("docs"), Some("mail"), Some("logs")],
            "the workspaces between shift back a slot to make room"
        );
        assert_eq!(
            state.current().workspaces[3].layout_kind,
            LayoutKind::Master
        );
    }

    /// Moving the fifth workspace to the front puts it first and pushes every other one back a slot,
    /// rather than trading the first workspace to the back. Whatever is on screen stays on screen,
    /// under its new number.
    #[test]
    fn moving_a_workspace_forward_shifts_the_others_and_the_view_follows_its_content() {
        let mut state = state_with_tiled(&[1, 2]);
        for (slot, name) in ["one", "two", "three", "four", "five"].iter().enumerate() {
            state.current_mut().workspaces[slot].name = Some((*name).to_string());
        }
        state.current_mut().active_workspace = 0;
        state.current_mut().focused_pane = Some(2);

        move_workspace(&mut state, 4, 0);

        let names: Vec<_> = state.current().workspaces[..5]
            .iter()
            .map(|workspace| workspace.name.as_deref().unwrap_or_default())
            .collect();
        assert_eq!(names, ["five", "one", "two", "three", "four"]);
        assert_eq!(state.current().active_workspace, 1);
        assert!(workspace_holds(&state, 1, 2));
        assert_eq!(state.current().focused_pane, Some(2));

        move_workspace(&mut state, 1, 4);
        let names: Vec<_> = state.current().workspaces[..5]
            .iter()
            .map(|workspace| workspace.name.as_deref().unwrap_or_default())
            .collect();
        assert_eq!(names, ["five", "two", "three", "four", "one"]);
        assert_eq!(
            state.current().active_workspace,
            4,
            "the dragged workspace keeps the view"
        );
    }

    /// Workspaces shift only as far as the nearest vacant slot, and the view follows its content
    /// whichever part it is in: the dragged workspace, a shifted one, the vacated slot, or past it.
    #[test]
    fn moving_a_workspace_stops_shifting_at_the_nearest_vacant_slot() {
        for (from, to, expected) in [
            (4, 0, ["five", "one", "", "four", ""]),
            (0, 3, ["", "", "four", "one", "five"]),
            (3, 2, ["one", "", "four", "", "five"]),
        ] {
            for active in 0..5 {
                let mut state = state_with_tiled(&[]);
                for (slot, name) in ["one", "", "", "four", "five"].iter().enumerate() {
                    let workspace = &mut state.current_mut().workspaces[slot];
                    workspace.name = Some((*name).to_string());
                    workspace.synchronized = slot == active;
                }
                state.current_mut().active_workspace = active;

                move_workspace(&mut state, from, to);

                let current = state.current();
                let names: Vec<_> = current.workspaces[..5]
                    .iter()
                    .map(|workspace| workspace.name.as_deref().unwrap_or_default())
                    .collect();
                assert_eq!(names, expected, "{from} to {to}");
                assert!(
                    current.workspaces[current.active_workspace].synchronized,
                    "{from} to {to} lost the view of {active}"
                );
            }
        }
    }

    /// Moving a workspace while another desktop window owns some slots moves only this window's
    /// own: the other window's workspace stays put, and a step past it lands beyond it.
    #[test]
    fn moving_a_workspace_passes_over_another_windows_workspaces() {
        let mut state = state_with_tiled(&[1, 2]);
        for (slot, name) in ["one", "theirs", "three", "four"].iter().enumerate() {
            state.current_mut().workspaces[slot].name = Some((*name).to_string());
        }
        state.current_mut().workspaces[1].window = Some(9);
        state.current_mut().active_workspace = 0;

        move_workspace(&mut state, 0, 1);

        let names = |state: &State| -> Vec<String> {
            state.current().workspaces[..4]
                .iter()
                .map(|workspace| workspace.name.clone().unwrap_or_default())
                .collect()
        };
        assert_eq!(names(&state), ["three", "theirs", "one", "four"]);
        assert_eq!(state.current().workspaces[1].window, Some(9));
        assert_eq!(state.current().active_workspace, 2);

        move_workspace(&mut state, 3, 0);
        assert_eq!(names(&state), ["four", "theirs", "three", "one"]);
        assert_eq!(state.current().workspaces[1].window, Some(9));
        assert_eq!(state.current().active_workspace, 3);
    }

    #[test]
    fn relocate_active_workspace_preserves_layout_on_empty_target() {
        let mut state = state_with_tiled(&[1, 2]);
        state.current_mut().workspaces[0].layout_kind = LayoutKind::Master;
        state.current_mut().workspaces[0].split_ratios[0] = 0.71;
        state.current_mut().workspaces[0].spatial.origin = Some((-40, 18));
        let source_tree = state.current().workspaces[0].tile_tree.clone();
        state.current_mut().active_workspace = 0;
        state.current_mut().focused_pane = Some(2);

        relocate_active_workspace(&mut state, 2);

        assert_eq!(state.current().active_workspace, 2);
        assert_eq!(
            state.current().workspaces[2].spatial.origin,
            Some((-40, 18))
        );
        assert_eq!(state.current().workspaces[0].spatial.origin, None);
        assert_eq!(
            state.current().workspaces[2].layout_kind,
            LayoutKind::Master
        );
        assert_eq!(state.current().workspaces[2].split_ratios[0], 0.71);
        assert_eq!(state.current().workspaces[2].tile_tree, source_tree);
        assert_eq!(state.current().workspaces[2].panes.len(), 2);
        assert_eq!(state.current().workspaces[0].panes.len(), 0);
    }

    #[test]
    fn promote_swaps_focused_into_master_slot() {
        let mut state = state_with_tiled(&[1, 2, 3]);
        state.current_mut().focused_pane = Some(3);
        assert!(promote_focused_to_master(&mut state));

        let mut leaves = Vec::new();
        collect_tree_leaves(
            state.current().workspaces[0].tile_tree.as_ref().unwrap(),
            &mut leaves,
        );
        assert_eq!(leaves.first(), Some(&3));
        assert_eq!(state.current().focused_pane, Some(3));

        // Already the master → no-op.
        assert!(!promote_focused_to_master(&mut state));
    }

    #[test]
    fn promote_scrollable_reveals_focused_under_preserved_non_focus_anchor() {
        crate::test_support::on_large_stack(|| {
            use crate::{AppRoot, Msg};
            use tui_lipan::TestBackend;

            let mut backend = TestBackend::new(AppRoot::default());
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 100,
                h: 30,
            });
            {
                let state = backend.state_mut();
                let rect = FloatRect {
                    x: 0.0,
                    y: 0.0,
                    w: 80.0,
                    h: 24.0,
                };
                state.current_mut().workspaces[0].layout_kind = LayoutKind::Scrollable;
                state.current_mut().workspaces[0].panes.clear();
                for id in [1, 2, 3, 4] {
                    let mut pane = Pane::new(id, 100, rect);
                    pane.scrollable_width = 0.30;
                    state.current_mut().workspaces[0].panes.push(pane);
                    append_tiled_window(&mut state.current_mut().workspaces[0], id);
                }
                focus_pane(state, 4);
                state.animation = GeometryAnimation::None;
            }
            backend.render();
            backend
                .dispatch(Msg::FocusPane(3))
                .expect("visible under right");
            assert_eq!(
                backend.state().current().workspaces[0].scrollable_anchor,
                Some(4)
            );
            assert!(promote_focused_to_master(backend.state_mut()));
            backend.state_mut().animation = GeometryAnimation::AxisChange;
            assert_eq!(backend.state().current().focused_pane, Some(3));
            assert_eq!(
                backend.state().current().workspaces[0].scrollable_anchor,
                Some(3)
            );
            assert_eq!(
                backend.state().current().workspaces[0].scrollable_reveal_edge,
                ScrollableRevealEdge::Left
            );
            assert_eq!(backend.state().animation, GeometryAnimation::AxisChange);
            backend.render();
            assert_left_edge_aligned(backend.state(), 3);
        });
    }

    fn set_reported_status(pane: &mut Pane, value: &str) {
        pane.terminal.reported_status = Some(crate::session::protocol::PaneStatus {
            value: value.to_string(),
            reason: None,
            set_at: 1,
        });
    }

    #[test]
    fn next_blocked_pane_wraps_across_workspaces_and_skips_closing() {
        let mut state = state_with_tiled(&[1, 2]);
        set_reported_status(&mut state.current_mut().workspaces[0].panes[0], "blocked");
        set_reported_status(&mut state.current_mut().workspaces[0].panes[1], "BLOCKED");
        state.current_mut().workspaces[0].panes[1].closing = true;
        state.current_mut().workspaces[1].panes.push(Pane::new(
            3,
            100,
            FloatRect {
                x: 0.0,
                y: 0.0,
                w: 80.0,
                h: 24.0,
            },
        ));
        set_reported_status(&mut state.current_mut().workspaces[1].panes[0], " blocked ");

        state.current_mut().focused_pane = Some(1);
        assert_eq!(next_blocked_pane(&state), Some(3));
        state.current_mut().focused_pane = Some(3);
        assert_eq!(next_blocked_pane(&state), Some(1));
    }

    #[test]
    fn next_blocked_pane_handles_no_focus_and_no_other_match() {
        let mut state = state_with_tiled(&[1, 2]);
        set_reported_status(&mut state.current_mut().workspaces[0].panes[1], "blocked");
        state.current_mut().focused_pane = None;
        assert_eq!(next_blocked_pane(&state), Some(2));

        state.current_mut().focused_pane = Some(2);
        assert_eq!(next_blocked_pane(&state), None);
        state.current_mut().workspaces[0].panes[1]
            .terminal
            .reported_status = None;
        assert_eq!(next_blocked_pane(&state), None);
    }

    #[test]
    fn next_blocked_pane_uses_effective_status_and_skips_exited() {
        let mut state = state_with_tiled(&[1, 2]);
        {
            let panes = &mut state.current_mut().workspaces[0].panes;
            panes[0].terminal.detected_agent = Some(crate::session::protocol::DetectedAgent {
                blocker: None,
                agent: crate::session::protocol::AgentIdentity::new("opencode", "OpenCode").into(),
                state: crate::session::protocol::DetectedAgentState::Blocked,
            });
            panes[1].terminal.detected_agent = Some(crate::session::protocol::DetectedAgent {
                blocker: None,
                agent: crate::session::protocol::AgentIdentity::new("opencode", "OpenCode").into(),
                state: crate::session::protocol::DetectedAgentState::Blocked,
            });
            set_reported_status(&mut panes[0], "idle");
            set_reported_status(&mut panes[1], "working");
        }
        state.current_mut().focused_pane = None;
        assert_eq!(next_blocked_pane(&state), Some(1));

        state.current_mut().workspaces[0].panes[0].terminal.status =
            ManagedTerminalStatus::Exited(0);
        assert_eq!(next_blocked_pane(&state), None);
    }

    fn scrollable_state(ids: &[PaneId], focus: PaneId) -> State {
        let mut state = state_with_tiled(ids);
        state.current_mut().workspaces[0].layout_kind = LayoutKind::Scrollable;
        focus_pane(&mut state, focus);
        state.animation = GeometryAnimation::None;
        state
    }

    #[test]
    fn scrollable_close_neighbor_uses_preclose_tree_order() {
        let mut state = state_with_tiled(&[20, 10, 30]);
        {
            let workspace = &mut state.current_mut().workspaces[0];
            workspace.layout_kind = LayoutKind::Scrollable;
            workspace.tile_tree = crate::layout::tiling::build_dwindle_tree(
                &[10, 30, 20],
                crate::layout::model::SplitAxis::Horizontal,
                &[0.5, 0.5],
            );
            workspace.focused_pane = Some(30);
            workspace.scrollable_anchor = Some(30);
        }
        state.current_mut().focused_pane = Some(30);

        assert_eq!(state.current().workspaces[0].tiled_ids(), [10, 30, 20]);
        assert_eq!(
            scrollable_close_neighbor(&state.current().workspaces[0], 30),
            Some(20)
        );

        state.current_mut().focused_pane = Some(20);
        state.current_mut().workspaces[0].focused_pane = Some(20);
        assert_eq!(
            scrollable_close_neighbor(&state.current().workspaces[0], 20),
            Some(30)
        );

        state.current_mut().focused_pane = Some(10);
        state.current_mut().workspaces[0].focused_pane = Some(10);
        assert_eq!(
            scrollable_close_neighbor(&state.current().workspaces[0], 10),
            Some(30)
        );

        state.current_mut().focused_pane = Some(30);
        state.current_mut().workspaces[0].focused_pane = Some(30);
        assert_eq!(
            scrollable_close_neighbor(&state.current().workspaces[0], 10),
            Some(30)
        );
    }

    fn placement_x(state: &State, id: PaneId) -> f32 {
        placement_of(state, id).x
    }

    fn placement_of(state: &State, id: PaneId) -> FloatRect {
        let viewport = state.last_viewport.get().expect("viewport");
        let letterbox = crate::view::follower_letterbox_bounds(state, viewport);
        let local = state.canvas_bounds_from_terminal_viewport(viewport);
        let placements = workspace_target_rects_with_visible_bounds(
            &state.current().workspaces[state.current().active_workspace],
            letterbox,
            local,
            state.workspace_top_gap(),
            state.tile_gap(),
        );
        placement_for(&placements, id).expect("placement")
    }

    fn visible_tile(state: &State) -> FloatRect {
        let viewport = state.last_viewport.get().expect("viewport");
        let letterbox = crate::view::follower_letterbox_bounds(state, viewport);
        let local = state.canvas_bounds_from_terminal_viewport(viewport);
        let top_gap = state.workspace_top_gap();
        let tile_letterbox = workspace_tile_bounds(letterbox, top_gap);
        let tile_local = workspace_tile_bounds(local, top_gap);
        let left = tile_letterbox.x.max(tile_local.x);
        let right = (tile_letterbox.x + tile_letterbox.w).min(tile_local.x + tile_local.w);
        FloatRect {
            x: left,
            y: tile_local.y,
            w: (right - left).max(0.0),
            h: tile_local.h,
        }
    }

    fn assert_fully_in_visible(state: &State, id: PaneId) {
        let visible = visible_tile(state);
        let rect = placement_of(state, id);
        assert!(
            rect.x >= visible.x - 0.5 && rect.x + rect.w <= visible.x + visible.w + 0.5,
            "pane {id} {rect:?} not inside visible {visible:?}"
        );
    }

    fn assert_left_edge_aligned(state: &State, id: PaneId) {
        let visible = visible_tile(state);
        let rect = placement_of(state, id);
        assert!(
            (rect.x - visible.x).abs() < 0.5,
            "pane {id} left edge {rect:?} must meet visible left {visible:?}"
        );
    }

    fn assert_right_edge_aligned(state: &State, id: PaneId) {
        let visible = visible_tile(state);
        let rect = placement_of(state, id);
        assert!(
            (rect.x + rect.w - (visible.x + visible.w)).abs() < 0.5,
            "pane {id} right edge {rect:?} must meet visible right {visible:?}"
        );
    }

    #[test]
    fn scrollable_focus_pane_arms_axis_change_only_when_anchor_moves() {
        let mut state = scrollable_state(&[1, 2, 3, 4], 1);
        assert_eq!(state.animation, GeometryAnimation::None);
        focus_pane(&mut state, 1);
        assert_eq!(
            state.animation,
            GeometryAnimation::None,
            "reaffirming the focused/anchored pane must not re-arm"
        );

        // No last_viewport yet: fall back to scroll-to-target.
        focus_pane(&mut state, 4);
        assert_eq!(state.animation, GeometryAnimation::AxisChange);
        assert_eq!(state.current().workspaces[0].scrollable_anchor, Some(4));

        state.animation = GeometryAnimation::None;
        focus_pane(&mut state, 4);
        assert_eq!(state.animation, GeometryAnimation::None);

        let anchor = state.current().workspaces[0].scrollable_anchor;
        let mut floating = Pane::new(
            99,
            100,
            FloatRect {
                x: 5.0,
                y: 5.0,
                w: 20.0,
                h: 10.0,
            },
        );
        floating.floating = true;
        floating.opening = false;
        state.current_mut().workspaces[0].panes.push(floating);
        state.animation = GeometryAnimation::None;
        focus_pane(&mut state, 99);
        assert_eq!(state.current().focused_pane, Some(99));
        assert_eq!(
            state.current().workspaces[0].scrollable_anchor,
            anchor,
            "floating focus must not rewrite the tiled Scrollable anchor"
        );
        assert_eq!(
            state.animation,
            GeometryAnimation::None,
            "floating focus must not arm strip animation"
        );

        focus_pane(&mut state, 999);
        assert_eq!(state.animation, GeometryAnimation::None);
        assert_eq!(state.current().focused_pane, Some(99));
    }

    #[test]
    fn scrollable_focus_preserves_viewport_for_fully_visible_targets() {
        crate::test_support::on_large_stack(|| {
            use crate::{AppRoot, Msg};
            use tui_lipan::TestBackend;

            let mut backend = TestBackend::new(AppRoot::default());
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 100,
                h: 30,
            });
            {
                let state = backend.state_mut();
                let rect = FloatRect {
                    x: 0.0,
                    y: 0.0,
                    w: 80.0,
                    h: 24.0,
                };
                state.current_mut().workspaces[0].layout_kind = LayoutKind::Scrollable;
                state.current_mut().workspaces[0].panes.clear();
                state.current_mut().workspaces[0].tile_tree = None;
                for id in [1, 2, 3, 4] {
                    state.current_mut().workspaces[0]
                        .panes
                        .push(Pane::new(id, 100, rect));
                    append_tiled_window(&mut state.current_mut().workspaces[0], id);
                }
                focus_pane(state, 1);
                state.animation = GeometryAnimation::None;
            }
            backend.render();

            let before = placement_x(backend.state(), 1);
            backend.dispatch(Msg::FocusPane(2)).expect("focus visible");
            assert_eq!(backend.state().current().focused_pane, Some(2));
            assert_eq!(
                backend.state().current().workspaces[0].scrollable_anchor,
                Some(1),
                "fully visible focus materializes/preserves the pre-focus effective anchor"
            );
            assert_eq!(backend.state().animation, GeometryAnimation::None);
            assert!(
                (placement_x(backend.state(), 1) - before).abs() < 1e-5,
                "fully visible focus must not shift placements"
            );

            let before = placement_x(backend.state(), 1);
            backend.dispatch(Msg::FocusPane(3)).expect("focus clipped");
            assert_eq!(backend.state().current().focused_pane, Some(3));
            assert_eq!(
                backend.state().current().workspaces[0].scrollable_anchor,
                Some(3)
            );
            assert_eq!(backend.state().animation, GeometryAnimation::AxisChange);
            assert!(
                (placement_x(backend.state(), 1) - before).abs() > 0.5,
                "partly/outside focus must scroll the strip"
            );
            assert_right_edge_aligned(backend.state(), 3);
            let sibling = &backend.state().current().workspaces[0].panes[0];
            let cfg = crate::layout::anim::geometry_transition_for_pane(
                backend.state(),
                sibling,
                false,
                None,
            );
            assert!(cfg.duration > std::time::Duration::ZERO);

            // Pan to the far end and click the last column. It should stay under the pointer.
            backend
                .state_mut()
                .active_workspace_mut()
                .scrollable_pan_offset = Some(100.0);
            backend.render();
            let before = placement_x(backend.state(), 4);
            backend
                .dispatch(Msg::FocusPane(4))
                .expect("focus panned column");
            assert_eq!(backend.state().focused_pane(), Some(4));
            assert_eq!(placement_x(backend.state(), 4), before);
        });
    }

    /// Directional focus sees one scratch content model but two presentation boxes: docked tiles
    /// below and floating panes across the client canvas.
    #[test]
    fn scratch_focus_geometry_combines_docked_tiles_and_canvas_floats() {
        let viewport = Rect {
            x: 0,
            y: 0,
            w: 100,
            h: 30,
        };
        let mut state = State::new(crate::config::Config::default(), Theme::default());
        state.last_viewport.set(Some(viewport));
        state.scratch_visible = true;
        state
            .scratch
            .panes
            .push(Pane::new(1, 100, FloatRect::default()));
        append_tiled_window(&mut state.scratch, 1);
        let mut floating = Pane::new(
            2,
            100,
            FloatRect {
                x: 30.0,
                y: 3.0,
                w: 30.0,
                h: 8.0,
            },
        );
        floating.floating = true;
        state.scratch.panes.push(floating);
        state.scratch.focused_pane = Some(1);

        let placements = visible_pane_placements(&state, &state.scratch);
        let tiled = placements
            .iter()
            .find(|(id, _)| *id == 1)
            .expect("tiled placement")
            .1;
        let floating = placements
            .iter()
            .find(|(id, _)| *id == 2)
            .expect("floating placement")
            .1;
        let dock = crate::scratchpad::deployed_rect(&state, viewport);

        assert!(tiled.y >= dock.y);
        assert!(floating.y < dock.y);
        assert_eq!(
            focus_in_direction(&mut state, Direction::Up, viewport),
            Some(2)
        );
    }

    /// Scrollable reveal has to read the workspace that is actually on top and measure it against
    /// the box it occupies. Reading the hidden attachment workspace instead made every scratch
    /// focus fall through to the no-decision path, which anchors the target to the left edge - so
    /// the strip scrolled on every focus even when the target was already fully visible.
    #[test]
    fn scrollable_focus_in_the_scratchpad_preserves_a_fully_visible_target() {
        crate::test_support::on_large_stack(|| {
            use crate::{AppRoot, Msg};
            use tui_lipan::TestBackend;

            let mut backend = TestBackend::new(AppRoot::default());
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 100,
                h: 30,
            });
            {
                let state = backend.state_mut();
                state.scratch.layout_kind = LayoutKind::Scrollable;
                for id in [1, 2, 3, 4] {
                    let mut pane = Pane::new(id, 100, FloatRect::default());
                    pane.opening = false;
                    state.scratch.panes.push(pane);
                    append_tiled_window(&mut state.scratch, id);
                }
                state.scratch_visible = true;
                focus_pane(state, 1);
                state.animation = GeometryAnimation::None;
            }
            backend.render();

            let placement_x = |state: &State, id: PaneId| {
                let viewport = state.last_viewport.get().expect("viewport");
                let bounds = state.layout_bounds(viewport);
                let placements = workspace_target_rects_with_visible_bounds(
                    &state.scratch,
                    bounds,
                    bounds,
                    state.layout_top_gap(),
                    state.tile_gap(),
                );
                placement_for(&placements, id).expect("placement").x
            };

            let before = placement_x(backend.state(), 1);
            backend.dispatch(Msg::FocusPane(2)).expect("focus visible");
            assert_eq!(backend.state().scratch.focused_pane, Some(2));
            assert_eq!(
                backend.state().scratch.scrollable_anchor,
                Some(1),
                "a fully visible target keeps the strip where it is"
            );
            assert!(
                (placement_x(backend.state(), 1) - before).abs() < 1e-5,
                "fully visible focus must not shift placements"
            );

            // A target off the right edge still scrolls, exactly as in a workspace.
            backend.dispatch(Msg::FocusPane(4)).expect("focus clipped");
            assert_eq!(backend.state().scratch.scrollable_anchor, Some(4));
            assert!((placement_x(backend.state(), 1) - before).abs() > 0.5);
        });
    }

    #[test]
    fn scrollable_focus_from_right_scroll_preserves_visible_and_scrolls_clipped() {
        crate::test_support::on_large_stack(|| {
            use crate::{AppRoot, Msg};
            use tui_lipan::TestBackend;

            let mut backend = TestBackend::new(AppRoot::default());
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 100,
                h: 30,
            });
            {
                let state = backend.state_mut();
                let rect = FloatRect {
                    x: 0.0,
                    y: 0.0,
                    w: 80.0,
                    h: 24.0,
                };
                state.current_mut().workspaces[0].layout_kind = LayoutKind::Scrollable;
                state.current_mut().workspaces[0].panes.clear();
                for id in [1, 2, 3, 4] {
                    let mut pane = Pane::new(id, 100, rect);
                    // Narrow enough that panes 2 and 3 stay fully visible under a right
                    // anchor on 4, while pane 1 stays left-clipped.
                    pane.scrollable_width = 0.30;
                    state.current_mut().workspaces[0].panes.push(pane);
                    append_tiled_window(&mut state.current_mut().workspaces[0], id);
                }
                focus_pane(state, 4);
                state.animation = GeometryAnimation::None;
            }
            backend.render();
            assert_eq!(
                backend.state().current().workspaces[0].scrollable_anchor,
                Some(4)
            );
            {
                let visible = visible_tile(backend.state());
                let p2 = placement_of(backend.state(), 2);
                let p1 = placement_of(backend.state(), 1);
                assert!(
                    p2.x >= visible.x - 0.5 && p2.x + p2.w <= visible.x + visible.w + 0.5,
                    "precondition: pane 2 fully visible"
                );
                assert!(
                    p1.x < visible.x - 0.5 && p1.x + p1.w > visible.x + 0.5,
                    "precondition: pane 1 partly left-clipped ({p1:?} vs {visible:?})"
                );
            }

            let before = placement_x(backend.state(), 4);
            backend.dispatch(Msg::FocusPane(3)).expect("focus visible");
            assert_eq!(backend.state().current().focused_pane, Some(3));
            assert_eq!(
                backend.state().current().workspaces[0].scrollable_anchor,
                Some(4)
            );
            assert_eq!(backend.state().animation, GeometryAnimation::None);
            assert!((placement_x(backend.state(), 4) - before).abs() < 1e-5);

            // Adjacent still-visible pane to the left of 3 must not move the strip.
            let before = placement_x(backend.state(), 4);
            backend
                .dispatch(Msg::FocusPane(2))
                .expect("focus adjacent visible");
            assert_eq!(backend.state().current().focused_pane, Some(2));
            assert_eq!(
                backend.state().current().workspaces[0].scrollable_anchor,
                Some(4),
                "fully visible leftward focus keeps the right-scrolled anchor"
            );
            assert_eq!(backend.state().animation, GeometryAnimation::None);
            assert!((placement_x(backend.state(), 4) - before).abs() < 1e-5);

            let before = placement_x(backend.state(), 4);
            backend
                .dispatch(Msg::FocusPane(1))
                .expect("focus left-clipped");
            assert_eq!(backend.state().current().focused_pane, Some(1));
            assert_eq!(
                backend.state().current().workspaces[0].scrollable_anchor,
                Some(1)
            );
            assert_eq!(
                backend.state().current().workspaces[0].scrollable_reveal_edge,
                ScrollableRevealEdge::Left
            );
            assert_eq!(backend.state().animation, GeometryAnimation::AxisChange);
            assert!((placement_x(backend.state(), 4) - before).abs() > 0.5);
            assert_fully_in_visible(backend.state(), 1);
            assert_left_edge_aligned(backend.state(), 1);
        });
    }

    #[test]
    fn scrollable_focus_materializes_stale_none_anchor_without_scrolling() {
        crate::test_support::on_large_stack(|| {
            use crate::{AppRoot, Msg};
            use tui_lipan::TestBackend;

            let mut backend = TestBackend::new(AppRoot::default());
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 100,
                h: 30,
            });
            {
                let state = backend.state_mut();
                let rect = FloatRect {
                    x: 0.0,
                    y: 0.0,
                    w: 80.0,
                    h: 24.0,
                };
                state.current_mut().workspaces[0].layout_kind = LayoutKind::Scrollable;
                state.current_mut().workspaces[0].panes.clear();
                for id in [1, 2] {
                    state.current_mut().workspaces[0]
                        .panes
                        .push(Pane::new(id, 100, rect));
                    append_tiled_window(&mut state.current_mut().workspaces[0], id);
                }
                state.current_mut().workspaces[0].focused_pane = Some(1);
                state.current_mut().focused_pane = Some(1);
                state.current_mut().workspaces[0].scrollable_anchor = None;
                state.animation = GeometryAnimation::None;
            }
            backend.render();
            let before = placement_x(backend.state(), 1);
            backend.dispatch(Msg::FocusPane(2)).expect("focus visible");
            assert_eq!(backend.state().current().focused_pane, Some(2));
            assert_eq!(
                backend.state().current().workspaces[0].scrollable_anchor,
                Some(1),
                "None/stale stored anchor must materialize the pre-focus effective fallback"
            );
            assert_eq!(backend.state().animation, GeometryAnimation::None);
            assert!((placement_x(backend.state(), 1) - before).abs() < 1e-5);
        });
    }

    #[test]
    fn scrollable_follower_letterbox_uses_local_visible_intersection() {
        crate::test_support::on_large_stack(|| {
            use crate::state::SharedSessionState;
            use crate::{AppRoot, Msg};
            use tui_lipan::TestBackend;

            let mut backend = TestBackend::new(AppRoot::default());
            // Local viewport narrower than the controller canvas → letterbox overhang.
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 50,
                h: 30,
            });
            {
                let state = backend.state_mut();
                let rect = FloatRect {
                    x: 0.0,
                    y: 0.0,
                    w: 80.0,
                    h: 24.0,
                };
                state.current_mut().session_attached = true;
                let mut shared = SharedSessionState::new(1);
                shared.controller = Some(2);
                shared.canonical_canvas = Some((100, 28));
                state.current_mut().shared = Some(shared);
                state.current_mut().workspaces[0].layout_kind = LayoutKind::Scrollable;
                state.current_mut().workspaces[0].panes.clear();
                for id in [1, 2] {
                    let mut pane = Pane::new(id, 100, rect);
                    // Wide enough that pane 2 sits inside the canonical tile but past the
                    // local visible edge when anchored on pane 1.
                    pane.scrollable_width = 0.45;
                    state.current_mut().workspaces[0].panes.push(pane);
                    append_tiled_window(&mut state.current_mut().workspaces[0], id);
                }
                focus_pane(state, 1);
                state.animation = GeometryAnimation::None;
            }
            backend.render();
            let before = placement_of(backend.state(), 2);
            assert!(
                before.x + before.w
                    > visible_tile(backend.state()).x + visible_tile(backend.state()).w,
                "precondition: pane 2 must start locally clipped"
            );

            backend
                .dispatch(Msg::FocusPane(2))
                .expect("focus locally clipped");
            assert_eq!(backend.state().current().focused_pane, Some(2));
            assert_eq!(
                backend.state().current().workspaces[0].scrollable_anchor,
                Some(2),
                "local letterbox clip must not count as fully visible"
            );
            assert_eq!(backend.state().animation, GeometryAnimation::AxisChange);
            let after = placement_of(backend.state(), 2);
            assert!(
                (after.x - before.x).abs() > 0.5,
                "follower scroll must actually move placements"
            );
            assert_fully_in_visible(backend.state(), 2);
            assert_eq!(backend.state().animation, GeometryAnimation::AxisChange);

            // First pane starts left of the local viewport under canonical letterbox; focusing
            // it must use negative scroll range to reveal it.
            {
                let state = backend.state_mut();
                focus_pane(state, 2);
                state.animation = GeometryAnimation::None;
            }
            backend.render();
            let before_first = placement_of(backend.state(), 1);
            assert!(
                before_first.x < visible_tile(backend.state()).x - 0.5,
                "precondition: first pane left-clipped by letterbox"
            );
            backend
                .dispatch(Msg::FocusPane(1))
                .expect("reveal first pane");
            assert_eq!(
                backend.state().current().workspaces[0].scrollable_anchor,
                Some(1)
            );
            assert_eq!(backend.state().animation, GeometryAnimation::AxisChange);
            assert_fully_in_visible(backend.state(), 1);
            assert!((placement_of(backend.state(), 1).x - before_first.x).abs() > 0.5);

            // Narrower panes with a third column so 1–2 stay preferred (no two-pane flex)
            // and both fit inside the local visible interval under a left anchor.
            {
                let state = backend.state_mut();
                let rect = FloatRect {
                    x: 0.0,
                    y: 0.0,
                    w: 80.0,
                    h: 24.0,
                };
                for pane in &mut state.current_mut().workspaces[0].panes {
                    pane.scrollable_width = 0.20;
                }
                let mut third = Pane::new(3, 100, rect);
                third.scrollable_width = 0.20;
                state.current_mut().workspaces[0].panes.push(third);
                append_tiled_window(&mut state.current_mut().workspaces[0], 3);
                focus_pane(state, 1);
                state.animation = GeometryAnimation::None;
            }
            backend.render();
            let before = placement_x(backend.state(), 1);
            backend
                .dispatch(Msg::FocusPane(2))
                .expect("focus locally visible");
            assert_eq!(backend.state().current().focused_pane, Some(2));
            assert_eq!(
                backend.state().current().workspaces[0].scrollable_anchor,
                Some(1)
            );
            assert_eq!(backend.state().animation, GeometryAnimation::None);
            assert!((placement_x(backend.state(), 1) - before).abs() < 1e-5);
        });
    }

    #[test]
    fn scrollable_focus_wide_pane_reaffirm_keeps_reveal_edge() {
        crate::test_support::on_large_stack(|| {
            use crate::{AppRoot, Msg};
            use tui_lipan::TestBackend;

            let mut backend = TestBackend::new(AppRoot::default());
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 40,
                h: 30,
            });
            {
                let state = backend.state_mut();
                let rect = FloatRect {
                    x: 0.0,
                    y: 0.0,
                    w: 80.0,
                    h: 24.0,
                };
                state.current_mut().workspaces[0].layout_kind = LayoutKind::Scrollable;
                state.current_mut().workspaces[0].panes.clear();
                for id in [1, 2] {
                    let mut pane = Pane::new(id, 100, rect);
                    // Wider than the local viewport so both edges stay clipped.
                    pane.scrollable_width = 0.80;
                    state.current_mut().workspaces[0].panes.push(pane);
                    append_tiled_window(&mut state.current_mut().workspaces[0], id);
                }
                focus_pane(state, 1);
                state.animation = GeometryAnimation::None;
            }
            backend.render();
            backend
                .dispatch(Msg::FocusPane(2))
                .expect("focus wide rightward");
            assert_eq!(
                backend.state().current().workspaces[0].scrollable_reveal_edge,
                ScrollableRevealEdge::Right
            );
            assert_eq!(backend.state().animation, GeometryAnimation::AxisChange);
            backend.state_mut().animation = GeometryAnimation::None;
            backend.dispatch(Msg::FocusPane(2)).expect("reaffirm");
            assert_eq!(
                backend.state().current().workspaces[0].scrollable_reveal_edge,
                ScrollableRevealEdge::Right
            );
            assert_eq!(
                backend.state().animation,
                GeometryAnimation::None,
                "reaffirming a wide anchored pane must not re-arm"
            );
        });
    }

    #[test]
    fn focus_pane_anywhere_cross_workspace_finishes_instant() {
        crate::test_support::on_large_stack(|| {
            use std::sync::mpsc;

            use crate::control::{ControlCommand, ControlEnvelope, ControlRequest};
            use crate::{AppRoot, Msg};
            use tui_lipan::TestBackend;

            let mut backend = TestBackend::new(AppRoot::default());
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 100,
                h: 30,
            });
            {
                let state = backend.state_mut();
                let rect = FloatRect {
                    x: 0.0,
                    y: 0.0,
                    w: 80.0,
                    h: 24.0,
                };
                state.current_mut().workspaces[0].layout_kind = LayoutKind::Scrollable;
                for id in [2, 3, 4] {
                    state.current_mut().workspaces[0]
                        .panes
                        .push(Pane::new(id, 100, rect));
                    append_tiled_window(&mut state.current_mut().workspaces[0], id);
                }
                state.current_mut().workspaces[1].layout_kind = LayoutKind::Scrollable;
                state.current_mut().workspaces[1]
                    .panes
                    .push(Pane::new(10, 100, rect));
                append_tiled_window(&mut state.current_mut().workspaces[1], 10);
                state.current_mut().workspaces[1]
                    .panes
                    .push(Pane::new(11, 100, rect));
                append_tiled_window(&mut state.current_mut().workspaces[1], 11);
                focus_pane(state, 1);
                state.animation = GeometryAnimation::None;
            }
            backend.render();

            let (reply, response) = mpsc::channel();
            backend
                .dispatch(Msg::ControlRequest(ControlEnvelope {
                    request: ControlRequest {
                        command: ControlCommand::Focus { target: 10 },
                        source_pane: None,
                        source_session: None,
                        extension: None,
                        caller_context: None,
                        credential: None,
                    },
                    reply,
                    worker: None,
                    caller: None,
                }))
                .expect("cross-workspace focus");
            assert!(response.recv().unwrap().ok);
            assert_eq!(backend.state().current().active_workspace, 1);
            assert_eq!(backend.state().current().focused_pane, Some(10));
            assert_eq!(
                backend.state().animation,
                GeometryAnimation::None,
                "cross-workspace focus_pane_anywhere must finish instant"
            );

            backend.state_mut().animation = GeometryAnimation::None;
            let (reply, response) = mpsc::channel();
            backend
                .dispatch(Msg::ControlRequest(ControlEnvelope {
                    request: ControlRequest {
                        command: ControlCommand::Focus { target: 11 },
                        source_pane: None,
                        source_session: None,
                        extension: None,
                        caller_context: None,
                        credential: None,
                    },
                    reply,
                    worker: None,
                    caller: None,
                }))
                .expect("same-workspace focus");
            assert!(response.recv().unwrap().ok);
            assert_eq!(backend.state().current().active_workspace, 1);
            assert_eq!(backend.state().current().focused_pane, Some(11));
            assert_eq!(
                backend.state().current().workspaces[1].scrollable_anchor,
                Some(10),
                "same-workspace fully visible focus preserves the viewport"
            );
            assert_eq!(backend.state().animation, GeometryAnimation::None);
        });
    }
}
