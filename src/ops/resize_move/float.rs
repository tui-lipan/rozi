use tui_lipan::FloatRect;
use tui_lipan::prelude::*;

use crate::AppRoot;
use crate::layout::anim::GeometryAnimation;
#[cfg(test)]
use crate::layout::anim::PaneAnimationStyle;
use crate::layout::geometry::{
    canvas_local_point_from_mouse, clamp_float_rect, clamp_floating_rect,
    grabbed_edge_on_outer_border, resize_float_rect_from_corner, workspace_tile_bounds,
};
use crate::layout::model::{
    Direction, EVEN_SPLIT_RATIO, LayoutKind, ResizeCorner, SplitAxis, TileGap,
};
use crate::layout::tiling::{
    SplitEdge, allocate_dwindle, move_tiled_window_around_target, resize_tiled_split_for_edge,
};
use crate::layout::{
    self, placement_for, target_tiled_pane_for_drop, workspace_target_rects,
    workspace_target_rects_excluding,
};
use crate::ops::focus::{
    active_pane_mut, focus_pane, focus_pane_in_place, pin_scrollable_scroll, request_pane_focus,
    scrollable_scroll, scrollable_visible_span, settle_scrollable_after_reorder,
    step_scrollable_strip, sync_scrollable_reveal,
};
use crate::pane::id::PaneId;
use crate::state::{MoveSession, Pane, ResizeSession, State, Workspace};

use super::tiling::{
    master_available_width, resize_master_split_by_pixels, resize_scrollable_width_by_pixels,
};

/// Whether tree-based split resizing applies to this layout. Grid and monocle place panes
/// purely by formula - there is no ratio to adjust, and writing into the dwindle tree
/// would silently rearrange the layouts that do read it.
pub(super) fn layout_has_resizable_splits(kind: LayoutKind) -> bool {
    kind == LayoutKind::Dwindle
}

pub(super) fn ensure_tile_tree(workspace: &mut Workspace) {
    if workspace.tile_tree.is_none() {
        workspace.tile_tree = layout::effective_tile_tree(workspace, None);
    }
}

fn float_keyboard_delta(direction: Direction, bounds: FloatRect) -> (f32, f32) {
    match direction {
        Direction::Left => (-super::keyboard_step_cells(bounds.w), 0.0),
        Direction::Right => (super::keyboard_step_cells(bounds.w), 0.0),
        Direction::Up => (0.0, -super::keyboard_step_cells(bounds.h)),
        Direction::Down => (0.0, super::keyboard_step_cells(bounds.h)),
    }
}

/// Translate the focused floating pane one step. Returns whether the focus was floating at all, so
/// `super::tiling::reorder_focused_in_direction` can fall through to the tiled reorder when it was
/// not.
pub(super) fn move_focused_float(ctx: &mut Context<AppRoot>, direction: Direction) -> bool {
    let Some(id) = ctx.state.focused_pane() else {
        return false;
    };
    let bounds = ctx.state.floating_bounds(ctx.viewport());
    let (dx, dy) = float_keyboard_delta(direction, bounds);
    let Some(pane) = active_pane_mut(&mut ctx.state, id) else {
        return false;
    };
    if !pane.floating || pane.fullscreen {
        return false;
    }
    // Same visible-margin clamp as the pointer drag.
    let moved = clamp_floating_rect(
        FloatRect {
            x: pane.floating_rect.x + dx,
            y: pane.floating_rect.y + dy,
            ..pane.floating_rect
        },
        bounds,
    );
    if moved != pane.floating_rect {
        pane.floating_rect = moved;
        // Snap, matching the pointer drag. Held keys repeat faster than a glide completes, so each
        // step would restart the previous one mid-flight and the pane would trail the keypresses.
        ctx.state.animation = GeometryAnimation::None;
    }
    // Credit the keyboard move even when the pane is already against an edge and the clamp kept
    // it in place: the user performed the gesture the tour asks for.
    crate::ops::welcome::note_power_float_move(ctx, crate::state::TutorialInputKind::Keyboard);
    true
}

/// Grow (`Right`/`Down`) or shrink (`Left`/`Up`) the focused floating pane one step, anchored at
/// its top-left corner - dragging the top-left instead would walk the pane across the workspace as
/// it resized. Returns whether the focus was floating at all.
pub(super) fn resize_focused_float(ctx: &mut Context<AppRoot>, direction: Direction) -> bool {
    let Some(id) = ctx.state.focused_pane() else {
        return false;
    };
    let bounds = ctx.state.floating_bounds(ctx.viewport());
    let (dx, dy) = float_keyboard_delta(direction, bounds);
    let Some(pane) = active_pane_mut(&mut ctx.state, id) else {
        return false;
    };
    if !pane.floating || pane.fullscreen {
        return false;
    }
    let mut resized =
        resize_float_rect_from_corner(pane.floating_rect, ResizeCorner::LowerRight, dx, dy, bounds);
    // A pane already flush against the right or bottom edge cannot grow that way, which would
    // leave the key dead. Fall back to the opposite corner so it grows inward instead.
    if resized == pane.floating_rect {
        resized = resize_float_rect_from_corner(
            pane.floating_rect,
            ResizeCorner::UpperLeft,
            -dx,
            -dy,
            bounds,
        );
    }
    if resized != pane.floating_rect {
        pane.floating_rect = resized;
        ctx.state.animation = GeometryAnimation::None;
    }
    true
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn begin_move(
    ctx: &mut Context<AppRoot>,
    id: PaneId,
    current_rect: FloatRect,
    from_local_x: u16,
    from_local_y: u16,
    target_w: u16,
    target_h: u16,
    modified: bool,
) -> Update {
    if !modified {
        return Update::none();
    }
    // The scratchpad is client-local, so a follower moves and resizes its panes freely; only the
    // shared workspace needs the lease.
    if !ctx.state.scratch_visible && crate::ops::session::nudge_if_follower(ctx) {
        return Update::full();
    }
    if ctx.state.active_workspace_ref().layout_kind == LayoutKind::Spatial {
        focus_pane_in_place(&mut ctx.state, id);
    } else {
        focus_pane(&mut ctx.state, id);
    }
    request_pane_focus(ctx, id);
    let content_left = ctx.state.terminal_content_left_offset(ctx.viewport());
    let content_top = ctx.state.content_top_offset();
    let mut session = None;
    if let Some(pane) = active_pane_mut(&mut ctx.state, id) {
        pane.opening = false;
        if !pane.fullscreen {
            let was_floating = pane.floating;
            // The view supplies the rendered rectangle in root space. Layout and drag publishing
            // use canvas space, whose origin is below a top workbar.
            let drag_rect = FloatRect {
                y: current_rect.y - f32::from(content_top),
                ..current_rect
            };
            if was_floating {
                pane.floating_rect = drag_rect;
            }
            let pointer_x = i32::from(content_left)
                + drag_rect.x.round() as i32
                + i32::from(from_local_x.min(target_w.saturating_sub(1)));
            let pointer_y = i32::from(content_top)
                + drag_rect.y.round() as i32
                + i32::from(from_local_y.min(target_h.saturating_sub(1)));
            session = Some(MoveSession {
                id,
                was_floating,
                drag_rect,
                start_rect: drag_rect,
                pointer_x,
                pointer_y,
                pointer_exact_x: pointer_x as f32,
                pointer_exact_y: pointer_y as f32,
                outside_window: false,
                drop_rect: None,
                drop_jump: 0.0,
            });
        }
    }
    if session.is_some_and(|session| !session.was_floating) {
        // Lifting a column shortens the Scrollable strip and takes the viewport anchor out of it.
        // Pin the scroll it has now so the columns left behind stay under the pointer instead of
        // jumping to wherever the anchor fallback lands.
        if let Some(scroll) = scrollable_scroll(&ctx.state, None) {
            pin_scrollable_scroll(&mut ctx.state, Some(id), scroll);
        }
    }
    ctx.state.moving_pane = session;
    refresh_drop_preview(ctx);
    arm_drag_edge_scroll(ctx);
    ctx.state.animation = if session.is_some_and(|session| !session.was_floating) {
        GeometryAnimation::TileFloat
    } else {
        GeometryAnimation::None
    };
    publish_tiled_drag(ctx, session);
    Update::full()
}

/// Mirror a tiled drag to the other clients. A floating drag needs nothing: its rectangle is part
/// of the shared document, so the ordinary layout commit already replicates it.
fn publish_tiled_drag(ctx: &mut Context<AppRoot>, session: Option<MoveSession>) {
    // A client-relative drag rectangle has no meaning in another camera.
    if ctx.state.active_workspace_ref().layout_kind == LayoutKind::Spatial {
        return;
    }
    if let Some(session) = session.filter(|session| !session.was_floating) {
        crate::ops::session::publish_drag(ctx, session.id, session.drag_rect);
    }
}

pub(crate) fn move_pane(
    ctx: &mut Context<AppRoot>,
    id: PaneId,
    dx: f32,
    dy: f32,
    outside: bool,
) -> Update {
    // The modifier or prefix authorizes pickup. The captured mouse button owns the move
    // until release, even if later pointer reports omit the modifier.
    let layout_bounds = ctx.state.layout_bounds(ctx.viewport());
    let floating_bounds = ctx.state.floating_bounds(ctx.viewport());
    let scratch = ctx.state.scratch_visible;
    let spatial = ctx.state.active_workspace_ref().layout_kind == LayoutKind::Spatial;
    let mut persisted_floating_rect = None;
    if let Some(session) = ctx
        .state
        .moving_pane
        .as_mut()
        .filter(|session| session.id == id)
    {
        session.drag_rect.x += dx;
        session.drag_rect.y += dy;
        let bounds = if session.was_floating {
            floating_bounds
        } else {
            layout_bounds
        };
        session.drag_rect = if spatial && !session.was_floating {
            session.drag_rect
        } else if scratch && !session.was_floating {
            clamp_float_rect(session.drag_rect, bounds)
        } else {
            clamp_floating_rect(session.drag_rect, bounds)
        };
        session.pointer_exact_x += dx;
        session.pointer_exact_y += dy;
        session.pointer_x = session.pointer_exact_x.round() as i32;
        session.pointer_y = session.pointer_exact_y.round() as i32;
        session.outside_window = outside;
        if session.was_floating {
            persisted_floating_rect = Some(session.drag_rect);
        }
        // A scrolling canvas moves the other tiles a little every tick. Easing them there would
        // leave them trailing behind.
        let scrolling = spatial && ctx.state.drag_edge_scroll_armed;
        ctx.state.animation = if session.was_floating || scrolling {
            GeometryAnimation::None
        } else {
            GeometryAnimation::TileFloat
        };
    }
    if let Some(rect) = persisted_floating_rect
        && let Some(pane) = active_pane_mut(&mut ctx.state, id)
    {
        pane.floating_rect = rect;
    }
    refresh_drop_preview(ctx);
    arm_drag_edge_scroll(ctx);
    let session = ctx.state.moving_pane.filter(|session| session.id == id);
    publish_tiled_drag(ctx, session);
    if outside && session.is_some() {
        crate::ops::window_drag::start(ctx, id);
    }
    Update::full()
}

pub(crate) fn end_move(
    ctx: &mut Context<AppRoot>,
    id: PaneId,
    x: u16,
    y: u16,
    outside: bool,
) -> Update {
    crate::ops::session::flush_live_layout_gesture(ctx);
    crate::ops::window_drag::released(&mut ctx.state);
    let session = ctx.state.moving_pane.filter(|session| session.id == id);
    if session.is_some() {
        ctx.state.moving_pane = None;
    }
    if let Some(session) = session {
        let should_tear_off = (outside || session.outside_window)
            && !ctx.state.scratch_visible
            && ctx.host().supports_windows()
            && crate::ops::window::can_tear_off_pane(&ctx.state, id);
        if should_tear_off {
            return crate::ops::window::tear_off_pane_to_new_window(ctx, id, true);
        }
        if session.was_floating {
            let snapped = FloatRect {
                x: session.drag_rect.x.round(),
                y: session.drag_rect.y.round(),
                w: session.drag_rect.w.round().max(1.0),
                h: session.drag_rect.h.round().max(1.0),
            };
            if let Some(pane) = active_pane_mut(&mut ctx.state, id) {
                pane.floating_rect = snapped;
            }
            ctx.restart_transition_from(
                crate::view::animation::float_settle_key(id),
                session.drag_rect,
                snapped,
                crate::view::animation::FLOAT_SETTLE,
            );
            crate::ops::welcome::note_power_float_move(ctx, crate::state::TutorialInputKind::Mouse);
        } else {
            let viewport = ctx.viewport();
            if ctx.state.active_workspace_ref().layout_kind == LayoutKind::Spatial {
                drop_spatial_tile(ctx, session, viewport);
            } else {
                drop_tiled_pane_at(&mut ctx.state, id, x, y, viewport);
            }
            // Commit the tree the drop produced before retiring the lifted copy; see
            // `finish_published_drag`. `moving_pane` is already cleared above, so the commit this
            // flushes describes the settled layout rather than the gesture.
            crate::ops::session::finish_published_drag(ctx);
        }
        crate::ops::welcome::note_rearrange(ctx, crate::state::TutorialInputKind::Mouse);
    }
    Update::full()
}

/// The platform took over a pane drag that left the window, to carry the pane to another one. The
/// pane goes back to where it was; the window it is dropped on decides where it goes next.
pub(crate) fn hand_move_to_platform(ctx: &mut Context<AppRoot>) {
    crate::ops::session::flush_live_layout_gesture(ctx);
    let Some(session) = ctx.state.moving_pane.take() else {
        return;
    };
    if !session.was_floating {
        ctx.state.animation = GeometryAnimation::TileFloat;
        crate::ops::spatial::end_pan(ctx);
        crate::ops::session::finish_published_drag(ctx);
    }
}

/// Place pane `id`, just brought into the active workspace, where it was dropped: root cell
/// `(x, y)`. A floating pane keeps its own place.
pub(crate) fn place_dropped_pane(ctx: &mut Context<AppRoot>, id: PaneId, x: u16, y: u16) {
    let floating = active_pane_mut(&mut ctx.state, id).is_none_or(|pane| pane.floating);
    if floating {
        return;
    }
    let viewport = ctx.viewport();
    if ctx.state.active_workspace_ref().layout_kind == LayoutKind::Spatial {
        // The pointer carries the pane by its top-left corner.
        let at = crate::ops::spatial::canvas_cell(&ctx.state, x, y, viewport);
        let tile = workspace_tile_bounds(
            ctx.state.layout_bounds(viewport),
            ctx.state.layout_top_gap(),
        );
        let ws = ctx.state.active_workspace_mut();
        let Some(pane) = ws.panes.iter_mut().find(|pane| pane.id == id) else {
            return;
        };
        let size = pane.place.take().map(|place| (place.cols, place.rows));
        let anchor = ws.focused_pane.filter(|focused| *focused != id);
        let place = ws.free_place_at(at, size, anchor, (tile.w as u16, tile.h as u16));
        if let Some(pane) = active_pane_mut(&mut ctx.state, id) {
            pane.place = Some(place);
        }
        ctx.state.animation = GeometryAnimation::TileFloat;
    } else {
        drop_tiled_pane_at(&mut ctx.state, id, x, y, viewport);
    }
}

/// End any pointer gesture on the shared workspace before a discrete change to the shared layout.
///
/// Every such change - a layout action, a control write, a spawn, a user close - calls this first,
/// so the gesture's last step goes out as its own live revision and the change becomes an ordinary
/// one that followers animate. Without it the two would share one live commit, and followers
/// would snap a transition the controller animates. A gesture in the client-local scratchpad has
/// nothing to do with the shared layout and is left alone.
pub(crate) fn finish_shared_pointer_gesture(ctx: &mut Context<AppRoot>) {
    if !ctx.state.scratch_visible {
        finish_pointer_layout_interaction(ctx);
    }
}

/// Finish any pointer-driven layout edit before an action changes pane/layout mode. Mouse drag-end
/// events arriving afterward become harmless because their session has already been cleared.
pub(crate) fn finish_pointer_layout_interaction(ctx: &mut Context<AppRoot>) {
    // Before the action that follows can change the layout, so the two never share a commit.
    crate::ops::session::flush_live_layout_gesture(ctx);
    if let Some(session) = ctx.state.moving_pane {
        // In place: the drop settles the Scrollable viewport from the strip as it is drawn mid-drag.
        focus_pane_in_place(&mut ctx.state, session.id);
        request_pane_focus(ctx, session.id);
        let x = session.pointer_x.clamp(0, i32::from(u16::MAX)) as u16;
        let y = session.pointer_y.clamp(0, i32::from(u16::MAX)) as u16;
        end_move(ctx, session.id, x, y, false);
    }
    ctx.state.resizing_pane = None;
    ctx.state.split_drag = None;
}

pub(crate) fn begin_resize(
    ctx: &mut Context<AppRoot>,
    id: PaneId,
    corner: ResizeCorner,
    x: u16,
    y: u16,
    modified: bool,
) -> Update {
    if !modified {
        return Update::none();
    }
    // The scratchpad is client-local, so a follower moves and resizes its panes freely; only the
    // shared workspace needs the lease.
    if !ctx.state.scratch_visible && crate::ops::session::nudge_if_follower(ctx) {
        return Update::full();
    }
    let workspace = ctx.state.layout_target();
    let scrollable_layout =
        ctx.state.workspace_for(workspace).layout_kind == LayoutKind::Scrollable;
    // Clear first; focus_pane re-arms AxisChange only when Scrollable focus/anchor actually moves.
    ctx.state.animation = GeometryAnimation::None;
    if ctx.state.active_workspace_ref().layout_kind == LayoutKind::Spatial {
        focus_pane_in_place(&mut ctx.state, id);
        // Unlike a left press, a right press has not focused the pane and brought it into view.
        crate::ops::spatial::glide_to_reveal(ctx, id);
    } else {
        focus_pane(&mut ctx.state, id);
    }
    request_pane_focus(ctx, id);
    ensure_tile_tree(ctx.state.workspace_for_mut(workspace));
    let start_floating_rect = active_pane_mut(&mut ctx.state, id)
        .filter(|pane| pane.floating)
        .map(|pane| pane.floating_rect);
    let start_scrollable_width = {
        let ws = ctx.state.workspace_for(workspace);
        (scrollable_layout && start_floating_rect.is_none())
            .then(|| {
                ws.panes
                    .iter()
                    .find(|pane| pane.id == id && !pane.floating && !pane.closing)
                    .map(|pane| pane.scrollable_width)
            })
            .flatten()
    };
    // Grabbing an upper corner of a pane against the dropdown's top edge grabs the dropdown's own
    // border: there is no split above it to move, so the drag's vertical component resizes the
    // scratchpad instead. Recorded once here so every event applies its delta from this origin.
    let start_scratch_height = (ctx.state.scratch_visible
        && start_floating_rect.is_none()
        && matches!(corner, ResizeCorner::UpperLeft | ResizeCorner::UpperRight)
        && crate::scratchpad::pane_touches_top_edge(&ctx.state, id))
    .then(|| crate::scratchpad::scratch_height_fraction(&ctx.state));
    ctx.state.resizing_pane = Some(ResizeSession {
        id,
        corner,
        workspace,
        start_x: x,
        start_y: y,
        start_tile_tree: ctx.state.workspace_for(workspace).tile_tree.clone(),
        start_split_ratios: ctx.state.workspace_for(workspace).split_ratios.clone(),
        start_floating_rect,
        start_place: crate::layout::TileSource::place(ctx.state.workspace_for(workspace), id),
        place_rest: FloatRect::default(),
        start_scrollable_width,
        start_scratch_height,
    });
    Update::full()
}

pub(crate) fn resize_pane(
    ctx: &mut Context<AppRoot>,
    id: PaneId,
    // The corner is fixed when the resize begins; the per-event callback value is ignored in favor
    // of the session's stored corner so a jittery pointer near a border does not flip axes mid-drag.
    _corner: ResizeCorner,
    from: (u16, u16),
    current: (f32, f32),
) -> Update {
    // The modifier or prefix authorizes pickup. The captured mouse button owns the resize
    // until release, even if later pointer reports omit the modifier.
    // The drag delta is applied relative to the start snapshot captured by `begin_resize`. Without
    // a matching session (a follower blocked from mutating the layout, or a stray drag event) there
    // is no tree to restore first, so each event would restack the delta onto the already-resized
    // tree and compound the drag. Bail instead of resizing.
    let Some(session) = ctx.state.resizing_pane.as_ref().filter(|session| {
        session.id == id && session.start_x == from.0 && session.start_y == from.1
    }) else {
        return Update::none();
    };
    let corner = session.corner;
    let target = session.workspace;
    let start_tile_tree = session.start_tile_tree.clone();
    let start_split_ratios = session.start_split_ratios.clone();
    let start_floating_rect = session.start_floating_rect;
    let start_place = session.start_place;
    let start_scrollable_width = session.start_scrollable_width;
    let start_scratch_height = session.start_scratch_height;
    let scrollable_resize = start_scrollable_width.is_some();
    if !scrollable_resize {
        // Scrollable mouse resize retains an AxisChange armed by begin_resize so strip siblings
        // can animate; other layouts keep snapping during the drag.
        ctx.state.animation = GeometryAnimation::None;
    }
    let workspace = ctx.state.workspace_for_mut(target);
    workspace.tile_tree = start_tile_tree;
    workspace.split_ratios = start_split_ratios;
    if let Some(rect) = start_floating_rect
        && let Some(pane) = active_pane_mut(&mut ctx.state, id)
    {
        pane.floating_rect = rect;
    }
    if let Some(width) = start_scrollable_width
        && let Some(pane) = ctx
            .state
            .workspace_for_mut(target)
            .panes
            .iter_mut()
            .find(|pane| pane.id == id)
    {
        pane.scrollable_width = width;
    }
    if let Some(place) = start_place
        && let Some(pane) = active_pane_mut(&mut ctx.state, id)
    {
        pane.place = Some(place);
    }
    let dx = current.0 - f32::from(from.0);
    let dy = current.1 - f32::from(from.1);
    let viewport = ctx.viewport();
    // Dragging the grabbed top edge up (negative dy) grows the bottom-anchored dropdown. The
    // vertical delta is spent here, so `resize_pane_state` only applies the horizontal one and
    // does not also hunt for a vertical split that the outer border has no room for.
    let dy = if let Some(start) = start_scratch_height {
        crate::scratchpad::set_height_from(&mut ctx.state, start, -dy, viewport);
        0.0
    } else {
        dy
    };
    resize_pane_state(&mut ctx.state, id, corner, dx, dy, viewport);
    Update::full()
}

fn resize_pane_state(
    state: &mut State,
    id: PaneId,
    corner: ResizeCorner,
    dx: f32,
    dy: f32,
    viewport: Rect,
) {
    if state.active_workspace_ref().layout_kind == LayoutKind::Spatial {
        focus_pane_in_place(state, id);
    } else {
        focus_pane(state, id);
    }
    let floating = state
        .active_workspace_ref()
        .panes
        .iter()
        .any(|pane| pane.id == id && pane.floating);
    let bounds = if floating {
        state.floating_bounds(viewport)
    } else {
        state.layout_bounds(viewport)
    };
    let Some(pane) = active_pane_mut(state, id) else {
        return;
    };

    if pane.fullscreen {
        return;
    }

    if pane.floating {
        pane.floating_rect =
            resize_float_rect_from_corner(pane.floating_rect, corner, dx, dy, bounds);
        return;
    }

    let effective_dx = match corner {
        ResizeCorner::UpperLeft | ResizeCorner::LowerLeft => -dx,
        ResizeCorner::UpperRight | ResizeCorner::LowerRight => dx,
    };
    let effective_dy = match corner {
        ResizeCorner::UpperLeft | ResizeCorner::UpperRight => -dy,
        ResizeCorner::LowerLeft | ResizeCorner::LowerRight => dy,
    };

    let layout_kind = state.active_workspace_ref().layout_kind;
    if layout_kind == LayoutKind::Spatial {
        let rest = state
            .active_workspace_mut()
            .resize_spatial(id, corner, dx, dy);
        if let Some(session) = state.resizing_pane.as_mut() {
            session.place_rest = rest;
        }
        return;
    }
    if layout_kind == LayoutKind::Master {
        let tile_bounds = workspace_tile_bounds(bounds, state.layout_top_gap());
        let focused_rect = {
            let placements = workspace_target_rects(
                state.active_workspace_ref(),
                bounds,
                state.layout_top_gap(),
                state.tile_gap(),
            );
            placement_for(&placements, id)
        };
        if focused_rect.is_some_and(|rect| {
            grabbed_edge_on_outer_border(
                rect,
                tile_bounds,
                corner,
                crate::layout::model::SplitAxis::Horizontal,
            )
        }) {
            return;
        }
        let tile_gap = state.tile_gap();
        resize_master_split_by_pixels(
            state.active_workspace_mut(),
            id,
            effective_dx,
            master_available_width(tile_bounds, tile_gap),
        );
        state.animation = GeometryAnimation::None;
        return;
    }
    if layout_kind == LayoutKind::Scrollable {
        // Horizontal delta only; vertical is ignored. Corner convention matches dwindle/master.
        let tile_bounds = workspace_tile_bounds(bounds, state.layout_top_gap());
        let resized = resize_scrollable_width_by_pixels(
            state.active_workspace_mut(),
            id,
            effective_dx,
            tile_bounds.w.max(1.0),
        );
        if resized {
            // Sync local reveal from post-resize geometry without arming AxisChange. Do not force
            // None here — begin_resize may have armed AxisChange so strip siblings still animate.
            sync_scrollable_reveal(state, id, false);
        }
        return;
    }
    if !layout_has_resizable_splits(layout_kind) {
        return;
    }

    let tile_bounds = workspace_tile_bounds(bounds, state.layout_top_gap());
    ensure_tile_tree(state.active_workspace_mut());
    let Some(tree) = layout::effective_tile_tree(state.active_workspace_ref(), None) else {
        return;
    };

    // The grabbed corner's edge on each axis. An edge on the terminal boundary has no
    // divider to drag, so skip resizing that axis instead of inverting the inner divider.
    let focused_rect = {
        let mut placements = Vec::new();
        allocate_dwindle(&tree, tile_bounds, TileGap::DEFAULT, &mut placements);
        placement_for(&placements, id)
    };

    for (axis, pixels) in [
        (crate::layout::model::SplitAxis::Horizontal, effective_dx),
        (crate::layout::model::SplitAxis::Vertical, effective_dy),
    ] {
        if pixels == 0.0 {
            continue;
        }
        if focused_rect.is_some_and(|r| grabbed_edge_on_outer_border(r, tile_bounds, corner, axis))
        {
            continue;
        }
        let edge = split_edge_for_corner(axis, corner);
        let tile_gap = state.tile_gap();
        resize_tiled_split_for_edge(
            state.active_workspace_mut(),
            tile_bounds,
            tile_gap,
            id,
            axis,
            edge,
            pixels,
        );
    }

    state.animation = GeometryAnimation::None;
}

fn split_edge_for_corner(axis: crate::layout::model::SplitAxis, corner: ResizeCorner) -> SplitEdge {
    match axis {
        crate::layout::model::SplitAxis::Horizontal => match corner {
            ResizeCorner::UpperLeft | ResizeCorner::LowerLeft => SplitEdge::Leading,
            ResizeCorner::UpperRight | ResizeCorner::LowerRight => SplitEdge::Trailing,
        },
        crate::layout::model::SplitAxis::Vertical => match corner {
            ResizeCorner::UpperLeft | ResizeCorner::UpperRight => SplitEdge::Leading,
            ResizeCorner::LowerLeft | ResizeCorner::LowerRight => SplitEdge::Trailing,
        },
    }
}

/// Where a tiled pane released at root point `(x, y)` lands: the pane whose slot is split for it,
/// and how. `None` sends it back to its own slot.
struct TiledDrop {
    target: PaneId,
    axis: SplitAxis,
    moving_first: bool,
}

fn tiled_drop_at(state: &State, id: PaneId, x: u16, y: u16, viewport: Rect) -> Option<TiledDrop> {
    let bounds = state.layout_bounds(viewport);
    let drop_point = canvas_local_point_from_mouse(
        x,
        y,
        bounds,
        state.terminal_content_left_offset(viewport),
        state.content_top_offset(),
    );
    let workspace = state.active_workspace_ref();
    let placements = workspace_target_rects_excluding(
        workspace,
        bounds,
        Some(id),
        state.layout_top_gap(),
        state.tile_gap(),
    );
    let tiled_ids: Vec<PaneId> = workspace
        .tiled_ids()
        .into_iter()
        .filter(|target_id| *target_id != id)
        .collect();
    let target = target_tiled_pane_for_drop(&placements, &tiled_ids, drop_point)?;
    let target_rect = placement_for(&placements, target)?;
    // `target_rect` comes from the layout with the dragged pane already taken out, which is both
    // what the drop edge is measured against and the slot the new split will divide.
    let (axis, moving_first) = layout::drop_split_for_target(target_rect, drop_point);
    Some(TiledDrop {
        target,
        axis,
        moving_first,
    })
}

fn drop_tiled_pane_at(state: &mut State, id: PaneId, x: u16, y: u16, viewport: Rect) {
    state.animation = GeometryAnimation::TileFloat;
    // The strip the pointer dropped onto is the one drawn with this pane lifted out; its scroll is
    // what the landing is measured against.
    let prior_scroll = scrollable_scroll(state, Some(id));
    // No target: the pane returns to its own slot, under the same scroll.
    if let Some(drop) = tiled_drop_at(state, id, x, y, viewport) {
        // The target's slot is always halved: dropping a pane onto another is a fresh split, so it
        // reads as one regardless of how wide or tall either pane happened to be beforehand.
        move_tiled_window_around_target(
            state.active_workspace_mut(),
            id,
            drop.target,
            drop.axis,
            drop.moving_first,
            EVEN_SPLIT_RATIO,
        );
    }
    settle_scrollable_after_reorder(state, id, prior_scroll);
}

/// The canvas rect tiled pane `id` would take if released at root point `(x, y)`. The release
/// itself runs - the tree move and the Scrollable viewport settling after it - is measured, and is
/// undone, so the outline and the landing cannot disagree.
fn tiled_drop_preview(
    state: &mut State,
    id: PaneId,
    x: u16,
    y: u16,
    viewport: Rect,
) -> Option<FloatRect> {
    let animation = state.animation;
    let workspace = state.active_workspace_ref();
    let saved = (
        workspace.tile_tree.clone(),
        workspace.last_move_swap,
        workspace.last_directional_focus,
        workspace.scrollable_anchor,
        workspace.scrollable_reveal_edge,
    );
    drop_tiled_pane_at(state, id, x, y, viewport);
    let rect = placement_for(
        &workspace_target_rects(
            state.active_workspace_ref(),
            state.layout_bounds(viewport),
            state.layout_top_gap(),
            state.tile_gap(),
        ),
        id,
    );
    state.animation = animation;
    let workspace = state.active_workspace_mut();
    (
        workspace.tile_tree,
        workspace.last_move_swap,
        workspace.last_directional_focus,
        workspace.scrollable_anchor,
        workspace.scrollable_reveal_edge,
    ) = saved;
    rect
}

/// The canvas rect a pane coming from another window would take if dropped at root point `(x, y)`.
///
/// The drop runs on `stand_in`, a pane put into the active workspace for the measurement and taken
/// out again, through the same path as the drop itself, so the outline and the landing agree.
pub(crate) fn incoming_drop_preview(
    state: &mut State,
    stand_in: Pane,
    x: u16,
    y: u16,
    viewport: Rect,
) -> (Option<FloatRect>, Pane) {
    let id = stand_in.id;
    let workspace = state.active_workspace_mut();
    let saved = (
        workspace.tile_tree.clone(),
        workspace.last_move_swap,
        workspace.last_directional_focus,
        workspace.scrollable_anchor,
        workspace.scrollable_reveal_edge,
    );
    workspace.panes.push(stand_in);
    crate::layout::tiling::append_tiled_window(workspace, id);
    let rect = tiled_drop_preview(state, id, x, y, viewport);
    let workspace = state.active_workspace_mut();
    let at = workspace
        .panes
        .iter()
        .rposition(|pane| pane.id == id)
        .expect("the stand-in was put in above");
    let stand_in = workspace.panes.remove(at);
    (
        workspace.tile_tree,
        workspace.last_move_swap,
        workspace.last_directional_focus,
        workspace.scrollable_anchor,
        workspace.scrollable_reveal_edge,
    ) = saved;
    (rect, stand_in)
}

/// The canvas rect tiled pane `id` of the active workspace, away in a drag to another window, would
/// take if dropped back at root point `(x, y)`. Measured with the pane itself left out, as it is
/// drawn while away.
pub(crate) fn returning_drop_preview(
    state: &mut State,
    id: PaneId,
    x: u16,
    y: u16,
    viewport: Rect,
) -> Option<FloatRect> {
    tiled_drop_preview(state, id, x, y, viewport)
}

/// How close to the strip's visible edge, in cells, a dragged pane's pointer scrolls it. Wider than
/// a ScrollView's two-row zone: a column is a big target, and a thin strip at the screen edge is
/// hard to hit with a pane in hand.
const DRAG_EDGE_SCROLL_MARGIN: f32 = 6.0;
/// How long the pointer rests at the edge before each column the strip scrolls.
const DRAG_EDGE_SCROLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(400);

/// The side of the Scrollable strip a tiled drag's pointer rests against, if any: `true` right.
fn drag_edge_side(state: &State, viewport: Rect) -> Option<bool> {
    let session = state.moving_pane.filter(|session| !session.was_floating)?;
    let (left, right) = scrollable_visible_span(state, Some(session.id))?;
    let (x, _) = canvas_local_point_from_mouse(
        session.pointer_x.clamp(0, i32::from(u16::MAX)) as u16,
        session.pointer_y.clamp(0, i32::from(u16::MAX)) as u16,
        state.layout_bounds(viewport),
        state.terminal_content_left_offset(viewport),
        state.content_top_offset(),
    );
    if x < left + DRAG_EDGE_SCROLL_MARGIN {
        Some(false)
    } else if x >= right - DRAG_EDGE_SCROLL_MARGIN {
        Some(true)
    } else {
        None
    }
}

/// How often a Spatial canvas follows a tile held past the edge of the view.
const CANVAS_SCROLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(16);

/// How fast, in cells per second, a Spatial tile held past the edge scrolls the canvas, if it does.
fn canvas_scroll_speed(state: &State, viewport: Rect) -> Option<(f32, f32)> {
    let session = state
        .moving_pane
        .filter(|session| !session.was_floating && !session.outside_window)?;
    let ws = state.active_workspace_ref();
    if ws.layout_kind != LayoutKind::Spatial || ws.spatial.preview() {
        return None;
    }
    let view = workspace_tile_bounds(state.layout_bounds(viewport), state.layout_top_gap());
    let pointer = (
        session.pointer_exact_x - f32::from(state.terminal_content_left_offset(viewport)),
        session.pointer_exact_y - f32::from(state.content_top_offset()),
    );
    let speed =
        crate::layout::spatial::edge_scroll(session.start_rect, session.drag_rect, pointer, view);
    (speed != (0., 0.)).then_some(speed)
}

/// Queue a scroll when a tiled drag reaches the edge of a Scrollable strip with columns clipped
/// beyond it, or carries a Spatial tile out of view. The tick scrolls only if it is still there.
fn arm_drag_edge_scroll(ctx: &mut Context<AppRoot>) {
    if ctx.state.drag_edge_scroll_armed {
        return;
    }
    let viewport = ctx.viewport();
    let interval = if canvas_scroll_speed(&ctx.state, viewport).is_some() {
        CANVAS_SCROLL_INTERVAL
    } else if drag_edge_side(&ctx.state, viewport).is_some() {
        DRAG_EDGE_SCROLL_INTERVAL
    } else {
        return;
    };
    let Some(link) = ctx.state.command_link.clone() else {
        return;
    };
    ctx.state.drag_edge_scroll_armed = true;
    link.send_after(interval, crate::Msg::DragEdgeScrollTick);
}

/// Scroll the strip one column toward the edge the dragged pane rests against, or a Spatial canvas
/// a little toward the tile held past its edge, then wait for the next one.
pub(crate) fn drag_edge_scroll_tick(ctx: &mut Context<AppRoot>) -> Update {
    ctx.state.drag_edge_scroll_armed = false;
    if let Some((x, y)) = canvas_scroll_speed(&ctx.state, ctx.viewport()) {
        let step = CANVAS_SCROLL_INTERVAL.as_secs_f32();
        // The tile stays under the pointer, so only the canvas below it moves.
        let update = crate::ops::spatial::pan(ctx, -x * step, -y * step);
        arm_drag_edge_scroll(ctx);
        return update;
    }
    let Some(rightward) = drag_edge_side(&ctx.state, ctx.viewport()) else {
        return Update::none();
    };
    let Some(id) = ctx.state.moving_pane.map(|session| session.id) else {
        return Update::none();
    };
    if !step_scrollable_strip(&mut ctx.state, Some(id), rightward) {
        return Update::none();
    }
    ctx.state.animation = GeometryAnimation::TileFloat;
    refresh_drop_preview(ctx);
    arm_drag_edge_scroll(ctx);
    Update::full()
}

/// Set a Spatial tile down where the pointer left it. Tiles snap beside a near neighbour and never
/// overlap, so one released on top of others goes to the nearest free place.
fn drop_spatial_tile(ctx: &mut Context<AppRoot>, session: MoveSession, viewport: Rect) {
    let Some((place, landing)) = spatial_drop(&ctx.state, session, viewport) else {
        return;
    };
    if let Some(pane) = active_pane_mut(&mut ctx.state, session.id) {
        pane.place = Some(place);
    }
    // Scrolling while the tile was held may have left the canvas between two cells.
    crate::ops::spatial::end_pan(ctx);
    let from = FloatRect {
        x: session.drag_rect.x - landing.x,
        y: session.drag_rect.y - landing.y,
        ..FloatRect::default()
    };
    // Onto the grid or a snap line it settles like a floating pane. Farther, it needs time to be
    // followed.
    let animations = ctx.state.config.animations;
    let config = if from.x.abs().max(from.y.abs()) <= 3.0 {
        crate::view::animation::FLOAT_SETTLE
    } else if animations.enabled && animations.tile_float {
        crate::layout::anim::geometry_transition(animations.geometry_duration)
    } else {
        crate::layout::anim::instant_transition()
    };
    ctx.restart_transition_from(
        crate::view::animation::spatial_settle_key(session.id),
        from,
        FloatRect::default(),
        config,
    );
}

/// The place a Spatial tile takes when released now, and where that is on the canvas.
fn spatial_drop(
    state: &State,
    session: MoveSession,
    viewport: Rect,
) -> Option<(crate::layout::spatial::Place, FloatRect)> {
    use crate::layout::TileSource;
    let ws = state.active_workspace_ref();
    let bounds = workspace_tile_bounds(state.layout_bounds(viewport), state.layout_top_gap());
    let view = ws.spatial_view(bounds);
    let (x, y) = view.origin.unwrap_or_default();
    // Where the canvas cell at the view's origin is drawn.
    let left = bounds.x + view.pan_rest.0;
    let top = bounds.y + view.pan_rest.1;
    let current = ws.place(session.id)?;
    let others = ws.other_places(session.id);
    let released = crate::layout::spatial::Place {
        x: x + (session.drag_rect.x - left).round() as i32,
        y: y + (session.drag_rect.y - top).round() as i32,
        ..current
    };
    let free = |place: crate::layout::spatial::Place| {
        place.valid() && !others.iter().any(|p| place.overlaps(*p))
    };
    let mut place = released.snapped(&others);
    if !free(place) {
        place = crate::layout::spatial::free_place(released, &others);
    }
    if !free(place) {
        place = current;
    }
    Some((
        place,
        FloatRect {
            x: left + (place.x - x) as f32,
            y: top + (place.y - y) as f32,
            w: f32::from(place.cols),
            h: f32::from(place.rows),
        },
    ))
}

fn refresh_drop_preview(ctx: &mut Context<AppRoot>) {
    let Some(session) = ctx.state.moving_pane else {
        return;
    };
    // A Spatial tile lands where it is held, so there is no slot to outline.
    let spatial = ctx.state.active_workspace_ref().layout_kind == LayoutKind::Spatial;
    let rect = (ctx.state.config.pane.drop_preview && !session.was_floating && !spatial)
        .then(|| {
            let viewport = ctx.viewport();
            let x = session.pointer_x.clamp(0, i32::from(u16::MAX)) as u16;
            let y = session.pointer_y.clamp(0, i32::from(u16::MAX)) as u16;
            tiled_drop_preview(&mut ctx.state, session.id, x, y, viewport)
        })
        .flatten();
    if let Some(session) = ctx.state.moving_pane.as_mut() {
        if let (Some(old), Some(new)) = (session.drop_rect, rect)
            && old != new
        {
            session.drop_jump = [
                new.x - old.x,
                new.y - old.y,
                new.x + new.w - old.x - old.w,
                new.y + new.h - old.y - old.h,
            ]
            .into_iter()
            .fold(0.0, |far, edge| far.max(edge.abs()));
        }
        session.drop_rect = rect;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::model::SplitAxis;
    use crate::layout::tiling::DwindleTree;
    use crate::ops::resize_move::test_util::in_test_stack;
    use crate::state::{Pane, SharedSessionState};
    use crate::{AppRoot, Msg};
    use tui_lipan::TestBackend;

    /// A backend whose active workspace holds one focused floating pane at `rect`, in a 100x30
    /// viewport. `RATIO_STEP` (4%) of that canvas rounds to a 4-column / 1-row keyboard step.
    fn floating_backend(rect: FloatRect) -> TestBackend<AppRoot> {
        let mut backend = TestBackend::new(AppRoot::default());
        backend.set_viewport(Rect {
            x: 0,
            y: 0,
            w: 100,
            h: 30,
        });
        {
            let state = backend.state_mut();
            let workspace = state.active_workspace_mut();
            workspace.panes.clear();
            let mut pane = Pane::new(1, 100, rect);
            pane.floating = true;
            pane.opening = false;
            workspace.panes.push(pane);
            workspace.focused_pane = Some(1);
            state.current_mut().focused_pane = Some(1);
        }
        backend.render();
        backend
    }

    fn floating_rect(backend: &mut TestBackend<AppRoot>) -> FloatRect {
        let state = backend.state_mut();
        state.current().workspaces[state.current().active_workspace].panes[0].floating_rect
    }

    #[test]
    fn captured_alt_drag_tracks_motion_after_the_modifier_is_released() {
        use tui_lipan::core::event::{MouseButton, MouseEvent, MouseKind};

        in_test_stack(|| {
            let start = FloatRect {
                x: 20.0,
                y: 8.0,
                w: 40.0,
                h: 12.0,
            };
            let mut backend = floating_backend(start);
            backend.state_mut().config.input.modifier = crate::config::WmModifier::Alt;
            backend.render();
            let button = MouseButton::Left;
            for (x, kind, mods) in [
                (25, MouseKind::Down(button), KeyMods::ALT),
                (30, MouseKind::Drag(button), KeyMods::ALT),
            ] {
                backend
                    .send_mouse(MouseEvent {
                        x,
                        y: 12,
                        kind,
                        mods,
                    })
                    .unwrap();
            }
            assert_eq!(floating_rect(&mut backend).x, 25.0);
            backend
                .send_mouse(MouseEvent {
                    x: 42,
                    y: 12,
                    kind: MouseKind::Drag(button),
                    mods: KeyMods::NONE,
                })
                .unwrap();
            assert_eq!(
                floating_rect(&mut backend).x,
                37.0,
                "the mouse button still owns the move"
            );
            backend
                .send_mouse(MouseEvent {
                    x: 42,
                    y: 12,
                    kind: MouseKind::Up(button),
                    mods: KeyMods::NONE,
                })
                .unwrap();
            assert!(backend.state().moving_pane.is_none());
        });
    }

    #[test]
    fn captured_alt_resize_tracks_motion_after_the_modifier_is_released() {
        use tui_lipan::core::event::{MouseButton, MouseEvent, MouseKind};

        in_test_stack(|| {
            let start = FloatRect {
                x: 20.0,
                y: 8.0,
                w: 40.0,
                h: 12.0,
            };
            let mut backend = floating_backend(start);
            backend.state_mut().config.input.modifier = crate::config::WmModifier::Alt;
            backend.render();
            let button = MouseButton::Right;
            for (x, kind, mods) in [
                (55, MouseKind::Down(button), KeyMods::ALT),
                (60, MouseKind::Drag(button), KeyMods::ALT),
            ] {
                backend
                    .send_mouse(MouseEvent {
                        x,
                        y: 18,
                        kind,
                        mods,
                    })
                    .unwrap();
            }
            assert_eq!(floating_rect(&mut backend).w, 45.0);
            backend
                .send_mouse(MouseEvent {
                    x: 68,
                    y: 18,
                    kind: MouseKind::Drag(button),
                    mods: KeyMods::NONE,
                })
                .unwrap();
            assert_eq!(
                floating_rect(&mut backend).w,
                53.0,
                "the mouse button still owns the resize"
            );
            backend
                .send_mouse(MouseEvent {
                    x: 68,
                    y: 18,
                    kind: MouseKind::Up(button),
                    mods: KeyMods::NONE,
                })
                .unwrap();
            assert!(backend.state().resizing_pane.is_none());
        });
    }

    #[test]
    fn both_directional_actions_slide_a_floating_pane() {
        in_test_stack(|| {
            let start = FloatRect {
                x: 20.0,
                y: 8.0,
                w: 40.0,
                h: 12.0,
            };
            // A float occupies no slot: it has nothing to trade with and nothing to be re-inserted
            // beside, so `Swap` and `Move` both degrade to the same translation.
            for action in [crate::input::Action::Swap, crate::input::Action::Move] {
                let mut backend = floating_backend(start);

                backend
                    .dispatch(Msg::RunAction(action(Direction::Right)))
                    .expect("dispatch slide right");
                backend
                    .dispatch(Msg::RunAction(action(Direction::Up)))
                    .expect("dispatch slide up");

                let moved = floating_rect(&mut backend);
                assert_eq!(
                    (moved.x, moved.y),
                    (start.x + 4.0, start.y - 1.0),
                    "a floating pane should translate by one keyboard step per press"
                );
                assert_eq!(
                    (moved.w, moved.h),
                    (start.w, start.h),
                    "sliding must not change the pane's size"
                );
            }
        });
    }

    #[test]
    fn resize_mode_grows_and_shrinks_a_floating_pane() {
        in_test_stack(|| {
            let start = FloatRect {
                x: 20.0,
                y: 8.0,
                w: 40.0,
                h: 12.0,
            };
            let mut backend = floating_backend(start);
            backend
                .dispatch(Msg::RunAction(crate::input::Action::EnterResizeMode))
                .expect("enter resize mode");

            let key = |code| KeyEvent::new(code, KeyMods::default());
            let _ = backend.send_key(key(KeyCode::Char('l')));
            let _ = backend.send_key(key(KeyCode::Char('j')));

            let grown = floating_rect(&mut backend);
            assert_eq!(
                (grown.w, grown.h),
                (start.w + 4.0, start.h + 1.0),
                "`l`/`j` should grow a floating pane"
            );
            assert_eq!(
                (grown.x, grown.y),
                (start.x, start.y),
                "resizing anchors the top-left corner"
            );

            let _ = backend.send_key(key(KeyCode::Char('h')));
            let _ = backend.send_key(key(KeyCode::Char('k')));
            let shrunk = floating_rect(&mut backend);
            assert_eq!(
                (shrunk.w, shrunk.h),
                (start.w, start.h),
                "`h`/`k` should shrink it back"
            );
        });
    }

    #[test]
    fn resize_mode_grows_a_flush_floating_pane_inward() {
        in_test_stack(|| {
            // Flush against the right edge: the bottom-right corner has nowhere to go.
            let start = FloatRect {
                x: 60.0,
                y: 8.0,
                w: 40.0,
                h: 12.0,
            };
            let mut backend = floating_backend(start);
            backend
                .dispatch(Msg::RunAction(crate::input::Action::EnterResizeMode))
                .expect("enter resize mode");

            let _ = backend.send_key(KeyEvent::new(KeyCode::Char('l'), KeyMods::default()));

            let grown = floating_rect(&mut backend);
            assert_eq!(
                (grown.x, grown.w),
                (start.x - 4.0, start.w + 4.0),
                "growing at the workspace edge should extend the other side, not no-op"
            );
        });
    }

    #[test]
    fn follower_mouse_resize_leaves_the_layout_untouched() {
        in_test_stack(|| {
            let split = DwindleTree::Split {
                axis: SplitAxis::Horizontal,
                ratio: 0.5,
                first: Box::new(DwindleTree::Leaf(1)),
                second: Box::new(DwindleTree::Leaf(2)),
            };
            let mut backend = TestBackend::new(AppRoot::default());
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 100,
                h: 30,
            });
            {
                let state = backend.state_mut();
                // A follower: attached, but another client holds the layout lease.
                state.current_mut().session_attached = true;
                let mut shared = SharedSessionState::new(1);
                shared.controller = Some(2);
                state.current_mut().shared = Some(shared);

                let bounds = FloatRect {
                    x: 0.0,
                    y: 0.0,
                    w: 100.0,
                    h: 30.0,
                };
                let workspace = state.active_workspace_mut();
                workspace.panes.clear();
                workspace.panes.push(Pane::new(1, 100, bounds));
                workspace.panes.push(Pane::new(2, 100, bounds));
                workspace.tile_tree = Some(split.clone());
                state.current_mut().focused_pane = Some(1);
            }
            backend.render();

            // A drag that never got a `begin_resize` (followers are nudged and blocked there)
            // must not resize: without the start snapshot every event would restack its delta
            // onto the previous one and compound the drag.
            for step in 1..=5u16 {
                backend
                    .dispatch(Msg::ResizePane(
                        1,
                        ResizeCorner::LowerRight,
                        10,
                        10,
                        f32::from(10 + step),
                        10.0,
                    ))
                    .expect("dispatch follower resize");
            }

            let state = backend.state_mut();
            assert_eq!(
                state.current().workspaces[state.current().active_workspace].tile_tree,
                Some(split),
                "a follower's mouse resize must not mutate the layout"
            );
            assert!(
                state.resizing_pane.is_none(),
                "no resize session should be opened for a follower"
            );
        });
    }

    fn scrollable_backend(focus: PaneId) -> TestBackend<AppRoot> {
        scrollable_backend_with(4, crate::layout::model::DEFAULT_SCROLLABLE_WIDTH, focus)
    }

    /// `count` Scrollable columns of `width` in a 100x30 viewport, with the strip revealing `focus`.
    fn scrollable_backend_with(count: PaneId, width: f32, focus: PaneId) -> TestBackend<AppRoot> {
        let mut backend = TestBackend::new(AppRoot::default());
        backend.set_viewport(Rect {
            x: 0,
            y: 0,
            w: 100,
            h: 30,
        });
        let bounds = FloatRect {
            x: 0.0,
            y: 0.0,
            w: 100.0,
            h: 28.0,
        };
        {
            let state = backend.state_mut();
            let workspace = state.active_workspace_mut();
            workspace.layout_kind = LayoutKind::Scrollable;
            workspace.panes.clear();
            for id in 1..=count {
                let mut pane = Pane::new(id, 100, bounds);
                pane.scrollable_width = width;
                workspace.panes.push(pane);
                crate::layout::tiling::append_tiled_window(workspace, id);
            }
            workspace.focused_pane = Some(focus);
            workspace.scrollable_anchor = Some(focus);
            workspace.scrollable_reveal_edge = if focus == 1 {
                crate::layout::model::ScrollableRevealEdge::Left
            } else {
                crate::layout::model::ScrollableRevealEdge::Right
            };
            state.current_mut().focused_pane = Some(focus);
        }
        backend.render();
        backend
    }

    #[test]
    fn scrollable_mouse_resize_uses_horizontal_corners_and_ignores_dy() {
        in_test_stack(|| {
            let mut backend = scrollable_backend(1);
            let before = backend.state().current().workspaces[0].panes[0].scrollable_width;
            backend
                .dispatch(Msg::BeginResize(1, ResizeCorner::LowerRight, 10, 10, true))
                .expect("begin");
            backend
                .dispatch(Msg::ResizePane(
                    1,
                    ResizeCorner::LowerRight,
                    10,
                    10,
                    20.0,
                    40.0,
                ))
                .expect("resize right");
            let after_right = backend.state().current().workspaces[0].panes[0].scrollable_width;
            assert!(after_right > before, "right corner grows with +dx");

            backend.state_mut().current_mut().workspaces[0].panes[0].scrollable_width = before;
            backend
                .dispatch(Msg::BeginResize(1, ResizeCorner::LowerLeft, 50, 10, true))
                .expect("begin left");
            backend
                .dispatch(Msg::ResizePane(
                    1,
                    ResizeCorner::LowerLeft,
                    50,
                    10,
                    60.0,
                    40.0,
                ))
                .expect("resize left");
            let after_left = backend.state().current().workspaces[0].panes[0].scrollable_width;
            assert!(
                after_left < before,
                "left corner uses -dx so +pointer-x shrinks"
            );
        });
    }

    #[test]
    fn mouse_resize_extreme_delta_keeps_grow_direction() {
        // u16 delta 40000 narrows through i16 to a negative value and would flip grow→shrink.
        const EXTREME: u16 = 40_000;
        in_test_stack(|| {
            let mut scrollable = scrollable_backend(1);
            let before = scrollable.state().current().workspaces[0].panes[0].scrollable_width;
            scrollable
                .dispatch(Msg::BeginResize(1, ResizeCorner::LowerRight, 0, 0, true))
                .expect("begin scrollable");
            scrollable
                .dispatch(Msg::ResizePane(
                    1,
                    ResizeCorner::LowerRight,
                    0,
                    0,
                    f32::from(EXTREME),
                    0.0,
                ))
                .expect("extreme scrollable resize");
            let after = scrollable.state().current().workspaces[0].panes[0].scrollable_width;
            assert!(
                after > before,
                "scrollable LowerRight +{EXTREME} must grow (got {after}, before {before}); i16 wrap would shrink"
            );
            assert_eq!(after, crate::layout::model::MAX_SPLIT_RATIO);

            let start = FloatRect {
                x: 10.0,
                y: 4.0,
                w: 20.0,
                h: 10.0,
            };
            let mut floating = floating_backend(start);
            floating
                .dispatch(Msg::BeginResize(1, ResizeCorner::LowerRight, 0, 0, true))
                .expect("begin float");
            floating
                .dispatch(Msg::ResizePane(
                    1,
                    ResizeCorner::LowerRight,
                    0,
                    0,
                    f32::from(EXTREME),
                    f32::from(EXTREME),
                ))
                .expect("extreme float resize");
            let grown = floating_rect(&mut floating);
            assert!(
                grown.w > start.w && grown.h > start.h,
                "floating LowerRight extreme delta must grow, got {grown:?}"
            );
        });
    }

    #[test]
    fn scrollable_mouse_resize_deltas_do_not_compound() {
        in_test_stack(|| {
            let mut backend = scrollable_backend(1);
            backend
                .dispatch(Msg::BeginResize(1, ResizeCorner::LowerRight, 10, 10, true))
                .expect("begin");
            for step in [5u16, 10, 15, 20] {
                backend
                    .dispatch(Msg::ResizePane(
                        1,
                        ResizeCorner::LowerRight,
                        10,
                        10,
                        f32::from(10 + step),
                        10.0,
                    ))
                    .expect("resize step");
            }
            let width = backend.state().current().workspaces[0].panes[0].scrollable_width;
            let expected = crate::layout::tiling::sanitize_scrollable_width(
                crate::layout::tiling::cell_split_ratio(
                    crate::layout::tiling::scrollable_column_width(
                        100.0,
                        crate::layout::model::DEFAULT_SCROLLABLE_WIDTH,
                    ) + 20.0,
                    100.0,
                ),
            );
            assert!(
                (width - expected).abs() < 1e-5,
                "absolute delta from start, got {width} expected ~{expected}"
            );
        });
    }

    #[test]
    fn scrollable_resize_start_anchor_change_keeps_axis_change_for_siblings() {
        in_test_stack(|| {
            let mut backend = scrollable_backend(1);
            let sibling_before = {
                let state = backend.state();
                let bounds = state.canvas_bounds_from_terminal_viewport(Rect {
                    x: 0,
                    y: 0,
                    w: 100,
                    h: 30,
                });
                let placements = workspace_target_rects(
                    &state.current().workspaces[0],
                    bounds,
                    state.workspace_top_gap(),
                    state.tile_gap(),
                );
                placement_for(&placements, 1).expect("sibling placement")
            };
            let sibling_width = backend.state().current().workspaces[0].panes[0].scrollable_width;

            backend
                .dispatch(Msg::BeginResize(4, ResizeCorner::LowerRight, 10, 10, true))
                .expect("begin resize on later pane");
            assert_eq!(backend.state().animation, GeometryAnimation::AxisChange);
            assert_eq!(backend.state().current().focused_pane, Some(4));
            assert_eq!(
                backend.state().current().workspaces[0].scrollable_anchor,
                Some(4)
            );
            assert!(
                backend
                    .state()
                    .resizing_pane
                    .as_ref()
                    .is_some_and(|session| session.id == 4),
                "active resize session keeps the resized pane on the instant transition gate"
            );

            {
                let state = backend.state();
                let resized = &state.current().workspaces[0].panes[3];
                let sibling = &state.current().workspaces[0].panes[0];
                let resized_cfg =
                    crate::layout::anim::geometry_transition_for_pane(state, resized, false, None);
                let sibling_cfg =
                    crate::layout::anim::geometry_transition_for_pane(state, sibling, false, None);
                assert_eq!(
                    resized_cfg.duration,
                    std::time::Duration::ZERO,
                    "resized pane stays instant via resizing_pane gate"
                );
                assert_eq!(
                    sibling_cfg.duration, state.config.animations.geometry_duration,
                    "non-resized sibling keeps configured AxisChange duration"
                );
            }

            backend
                .dispatch(Msg::ResizePane(
                    4,
                    ResizeCorner::LowerRight,
                    10,
                    10,
                    18.0,
                    10.0,
                ))
                .expect("drag");
            assert_eq!(
                backend.state().animation,
                GeometryAnimation::AxisChange,
                "scrollable drag must retain the armed axis transition for strip siblings"
            );
            assert_eq!(
                backend.state().current().workspaces[0].panes[0].scrollable_width,
                sibling_width,
                "sibling width is pane-owned and unchanged by a peer resize"
            );
            let sibling_after = {
                let state = backend.state();
                let bounds = state.canvas_bounds_from_terminal_viewport(Rect {
                    x: 0,
                    y: 0,
                    w: 100,
                    h: 30,
                });
                let placements = workspace_target_rects(
                    &state.current().workspaces[0],
                    bounds,
                    state.workspace_top_gap(),
                    state.tile_gap(),
                );
                placement_for(&placements, 1).expect("sibling placement after")
            };
            assert!(
                (sibling_after.w - sibling_before.w).abs() < 1e-5,
                "sibling target width unchanged; only strip x should move"
            );
            assert!(
                (sibling_after.x - sibling_before.x).abs() > 0.5,
                "anchor change must shift sibling x (before {} after {})",
                sibling_before.x,
                sibling_after.x
            );

            // Once the anchor change has played, further drag steps must not re-arm it.
            backend.state_mut().animation = GeometryAnimation::None;
            backend
                .dispatch(Msg::ResizePane(
                    4,
                    ResizeCorner::LowerRight,
                    10,
                    10,
                    20.0,
                    10.0,
                ))
                .expect("drag again");
            assert_eq!(
                backend.state().animation,
                GeometryAnimation::None,
                "drag must not re-arm once the Scrollable anchor is unchanged"
            );
        });
    }

    fn placement_of(state: &crate::state::State, id: PaneId) -> FloatRect {
        let bounds = state.canvas_bounds_from_terminal_viewport(Rect {
            x: 0,
            y: 0,
            w: 100,
            h: 30,
        });
        let placements = workspace_target_rects(
            &state.current().workspaces[state.current().active_workspace],
            bounds,
            state.workspace_top_gap(),
            state.tile_gap(),
        );
        placement_for(&placements, id).expect("placement")
    }

    #[test]
    fn scrollable_focus_after_resize_rearms_axis_change() {
        in_test_stack(|| {
            let mut backend = scrollable_backend(1);
            backend
                .dispatch(Msg::BeginResize(1, ResizeCorner::LowerRight, 10, 10, true))
                .expect("begin");
            backend
                .dispatch(Msg::ResizePane(
                    1,
                    ResizeCorner::LowerRight,
                    10,
                    10,
                    30.0,
                    10.0,
                ))
                .expect("resize");
            assert_eq!(
                backend.state().animation,
                GeometryAnimation::None,
                "same-pane scrollable resize leaves animation None"
            );
            backend
                .dispatch(Msg::EndResize(1))
                .expect("end resize session");
            let before = placement_of(backend.state(), 1);

            for _ in 0..8 {
                backend
                    .dispatch(Msg::RunAction(crate::input::Action::Focus(
                        Direction::Right,
                    )))
                    .expect("directional focus");
                if backend.state().current().focused_pane == Some(4) {
                    break;
                }
            }
            assert_eq!(backend.state().current().focused_pane, Some(4));
            assert_eq!(backend.state().animation, GeometryAnimation::AxisChange);
            assert_eq!(
                backend.state().current().workspaces[0].scrollable_anchor,
                Some(4)
            );
            let after = placement_of(backend.state(), 1);
            assert!(
                (after.x - before.x).abs() > 0.5,
                "focus-scroll must shift placements (before.x={} after.x={})",
                before.x,
                after.x
            );
            let sibling = &backend.state().current().workspaces[0].panes[0];
            let cfg = crate::layout::anim::geometry_transition_for_pane(
                backend.state(),
                sibling,
                false,
                None,
            );
            assert_eq!(
                cfg.duration,
                backend.state().config.animations.geometry_duration
            );
            assert!(cfg.duration > std::time::Duration::ZERO);
        });
    }

    #[test]
    fn scrollable_cycle_and_click_focus_rearm_axis_change_after_none() {
        in_test_stack(|| {
            let mut backend = scrollable_backend(1);
            backend.state_mut().animation = GeometryAnimation::None;
            let before = placement_of(backend.state(), 1);
            backend
                .dispatch(Msg::RunAction(crate::input::Action::CycleFocus(true)))
                .expect("cycle");
            assert_eq!(backend.state().current().focused_pane, Some(2));
            assert_eq!(
                backend.state().current().workspaces[0].scrollable_anchor,
                Some(1),
                "cycle onto a fully visible neighbor must preserve the viewport anchor"
            );
            assert_eq!(backend.state().animation, GeometryAnimation::None);
            assert!((placement_of(backend.state(), 1).x - before.x).abs() < 1e-5);

            backend.state_mut().animation = GeometryAnimation::None;
            let before = placement_of(backend.state(), 1);
            backend.dispatch(Msg::FocusPane(4)).expect("click focus");
            assert_eq!(backend.state().current().focused_pane, Some(4));
            assert_eq!(backend.state().animation, GeometryAnimation::AxisChange);
            assert_eq!(
                backend.state().current().workspaces[0].scrollable_anchor,
                Some(4)
            );
            assert!(
                (placement_of(backend.state(), 1).x - before.x).abs() > 0.5,
                "clicking an off-viewport pane must shift the strip"
            );
        });
    }

    /// The on-screen tile interval of the 100x30 test canvas.
    fn visible_tile(state: &crate::state::State) -> FloatRect {
        let bounds = state.canvas_bounds_from_terminal_viewport(Rect {
            x: 0,
            y: 0,
            w: 100,
            h: 30,
        });
        workspace_tile_bounds(bounds, state.workspace_top_gap())
    }

    fn assert_fully_visible(state: &crate::state::State, id: PaneId) {
        let visible = visible_tile(state);
        let rect = placement_of(state, id);
        assert!(
            rect.x >= visible.x - 0.5 && rect.x + rect.w <= visible.x + visible.w + 0.5,
            "pane {id} {rect:?} must be inside {visible:?}"
        );
    }

    fn assert_same_x(actual: FloatRect, expected: FloatRect, what: &str) {
        assert!(
            (actual.x - expected.x).abs() < 0.5,
            "{what}: {actual:?} moved from {expected:?}"
        );
    }

    #[test]
    fn held_modifier_pauses_hover_focus_but_not_click_focus() {
        use tui_lipan::KeyMods;

        in_test_stack(|| {
            let mut backend = scrollable_backend(1);
            assert_eq!(backend.state().current().focused_pane, Some(1));

            backend
                .dispatch(Msg::HoverPane(2, KeyMods::SHIFT))
                .expect("modified hover");
            assert_eq!(backend.state().current().focused_pane, Some(1));

            backend.dispatch(Msg::FocusPane(2)).expect("click pane");
            assert_eq!(backend.state().current().focused_pane, Some(2));

            backend
                .dispatch(Msg::FocusPane(1))
                .expect("focus first pane");
            backend
                .dispatch(Msg::HoverPane(2, KeyMods::NONE))
                .expect("unmodified hover");
            assert_eq!(backend.state().current().focused_pane, Some(2));
        });
    }

    #[test]
    fn scrollable_hover_focus_waits_for_a_key_or_click_before_scrolling() {
        use tui_lipan::{KeyCode, KeyEvent, KeyMods};

        in_test_stack(|| {
            for reveal_by_click in [false, true] {
                let mut backend = scrollable_backend(1);
                assert!(backend.state().config.pane.focus_on_hover);
                backend.state_mut().animation = GeometryAnimation::None;
                let before = placement_of(backend.state(), 1);

                backend
                    .dispatch(Msg::HoverPane(4, KeyMods::NONE))
                    .expect("hover clipped");
                // The framework follows the app's focus request back; that echo is not intent.
                backend
                    .dispatch(Msg::FrameworkFocusEnteredPane(Some(4)))
                    .expect("framework focus sync");
                assert_eq!(backend.state().current().focused_pane, Some(4));
                assert_eq!(
                    backend.state().current().workspaces[0].scrollable_anchor,
                    Some(1),
                    "hovering a clipped column must leave the viewport anchor alone"
                );
                assert_eq!(backend.state().animation, GeometryAnimation::None);
                assert_same_x(
                    placement_of(backend.state(), 1),
                    before,
                    "hover must not scroll",
                );

                let message = if reveal_by_click {
                    Msg::FocusPane(4)
                } else {
                    Msg::PaneKey(4, KeyEvent::new(KeyCode::Char('x'), KeyMods::NONE))
                };
                backend.dispatch(message).expect("input reaches the pane");
                assert_eq!(
                    backend.state().current().workspaces[0].scrollable_anchor,
                    Some(4)
                );
                assert_eq!(backend.state().animation, GeometryAnimation::AxisChange);
                assert_fully_visible(backend.state(), 4);
            }
        });
    }

    #[test]
    fn scrollable_keyboard_move_into_a_visible_slot_keeps_the_strip_still() {
        in_test_stack(|| {
            for action in [crate::input::Action::Move, crate::input::Action::Swap] {
                // 30%-wide columns: 1..=3 fit in the viewport, 4 hangs off the right edge.
                let mut backend = scrollable_backend_with(4, 0.30, 1);
                let first = placement_of(backend.state(), 1);
                let second = placement_of(backend.state(), 2);

                backend
                    .dispatch(Msg::RunAction(action(Direction::Right)))
                    .expect("move right");
                backend.render();
                assert_eq!(
                    backend.state().active_workspace_ref().tiled_ids(),
                    vec![2, 1, 3, 4]
                );
                assert_same_x(
                    placement_of(backend.state(), 2),
                    first,
                    "the neighbor takes the moved pane's slot",
                );
                assert_same_x(
                    placement_of(backend.state(), 1),
                    second,
                    "the moved pane lands in the neighbor's visible slot",
                );

                // Past the last fully visible column the strip scrolls just far enough.
                for _ in 0..2 {
                    backend
                        .dispatch(Msg::RunAction(action(Direction::Right)))
                        .expect("move right again");
                    backend.render();
                }
                assert_eq!(
                    backend.state().active_workspace_ref().tiled_ids(),
                    vec![2, 3, 4, 1]
                );
                let visible = visible_tile(backend.state());
                let moved = placement_of(backend.state(), 1);
                assert!(
                    (moved.x + moved.w - (visible.x + visible.w)).abs() < 0.5,
                    "a pane moved into a clipped slot is revealed at the edge: {moved:?}"
                );
            }
        });
    }

    #[test]
    fn scrollable_drag_keeps_the_strip_still_and_lands_where_dropped() {
        in_test_stack(|| {
            // Six 30%-wide columns, scrolled so column 4 meets the right edge.
            let mut backend = scrollable_backend_with(6, 0.30, 1);
            backend.dispatch(Msg::FocusPane(4)).expect("scroll to 4");
            backend.render();
            let first = placement_of(backend.state(), 1);
            let dragged = placement_of(backend.state(), 2);
            let content_top = backend.state().content_top_offset();
            let rendered = FloatRect {
                y: dragged.y + f32::from(content_top),
                ..dragged
            };

            backend
                .dispatch(Msg::BeginMove(2, rendered, 0, 0, 30, 10, true))
                .expect("lift column 2");
            backend.render();
            let lifted = {
                let state = backend.state();
                let bounds = state.layout_bounds(Rect {
                    x: 0,
                    y: 0,
                    w: 100,
                    h: 30,
                });
                workspace_target_rects_excluding(
                    state.active_workspace_ref(),
                    bounds,
                    Some(2),
                    state.layout_top_gap(),
                    state.tile_gap(),
                )
            };
            assert_same_x(
                placement_for(&lifted, 1).expect("column 1"),
                first,
                "lifting a column must not scroll the columns left behind",
            );

            // Drop on the right half of column 4, which is fully visible.
            let target = placement_for(&lifted, 4).expect("column 4");
            let left = backend
                .state()
                .terminal_content_left_offset(backend.state().last_viewport.get().unwrap());
            let x = left + (target.x + target.w * 0.9) as u16;
            let y = content_top + (target.y + target.h * 0.5) as u16;
            backend
                .dispatch(Msg::EndMove(2, x, y, false))
                .expect("drop");
            backend.render();

            assert_eq!(
                backend.state().active_workspace_ref().tiled_ids(),
                vec![1, 3, 4, 2, 5, 6]
            );
            assert_same_x(
                placement_of(backend.state(), 1),
                first,
                "dropping into a visible slot must not scroll the strip",
            );
            assert_fully_visible(backend.state(), 2);
            assert!(
                placement_of(backend.state(), 2).x > target.x,
                "the dropped column lands right of its target, where it was dropped"
            );
        });
    }

    /// A drop past the visible end of the strip scrolls it, and the outline has to show the slot
    /// the pane lands in after that scroll, not before it.
    #[test]
    fn a_scrollable_drop_outline_follows_the_scroll_the_drop_makes() {
        in_test_stack(|| {
            let mut backend = scrollable_backend_with(3, 0.50, 1);
            backend.state_mut().config.pane.drop_preview = true;
            let start = placement_of(backend.state(), 1);
            let content_top = backend.state().content_top_offset();
            backend
                .dispatch(Msg::BeginMove(
                    1,
                    FloatRect {
                        y: start.y + f32::from(content_top),
                        ..start
                    },
                    0,
                    0,
                    10,
                    10,
                    true,
                ))
                .expect("lift column 1");
            backend.render();
            let target = {
                let state = backend.state();
                let lifted = workspace_target_rects_excluding(
                    state.active_workspace_ref(),
                    state.layout_bounds(state.last_viewport.get().unwrap()),
                    Some(1),
                    state.layout_top_gap(),
                    state.tile_gap(),
                );
                placement_for(&lifted, 3).expect("column 3")
            };
            // The right side of column 3: column 1 lands after it, past the visible strip.
            backend
                .dispatch(Msg::MovePane(
                    1,
                    (target.x + target.w * 0.9 - start.x).round(),
                    (target.y + target.h * 0.5 - start.y).round(),
                    false,
                ))
                .expect("drag onto column 3");
            let session = backend.state().moving_pane.expect("drag session");
            let outline = session.drop_rect.expect("drop outline");

            backend
                .dispatch(Msg::EndMove(
                    1,
                    session.pointer_x as u16,
                    session.pointer_y as u16,
                    false,
                ))
                .expect("drop");
            backend.render();
            assert_eq!(
                backend.state().active_workspace_ref().tiled_ids(),
                vec![2, 3, 1]
            );
            assert_fully_visible(backend.state(), 1);
            assert_eq!(placement_of(backend.state(), 1), outline);
        });
    }

    /// Holding a dragged column at the strip's edge scrolls the clipped column beyond it into view.
    #[test]
    fn a_drag_held_at_the_scrollable_edge_scrolls_the_strip() {
        in_test_stack(|| {
            let mut backend = scrollable_backend_with(4, 0.50, 1);
            let start = placement_of(backend.state(), 1);
            let content_top = backend.state().content_top_offset();
            backend
                .dispatch(Msg::BeginMove(
                    1,
                    FloatRect {
                        y: start.y + f32::from(content_top),
                        ..start
                    },
                    0,
                    0,
                    10,
                    10,
                    true,
                ))
                .expect("lift column 1");
            backend.render();
            backend
                .dispatch(Msg::MovePane(1, 500.0, 0.0, false))
                .expect("drag to the right edge");
            backend.render();
            backend
                .dispatch(Msg::DragEdgeScrollTick)
                .expect("edge scroll tick");
            backend.render();
            let state = backend.state();
            let lifted = workspace_target_rects_excluding(
                state.active_workspace_ref(),
                state.layout_bounds(state.last_viewport.get().unwrap()),
                Some(1),
                state.layout_top_gap(),
                state.tile_gap(),
            );
            let column = placement_for(&lifted, 4).expect("column 4");
            let visible = visible_tile(state);
            assert!(
                column.x >= visible.x - 0.5 && column.x + column.w <= visible.x + visible.w + 0.5,
                "column 4 {column:?} must be inside {visible:?}"
            );
        });
    }

    #[test]
    fn begin_move_converts_root_rect_y_to_canvas_once() {
        in_test_stack(|| {
            let mut backend = floating_backend(FloatRect {
                x: 10.0,
                y: 8.0,
                w: 30.0,
                h: 10.0,
            });
            backend.state_mut().config.pane.show_workbar = true;
            backend.state_mut().config.pane.workbar_at_bottom = false;
            let rendered = FloatRect {
                x: 10.0,
                y: 9.0,
                w: 30.0,
                h: 10.0,
            };
            backend
                .dispatch(Msg::BeginMove(1, rendered, 0, 0, 30, 10, true))
                .expect("begin top-workbar move");
            assert_eq!(backend.state().content_top_offset(), 1);
            assert_eq!(backend.state().moving_pane.unwrap().drag_rect.y, 8.0);
            assert_eq!(backend.state().moving_pane.unwrap().pointer_y, 9);

            let mut backend = floating_backend(FloatRect {
                x: 10.0,
                y: 8.0,
                w: 30.0,
                h: 10.0,
            });
            backend.state_mut().config.pane.show_workbar = true;
            backend.state_mut().config.pane.workbar_at_bottom = true;
            let rendered = FloatRect {
                x: 10.0,
                y: 8.0,
                w: 30.0,
                h: 10.0,
            };
            backend
                .dispatch(Msg::BeginMove(1, rendered, 0, 0, 30, 10, true))
                .expect("begin bottom-workbar move");
            assert_eq!(backend.state().content_top_offset(), 0);
            assert_eq!(backend.state().moving_pane.unwrap().drag_rect.y, 8.0);
            assert_eq!(backend.state().moving_pane.unwrap().pointer_y, 8);
        });
    }

    /// A tiled pane dragged inside the dropdown follows the pointer as a live preview, clamped to
    /// the dropdown rather than to the whole canvas - the same gesture as in a workspace, measured
    /// against the box the scratch workspace actually occupies.
    #[test]
    fn dragging_a_scratch_pane_previews_inside_the_dropdown() {
        in_test_stack(|| {
            let viewport = Rect {
                x: 0,
                y: 0,
                w: 100,
                h: 30,
            };
            let mut backend = TestBackend::new(AppRoot::default());
            backend.set_viewport(viewport);
            {
                let state = backend.state_mut();
                let mut pane = Pane::new(1, 100, FloatRect::default());
                pane.opening = false;
                state.scratch.panes.push(pane);
                crate::layout::tiling::append_tiled_window(&mut state.scratch, 1);
                state.scratch.focused_pane = Some(1);
                state.scratch_visible = true;
            }
            backend.render();
            let dropdown = crate::scratchpad::deployed_rect(backend.state(), viewport);
            let start = FloatRect {
                x: dropdown.x,
                y: dropdown.y,
                w: 20.0,
                h: 5.0,
            };

            backend
                .dispatch(Msg::BeginMove(1, start, 0, 0, 20, 5, true))
                .expect("begin move");
            backend
                .dispatch(Msg::MovePane(1, 6.0, -20.0, false))
                .expect("drag");

            let session = backend.state().moving_pane.expect("drag session");
            assert_eq!(session.drag_rect.x, start.x + 6.0, "tracks the pointer");
            assert!(
                session.drag_rect.y >= dropdown.y - 0.5,
                "a drag toward the workspace stops at the dropdown's top edge: {:?} vs {dropdown:?}",
                session.drag_rect
            );
        });
    }

    #[test]
    fn floating_scratch_pane_can_be_dragged_outside_the_dock() {
        in_test_stack(|| {
            let viewport = Rect {
                x: 0,
                y: 0,
                w: 100,
                h: 30,
            };
            let mut backend = TestBackend::new(AppRoot::default());
            backend.set_viewport(viewport);
            {
                let state = backend.state_mut();
                state.scratch_visible = true;
                let dropdown = crate::scratchpad::deployed_rect(state, viewport);
                let mut pane = Pane::new(
                    1,
                    100,
                    FloatRect {
                        x: dropdown.x + 10.0,
                        y: dropdown.y + 1.0,
                        w: 30.0,
                        h: 8.0,
                    },
                );
                pane.floating = true;
                pane.opening = false;
                state.scratch.panes.push(pane);
                state.scratch.focused_pane = Some(1);
            }
            backend.render();
            let dropdown = crate::scratchpad::deployed_rect(backend.state(), viewport);
            let start = backend.state().scratch.panes[0].floating_rect;
            let rendered = FloatRect {
                y: start.y + f32::from(backend.state().content_top_offset()),
                ..start
            };

            backend
                .dispatch(Msg::BeginMove(1, rendered, 0, 0, 30, 8, true))
                .expect("begin floating scratch move");
            backend
                .dispatch(Msg::MovePane(1, 0.0, -10.0, false))
                .expect("drag above dock");
            let moved = backend.state().scratch.panes[0].floating_rect;
            let canvas = backend
                .state()
                .canvas_bounds_from_terminal_viewport(viewport);
            assert_eq!(moved.y, start.y - 10.0);
            assert!(moved.y < dropdown.y);
            assert!(moved.y >= canvas.y);
        });
    }

    #[test]
    fn keyboard_movement_uses_the_client_canvas_for_a_floating_scratch_pane() {
        in_test_stack(|| {
            let viewport = Rect {
                x: 0,
                y: 0,
                w: 100,
                h: 30,
            };
            let mut backend = TestBackend::new(AppRoot::default());
            backend.set_viewport(viewport);
            {
                let state = backend.state_mut();
                state.scratch_visible = true;
                let dropdown = crate::scratchpad::deployed_rect(state, viewport);
                let mut pane = Pane::new(
                    1,
                    100,
                    FloatRect {
                        x: dropdown.x,
                        y: dropdown.y,
                        w: 30.0,
                        h: 8.0,
                    },
                );
                pane.floating = true;
                pane.opening = false;
                state.scratch.panes.push(pane);
                state.scratch.focused_pane = Some(1);
            }
            backend.render();

            for _ in 0..20 {
                backend
                    .dispatch(Msg::RunAction(crate::input::Action::Move(Direction::Up)))
                    .expect("move floating scratch pane up");
            }

            let dropdown = crate::scratchpad::deployed_rect(backend.state(), viewport);
            let canvas = backend
                .state()
                .canvas_bounds_from_terminal_viewport(viewport);
            let moved = backend.state().scratch.panes[0].floating_rect;
            assert!(moved.y < dropdown.y);
            assert!(
                moved.y + moved.h >= canvas.y,
                "the workspace visible-margin rule still keeps part of the float reachable"
            );
        });
    }

    #[test]
    fn resizing_a_floating_scratch_pane_does_not_change_the_docked_height() {
        in_test_stack(|| {
            let viewport = Rect {
                x: 0,
                y: 0,
                w: 100,
                h: 30,
            };
            let mut backend = TestBackend::new(AppRoot::default());
            backend.set_viewport(viewport);
            let start = FloatRect {
                x: 20.0,
                y: 5.0,
                w: 30.0,
                h: 8.0,
            };
            {
                let state = backend.state_mut();
                state.scratch_visible = true;
                state.scratch_height = Some(0.4);
                let mut pane = Pane::new(1, 100, start);
                pane.floating = true;
                pane.opening = false;
                state.scratch.panes.push(pane);
                state.scratch.focused_pane = Some(1);
            }
            let docked_height = backend.state().scratch_height;

            backend
                .dispatch(Msg::BeginResize(1, ResizeCorner::LowerRight, 20, 5, true))
                .expect("begin floating scratch resize");
            backend
                .dispatch(Msg::ResizePane(
                    1,
                    ResizeCorner::LowerRight,
                    20,
                    5,
                    26.0,
                    8.0,
                ))
                .expect("resize floating scratch pane");

            assert_ne!(backend.state().scratch.panes[0].floating_rect, start);
            assert_eq!(backend.state().scratch_height, docked_height);
        });
    }

    /// A right-drag grabbing an upper corner of a top-edge scratch pane moves the dropdown's own
    /// border - there is no split above it - while the horizontal half still resizes the pane.
    #[test]
    fn right_dragging_a_top_edge_scratch_pane_resizes_the_dropdown() {
        in_test_stack(|| {
            let viewport = Rect {
                x: 0,
                y: 0,
                w: 100,
                h: 30,
            };
            let mut backend = TestBackend::new(AppRoot::default());
            backend.set_viewport(viewport);
            {
                let state = backend.state_mut();
                for id in 1..=2 {
                    let mut pane = Pane::new(id, 100, FloatRect::default());
                    pane.opening = false;
                    state.scratch.panes.push(pane);
                }
                // Stacked, so only pane 1 sits against the dropdown's top edge.
                state.scratch.tile_tree = Some(crate::layout::tiling::DwindleTree::Split {
                    axis: SplitAxis::Vertical,
                    ratio: 0.5,
                    first: Box::new(crate::layout::tiling::DwindleTree::Leaf(1)),
                    second: Box::new(crate::layout::tiling::DwindleTree::Leaf(2)),
                });
                state.scratch.focused_pane = Some(1);
                state.scratch_visible = true;
            }
            backend.render();
            let start = crate::scratchpad::scratch_height_fraction(backend.state());
            let tree = backend.state().scratch.tile_tree.clone();

            backend
                .dispatch(Msg::BeginResize(1, ResizeCorner::UpperLeft, 10, 20, true))
                .expect("begin resize");
            backend
                .dispatch(Msg::ResizePane(
                    1,
                    ResizeCorner::UpperLeft,
                    10,
                    20,
                    10.0,
                    16.0,
                ))
                .expect("drag up");
            let grown = crate::scratchpad::scratch_height_fraction(backend.state());
            assert!(
                grown > start,
                "dragging up grows the dropdown: {grown} vs {start}"
            );
            assert_eq!(
                backend.state().scratch.tile_tree,
                tree,
                "the inner split belongs to the pane below, not to the dropdown edge"
            );

            // Absolute from the drag origin, so reversing past the start shrinks it again.
            backend
                .dispatch(Msg::ResizePane(
                    1,
                    ResizeCorner::UpperLeft,
                    10,
                    20,
                    10.0,
                    24.0,
                ))
                .expect("drag back down");
            assert!(crate::scratchpad::scratch_height_fraction(backend.state()) < start);

            // The lower pane has a split above it, so its right-drag stays an ordinary resize.
            backend.state_mut().scratch.focused_pane = Some(2);
            let height = crate::scratchpad::scratch_height_fraction(backend.state());
            backend
                .dispatch(Msg::BeginResize(2, ResizeCorner::UpperLeft, 10, 25, true))
                .expect("begin resize");
            backend
                .dispatch(Msg::ResizePane(
                    2,
                    ResizeCorner::UpperLeft,
                    10,
                    25,
                    10.0,
                    22.0,
                ))
                .expect("drag");
            assert_eq!(
                crate::scratchpad::scratch_height_fraction(backend.state()),
                height
            );
            assert_ne!(backend.state().scratch.tile_tree, tree, "the split moved");
        });
    }

    /// A dropped pane halves whatever slot it lands in. The drop is a fresh split, so a deliberate
    /// 75/25 on the pair the pane is leaving does not ride along to the pane it lands on.
    #[test]
    fn dropping_a_tiled_pane_halves_the_slot_it_lands_in() {
        in_test_stack(|| {
            let viewport = Rect {
                x: 0,
                y: 0,
                w: 100,
                h: 30,
            };
            let mut backend = TestBackend::new(AppRoot::default());
            backend.set_viewport(viewport);
            {
                let state = backend.state_mut();
                let workspace = state.active_workspace_mut();
                workspace.panes.clear();
                for id in [1, 2] {
                    let mut pane = Pane::new(id, 100, FloatRect::default());
                    pane.opening = false;
                    pane.opening_animation = None;
                    workspace.panes.push(pane);
                }
                workspace.layout_kind = LayoutKind::Dwindle;
                workspace.tile_tree = Some(DwindleTree::Split {
                    axis: SplitAxis::Horizontal,
                    ratio: 0.75,
                    first: Box::new(DwindleTree::Leaf(1)),
                    second: Box::new(DwindleTree::Leaf(2)),
                });
                workspace.focused_pane = Some(1);
                state.current_mut().focused_pane = Some(1);
            }
            backend.render();

            // Aim at the right third of pane 2's slot, so pane 1 docks after it on the horizontal
            // axis - the direction is incidental, the ratio is what the test is about.
            let (x, y) = {
                let state = backend.state_mut();
                let bounds = state.layout_bounds(viewport);
                let top_gap = state.layout_top_gap();
                let tile_gap = state.tile_gap();
                let left_offset = state.terminal_content_left_offset(viewport);
                let top_offset = state.content_top_offset();
                let workspace = state.active_workspace_ref();
                let placements =
                    workspace_target_rects_excluding(workspace, bounds, Some(1), top_gap, tile_gap);
                let slot = placement_for(&placements, 2).expect("pane 2 drop slot");
                (
                    (slot.x + slot.w * 0.8).round() as u16 + left_offset,
                    (slot.y + slot.h * 0.5).round() as u16 + top_offset,
                )
            };
            drop_tiled_pane_at(backend.state_mut(), 1, x, y, viewport);

            let tree = backend.state().active_workspace_ref().tile_tree.clone();
            let Some(DwindleTree::Split { ratio, .. }) = tree else {
                panic!("the drop leaves a two-pane split: {tree:?}");
            };
            assert!(
                (ratio - EVEN_SPLIT_RATIO).abs() < 1e-3,
                "the dropped pane halves its new slot, got {ratio}"
            );
        });
    }

    /// The drop outline is only worth having if the pane lands exactly on it.
    #[test]
    fn a_tiled_drop_lands_on_its_preview_outline() {
        in_test_stack(|| {
            let mut backend = TestBackend::new(AppRoot::default());
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 100,
                h: 30,
            });
            {
                let state = backend.state_mut();
                state.config.pane.drop_preview = true;
                let workspace = state.active_workspace_mut();
                workspace.panes.clear();
                for id in [1, 2] {
                    let mut pane = Pane::new(id, 100, FloatRect::default());
                    pane.opening = false;
                    pane.opening_animation = None;
                    workspace.panes.push(pane);
                }
                workspace.layout_kind = LayoutKind::Dwindle;
                workspace.tile_tree = Some(DwindleTree::Split {
                    axis: SplitAxis::Horizontal,
                    ratio: 0.5,
                    first: Box::new(DwindleTree::Leaf(1)),
                    second: Box::new(DwindleTree::Leaf(2)),
                });
                workspace.focused_pane = Some(1);
                state.current_mut().focused_pane = Some(1);
            }
            backend.render();
            let start = placement_of(backend.state(), 1);
            let right = placement_of(backend.state(), 2);
            backend
                .dispatch(Msg::BeginMove(
                    1,
                    start,
                    0,
                    0,
                    start.w.round() as u16,
                    start.h.round() as u16,
                    true,
                ))
                .expect("begin move");
            // From pane 1's top-left corner into the lower part of pane 2's slot.
            backend
                .dispatch(Msg::MovePane(
                    1,
                    (right.x + right.w * 0.5 - start.x).round(),
                    (right.y + right.h * 0.85 - start.y).round(),
                    false,
                ))
                .expect("drag onto pane 2");
            backend.render();
            let session = backend.state().moving_pane.expect("drag session");
            let outline = session.drop_rect.expect("drop outline");
            // Pane 2 fills the row while pane 1 is lifted, so its lower half spans the row.
            assert!(
                outline.y > right.y + right.h * 0.4 && outline.w > right.w,
                "the outline takes the lower half of pane 2's slot: {outline:?}"
            );

            backend
                .dispatch(Msg::EndMove(
                    1,
                    session.pointer_x as u16,
                    session.pointer_y as u16,
                    false,
                ))
                .expect("drop");
            assert_eq!(placement_of(backend.state(), 1), outline);
        });
    }

    mod collaboration {
        use super::*;
        use crate::layout::shared::RemoteDrag;
        use crate::session::client::{ClientOutbound, SessionClient};
        use crate::session::protocol::ClientMessage;
        use std::sync::mpsc::Receiver;

        const VIEWPORT: Rect = Rect {
            x: 0,
            y: 0,
            w: 100,
            h: 30,
        };

        /// Two tiled panes side by side in a shared session, plus an observer on the outbound
        /// stream. `controller` decides whether this client holds the layout lease.
        fn shared_backend(controller: bool) -> (TestBackend<AppRoot>, Receiver<ClientOutbound>) {
            let mut backend = TestBackend::new(AppRoot::default());
            backend.set_viewport(VIEWPORT);
            let (client, rx) = SessionClient::test_channel();
            {
                let state = backend.state_mut();
                state.current_mut().session_attached = true;
                state.current_mut().session_client = Some(client);
                let mut shared = SharedSessionState::new(1);
                shared.controller = Some(if controller { 1 } else { 2 });
                // The canvas a follower letterboxes remote geometry into. Matches this viewport,
                // so canonical and local coordinates coincide and the assertions stay readable.
                shared.canonical_canvas = Some((100, 29));
                state.current_mut().shared = Some(shared);
                state.config.animations.pane_open_style = PaneAnimationStyle::Slide;
                state.config.animations.pane_close_style = PaneAnimationStyle::Slide;

                let workspace = state.active_workspace_mut();
                workspace.panes.clear();
                for id in 1..=2 {
                    let mut pane = Pane::new(id, 100, FloatRect::default());
                    pane.opening = false;
                    workspace.panes.push(pane);
                    crate::layout::tiling::append_tiled_window(workspace, id);
                }
                workspace.focused_pane = Some(1);
                state.current_mut().focused_pane = Some(1);
            }
            backend.render();
            (backend, rx)
        }

        fn control_messages(rx: &Receiver<ClientOutbound>) -> Vec<ClientMessage> {
            rx.try_iter()
                .filter_map(|message| match message {
                    ClientOutbound::Control(message) => Some(message),
                    _ => None,
                })
                .collect()
        }

        fn pickup(backend: &mut TestBackend<AppRoot>) -> FloatRect {
            let start = placement_of(backend.state(), 1);
            backend
                .dispatch(Msg::BeginMove(
                    1,
                    start,
                    0,
                    0,
                    start.w.round() as u16,
                    start.h.round() as u16,
                    true,
                ))
                .expect("begin move");
            start
        }

        /// The gesture itself goes on the wire. Without it a follower sees the tiles behind the
        /// lifted pane reflow around a pane that, on its screen, never moved.
        #[test]
        fn a_tiled_drag_publishes_every_position_it_passes_through() {
            in_test_stack(|| {
                let (mut backend, rx) = shared_backend(true);
                let start = pickup(&mut backend);
                backend
                    .dispatch(Msg::MovePane(1, 6.0, 2.0, false))
                    .expect("drag");
                backend
                    .dispatch(Msg::MovePane(1, 6.0, 2.0, false))
                    .expect("drag");

                let lifted: Vec<_> = control_messages(&rx)
                    .into_iter()
                    .filter_map(|message| match message {
                        ClientMessage::DragUpdate { pane_id, rect } => Some((pane_id, rect.x)),
                        _ => None,
                    })
                    .collect();
                assert_eq!(lifted.len(), 3, "one for the pickup and one per move");
                assert!(lifted.iter().all(|(pane_id, _)| *pane_id == 1));
                assert!(
                    lifted[0].1 < lifted[1].1 && lifted[1].1 < lifted[2].1,
                    "each update carries the position it was sent at: {lifted:?}"
                );
                // Fractions of the canonical canvas, like a floating pane's rect.
                assert!(
                    (lifted[0].1 - start.x / 100.0).abs() < 1e-3,
                    "pickup publishes where the pane already is"
                );
            });
        }

        /// A floating pane's rectangle is part of the shared document already, so dragging one
        /// must not also open a transient - the two would replicate the same motion twice.
        #[test]
        fn dragging_a_floating_pane_publishes_no_transient() {
            in_test_stack(|| {
                let (mut backend, rx) = shared_backend(true);
                {
                    let state = backend.state_mut();
                    state.active_workspace_mut().panes[0].floating = true;
                }
                let start = placement_of(backend.state(), 1);
                backend
                    .dispatch(Msg::BeginMove(1, start, 0, 0, 10, 5, true))
                    .expect("begin move");
                backend
                    .dispatch(Msg::MovePane(1, 4.0, 0.0, false))
                    .expect("drag");

                assert!(
                    !control_messages(&rx)
                        .iter()
                        .any(|message| matches!(message, ClientMessage::DragUpdate { .. })),
                    "a float replicates through the layout commit alone"
                );
            });
        }

        /// Fire the debounced commit the way its timer would, then report whether each
        /// `CommitLayout` sent since the last drain was marked live.
        fn flushed_liveness(
            backend: &mut TestBackend<AppRoot>,
            rx: &Receiver<ClientOutbound>,
        ) -> Vec<bool> {
            let epoch = backend.state().runtime_epoch;
            backend
                .dispatch(Msg::FlushLayoutCommit { epoch })
                .expect("flush the layout commit");
            control_messages(rx)
                .into_iter()
                .filter_map(|message| match message {
                    ClientMessage::CommitLayout { live, .. } => Some(live),
                    _ => None,
                })
                .collect()
        }

        /// Every step of a split drag is a live commit, so followers draw it rather than ease
        /// toward it. A step still pending at release goes out live; the first layout change after
        /// that is an ordinary commit again.
        #[test]
        fn a_split_drag_commits_live_steps_and_then_ordinary_ones() {
            in_test_stack(|| {
                let (mut backend, rx) = shared_backend(true);
                flushed_liveness(&mut backend, &rx);
                backend
                    .dispatch(Msg::BeginResizeSplit(1, true, 50, 10))
                    .expect("grab the split");
                backend
                    .dispatch(Msg::ResizeSplit(1, true, 50, 10, 60.0, 10.0))
                    .expect("drag the split");
                assert_eq!(flushed_liveness(&mut backend, &rx), vec![true]);

                backend
                    .dispatch(Msg::ResizeSplit(1, true, 50, 10, 64.0, 10.0))
                    .expect("drag the split further");
                backend
                    .dispatch(Msg::EndResizeSplit)
                    .expect("release before the debounced commit goes out");
                assert_eq!(
                    flushed_liveness(&mut backend, &rx),
                    vec![true],
                    "the release publishes the last step while it is still part of the gesture"
                );

                backend.state_mut().active_workspace_mut().panes[1].floating = true;
                assert_eq!(flushed_liveness(&mut backend, &rx), vec![false]);
            });
        }

        /// A floating pane's move and resize edit the shared document in place, step by step.
        #[test]
        fn floating_moves_and_resizes_commit_live_steps() {
            in_test_stack(|| {
                let (mut backend, rx) = shared_backend(true);
                backend.state_mut().active_workspace_mut().panes[0].floating = true;
                backend.render();
                flushed_liveness(&mut backend, &rx);

                let start = placement_of(backend.state(), 1);
                backend
                    .dispatch(Msg::BeginMove(1, start, 0, 0, 10, 5, true))
                    .expect("begin move");
                backend
                    .dispatch(Msg::MovePane(1, 4.0, 0.0, false))
                    .expect("move");
                assert_eq!(flushed_liveness(&mut backend, &rx), vec![true]);
                backend
                    .dispatch(Msg::EndMove(1, 50, 10, false))
                    .expect("drop");

                let rect = backend.state().active_workspace_ref().panes[0].floating_rect;
                let (x, y) = (rect.x as u16 + 2, rect.y as u16 + 2);
                backend
                    .dispatch(Msg::BeginResize(1, ResizeCorner::LowerRight, x, y, true))
                    .expect("begin resize");
                backend
                    .dispatch(Msg::ResizePane(
                        1,
                        ResizeCorner::LowerRight,
                        x,
                        y,
                        f32::from(x + 4),
                        f32::from(y + 2),
                    ))
                    .expect("resize");
                assert_eq!(flushed_liveness(&mut backend, &rx), vec![true]);
            });
        }

        /// A lifted tile is mirrored through the drag channel instead. Its drop reflows the tiles
        /// once, which followers animate exactly as the controller does.
        #[test]
        fn a_tiled_drop_is_an_ordinary_commit() {
            in_test_stack(|| {
                let (mut backend, rx) = shared_backend(true);
                flushed_liveness(&mut backend, &rx);
                pickup(&mut backend);
                backend
                    .dispatch(Msg::MovePane(1, 40.0, 0.0, false))
                    .expect("drag across");
                backend
                    .dispatch(Msg::EndMove(1, 80, 15, false))
                    .expect("drop the pane");
                let live = flushed_liveness(&mut backend, &rx);
                assert!(
                    !live.is_empty() && live.iter().all(|live| !*live),
                    "{live:?}"
                );
            });
        }

        /// A client taking control from a different workspace than the old controller's brings
        /// the pinned panes over at once, publishes them there, and keeps carrying them.
        #[test]
        fn taking_control_gathers_pinned_panes_onto_the_new_controllers_workspace() {
            in_test_stack(|| {
                let (mut backend, rx) = shared_backend(false);
                {
                    let state = backend.state_mut();
                    let mut pinned = Pane::new(
                        3,
                        100,
                        FloatRect {
                            x: 10.0,
                            y: 4.0,
                            w: 30.0,
                            h: 10.0,
                        },
                    );
                    pinned.opening = false;
                    pinned.floating = true;
                    pinned.pinned = true;
                    state.current_mut().workspaces[1].panes.push(pinned);
                }
                let holds = |backend: &TestBackend<AppRoot>, index: usize| {
                    backend.state().current().workspaces[index]
                        .panes
                        .iter()
                        .any(|pane| pane.id == 3 && pane.pinned)
                };
                backend
                    .dispatch(Msg::RunAction(crate::input::Action::SwitchWorkspace(4)))
                    .expect("follower looks elsewhere");
                assert!(holds(&backend, 1), "a follower does not carry pinned panes");
                {
                    // A pane of its own already holds focus there, and the keyboard is elsewhere.
                    let state = backend.state_mut();
                    let mut own = Pane::new(4, 100, FloatRect::default());
                    own.opening = false;
                    own.terminal_active = true;
                    let workspace = &mut state.current_mut().workspaces[4];
                    workspace.panes.push(own);
                    crate::layout::tiling::append_tiled_window(workspace, 4);
                    workspace.focused_pane = Some(4);
                    state.current_mut().focused_pane = Some(4);
                    state.sidebar.focused = true;
                }

                let epoch = backend.state().runtime_epoch;
                backend
                    .dispatch(Msg::SessionControllerChanged {
                        epoch,
                        controller: Some(1),
                        reason: crate::session::protocol::ControllerChangeReason::Granted,
                    })
                    .expect("take control");
                assert!(holds(&backend, 4));
                assert!(!holds(&backend, 1));
                assert_eq!(backend.state().focused_pane(), Some(4));
                assert!(
                    backend.state().sidebar.focused,
                    "gathering a pin does not pull the keyboard out of the sidebar"
                );
                backend
                    .dispatch(Msg::FlushLayoutCommit { epoch })
                    .expect("flush the layout commit");
                let published = control_messages(&rx)
                    .into_iter()
                    .filter_map(|message| match message {
                        ClientMessage::CommitLayout { layout, .. } => Some(layout),
                        _ => None,
                    })
                    .next_back()
                    .expect("the takeover publishes");
                let workspace = published
                    .workspaces
                    .iter()
                    .find(|workspace| workspace.panes.iter().any(|pane| pane.pane_id == 3))
                    .expect("pinned pane placed");
                assert_eq!(workspace.index, 4);
                assert!(
                    workspace
                        .panes
                        .iter()
                        .any(|pane| pane.pane_id == 3 && pane.pinned)
                );

                backend
                    .dispatch(Msg::RunAction(crate::input::Action::SwitchWorkspace(5)))
                    .expect("switch as controller");
                assert!(holds(&backend, 5));
            });
        }

        /// Taking control while looking at an empty workspace hands the arriving pin focus, in
        /// state and in the framework, as switching to an empty workspace would.
        #[test]
        fn taking_control_on_an_empty_workspace_focuses_the_gathered_pin() {
            in_test_stack(|| {
                let (mut backend, _rx) = shared_backend(false);
                {
                    let state = backend.state_mut();
                    let mut pinned = Pane::new(
                        3,
                        100,
                        FloatRect {
                            x: 10.0,
                            y: 4.0,
                            w: 30.0,
                            h: 10.0,
                        },
                    );
                    pinned.opening = false;
                    pinned.terminal_active = true;
                    pinned.floating = true;
                    pinned.pinned = true;
                    state.active_workspace_mut().panes.push(pinned);
                }
                backend
                    .dispatch(Msg::RunAction(crate::input::Action::SwitchWorkspace(5)))
                    .expect("follower looks at an empty workspace");
                assert_eq!(backend.state().focused_pane(), None);

                let epoch = backend.state().runtime_epoch;
                backend
                    .dispatch(Msg::SessionControllerChanged {
                        epoch,
                        controller: Some(1),
                        reason: crate::session::protocol::ControllerChangeReason::Granted,
                    })
                    .expect("take control");
                assert_eq!(backend.state().focused_pane(), Some(3));
                backend.render();
                let terminal = backend.state().current().workspaces[5].panes[0]
                    .keys
                    .terminal
                    .clone();
                assert_eq!(backend.focused_key(), Some(&terminal));
            });
        }

        /// A lease lost mid-gesture abandons the gesture's liveness with it. When this client
        /// controls again, its republish is an ordinary revision that followers animate.
        #[test]
        fn a_republish_after_regaining_control_is_not_live() {
            in_test_stack(|| {
                let (mut backend, rx) = shared_backend(true);
                flushed_liveness(&mut backend, &rx);
                backend
                    .dispatch(Msg::BeginResizeSplit(1, true, 50, 10))
                    .expect("grab the split");
                backend
                    .dispatch(Msg::ResizeSplit(1, true, 50, 10, 60.0, 10.0))
                    .expect("drag before the commit goes out");

                let epoch = backend.state().runtime_epoch;
                for controller in [2, 1] {
                    backend
                        .dispatch(Msg::SessionControllerChanged {
                            epoch,
                            controller: Some(controller),
                            reason: crate::session::protocol::ControllerChangeReason::Granted,
                        })
                        .expect("hand the lease over and back");
                }
                let live = flushed_liveness(&mut backend, &rx);
                assert!(
                    !live.is_empty() && live.iter().all(|live| !*live),
                    "{live:?}"
                );
            });
        }

        /// A layout action taken mid-gesture ends the gesture first: its last step goes out live
        /// and the action's change is its own ordinary revision, animated on followers as it is
        /// on the controller.
        #[test]
        fn a_layout_action_during_a_split_drag_is_an_ordinary_commit() {
            in_test_stack(|| {
                let (mut backend, rx) = shared_backend(true);
                flushed_liveness(&mut backend, &rx);
                backend
                    .dispatch(Msg::BeginResizeSplit(1, true, 50, 10))
                    .expect("grab the split");
                backend
                    .dispatch(Msg::ResizeSplit(1, true, 50, 10, 60.0, 10.0))
                    .expect("drag before the commit goes out");
                backend
                    .dispatch(Msg::RunAction(crate::input::Action::FlipSplit))
                    .expect("flip the split before releasing the mouse");

                assert_eq!(
                    flushed_liveness(&mut backend, &rx),
                    vec![true, false],
                    "the gesture's last step is live; the flip is its own ordinary revision"
                );
                assert!(
                    backend.state().split_drag.is_none(),
                    "the action ended the gesture"
                );
            });
        }

        /// The release publishes the gesture's last step on its own, live. A discrete change
        /// right after it - inside the commit debounce - must not share that revision, or followers
        /// would snap the transition the controller animates.
        #[test]
        fn toggling_tiling_right_after_a_floating_drag_is_an_ordinary_commit() {
            in_test_stack(|| {
                let (mut backend, rx) = shared_backend(true);
                backend.state_mut().active_workspace_mut().panes[0].floating = true;
                backend.render();
                flushed_liveness(&mut backend, &rx);

                let start = placement_of(backend.state(), 1);
                backend
                    .dispatch(Msg::BeginMove(1, start, 0, 0, 10, 5, true))
                    .expect("begin move");
                backend
                    .dispatch(Msg::MovePane(1, 4.0, 0.0, false))
                    .expect("move before the commit goes out");
                backend
                    .dispatch(Msg::EndMove(1, 50, 10, false))
                    .expect("drop");
                backend
                    .dispatch(Msg::RunAction(crate::input::Action::ToggleFloat))
                    .expect("tile the pane before the debounce fires");

                assert_eq!(
                    flushed_liveness(&mut backend, &rx),
                    vec![true, false],
                    "the drop's step is live; the tiling change is its own ordinary revision"
                );
                assert!(!backend.state().active_workspace_ref().panes[0].floating);
            });
        }

        /// The ordering the whole design rests on. Both messages ride one ordered stream, so a
        /// `DragEnd` ahead of its commit would drop the pane into its old slot on every follower
        /// for as long as the commit debounce takes.
        #[test]
        fn a_drop_commits_the_layout_before_it_stops_lifting_the_pane() {
            in_test_stack(|| {
                let (mut backend, rx) = shared_backend(true);
                pickup(&mut backend);
                backend
                    .dispatch(Msg::MovePane(1, 40.0, 0.0, false))
                    .expect("drag across");
                let _ = control_messages(&rx);

                backend
                    .dispatch(Msg::EndMove(1, 80, 15, false))
                    .expect("drop the pane");

                let messages = control_messages(&rx);
                let commit = messages
                    .iter()
                    .position(|message| matches!(message, ClientMessage::CommitLayout { .. }))
                    .expect("the drop commits the tree it produced");
                let end = messages
                    .iter()
                    .position(|message| matches!(message, ClientMessage::DragEnd))
                    .expect("the drop ends the transient");
                assert!(
                    commit < end,
                    "commit must precede DragEnd, got {messages:?}"
                );
            });
        }

        /// A follower's screen never carries the gesture, so it must not carry its own `DragEnd`
        /// either - and `begin_move` already refuses the pickup.
        #[test]
        fn a_follower_publishes_no_drag_at_all() {
            in_test_stack(|| {
                let (mut backend, rx) = shared_backend(false);
                let start = placement_of(backend.state(), 1);
                backend
                    .dispatch(Msg::BeginMove(1, start, 0, 0, 10, 5, true))
                    .expect("begin move");
                backend
                    .dispatch(Msg::MovePane(1, 6.0, 2.0, false))
                    .expect("drag");
                backend
                    .dispatch(Msg::EndMove(1, 40, 10, false))
                    .expect("drop");

                assert!(backend.state().moving_pane.is_none());
                assert!(
                    !control_messages(&rx).iter().any(|message| matches!(
                        message,
                        ClientMessage::DragUpdate { .. } | ClientMessage::DragEnd
                    )),
                    "a follower has no lease and publishes no gesture"
                );
            });
        }

        /// The tiles a lift vacates reflow on every client, so their programs reflow with them
        /// rather than waiting for the drop.
        #[test]
        fn a_tiled_drag_resizes_the_tiles_it_vacates() {
            in_test_stack(|| {
                let (mut backend, rx) = shared_backend(true);
                pickup(&mut backend);
                let _ = control_messages(&rx);

                // The reflow the lift causes: pane 2 takes the whole canvas and reports it.
                backend
                    .dispatch(Msg::PaneResize(2, 98, 27))
                    .expect("neighbour reports its reflowed size");
                backend
                    .dispatch(Msg::FlushPaneResizes {
                        epoch: 0,
                        generation: 1,
                    })
                    .expect("flush while the drag is in flight");

                assert!(
                    control_messages(&rx).iter().any(|message| matches!(
                        message,
                        ClientMessage::Resize {
                            pane_id: 2,
                            cols: 98,
                            rows: 27,
                            ..
                        }
                    )),
                    "the neighbour's PTY follows its reflowed tile mid-drag"
                );
            });
        }

        /// The follower's half: the same pane leaves the same tiling, and is drawn where the
        /// controller is carrying it.
        #[test]
        fn a_follower_lifts_the_pane_the_controller_is_carrying() {
            in_test_stack(|| {
                let (mut backend, _rx) = shared_backend(false);
                let settled = backend
                    .rect_of_key(&crate::view::pane_window_key(2, 0).into())
                    .expect("pane 2 is on screen");

                backend.state_mut().current_mut().remote_drag = Some(RemoteDrag {
                    pane_id: 1,
                    rect: crate::layout::shared::FracRect {
                        x: 0.1,
                        y: 0.2,
                        w: 0.3,
                        h: 0.4,
                    },
                });
                backend.render();

                let neighbour = backend
                    .rect_of_key(&crate::view::pane_window_key(2, 0).into())
                    .expect("pane 2 is still on screen");
                assert!(
                    neighbour.w > settled.w,
                    "the tile behind the lifted pane reflows here too: {neighbour:?} vs {settled:?}"
                );

                let lifted = backend
                    .rect_of_key(&crate::view::pane_window_key(1, 0).into())
                    .expect("the lifted pane is still drawn");
                let top = f32::from(backend.state().content_top_offset());
                assert!(
                    (f32::from(lifted.x) - 10.0).abs() <= 1.0
                        && (f32::from(lifted.y) - (0.2 * 29.0 + top)).abs() <= 1.0,
                    "the lifted pane follows the published rect, got {lifted:?}"
                );
            });
        }

        /// Workspace membership decides whether a drag applies here. A follower choosing its own
        /// active workspace can be watching one the controller is not rearranging, and a pane it
        /// cannot see must not vacate a tile on its screen.
        #[test]
        fn a_follower_ignores_a_drag_on_a_pane_it_is_not_showing() {
            in_test_stack(|| {
                let (mut backend, _rx) = shared_backend(false);
                let settled = backend
                    .rect_of_key(&crate::view::pane_window_key(2, 0).into())
                    .expect("pane 2 is on screen");

                backend.state_mut().current_mut().remote_drag = Some(RemoteDrag {
                    pane_id: 99,
                    rect: crate::layout::shared::FracRect {
                        x: 0.1,
                        y: 0.2,
                        w: 0.3,
                        h: 0.4,
                    },
                });
                backend.render();

                assert_eq!(
                    backend
                        .rect_of_key(&crate::view::pane_window_key(2, 0).into())
                        .expect("pane 2 is still on screen"),
                    settled,
                    "a drag on a pane outside this workspace changes nothing here"
                );
            });
        }
    }

    #[test]
    fn subcell_float_drag_tracks_fractional_position_and_snaps_on_drop() {
        in_test_stack(|| {
            let start = FloatRect {
                x: 10.0,
                y: 5.0,
                w: 30.0,
                h: 10.0,
            };
            let mut backend = floating_backend(start);
            let top = f32::from(backend.state().content_top_offset());
            let start_root = FloatRect {
                y: start.y + top,
                ..start
            };
            backend
                .dispatch(Msg::BeginMove(1, start_root, 4, 2, 30, 10, true))
                .expect("begin drag");
            backend
                .dispatch(Msg::MovePane(1, 0.25, 0.5, false))
                .expect("first sub-cell step");
            backend
                .dispatch(Msg::MovePane(1, 0.5, 0.25, true))
                .expect("second sub-cell step outside window");

            let session = backend.state().moving_pane.expect("move session active");
            assert!((session.drag_rect.x - 10.75).abs() < 1e-4);
            assert!((session.drag_rect.y - 5.75).abs() < 1e-4);
            assert!(session.outside_window);

            // Dropping back inside snaps the floating pane rect to integer cells.
            backend
                .dispatch(Msg::MovePane(1, 0.0, 0.0, false))
                .expect("re-enter window");
            backend
                .dispatch(Msg::EndMove(1, 15, 8, false))
                .expect("drop inside");

            let settled = floating_rect(&mut backend);
            assert_eq!(settled.x, 11.0);
            assert_eq!(settled.y, 6.0);
        });
    }
}
