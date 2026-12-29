//! Navigation is entirely local. Only tidy, moves and resizes edit the shared places.
use crate::{
    AppRoot,
    input::Action,
    layout::{
        TileSource,
        anim::GeometryAnimation,
        geometry::workspace_tile_bounds,
        model::{Direction, LayoutKind},
    },
    pane::id::PaneId,
    state::State,
};
use tui_lipan::{FloatRect, prelude::*};

/// Stale events from a previously mounted terminal must not leak into a preview.
pub(crate) fn is_preview(state: &State, id: PaneId) -> bool {
    let ws = state.active_workspace_ref();
    ws.layout_kind == LayoutKind::Spatial
        && ws.spatial.preview()
        && ws
            .panes
            .iter()
            .any(|pane| pane.id == id && !pane.floating && !pane.fullscreen)
}

/// Keep the canvas where it is drawn. A view nobody has moved yet follows the focused tile, so
/// without this a focus change would move the canvas at once, even one that must not scroll.
pub(crate) fn hold_view(state: &mut State) {
    let Some(viewport) = state.last_viewport.get() else {
        return;
    };
    let bounds = workspace_tile_bounds(state.layout_bounds(viewport), state.layout_top_gap());
    let ws = state.active_workspace_mut();
    if ws.layout_kind == LayoutKind::Spatial {
        ws.spatial.origin = ws.spatial_view(bounds).origin;
    }
}

pub(crate) fn reveal(state: &mut State, id: PaneId) -> bool {
    if state.active_workspace_ref().layout_kind != LayoutKind::Spatial
        // A carried tile is where the pointer is, not at its place.
        || state.moving_pane.is_some_and(|session| session.id == id)
    {
        return false;
    }
    let Some(viewport) = state.last_viewport.get() else {
        return false;
    };
    let bounds = workspace_tile_bounds(state.layout_bounds(viewport), state.layout_top_gap());
    reveal_in(state.active_workspace_mut(), id, bounds)
}

pub(crate) fn reveal_in(
    workspace: &mut crate::state::Workspace,
    id: PaneId,
    bounds: tui_lipan::FloatRect,
) -> bool {
    if workspace.layout_kind != LayoutKind::Spatial || workspace.spatial.overview {
        return false;
    }
    let Some(place) = workspace.place(id) else {
        return false;
    };
    let old = workspace.spatial.origin;
    workspace.spatial.reveal(place, bounds);
    workspace.spatial.origin != old
}

/// [`reveal`] by gliding the whole canvas, including a tile the pointer is resizing. Animating each
/// tile's rect instead would leave that one out, because its rect has to follow the pointer.
pub(crate) fn glide_to_reveal(ctx: &mut Context<AppRoot>, id: PaneId) {
    let bounds = workspace_tile_bounds(
        ctx.state.layout_bounds(ctx.viewport()),
        ctx.state.layout_top_gap(),
    );
    let ws = ctx.state.active_workspace_ref();
    if ws.layout_kind != LayoutKind::Spatial {
        return;
    }
    let key = crate::view::animation::spatial_pan_key(ws.id);
    let view = ws.spatial_view(bounds);
    // An earlier glide may still be under way.
    let shown = crate::view::animation::spatial_pan(ctx, ws);
    let old = view.origin.unwrap_or_default();
    if !reveal(&mut ctx.state, id) {
        return;
    }
    let new = ctx
        .state
        .active_workspace_ref()
        .spatial
        .origin
        .unwrap_or_default();
    let from = FloatRect {
        x: shown.x + (new.0 - old.0) as f32 * view.scale,
        y: shown.y + (new.1 - old.1) as f32 * view.scale,
        ..FloatRect::default()
    };
    let animations = ctx.state.config.animations;
    let config = if animations.enabled && animations.axis_change {
        crate::layout::anim::geometry_transition(animations.geometry_duration)
    } else {
        crate::layout::anim::instant_transition()
    };
    ctx.restart_transition_from(key, from, FloatRect::default(), config);
}

pub(crate) fn map_click(
    ctx: &mut Context<AppRoot>,
    id: crate::state::WorkspaceId,
    target: Option<PaneId>,
    center: (i32, i32),
) -> Update {
    let ws = ctx.state.active_workspace_mut();
    if ws.id != id || !ws.minimap || !ws.spatial_canvas_visible() || ws.spatial.overview {
        return Update::none();
    }
    if let Some(target) = target {
        if ws.place(target).is_none() {
            return Update::none();
        }
        super::focus::focus_pane(&mut ctx.state, target);
        reveal(&mut ctx.state, target);
        super::focus::request_pane_focus(ctx, target);
    } else {
        ws.spatial.origin = Some(center);
        ws.spatial.pan_rest = (0., 0.);
    }
    Update::full()
}

pub(crate) fn pan(ctx: &mut Context<AppRoot>, dx: f32, dy: f32) -> Update {
    let bounds = workspace_tile_bounds(
        ctx.state.layout_bounds(ctx.viewport()),
        ctx.state.layout_top_gap(),
    );
    let ws = ctx.state.active_workspace_mut();
    if ws.layout_kind != LayoutKind::Spatial || ws.spatial.overview {
        return Update::none();
    }
    let from = ws.spatial_view(bounds).origin.unwrap_or_default();
    ws.spatial.pan(from, dx, dy);
    ctx.state.animation = GeometryAnimation::None;
    Update::full()
}

/// Let the canvas glide the last fraction of a cell, so text rests on the cell grid.
pub(crate) fn end_pan(ctx: &mut Context<AppRoot>) -> Update {
    // A key can switch workspaces before the button comes up, so look for the one that was panned.
    let panned: Vec<_> = ctx
        .state
        .current_mut()
        .workspaces
        .iter_mut()
        .filter(|ws| ws.spatial.pan_rest != (0., 0.))
        .map(|ws| (ws.id, std::mem::take(&mut ws.spatial.pan_rest)))
        .collect();
    for (id, (x, y)) in panned {
        ctx.restart_transition_from(
            crate::view::animation::spatial_pan_key(id),
            FloatRect {
                x,
                y,
                ..FloatRect::default()
            },
            FloatRect::default(),
            crate::view::animation::FLOAT_SETTLE,
        );
    }
    Update::full()
}

/// The canvas cell drawn at root point `(x, y)`.
pub(crate) fn canvas_cell(state: &State, x: u16, y: u16, viewport: Rect) -> (i32, i32) {
    let bounds = state.layout_bounds(viewport);
    let (x, y) = crate::layout::geometry::canvas_local_point_from_mouse(
        x,
        y,
        bounds,
        state.terminal_content_left_offset(viewport),
        state.content_top_offset(),
    );
    let bounds = workspace_tile_bounds(bounds, state.layout_top_gap());
    let ws = state.active_workspace_ref();
    let tiles: Vec<_> = ws
        .tiled_ids()
        .into_iter()
        .filter_map(|id| Some((id, ws.place(id)?)))
        .collect();
    let (left, top, scale) = ws.spatial_view(bounds).project(&tiles, bounds);
    (
        ((x - left) / scale).floor() as i32,
        ((y - top) / scale).floor() as i32,
    )
}

pub(crate) fn action(ctx: &mut Context<AppRoot>, action: Action) -> Update {
    let bounds = workspace_tile_bounds(
        ctx.state.layout_bounds(ctx.viewport()),
        ctx.state.layout_top_gap(),
    );
    let focused = ctx.state.focused_pane();
    let ws = ctx.state.active_workspace_mut();
    if !ws.spatial_canvas_visible() {
        return Update::none();
    }
    let Some(id) = focused
        .filter(|id| ws.place(*id).is_some())
        .or_else(|| ws.tiled_ids().first().copied())
    else {
        return Update::none();
    };
    match action {
        Action::SpatialTidy => {
            crate::layout::shared::edit_live_workspace(ws, |layout| layout.tidy(0));
        }
        Action::SpatialOverview => {
            let enter = !ws.spatial.preview();
            ws.spatial.overview = enter;
            ws.spatial.scale = 1.;
        }
        Action::SpatialZoom(grow) => {
            let tiles: Vec<_> = ws
                .tiled_ids()
                .into_iter()
                .filter_map(|id| Some((id, ws.place(id)?)))
                .collect();
            let (x, y, scale) = ws.spatial_view(bounds).project(&tiles, bounds);
            let next = if grow {
                (scale * 1.25).min(1.)
            } else {
                (scale * 0.8).max(0.01)
            };
            let center = |origin: f32, start: f32, span: f32| {
                ((start - origin + span / 2.) / scale - span / (2. * next)).round() as i32
            };
            ws.spatial.origin =
                Some((center(x, bounds.x, bounds.w), center(y, bounds.y, bounds.h)));
            ws.spatial.pan_rest = (0., 0.);
            ws.spatial.overview = false;
            ws.spatial.scale = next;
        }
        _ => return Update::none(),
    }
    if focused != Some(id) {
        super::focus::focus_pane(&mut ctx.state, id);
    }
    if !ctx.state.active_workspace_ref().spatial.preview() {
        reveal(&mut ctx.state, id);
        super::focus::request_pane_focus(ctx, id);
    }
    ctx.state.animation = GeometryAnimation::AxisChange;
    Update::full()
}

pub(crate) fn preview_key(ctx: &mut Context<AppRoot>, key: KeyEvent) -> Option<Update> {
    if ctx.state.has_modal_overlay()
        || ctx.state.sidebar.focused
        || ctx.state.current().workspaces.is_empty()
    {
        return None;
    }
    let ws = ctx.state.active_workspace_ref();
    if ws.layout_kind != LayoutKind::Spatial
        || !ws.spatial.preview()
        || ws.panes.iter().any(|p| p.fullscreen && !p.closing)
    {
        return None;
    }
    if ctx
        .state
        .focused_pane()
        .is_some_and(|id| ws.place(id).is_none())
    {
        return None;
    }
    let direction = match key.code {
        KeyCode::Enter | KeyCode::Esc => return Some(action(ctx, Action::SpatialOverview)),
        KeyCode::Char('+' | '=' | '-')
            if ctx.state.config.input.frontend != crate::config::InputFrontend::Terminal =>
        {
            return Some(action(
                ctx,
                Action::SpatialZoom(key.code != KeyCode::Char('-')),
            ));
        }
        KeyCode::Left => Direction::Left,
        KeyCode::Down => Direction::Down,
        KeyCode::Right => Direction::Right,
        KeyCode::Up => Direction::Up,
        _ => return Some(Update::none()),
    };
    let viewport = ctx.viewport();
    super::focus::focus_in_direction_no_wrap(&mut ctx.state, direction, viewport);
    Some(Update::full())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Msg,
        layout::{shared::shared_layout_from_state, spatial::Place},
        state::Pane,
    };
    use tui_lipan::TestBackend;
    use tui_lipan::core::event::{MouseButton, MouseEvent, MouseKind};

    fn canvas() -> TestBackend<AppRoot> {
        let mut backend = TestBackend::new_with_viewport(
            AppRoot::default(),
            Rect {
                x: 0,
                y: 0,
                w: 100,
                h: 32,
            },
        );
        let state = backend.state_mut();
        state.config.animations.enabled = false;
        state.config.input.modifier = crate::config::WmModifier::Alt;
        let ws = state.active_workspace_mut();
        ws.layout_kind = LayoutKind::Spatial;
        ws.panes.clear();
        ws.focused_pane = Some(1);
        for (id, x) in [(1, 0), (2, 120)] {
            let mut pane = Pane::new(
                id,
                100,
                FloatRect {
                    x: 0.,
                    y: 0.,
                    w: 40.,
                    h: 15.,
                },
            );
            pane.place = Some(Place {
                x,
                y: 0,
                cols: 40,
                rows: 15,
            });
            pane.terminal_active = true;
            pane.opening = false;
            ws.panes.push(pane);
        }
        state.current_mut().focused_pane = Some(1);
        backend.render();
        backend
    }

    #[test]
    fn spatial_minimap_draws_over_crossing_pane_borders() {
        crate::test_support::on_deeper_stack(|| {
            let mut backend = canvas();
            let ws = backend.state_mut().active_workspace_mut();
            ws.panes[0].place = Some(Place {
                x: 0,
                y: 0,
                cols: 86,
                rows: 27,
            });
            backend.render();
            let before = backend.capture_frame().to_fixed_grid_lines();
            backend
                .dispatch(Msg::RunAction(Action::SpatialMinimap))
                .unwrap();
            backend.render();
            let lines = backend.capture_frame().to_fixed_grid_lines();
            let top = lines.iter().position(|line| line.contains("Map")).unwrap();
            // A 160-column canvas fits the width limit, using only five map rows.
            assert_eq!(top, 24, "{}", lines.join("\n"));
            // The tile's right edge crosses the top of the map and its bottom edge crosses the left.
            let x = (81..98)
                .find(|&x| before[top].chars().nth(x) == Some('│'))
                .unwrap();
            assert_eq!(lines[top].chars().nth(x), Some('─'), "{}", lines.join("\n"));
            let y = (top + 1..top + 6)
                .find(|&y| before[y].chars().nth(73) == Some('─'))
                .unwrap();
            assert_eq!(lines[y].chars().nth(73), Some('│'), "{}", lines.join("\n"));
        });
    }

    #[test]
    fn stacked_tiles_shrink_the_minimap_width_and_clicks_use_the_same_scale() {
        crate::test_support::on_deeper_stack(|| {
            let mut backend = canvas();
            let ws = backend.state_mut().active_workspace_mut();
            ws.panes[1].place = Some(Place {
                x: 0,
                y: 85,
                cols: 40,
                rows: 15,
            });
            backend
                .dispatch(Msg::RunAction(Action::SpatialMinimap))
                .unwrap();
            backend.render();
            // The viewport and tiles span 100 by 100 canvas cells. The ten-by-ten
            // map starts at (88, 20) inside its frame, one cell from the window edges.
            let lines = backend.capture_frame().to_fixed_grid_lines();
            assert!(
                lines[19]
                    .chars()
                    .skip(87)
                    .take(12)
                    .collect::<String>()
                    .contains("Map"),
                "{}",
                lines.join("\n")
            );
            let click = |backend: &mut TestBackend<AppRoot>, x, y| {
                for kind in [
                    MouseKind::Down(MouseButton::Left),
                    MouseKind::Up(MouseButton::Left),
                ] {
                    backend
                        .send_mouse(MouseEvent {
                            x,
                            y,
                            kind,
                            mods: KeyMods::NONE,
                        })
                        .unwrap();
                    backend.render();
                }
            };
            // Center on a gap at (65, 55), then click the bottom tile.
            click(&mut backend, 94, 25);
            assert_eq!(
                backend.state().active_workspace_ref().spatial.origin,
                Some((15, 40))
            );
            click(&mut backend, 89, 29);
            assert_eq!(backend.state().focused_pane(), Some(2));
        });
    }

    #[test]
    fn spatial_bookmarks_restore_the_view_and_the_map_focuses_without_layout_edits() {
        crate::test_support::on_deeper_stack(|| {
            let mut backend = canvas();
            let before = shared_layout_from_state(backend.state(), (100, 31));
            let press = |backend: &mut TestBackend<AppRoot>, code, mods| {
                backend.send_key(KeyEvent::new(code, mods)).unwrap();
                backend.render();
            };
            backend
                .dispatch(Msg::RunAction(Action::SpatialBookmarks))
                .unwrap();
            backend.render();
            press(&mut backend, KeyCode::Char('a'), KeyMods::NONE);
            press(&mut backend, KeyCode::Char('n'), KeyMods::CTRL);
            assert!(backend.state().saved_picker.is_none());
            assert!(
                backend
                    .state()
                    .active_workspace_ref()
                    .bookmarks
                    .contains_key("a")
            );
            backend
                .dispatch(Msg::RunAction(Action::SpatialMinimap))
                .unwrap();
            backend.render();
            for kind in [
                MouseKind::Down(MouseButton::Left),
                MouseKind::Up(MouseButton::Left),
            ] {
                backend
                    .send_mouse(MouseEvent {
                        x: 95,
                        y: 25,
                        kind,
                        mods: KeyMods::NONE,
                    })
                    .unwrap();
                backend.render();
            }
            assert_eq!(backend.state().focused_pane(), Some(2));
            backend
                .dispatch(Msg::RunAction(Action::SpatialBookmarks))
                .unwrap();
            backend.render();
            // The footer is clickable as well as a reminder of the Enter shortcut.
            let (y, x) = backend
                .capture_frame()
                .to_fixed_grid_lines()
                .iter()
                .enumerate()
                .find_map(|(y, line)| {
                    let start = line.find("go Enter")?;
                    Some((y as u16, line[..start].chars().count() as u16))
                })
                .unwrap();
            for kind in [
                MouseKind::Down(MouseButton::Left),
                MouseKind::Up(MouseButton::Left),
            ] {
                backend
                    .send_mouse(MouseEvent {
                        x,
                        y,
                        kind,
                        mods: KeyMods::NONE,
                    })
                    .unwrap();
            }
            backend.render();
            assert_eq!(backend.state().focused_pane(), Some(1));
            assert_eq!(
                backend.state().active_workspace_ref().spatial.origin,
                Some((0, 0))
            );
            assert_eq!(before, shared_layout_from_state(backend.state(), (100, 31)));

            // A different client may make a pane fullscreen while the picker is open.
            backend.dispatch(Msg::FocusPane(2)).unwrap();
            backend
                .dispatch(Msg::RunAction(Action::SpatialBookmarks))
                .unwrap();
            backend.render();
            backend
                .state_mut()
                .active_workspace_mut()
                .panes
                .iter_mut()
                .find(|p| p.id == 2)
                .unwrap()
                .fullscreen = true;
            press(&mut backend, KeyCode::Enter, KeyMods::NONE);
            assert_eq!(backend.state().focused_pane(), Some(2));
            backend
                .state_mut()
                .active_workspace_mut()
                .panes
                .iter_mut()
                .find(|p| p.id == 2)
                .unwrap()
                .fullscreen = false;
            // A replacement in the same slot must not be activated by an old bookmark.
            backend.render();
            let ws = backend.state_mut().active_workspace_mut();
            ws.panes
                .iter_mut()
                .find(|p| p.id == 1)
                .unwrap()
                .pty_generation += 1;
            ws.spatial.origin = Some((60, 0));
            backend
                .dispatch(Msg::RunAction(Action::SpatialBookmarks))
                .unwrap();
            backend.render();
            press(&mut backend, KeyCode::Enter, KeyMods::NONE);
            assert_eq!(backend.state().focused_pane(), Some(2));
            assert_eq!(
                backend.state().active_workspace_ref().spatial.origin,
                Some((0, 0))
            );
            backend
                .dispatch(Msg::RunAction(Action::SpatialBookmarks))
                .unwrap();
            backend.render();
            for _ in 0..2 {
                press(&mut backend, KeyCode::Char('k'), KeyMods::CTRL);
            }
            assert!(backend.state().active_workspace_ref().bookmarks.is_empty());
        });
    }

    #[test]
    fn spatial_overview_navigates_without_changing_shared_geometry() {
        crate::test_support::on_deeper_stack(|| {
            let mut backend = canvas();
            let before = shared_layout_from_state(backend.state(), (100, 31));
            backend
                .dispatch(Msg::RunAction(Action::SpatialOverview))
                .unwrap();
            backend.render();
            assert!(backend.state().active_workspace_ref().spatial.overview);
            for code in [KeyCode::Char('x'), KeyCode::Right, KeyCode::Enter] {
                backend
                    .send_key(KeyEvent::new(code, KeyMods::NONE))
                    .unwrap();
                backend.render();
            }
            assert_eq!(backend.state().focused_pane(), Some(2));
            let ws = backend.state().active_workspace_ref();
            assert!(!ws.spatial.preview());
            assert_eq!(ws.spatial.origin, Some((60, 0)));
            assert_eq!(before, shared_layout_from_state(backend.state(), (100, 31)));
        });
    }

    #[test]
    fn spatial_background_drag_changes_only_the_view_and_tile_drag_changes_the_place() {
        crate::test_support::on_deeper_stack(|| {
            let mut backend = canvas();
            let mut drag = |from, to, mods| {
                let btn = MouseButton::Left;
                for (x, kind) in [
                    (from, MouseKind::Down(btn)),
                    (to, MouseKind::Drag(btn)),
                    (to, MouseKind::Up(btn)),
                ] {
                    backend
                        .send_mouse(MouseEvent {
                            x,
                            y: 8,
                            kind,
                            mods,
                        })
                        .unwrap();
                    backend.render();
                }
                let ws = backend.state().active_workspace_ref();
                (ws.spatial.origin, ws.place(1).unwrap().x)
            };
            assert_eq!(drag(65, 75, KeyMods::NONE), (Some((-10, 0)), 0));
            assert_eq!(drag(20, 40, KeyMods::ALT), (Some((-10, 0)), 20));
        });
    }

    #[test]
    fn spatial_drag_preserves_oversized_and_tiny_grids() {
        crate::test_support::on_deeper_stack(|| {
            let mut backend = canvas();
            for (x, cols, rows) in [(-150, 200, 40), (10, 12, 5)] {
                let ws = backend.state_mut().active_workspace_mut();
                let p = Place {
                    x,
                    y: 0,
                    cols,
                    rows,
                };
                ws.panes[0].place = Some(p);
                ws.spatial.origin = Some((0, 0));
                backend.render();
                let rect = FloatRect {
                    x: x as f32,
                    y: 2.,
                    w: cols.into(),
                    h: rows.into(),
                };
                backend
                    .dispatch(Msg::BeginMove(1, rect, 2, 2, cols, rows, true))
                    .unwrap();
                backend.dispatch(Msg::MovePane(1, 1., 0., false)).unwrap();
                let dragged = backend.state().moving_pane.unwrap().drag_rect;
                assert_eq!(
                    dragged,
                    FloatRect {
                        x: rect.x + 1.,
                        y: rect.y - f32::from(backend.state().content_top_offset()),
                        ..rect
                    }
                );
                backend.dispatch(Msg::EndMove(1, 12, 4, false)).unwrap();
                assert_eq!(
                    backend.state().active_workspace_ref().place(1),
                    Some(Place { x: x + 1, ..p })
                );
            }
        });
    }

    #[test]
    fn spatial_pan_keeps_every_fraction_of_a_cell_the_pointer_moved() {
        crate::test_support::on_deeper_stack(|| {
            let mut backend = canvas();
            for _ in 0..13 {
                backend.dispatch(Msg::PanSpatial(0.25, -0.125)).unwrap();
            }
            let view = backend.state().active_workspace_ref().spatial;
            assert_eq!(view.origin, Some((-3, 2)));
            assert_eq!(view.pan_rest, (0.25, 0.375));
            backend.dispatch(Msg::EndPanSpatial).unwrap();
            let view = backend.state().active_workspace_ref().spatial;
            assert_eq!((view.origin, view.pan_rest), (Some((-3, 2)), (0., 0.)));
        });
    }

    #[test]
    fn spatial_drop_has_no_outline_and_makes_room_beside_a_covered_tile() {
        crate::test_support::on_deeper_stack(|| {
            let mut backend = canvas();
            backend.state_mut().config.pane.drop_preview = true;
            let top = f32::from(backend.state().content_top_offset());
            let rect = FloatRect {
                x: 0.,
                y: top,
                w: 40.,
                h: 15.,
            };
            backend
                .dispatch(Msg::BeginMove(1, rect, 2, 2, 40, 15, true))
                .unwrap();
            // Over the left part of tile 2, which starts at column 120.
            backend.dispatch(Msg::MovePane(1, 100., 0., false)).unwrap();
            assert_eq!(backend.state().moving_pane.unwrap().drop_rect, None);
            backend.dispatch(Msg::EndMove(1, 102, 4, false)).unwrap();
            let ws = backend.state().active_workspace_ref();
            let (moved, other) = (ws.place(1).unwrap(), ws.place(2).unwrap());
            assert_eq!(other.x, 120, "the tile underneath stays");
            assert!(!moved.overlaps(other));
            assert_eq!((moved.x, moved.cols, moved.rows), (78, 40, 15));
        });
    }

    #[test]
    fn spatial_mouse_resize_brings_the_tile_into_view_and_keeps_it_there() {
        crate::test_support::on_deeper_stack(|| {
            let mut backend = canvas();
            let ws = backend.state_mut().active_workspace_mut();
            // The screen shows columns 0 to 100, so tile 2 starts out half hidden.
            ws.spatial.origin = Some((0, 0));
            ws.panes[1].place.as_mut().unwrap().x = 80;
            backend.render();
            let mut send = |x, kind| {
                backend
                    .send_mouse(MouseEvent {
                        x,
                        y: 12,
                        kind,
                        mods: KeyMods::ALT,
                    })
                    .unwrap();
                backend.render();
                let state = backend.state();
                let ws = state.active_workspace_ref();
                let place = ws.place(2).unwrap();
                (
                    state.focused_pane(),
                    ws.spatial.origin,
                    (place.x, place.cols),
                )
            };
            let right = MouseButton::Right;
            // The press alone may still become a menu, which must not scroll.
            assert_eq!(
                send(97, MouseKind::Down(right)),
                (Some(1), Some((0, 0)), (80, 40))
            );
            // The pointer has the left edge here: 5 cells left make the tile 5 wider.
            assert_eq!(
                send(92, MouseKind::Drag(right)),
                (Some(2), Some((20, 0)), (75, 45))
            );
            send(92, MouseKind::Up(right));

            // Its right edge is now at the edge of the screen. Growing it there scrolls on release.
            send(90, MouseKind::Down(right));
            assert_eq!(
                send(95, MouseKind::Drag(right)),
                (Some(2), Some((20, 0)), (75, 50))
            );
            assert_eq!(
                send(95, MouseKind::Up(right)),
                (Some(2), Some((25, 0)), (75, 50))
            );
        });
    }

    #[test]
    fn spatial_drag_past_the_edge_scrolls_until_the_tile_is_pulled_back() {
        crate::test_support::on_deeper_stack(|| {
            let mut backend = canvas();
            let state = backend.state_mut();
            state.active_workspace_mut().spatial.origin = Some((0, 0));
            state.active_workspace_mut().panes[1]
                .place
                .as_mut()
                .unwrap()
                .y = 100;
            backend.render();
            let top = f32::from(backend.state().content_top_offset());
            let rect = FloatRect {
                x: 0.,
                y: top,
                w: 40.,
                h: 15.,
            };
            let scrolled = |backend: &mut TestBackend<AppRoot>, dx| {
                backend.dispatch(Msg::MovePane(1, dx, 0., false)).unwrap();
                let origin = |backend: &TestBackend<AppRoot>| {
                    let view = backend.state().active_workspace_ref().spatial;
                    let (x, y) = view.origin.unwrap();
                    (x as f32 - view.pan_rest.0, y)
                };
                let before = origin(backend);
                for _ in 0..30 {
                    backend.dispatch(Msg::DragEdgeScrollTick).unwrap();
                }
                backend.render();
                let after = origin(backend);
                assert_eq!(after.1, before.1, "only sideways");
                after.0 - before.0
            };
            backend
                .dispatch(Msg::BeginMove(1, rect, 2, 2, 40, 15, true))
                .unwrap();
            assert_eq!(scrolled(&mut backend, 60.), 0., "flush with the edge");
            let slow = scrolled(&mut backend, 5.);
            let fast = scrolled(&mut backend, 10.);
            assert!(slow > 0. && fast > 4. * slow, "{slow} {fast}");
            assert_eq!(scrolled(&mut backend, -20.), 0., "back inside");
            assert!(scrolled(&mut backend, -70.) < 0., "the other way");

            // A key that reaffirms focus must not scroll back to where the tile came from.
            let view = backend.state().active_workspace_ref().spatial;
            crate::ops::focus::focus_pane(backend.state_mut(), 1);
            assert_eq!(backend.state().active_workspace_ref().spatial, view);

            backend.dispatch(Msg::EndMove(1, 0, 4, false)).unwrap();
            let ws = backend.state().active_workspace_ref();
            assert_eq!(ws.spatial.pan_rest, (0., 0.));
            // Dropped at column -15 of the screen, wherever the canvas is by now.
            let left = view.origin.unwrap().0 as f32 - 15. - view.pan_rest.0;
            assert_eq!(ws.place(1).unwrap().x, left.round() as i32);
        });
    }

    #[test]
    fn spatial_edge_scroll_ignores_what_was_out_of_view_at_pickup() {
        let rect = |x, w| FloatRect {
            x,
            y: 0.,
            w,
            h: 10.,
        };
        let view = FloatRect {
            x: 0.,
            y: 0.,
            w: 100.,
            h: 30.,
        };
        let speed = |start, moved, pointer| {
            crate::layout::spatial::edge_scroll(start, moved, (pointer, 5.), view).0
        };
        let wide = rect(-50., 200.);
        assert_eq!(speed(wide, wide, 50.), 0.);
        assert!(speed(wide, rect(-30., 200.), 70.) > 0.);
        assert!(speed(wide, rect(-70., 200.), 30.) < 0.);
        // Held by its right end, a tile can't go far out before the pointer meets the edge.
        let start = rect(50., 40.);
        let pushed = speed(start, rect(63., 40.), 99.);
        assert!(pushed > 4. * speed(start, rect(63., 40.), 80.), "{pushed}");
    }

    #[test]
    fn spatial_background_menu_opens_a_pane_where_it_was_clicked() {
        use crate::ops::context_menu::{ContextMenuMsg, workspace_entries};
        use crate::state::ContextMenuTarget;
        crate::test_support::on_large_stack(|| {
            let mut backend = canvas();
            let state = backend.state_mut();
            state.window_focused = true;
            state.current_mut().session_attached = true;
            state.active_workspace_mut().spatial.origin = Some((-5, 0));
            state.active_workspace_mut().panes[1].place = Some(Place {
                x: 200,
                y: 0,
                cols: 40,
                rows: 15,
            });
            backend.render();
            let mut right_click = |x, y| {
                for kind in [
                    MouseKind::Down(MouseButton::Right),
                    MouseKind::Up(MouseButton::Right),
                ] {
                    backend
                        .send_mouse(MouseEvent {
                            x,
                            y,
                            kind,
                            mods: KeyMods::NONE,
                        })
                        .unwrap();
                }
                let target = backend
                    .state()
                    .context_menu
                    .as_ref()
                    .map(|menu| menu.target.clone());
                backend
                    .dispatch(Msg::ContextMenu(ContextMenuMsg::Close))
                    .unwrap();
                backend.render();
                target
            };
            assert!(matches!(
                right_click(20, 8),
                Some(ContextMenuTarget::Pane { id: 1, .. })
            ));
            let Some(ContextMenuTarget::SpatialCanvas(_, (x, y))) = right_click(70, 20) else {
                panic!("no menu on the canvas");
            };
            assert_eq!(x, 65);
            backend
                .dispatch(Msg::ContextMenu(ContextMenuMsg::WorkspaceBackground(
                    backend.state().active_workspace_ref().id,
                    (70, 20),
                )))
                .unwrap();
            backend
                .dispatch(Msg::ContextMenu(ContextMenuMsg::Activate(
                    workspace_entries::NEW.into(),
                )))
                .unwrap();
            let state = backend.state();
            assert_eq!(state.spatial_spawn_at, None);
            let ws = state.active_workspace_ref();
            let new = ws.panes.last().unwrap();
            assert_eq!(ws.panes.len(), 3);
            assert_eq!(
                new.place,
                Some(Place {
                    x,
                    y,
                    cols: 40,
                    rows: 15
                })
            );
        });
    }
}
