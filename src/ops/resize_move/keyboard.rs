use tui_lipan::prelude::*;

use crate::AppRoot;
use crate::layout::anim::GeometryAnimation;
use crate::layout::geometry::workspace_tile_bounds;
use crate::layout::model::{Direction, LayoutKind};
use crate::layout::tiling::{
    focused_is_first_in_nearest_axis_split, nearest_split_available, resize_tiled_split,
};
use crate::ops::focus::{active_pane_is_fullscreen, sync_scrollable_reveal};

use super::float::{ensure_tile_tree, layout_has_resizable_splits, resize_focused_float};
use super::tiling::{
    master_available_width, resize_master_split_by_pixels, resize_scrollable_width_by_pixels,
};

pub(crate) fn resize_focused_in_direction(ctx: &mut Context<AppRoot>, direction: Direction) {
    let Some(focused) = ctx.state.focused_pane() else {
        return;
    };
    if active_pane_is_fullscreen(&ctx.state, focused) {
        return;
    }
    // A floating pane has no split to push against; it resizes its own rect instead.
    if resize_focused_float(ctx, direction) {
        return;
    }
    // The dropdown's top edge is the scratch workspace's outer border, so a pane sitting against
    // it has no split to push against vertically - it moves the whole dropdown instead, which is
    // the keyboard counterpart of dragging that edge.
    if ctx.state.scratch_visible
        && matches!(direction, Direction::Up | Direction::Down)
        && crate::scratchpad::pane_touches_top_edge(&ctx.state, focused)
    {
        let step = crate::scratchpad::height_step_rows(&ctx.state, ctx.viewport());
        let rows = if direction == Direction::Up {
            step
        } else {
            -step
        };
        if crate::scratchpad::resize_by_rows(ctx, rows) {
            ctx.state.animation = GeometryAnimation::None;
        }
        return;
    }
    let bounds = ctx.state.layout_bounds(ctx.viewport());
    let tile_bounds = workspace_tile_bounds(bounds, ctx.state.layout_top_gap());
    let tile_gap = ctx.state.tile_gap();
    let layout_kind = ctx.state.active_workspace_ref().layout_kind;
    if !ctx
        .state
        .active_workspace_ref()
        .active_tiled_ids_by_pane_order()
        .contains(&focused)
    {
        return;
    }

    if layout_kind == LayoutKind::Master {
        let workspace = ctx.state.active_workspace_mut();
        let axis = crate::ops::focus::split_axis_for_direction(direction);
        if axis != crate::layout::model::SplitAxis::Horizontal {
            return;
        }
        let available = master_available_width(tile_bounds, tile_gap);
        let ids = workspace.tiled_ids();
        let focused_is_first = ids.first() == Some(&focused);
        let pixels = keyboard_resize_pixels(direction, focused_is_first, available);
        if resize_master_split_by_pixels(workspace, focused, pixels, available) {
            ctx.state.animation = GeometryAnimation::None;
        }
        return;
    }
    if layout_kind == LayoutKind::Scrollable {
        let axis = crate::ops::focus::split_axis_for_direction(direction);
        if axis != crate::layout::model::SplitAxis::Horizontal {
            return;
        }
        let available = tile_bounds.w.max(1.0);
        // Right grows, Left shrinks — independent column, not a shared divider side.
        let pixels = match direction {
            Direction::Right => super::keyboard_step_cells(available),
            Direction::Left => -super::keyboard_step_cells(available),
            Direction::Up | Direction::Down => return,
        };
        let resized = resize_scrollable_width_by_pixels(
            ctx.state.active_workspace_mut(),
            focused,
            pixels,
            available,
        );
        if resized {
            sync_scrollable_reveal(&mut ctx.state, focused, false);
            ctx.state.animation = GeometryAnimation::None;
        }
        return;
    }
    if !layout_has_resizable_splits(layout_kind) {
        return;
    }

    let workspace = ctx.state.active_workspace_mut();
    ensure_tile_tree(workspace);
    let Some(tree) = workspace.tile_tree.as_ref() else {
        return;
    };

    let axis = crate::ops::focus::split_axis_for_direction(direction);
    let Some(available) = nearest_split_available(tree, tile_bounds, tile_gap, focused, axis)
    else {
        return;
    };
    let Some(focused_is_first) = focused_is_first_in_nearest_axis_split(tree, focused, axis) else {
        return;
    };
    let pixels = keyboard_resize_pixels(direction, focused_is_first, available);
    if resize_tiled_split(workspace, tile_bounds, tile_gap, focused, axis, pixels) {
        ctx.state.animation = GeometryAnimation::None;
    }
}

fn keyboard_resize_pixels(direction: Direction, focused_is_first: bool, available: f32) -> f32 {
    let grows_focused = match direction {
        Direction::Left | Direction::Up => !focused_is_first,
        Direction::Right | Direction::Down => focused_is_first,
    };
    let step = super::keyboard_step_cells(available);
    if grows_focused { step } else { -step }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::Action;
    use crate::layout::model::{LayoutKind, SplitAxis};
    use crate::ops::resize_move::test_util::{
        first_pane_extent, in_test_stack, steps, two_pane_backend,
    };
    use crate::{AppRoot, Msg};
    use tui_lipan::TestBackend;
    use tui_lipan::core::event::{KeyCode, KeyEvent, KeyMods};

    /// A backend whose *scratch* workspace holds two panes split along `axis`, pane 1 focused and
    /// the dropdown deployed. The attachment workspace is left alone so a stray edit shows up.
    fn scratch_backend(axis: SplitAxis) -> TestBackend<AppRoot> {
        use crate::layout::tiling::DwindleTree;
        use crate::state::Pane;
        use tui_lipan::FloatRect;

        let mut backend = TestBackend::new(AppRoot::default());
        backend.set_viewport(crate::ops::resize_move::test_util::TEST_VIEWPORT);
        {
            let state = backend.state_mut();
            for id in 1..=2 {
                state
                    .scratch
                    .panes
                    .push(Pane::new(id, 100, FloatRect::default()));
            }
            state.scratch.tile_tree = Some(DwindleTree::Split {
                axis,
                ratio: 0.5,
                first: Box::new(DwindleTree::Leaf(1)),
                second: Box::new(DwindleTree::Leaf(2)),
            });
            state.scratch.focused_pane = Some(1);
            state.scratch_visible = true;
        }
        backend.render();
        backend
    }

    /// Resize mode edits whichever workspace is on top. The scratchpad is one, so its splits move
    /// and the hidden attachment workspace stays exactly as it was.
    #[test]
    fn resize_mode_moves_the_scratch_workspace_split() {
        in_test_stack(|| {
            let mut backend = scratch_backend(SplitAxis::Horizontal);
            let before = crate::ops::resize_move::test_util::root_ratio(&backend.state().scratch);
            let workspace_tree = backend.state().current().workspaces[0].tile_tree.clone();

            backend
                .dispatch(Msg::RunAction(Action::EnterResizeMode))
                .expect("enter resize mode");
            // The second key of a blocked focus chord is also a valid resize key on its own.
            for (code, mods) in [
                (KeyCode::Char('a'), KeyMods::CTRL),
                (KeyCode::Char('l'), KeyMods::NONE),
            ] {
                backend
                    .send_key(KeyEvent { code, mods })
                    .expect("try focus-right chord");
            }
            assert_eq!(backend.state().focused_pane(), Some(1));
            assert_eq!(
                crate::ops::resize_move::test_util::root_ratio(&backend.state().scratch),
                before,
                "the blocked focus chord must not resize the split"
            );
            backend
                .send_key(KeyEvent {
                    code: KeyCode::Char('l'),
                    mods: KeyMods::NONE,
                })
                .expect("resize key");

            let after = crate::ops::resize_move::test_util::root_ratio(&backend.state().scratch);
            assert!(after > before, "{after} should exceed {before}");
            assert_eq!(
                backend.state().current().workspaces[0].tile_tree,
                workspace_tree,
                "the hidden workspace must not move"
            );
        });
    }

    /// A pane against the dropdown's top border has no split above it, so the vertical resize keys
    /// move the dropdown's own edge instead - the keyboard counterpart of dragging that edge.
    #[test]
    fn resize_mode_on_the_top_pane_moves_the_dropdown_edge() {
        in_test_stack(|| {
            let mut backend = scratch_backend(SplitAxis::Vertical);
            let ratio = crate::ops::resize_move::test_util::root_ratio(&backend.state().scratch);
            let start = crate::scratchpad::scratch_height_fraction(backend.state());

            backend
                .dispatch(Msg::RunAction(Action::EnterResizeMode))
                .expect("enter resize mode");
            backend
                .send_key(KeyEvent {
                    code: KeyCode::Char('k'),
                    mods: KeyMods::NONE,
                })
                .expect("resize key");

            let grown = crate::scratchpad::scratch_height_fraction(backend.state());
            assert!(grown > start, "{grown} should exceed {start}");
            assert_eq!(
                crate::ops::resize_move::test_util::root_ratio(&backend.state().scratch),
                ratio,
                "the inner split belongs to the pane below, not to the dropdown edge"
            );

            backend
                .send_key(KeyEvent {
                    code: KeyCode::Char('j'),
                    mods: KeyMods::NONE,
                })
                .expect("resize key");
            assert!(crate::scratchpad::scratch_height_fraction(backend.state()) < grown);
        });
    }

    /// Every press of a resize-mode key must move the divider the same number of cells.
    ///
    /// The step is `RATIO_STEP` of the split, which is 1.12 rows of a 28-row split and 3.96
    /// columns of a 99-column one. Left as a ratio those land on a different cell from press to
    /// press - a run of presses came out 1,1,1,1,2,1,1 and 3,4,4,4,4,4 - so the step is committed
    /// in whole cells instead.
    #[test]
    fn every_resize_mode_press_moves_the_divider_the_same_number_of_cells() {
        in_test_stack(|| {
            for (axis, key) in [
                (SplitAxis::Horizontal, KeyCode::Char('l')),
                (SplitAxis::Vertical, KeyCode::Char('j')),
            ] {
                let mut backend = two_pane_backend(axis);
                let mut extents = vec![first_pane_extent(&mut backend, axis)];
                for _ in 0..5 {
                    backend
                        .dispatch(Msg::RunAction(Action::EnterResizeMode))
                        .expect("enter resize mode");
                    backend
                        .send_key(KeyEvent {
                            code: key,
                            mods: KeyMods::NONE,
                        })
                        .expect("resize key");
                    extents.push(first_pane_extent(&mut backend, axis));
                }

                let steps = steps(&extents);
                let first = steps[0];
                assert!(
                    first >= 1.0,
                    "{axis:?}: a press must move at least one cell"
                );
                assert!(
                    steps.iter().all(|step| *step == first),
                    "{axis:?}: uneven steps {steps:?} from extents {extents:?}"
                );
            }
        });
    }

    /// Growing and then shrinking by the same number of presses returns the divider to its
    /// column. A step that rounds differently on the way back would leave it adrift.
    #[test]
    fn resize_mode_presses_undo_each_other_exactly() {
        in_test_stack(|| {
            for (axis, grow, shrink) in [
                (
                    SplitAxis::Horizontal,
                    KeyCode::Char('l'),
                    KeyCode::Char('h'),
                ),
                (SplitAxis::Vertical, KeyCode::Char('j'), KeyCode::Char('k')),
            ] {
                let mut backend = two_pane_backend(axis);
                let before = first_pane_extent(&mut backend, axis);
                let press = |backend: &mut TestBackend<AppRoot>, code| {
                    backend
                        .dispatch(Msg::RunAction(Action::EnterResizeMode))
                        .expect("enter resize mode");
                    backend
                        .send_key(KeyEvent {
                            code,
                            mods: KeyMods::NONE,
                        })
                        .expect("resize key");
                };
                for _ in 0..3 {
                    press(&mut backend, grow);
                }
                for _ in 0..3 {
                    press(&mut backend, shrink);
                }
                assert_eq!(first_pane_extent(&mut backend, axis), before, "{axis:?}");
            }
        });
    }

    #[test]
    fn scrollable_grow_shrink_keys_are_reversible() {
        in_test_stack(|| {
            let mut backend = two_pane_backend(SplitAxis::Horizontal);
            {
                let state = backend.state_mut();
                let workspace = state.active_workspace_mut();
                workspace.layout_kind = LayoutKind::Scrollable;
                for pane in &mut workspace.panes {
                    pane.scrollable_width = crate::layout::model::DEFAULT_SCROLLABLE_WIDTH;
                }
            }
            backend.render();
            let before = backend.state().current().workspaces[0].panes[0].scrollable_width;
            backend
                .dispatch(Msg::RunAction(Action::AdjustRatio(true)))
                .expect("grow");
            let grown = backend.state().current().workspaces[0].panes[0].scrollable_width;
            assert!(grown > before);
            backend
                .dispatch(Msg::RunAction(Action::AdjustRatio(false)))
                .expect("shrink");
            assert!(
                (backend.state().current().workspaces[0].panes[0].scrollable_width - before).abs()
                    < 1e-5
            );
        });
    }

    #[test]
    fn scrollable_resize_mode_left_right_are_reversible_and_vertical_is_noop() {
        in_test_stack(|| {
            let mut backend = two_pane_backend(SplitAxis::Horizontal);
            {
                let state = backend.state_mut();
                let workspace = state.active_workspace_mut();
                workspace.layout_kind = LayoutKind::Scrollable;
                for pane in &mut workspace.panes {
                    pane.scrollable_width = crate::layout::model::DEFAULT_SCROLLABLE_WIDTH;
                }
            }
            backend.render();
            let before = backend.state().current().workspaces[0].panes[0].scrollable_width;
            let press = |backend: &mut TestBackend<AppRoot>, code| {
                backend
                    .dispatch(Msg::RunAction(Action::EnterResizeMode))
                    .expect("enter resize mode");
                backend
                    .send_key(KeyEvent {
                        code,
                        mods: KeyMods::NONE,
                    })
                    .expect("resize key");
            };
            press(&mut backend, KeyCode::Char('l'));
            let grown = backend.state().current().workspaces[0].panes[0].scrollable_width;
            assert!(grown > before);
            press(&mut backend, KeyCode::Char('h'));
            assert!(
                (backend.state().current().workspaces[0].panes[0].scrollable_width - before).abs()
                    < 1e-5
            );
            press(&mut backend, KeyCode::Char('j'));
            press(&mut backend, KeyCode::Char('k'));
            assert!(
                (backend.state().current().workspaces[0].panes[0].scrollable_width - before).abs()
                    < 1e-5,
                "Up/Down must not change Scrollable width"
            );
        });
    }

    #[test]
    fn keyboard_resize_directions_grow_toward_the_nearest_split() {
        let available = 100.0;
        let step = super::super::keyboard_step_cells(available);

        assert_eq!(
            keyboard_resize_pixels(Direction::Right, true, available),
            step
        );
        assert_eq!(
            keyboard_resize_pixels(Direction::Left, true, available),
            -step
        );
        assert_eq!(
            keyboard_resize_pixels(Direction::Left, false, available),
            step
        );
        assert_eq!(
            keyboard_resize_pixels(Direction::Right, false, available),
            -step
        );
        assert_eq!(
            keyboard_resize_pixels(Direction::Down, true, available),
            step
        );
        assert_eq!(
            keyboard_resize_pixels(Direction::Up, false, available),
            step
        );
    }
}
