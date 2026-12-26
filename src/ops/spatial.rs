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
use tui_lipan::prelude::*;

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

pub(crate) fn reveal(state: &mut State, id: PaneId) -> bool {
    if state.active_workspace_ref().layout_kind != LayoutKind::Spatial {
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

pub(crate) fn pan(ctx: &mut Context<AppRoot>, dx: f32, dy: f32) -> Update {
    let bounds = workspace_tile_bounds(
        ctx.state.layout_bounds(ctx.viewport()),
        ctx.state.layout_top_gap(),
    );
    let ws = ctx.state.active_workspace_mut();
    if ws.layout_kind != LayoutKind::Spatial || ws.spatial.overview {
        return Update::none();
    }
    let (x, y) = ws.spatial_view(bounds).origin.unwrap_or_default();
    let delta = |d: f32| (d / ws.spatial.scale).round() as i32;
    ws.spatial.origin = Some((x.saturating_sub(delta(dx)), y.saturating_sub(delta(dy))));
    ctx.state.animation = GeometryAnimation::None;
    Update::full()
}

pub(crate) fn action(ctx: &mut Context<AppRoot>, action: Action) -> Update {
    let bounds = workspace_tile_bounds(
        ctx.state.layout_bounds(ctx.viewport()),
        ctx.state.layout_top_gap(),
    );
    let focused = ctx.state.focused_pane();
    let ws = ctx.state.active_workspace_mut();
    if ws.layout_kind != LayoutKind::Spatial || ws.panes.iter().any(|p| p.fullscreen && !p.closing)
    {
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
    use tui_lipan::core::event::{MouseButton, MouseEvent, MouseKind};
    use tui_lipan::{FloatRect, TestBackend};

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
}
