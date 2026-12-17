//! Minimizing floating panes to the corner tray and restoring them.
//!
//! A minimized pane stays in its workspace and keeps running at the size it had; it is only left
//! out of drawing, hit-testing, and focus. The flag lives in the shared layout, so every client of a
//! session sees the same tray, and a pinned pane carries its pill along to every workspace.

use tui_lipan::prelude::*;

use crate::AppRoot;
use crate::pane::id::PaneId;
use crate::state::{Pane, State};

/// Why minimizing cannot be offered against the attached session, if it cannot. An older server
/// would drop the flag and bring the pane straight back.
pub(crate) fn unsupported_reason(state: &State) -> Option<String> {
    crate::input::capability_disabled_reason(
        Some(crate::session::protocol::Capability::MinimizedPanes),
        state
            .current()
            .session_client
            .as_ref()
            .map(|client| client.capabilities()),
    )
}

/// Minimize the focused pane. Only a floating pane goes to the tray; anything else is explained.
pub(crate) fn minimize_focused(ctx: &mut Context<AppRoot>) {
    let Some(id) = ctx.state.focused_pane() else {
        return;
    };
    let Some(pane) = ctx
        .state
        .active_workspace_ref()
        .panes
        .iter()
        .find(|pane| pane.id == id && !pane.closing)
    else {
        return;
    };
    if !pane.floating {
        crate::pane::pty_events::notify_info(ctx, "Only floating panes can be minimized");
        return;
    }
    minimize(&mut ctx.state, id);
    crate::ops::focus::request_current_pane_focus(ctx);
}

/// Minimize pane `id` of the active workspace and hand focus to what is left on screen.
pub(crate) fn minimize(state: &mut State, id: PaneId) -> bool {
    let changed =
        crate::layout::shared::edit_live_workspace(state.active_workspace_mut(), |layout| {
            layout.set_minimized(id, true)
        });
    leave_minimized_focus(state);
    changed
}

/// Restore pane `id` of the active workspace from the tray and focus it.
pub(crate) fn restore(ctx: &mut Context<AppRoot>, id: PaneId) {
    if !restore_in_state(&mut ctx.state, id) {
        return;
    }
    crate::ops::focus::focus_pane(&mut ctx.state, id);
    crate::ops::focus::request_pane_focus(ctx, id);
}

/// Restore the pane minimized most recently, pinned or not.
pub(crate) fn restore_newest(ctx: &mut Context<AppRoot>) {
    let newest = ctx
        .state
        .active_workspace_ref()
        .panes
        .iter()
        .filter(|pane| pane.minimized && !pane.closing)
        .max_by_key(|pane| (pane.minimized_seq, pane.id))
        .map(|pane| pane.id);
    match newest {
        Some(id) => restore(ctx, id),
        None => {
            crate::pane::pty_events::notify_info(ctx, "No minimized panes");
        }
    }
}

/// `Z`: minimize every floating pane on screen in one layout change, pinned ones included. With
/// none on screen, restore every minimized one instead and focus the one minimized last, so one
/// key clears the screen and brings it all back.
pub(crate) fn toggle_all(ctx: &mut Context<AppRoot>) {
    let workspace = ctx.state.active_workspace_ref();
    let floats = || {
        workspace
            .panes
            .iter()
            .filter(|pane| pane.floating && !pane.closing)
    };
    let shown: Vec<PaneId> = floats()
        .filter(|pane| !pane.minimized)
        .map(|pane| pane.id)
        .collect();
    if !shown.is_empty() {
        crate::layout::shared::edit_live_workspace(ctx.state.active_workspace_mut(), |layout| {
            shown.iter().fold(false, |changed, id| {
                layout.set_minimized(*id, true) | changed
            })
        });
        if leave_minimized_focus(&mut ctx.state) {
            crate::ops::focus::request_current_pane_focus(ctx);
        }
        return;
    }
    let newest = floats()
        .filter(|pane| pane.minimized)
        .max_by_key(|pane| (pane.minimized_seq, pane.id))
        .map(|pane| pane.id);
    let Some(newest) = newest else {
        crate::pane::pty_events::notify_info(ctx, "No floating panes to minimize");
        return;
    };
    let hidden: Vec<PaneId> = floats()
        .filter(|pane| pane.minimized)
        .map(|pane| pane.id)
        .collect();
    crate::layout::shared::edit_live_workspace(ctx.state.active_workspace_mut(), |layout| {
        hidden.iter().fold(false, |changed, id| {
            layout.set_minimized(*id, false) | changed
        })
    });
    crate::ops::focus::focus_pane(&mut ctx.state, newest);
    crate::ops::focus::request_pane_focus(ctx, newest);
}

/// Clear pane `id`'s minimized flag in the active workspace. Returns whether it was minimized.
pub(crate) fn restore_in_state(state: &mut State, id: PaneId) -> bool {
    let minimized = state
        .active_workspace_ref()
        .panes
        .iter()
        .any(|pane| pane.id == id && pane.minimized);
    if !minimized {
        return false;
    }
    crate::layout::shared::edit_live_workspace(state.active_workspace_mut(), |layout| {
        layout.set_minimized(id, false)
    });
    true
}

/// Move focus off a minimized pane on the active workspace: to the pane the workspace last used,
/// or else to any pane still on screen, tiles first. Returns whether focus moved.
pub(crate) fn leave_minimized_focus(state: &mut State) -> bool {
    if state.scratch_visible {
        return false;
    }
    let Some(focused) = state.focused_pane() else {
        return false;
    };
    let workspace = state.active_workspace_ref();
    let shown = |pane: &&Pane| !pane.closing && !pane.minimized;
    let minimized = workspace
        .panes
        .iter()
        .any(|pane| pane.id == focused && pane.minimized);
    if !minimized {
        return false;
    }
    let remembered = workspace.unpinned_focus.filter(|id| {
        *id != focused
            && workspace
                .panes
                .iter()
                .filter(shown)
                .any(|pane| pane.id == *id)
    });
    let fallback = remembered.or_else(|| {
        let mut candidates: Vec<&Pane> = workspace.panes.iter().filter(shown).collect();
        candidates.sort_by_key(|pane| pane.floating);
        candidates.first().map(|pane| pane.id)
    });
    match fallback {
        Some(id) => crate::ops::focus::focus_pane(state, id),
        None => {
            state.current_mut().focused_pane = None;
            state.active_workspace_mut().focused_pane = None;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use tui_lipan::core::event::{MouseButton, MouseKind};
    use tui_lipan::{FloatRect, KeyMods, MouseEvent, Rect, TestBackend};

    use crate::input::Action;
    use crate::layout::tiling::DwindleTree;
    use crate::msg::Msg;
    use crate::state::Pane;
    use crate::{AppRoot, test_support};

    const VIEWPORT: Rect = Rect {
        x: 0,
        y: 0,
        w: 100,
        h: 30,
    };

    fn float(id: crate::pane::id::PaneId, title: &str, x: f32) -> Pane {
        let mut pane = Pane::new(
            id,
            100,
            FloatRect {
                x,
                y: 4.0,
                w: 30.0,
                h: 10.0,
            },
        );
        pane.floating = true;
        pane.floating_rect_initialized = true;
        pane.opening = false;
        pane.identity.custom_title = Some(title.to_string());
        pane
    }

    /// Tile 1 under floats 2 (`logs`) and 3 (`server`), float 2 focused.
    fn backend() -> TestBackend<AppRoot> {
        test_support::isolate_user_dirs();
        let mut backend = TestBackend::new(AppRoot::default());
        backend.set_viewport(VIEWPORT);
        {
            let state = backend.state_mut();
            let workspace = state.active_workspace_mut();
            workspace.panes.clear();
            let mut tile = Pane::new(1, 100, FloatRect::default());
            tile.opening = false;
            workspace.panes.push(tile);
            workspace.panes.push(float(2, "logs", 10.0));
            workspace.panes.push(float(3, "server", 50.0));
            workspace.tile_tree = Some(DwindleTree::Leaf(1));
            workspace.focused_pane = Some(2);
            state.current_mut().focused_pane = Some(2);
        }
        backend.render();
        backend
    }

    fn pane(backend: &TestBackend<AppRoot>, id: crate::pane::id::PaneId) -> &Pane {
        backend
            .state()
            .active_workspace_ref()
            .panes
            .iter()
            .find(|pane| pane.id == id)
            .expect("pane")
    }

    /// Let every minimize and restore finish moving, then draw.
    fn settle(backend: &mut TestBackend<AppRoot>) {
        backend.advance(std::time::Duration::from_millis(1000));
        backend.render();
    }

    /// The frame's bottom row, where the tray sits.
    fn bottom_row(backend: &TestBackend<AppRoot>) -> String {
        backend
            .capture_frame()
            .to_fixed_grid_lines()
            .pop()
            .expect("a frame")
    }

    fn titles_on_screen(backend: &TestBackend<AppRoot>) -> String {
        let mut lines = backend.capture_frame().to_fixed_grid_lines();
        lines.pop();
        lines.join("\n")
    }

    fn click(backend: &mut TestBackend<AppRoot>, x: u16, y: u16) {
        for kind in [
            MouseKind::Down(MouseButton::Left),
            MouseKind::Up(MouseButton::Left),
        ] {
            backend
                .send_mouse(MouseEvent {
                    kind,
                    x,
                    y,
                    mods: KeyMods::NONE,
                })
                .expect("click");
        }
        backend.render();
    }

    #[test]
    fn a_minimized_float_leaves_the_screen_for_a_pill_that_brings_it_back() {
        test_support::on_large_stack(|| {
            let mut backend = backend();
            assert!(titles_on_screen(&backend).contains("logs"));

            backend
                .dispatch(Msg::RunAction(Action::MinimizePane))
                .expect("minimize");
            backend.render();
            assert!(pane(&backend, 2).minimized);
            assert_ne!(
                backend.state().focused_pane(),
                Some(2),
                "focus leaves the minimized pane"
            );
            assert!(
                titles_on_screen(&backend).contains("logs"),
                "the pane is still drawn on its way into the tray"
            );
            assert!(
                !bottom_row(&backend).contains("logs"),
                "its pill shows once the pane has arrived"
            );

            settle(&mut backend);
            assert!(
                !titles_on_screen(&backend).contains("logs"),
                "the pane is no longer drawn"
            );
            let tray = bottom_row(&backend);
            let byte = tray.find("logs").expect("a pill names the pane");
            let column = tray[..byte].chars().count() as u16;
            assert!(!tray.contains("server"), "only minimized panes get a pill");

            click(&mut backend, column, VIEWPORT.h - 1);
            assert!(
                !pane(&backend, 2).minimized,
                "clicking the pill restores it"
            );
            assert_eq!(backend.state().focused_pane(), Some(2));
            // It grows back out of the pill's slot into its own rect.
            settle(&mut backend);
            assert!(titles_on_screen(&backend).contains("logs"));
            assert!(!bottom_row(&backend).contains("logs"));
        });
    }

    /// Like a capped workbar badge: hovering lifts the pill's fill and its cap glyphs together,
    /// and leaves whatever is behind the caps alone.
    #[test]
    fn hovering_a_capped_pill_lifts_its_caps_with_its_fill() {
        test_support::on_large_stack(|| {
            let mut backend = backend();
            let config = &mut backend.state_mut().config;
            config.nerd_icons = true;
            config.pane.workbar_badge_style = tui_lipan::CapStyle::Round;
            config.animations.minimize = false;
            super::minimize(backend.state_mut(), 2);
            backend.render();
            let frame = backend.capture_frame();
            let width = usize::from(frame.width);
            let y = usize::from(VIEWPORT.h - 1);
            let row = &frame.cells[y * width..(y + 1) * width];
            let (left_cap, right_cap) = tui_lipan::CapStyle::Round.chars().expect("round caps");
            let left = row
                .iter()
                .position(|cell| cell.symbol == left_cap.to_string())
                .expect("the pill opens with a cap");
            let right = row
                .iter()
                .rposition(|cell| cell.symbol == right_cap.to_string())
                .expect("the pill closes with a cap");
            let body = left + 2;
            let resting = (row[left].clone(), row[body].clone(), row[right].clone());
            let lift = crate::view::HOVER_LIFT;

            backend
                .send_mouse(MouseEvent {
                    kind: MouseKind::Moved,
                    x: body as u16,
                    y: y as u16,
                    mods: KeyMods::NONE,
                })
                .expect("hover");
            backend.render();
            let frame = backend.capture_frame();
            let row = &frame.cells[y * width..(y + 1) * width];
            assert_eq!(
                row[body].bg,
                resting.1.bg.elevate_by(lift),
                "the fill lifts"
            );
            for (cell, rest) in [(&row[left], &resting.0), (&row[right], &resting.2)] {
                assert_eq!(
                    cell.fg,
                    rest.fg.elevate_by(lift),
                    "a cap lifts with the fill"
                );
                assert_eq!(cell.bg, rest.bg, "what is behind a cap stays put");
            }
        });
    }

    /// A resting pill is a soft tint of the accent with dark text, whatever the theme's own text
    /// colour; an alerting pane's pill keeps its alert colour.
    #[test]
    fn a_resting_pill_is_a_dark_label_on_an_accent_tint() {
        test_support::on_large_stack(|| {
            let mut backend = backend();
            backend.state_mut().config.animations.minimize = false;
            super::minimize(backend.state_mut(), 2);
            backend.render();
            let frame = backend.capture_frame();
            let width = usize::from(frame.width);
            let y = usize::from(VIEWPORT.h - 1);
            let row = &frame.cells[y * width..(y + 1) * width];
            let line: String = row.iter().map(|cell| cell.symbol.as_str()).collect();
            let byte = line.find("logs").expect("a pill names the pane");
            let letter = &row[line[..byte].chars().count()];
            let theme = &backend.state().theme;
            assert_eq!(
                letter.bg,
                theme
                    .border_active
                    .blend_toward(theme.surface.backdrop, 0.35)
            );
            assert!(letter.fg.is_dark(), "the label is dark: {:?}", letter.fg);
        });
    }

    #[test]
    fn with_the_minimize_animation_off_the_pill_shows_at_once() {
        test_support::on_large_stack(|| {
            let mut backend = backend();
            backend.state_mut().config.animations.minimize = false;
            backend
                .dispatch(Msg::RunAction(Action::MinimizePane))
                .expect("minimize");
            backend.render();
            assert!(!titles_on_screen(&backend).contains("logs"));
            assert!(bottom_row(&backend).contains("logs"));
        });
    }

    #[test]
    fn only_a_floating_pane_is_minimized() {
        test_support::on_large_stack(|| {
            let mut backend = backend();
            crate::ops::focus::focus_pane(backend.state_mut(), 1);
            backend
                .dispatch(Msg::RunAction(Action::MinimizePane))
                .expect("minimize");
            assert!(!pane(&backend, 1).minimized);
            assert_eq!(backend.state().focused_pane(), Some(1));
        });
    }

    #[test]
    fn restoring_brings_back_the_newest_and_focusing_restores_any() {
        test_support::on_large_stack(|| {
            let mut backend = backend();
            for id in [3, 2] {
                super::minimize(backend.state_mut(), id);
            }
            backend
                .dispatch(Msg::RunAction(Action::RestoreMinimized))
                .expect("restore");
            assert!(!pane(&backend, 2).minimized, "the newest comes back first");
            assert!(pane(&backend, 3).minimized);

            // The path the sidebar, agent jumps, and `rozi focus` share.
            crate::ops::focus::focus_pane(backend.state_mut(), 3);
            assert!(!pane(&backend, 3).minimized);
            assert_eq!(backend.state().focused_pane(), Some(3));
        });
    }

    #[test]
    fn shift_z_clears_every_float_then_brings_them_all_back() {
        test_support::on_large_stack(|| {
            let mut backend = backend();
            {
                let workspace = backend.state_mut().active_workspace_mut();
                crate::layout::shared::edit_live_workspace(workspace, |layout| {
                    layout.set_pinned(3, true)
                });
            }
            super::minimize(backend.state_mut(), 3);
            crate::ops::focus::focus_pane(backend.state_mut(), 2);

            // One float still on screen: the press clears it, pinned or not, and focus lands on
            // the tile underneath.
            backend
                .dispatch(Msg::RunAction(Action::ToggleMinimizeAll))
                .expect("minimize all");
            assert!(pane(&backend, 2).minimized && pane(&backend, 3).minimized);
            assert!(!pane(&backend, 1).minimized, "a tile is never minimized");
            assert_eq!(backend.state().focused_pane(), Some(1));

            // Nothing floats on screen: the press brings every float back, focusing the newest.
            backend
                .dispatch(Msg::RunAction(Action::ToggleMinimizeAll))
                .expect("restore all");
            assert!(!pane(&backend, 2).minimized && !pane(&backend, 3).minimized);
            assert!(pane(&backend, 3).pinned, "restoring keeps a pane pinned");
            assert_eq!(backend.state().focused_pane(), Some(2));
        });
    }

    #[test]
    fn focus_steps_past_a_minimized_pane() {
        test_support::on_large_stack(|| {
            let mut backend = backend();
            super::minimize(backend.state_mut(), 3);
            crate::ops::focus::focus_pane(backend.state_mut(), 2);
            let placements = crate::ops::focus::visible_pane_placements(
                backend.state(),
                backend.state().active_workspace_ref(),
            );
            assert!(placements.iter().all(|(id, _)| *id != 3));
            // Pane 3 sits to the right of pane 2; with it minimized, nothing floats there.
            backend
                .dispatch(Msg::RunAction(Action::Focus(
                    crate::layout::model::Direction::Right,
                )))
                .expect("focus right");
            assert_ne!(backend.state().focused_pane(), Some(3));
        });
    }

    #[test]
    fn pinned_panes_have_a_row_of_their_own_above_the_workspace_row() {
        test_support::on_large_stack(|| {
            let mut backend = backend();
            {
                let workspace = backend.state_mut().active_workspace_mut();
                crate::layout::shared::edit_live_workspace(workspace, |layout| {
                    layout.set_pinned(3, true)
                });
            }
            for id in [3, 2] {
                super::minimize(backend.state_mut(), id);
            }
            settle(&mut backend);
            let lines = backend.capture_frame().to_fixed_grid_lines();
            let row_of = |title: &str| lines.iter().rposition(|line| line.contains(title));
            assert_eq!(row_of("logs"), Some(lines.len() - 1));
            assert_eq!(row_of("server"), Some(lines.len() - 2));
        });
    }
}
