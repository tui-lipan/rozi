use tui_lipan::prelude::*;
use tui_lipan::{FloatRect, ForwardedMouseEvent, TerminalLinkKind};

use crate::input::routing::handle_key_routing;
use crate::layout::anim::GeometryAnimation;
use crate::layout::model::ResizeCorner;
use crate::ops::focus::{acknowledge_pane_input, focus_pane as focus, request_pane_focus};
use crate::pane::id::PaneId;
use crate::pane::lifecycle::find_pane_mut;
use crate::pane::pty_events::{
    handle_pane_input, handle_pane_mouse, handle_pane_resize, handle_pane_scroll,
};
use crate::state::{AlertMode, State};
use crate::{AppRoot, control, schedule_alert_pulse_tick};

pub(super) fn close_popup(ctx: &mut Context<AppRoot>) -> Update {
    crate::ops::popup::close(ctx)
}

pub(super) fn focus_pane(ctx: &mut Context<AppRoot>, id: PaneId) -> Update {
    // A click while hint mode is up dismisses it and stops there: the labels belong to the pane
    // that was focused when the mode was entered, so moving focus out from under them would leave
    // a pane wearing another pane's hints.
    if crate::ops::hints::cancel_for_pointer(ctx) {
        return Update::full();
    }
    // Copy mode holds the keyboard on its pane until it is left with a key, so a click on another
    // pane leaves focus where it is.
    if ctx
        .state
        .copy_mode
        .as_ref()
        .is_some_and(|copy| copy.target != id)
    {
        return Update::none();
    }
    let before = ctx.state.focused_pane();
    focus(&mut ctx.state, id);
    request_pane_focus(ctx, id);
    if ctx.state.focused_pane() != before && ctx.state.focused_pane().is_some() {
        crate::ops::welcome::note_focus_switch(ctx, crate::state::TutorialInputKind::Mouse);
    }
    Update::full()
}

pub(super) fn hover_pane(ctx: &mut Context<AppRoot>, id: PaneId, mods: KeyMods) -> Update {
    crate::ops::focus::hover_focus_pane(ctx, id, mods)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn begin_move(
    ctx: &mut Context<AppRoot>,
    id: PaneId,
    current_rect: FloatRect,
    from_local_x: u16,
    from_local_y: u16,
    target_w: u16,
    target_h: u16,
    modified: bool,
) -> Update {
    crate::ops::resize_move::begin_move(
        ctx,
        id,
        current_rect,
        from_local_x,
        from_local_y,
        target_w,
        target_h,
        modified,
    )
}

pub(super) fn move_pane(
    ctx: &mut Context<AppRoot>,
    id: PaneId,
    dx: f32,
    dy: f32,
    outside: bool,
) -> Update {
    crate::ops::resize_move::move_pane(ctx, id, dx, dy, outside)
}

pub(super) fn end_move(
    ctx: &mut Context<AppRoot>,
    id: PaneId,
    x: u16,
    y: u16,
    outside: bool,
) -> Update {
    crate::ops::resize_move::end_move(ctx, id, x, y, outside)
}

pub(super) fn begin_resize(
    ctx: &mut Context<AppRoot>,
    id: PaneId,
    corner: ResizeCorner,
    x: u16,
    y: u16,
    modified: bool,
) -> Update {
    crate::ops::resize_move::begin_resize(ctx, id, corner, x, y, modified)
}

pub(super) fn resize_pane(
    ctx: &mut Context<AppRoot>,
    id: PaneId,
    corner: ResizeCorner,
    from_x: u16,
    from_y: u16,
    x: f32,
    y: f32,
) -> Update {
    crate::ops::resize_move::resize_pane(ctx, id, corner, (from_x, from_y), (x, y))
}

pub(super) fn end_resize(ctx: &mut Context<AppRoot>, id: PaneId) -> Update {
    crate::ops::session::flush_live_layout_gesture(ctx);
    if let Some(session) = ctx.state.resizing_pane.take_if(|session| session.id == id) {
        if session.place_rest != FloatRect::default() {
            ctx.restart_transition_from(
                crate::view::animation::spatial_settle_key(id),
                session.place_rest,
                FloatRect::default(),
                crate::view::animation::FLOAT_SETTLE,
            );
        }
        // The tile may have grown past the edge of the screen.
        crate::ops::spatial::glide_to_reveal(ctx, id);
        if let Some(pane) = crate::ops::focus::active_pane_mut(&mut ctx.state, id)
            && pane.floating
        {
            pane.floating_rect = FloatRect {
                x: pane.floating_rect.x.round(),
                y: pane.floating_rect.y.round(),
                w: pane.floating_rect.w.round().max(1.0),
                h: pane.floating_rect.h.round().max(1.0),
            };
        }
        crate::ops::welcome::note_power_resize(ctx);
    }
    Update::full()
}

pub(super) fn begin_resize_split(
    ctx: &mut Context<AppRoot>,
    id: PaneId,
    horizontal_split: bool,
    x: u16,
    y: u16,
) -> Update {
    crate::ops::resize_move::begin_resize_split_drag(ctx, id, horizontal_split, x, y)
}

/// One move of a split or junction drag. The drag's begin message fixed which boundaries it moves;
/// the move only says where the pointer is now.
pub(super) fn resize_split(
    ctx: &mut Context<AppRoot>,
    from_x: u16,
    from_y: u16,
    x: f32,
    y: f32,
) -> Update {
    crate::ops::resize_move::continue_split_drag(ctx, from_x, from_y, x, y)
}

pub(super) fn begin_resize_split_junction(
    ctx: &mut Context<AppRoot>,
    horizontal_panes: Vec<PaneId>,
    vertical_panes: Vec<PaneId>,
    x: u16,
    y: u16,
) -> Update {
    crate::ops::resize_move::begin_resize_split_junction_drag(
        ctx,
        horizontal_panes,
        vertical_panes,
        x,
        y,
    )
}

pub(super) fn end_resize_split(ctx: &mut Context<AppRoot>) -> Update {
    crate::ops::session::flush_live_layout_gesture(ctx);
    if ctx.state.split_drag.take().is_some() {
        crate::ops::welcome::note_rearrange(ctx, crate::state::TutorialInputKind::Mouse);
        crate::ops::welcome::note_power_resize(ctx);
    }
    Update::full()
}

pub(super) fn begin_scratch_resize(ctx: &mut Context<AppRoot>, _from_y: u16) -> Update {
    crate::scratchpad::begin_resize(ctx)
}

pub(super) fn scratch_resize(ctx: &mut Context<AppRoot>, from_y: u16, y: u16) -> Update {
    crate::scratchpad::resize(ctx, from_y, y)
}

pub(super) fn end_scratch_resize(ctx: &mut Context<AppRoot>) -> Update {
    crate::scratchpad::end_resize(ctx)
}

pub(super) fn finish_open(
    ctx: &mut Context<AppRoot>,
    epoch: u64,
    id: PaneId,
    generation: u64,
) -> Update {
    if epoch != crate::pane::lifecycle::lifecycle_epoch(&ctx.state, id) {
        return Update::none();
    }
    let opened = match find_pane_mut(&mut ctx.state, id) {
        Some(pane) if pane.pty_generation != generation => return Update::none(),
        // Only the timer that ends the opening counts. A pane whose transition was armed again
        // (a session coming back from the background) can hear a second one.
        Some(pane) if !pane.closing => std::mem::replace(&mut pane.opening, false),
        _ => false,
    };
    if opened {
        // Re-arm through `begin_pane_event`, not a bare assignment: a close in the gap since the
        // spawn would otherwise leave the neighbours moving on the close clock.
        ctx.state.begin_pane_event(GeometryAnimation::Spawn);
    }
    Update::full()
}

pub(super) fn activate_pane(
    ctx: &mut Context<AppRoot>,
    epoch: u64,
    id: PaneId,
    generation: u64,
) -> Update {
    if epoch != crate::pane::lifecycle::lifecycle_epoch(&ctx.state, id) {
        return Update::none();
    }
    let focused = ctx.state.focused_pane() == Some(id)
        || (id == crate::pane::id::POPUP_PANE_ID && ctx.state.popup.is_some());
    if let Some(pane) = find_pane_mut(&mut ctx.state, id) {
        if pane.pty_generation != generation {
            return Update::none();
        }
        // Already activated: a repeated timer must not pull focus back from wherever it went since.
        if pane.terminal_active && pane.opening_animation.is_none() {
            return Update::none();
        }
        if !pane.closing {
            pane.terminal_active = true;
            pane.opening_animation = None;
            if focused {
                request_pane_focus(ctx, id);
            }
        }
    }
    Update::full()
}

pub(super) fn copy_feedback_expired(
    ctx: &mut Context<AppRoot>,
    attachment: u64,
    id: PaneId,
    epoch: u64,
) -> Update {
    crate::input::copy_mode::expire_copy_feedback(ctx, attachment, id, epoch)
}

pub(super) fn pane_input(
    ctx: &mut Context<AppRoot>,
    id: PaneId,
    input: TerminalInputEvent,
) -> Update {
    handle_pane_input(ctx, id, input)
}

pub(super) fn pane_key(ctx: &mut Context<AppRoot>, id: PaneId, key: KeyEvent) -> Update {
    if !key.is_dispatched() {
        if ctx.state.shift_move_repeat {
            if key.kind == tui_lipan::KeyEventKind::Repeat
                && let Some(direction) = crate::input::routing::shift_move_repeat_direction(key)
            {
                crate::ops::resize_move::swap_focused_in_direction(ctx, direction);
                crate::ops::welcome::note_rearrange(ctx, crate::state::TutorialInputKind::Keyboard);
                crate::ops::focus::request_current_pane_focus(ctx);
                return Update::full();
            }
            return Update::none();
        }
        let release = key.kind == tui_lipan::KeyEventKind::Release;
        if release || (ctx.state.mode == crate::state::Mode::Normal && !ctx.command_chord_pending())
        {
            return crate::pane::pty_events::forward_key_to_pane(ctx, id, key);
        }
        return Update::none();
    }
    if logical_focus_pending_activation(&ctx.state).is_none_or(|pending| pending == id) {
        focus(&mut ctx.state, id);
    }
    // Held here as well as in the PTY funnel: a key the app consumes as an action never reaches a
    // PTY, and typing at a pane is presence whether or not the keystroke ends up as pane input.
    acknowledge_pane_input(&mut ctx.state, id);
    let (_handled, update) = handle_key_routing(ctx, key, Some(id));
    update
}

pub(super) fn pane_link_activate(
    ctx: &mut Context<AppRoot>,
    id: PaneId,
    kind: TerminalLinkKind,
    link: std::sync::Arc<str>,
) -> Update {
    crate::ops::links::activate(ctx, id, kind, &link)
}

pub(super) fn pane_link_hover(
    ctx: &mut Context<AppRoot>,
    id: PaneId,
    link: Option<(TerminalLinkKind, std::sync::Arc<str>)>,
) -> Update {
    crate::ops::links::hover(ctx, id, link)
}

pub(super) fn forward_prefix(ctx: &mut Context<AppRoot>, key: KeyEvent) -> Update {
    let Some(id) = ctx.state.focused_pane() else {
        return Update::none();
    };
    crate::pane::pty_events::forward_key_to_pane(ctx, id, key)
}

pub(super) fn pane_mouse(
    ctx: &mut Context<AppRoot>,
    id: PaneId,
    event: ForwardedMouseEvent,
) -> Update {
    handle_pane_mouse(ctx, id, event)
}

pub(super) fn pane_resize(ctx: &mut Context<AppRoot>, id: PaneId, cols: u16, rows: u16) -> Update {
    // A pane shrinking into the picture of it a drag carries keeps its program's size.
    if ctx.state.drag_and_drop.is_away(id) || crate::ops::spatial::is_preview(&ctx.state, id) {
        return Update::none();
    }
    // The terminal also reports its viewport when mounted, after losing its widget selection.
    if let Some(pane) = find_pane_mut(&mut ctx.state, id) {
        pane.mouse_selection = None;
    }
    if id == crate::pane::id::POPUP_PANE_ID
        && let Some(update) = crate::ops::popup::report_viewport(&mut ctx.state, cols, rows)
    {
        return update;
    }
    // A spatial tile can be clipped or flying back from an overview. Its place
    // determines the grid even before the geometry transition settles.
    let workspace = ctx.state.active_workspace_ref();
    let (cols, rows) = if workspace.layout_kind == crate::layout::model::LayoutKind::Spatial
        && let Some(place) = workspace
            .panes
            .iter()
            .find(|p| p.id == id && !p.fullscreen && !p.floating)
            .and_then(|p| p.place)
    {
        crate::layout::shared::SharedPaneGeometry::from_config(ctx.state.pane_config_for(id))
            .spatial_grid(place)
    } else {
        (cols, rows)
    };
    handle_pane_resize(ctx, id, cols, rows)
}

pub(super) fn pane_scroll(ctx: &mut Context<AppRoot>, id: PaneId, offset: usize) -> Update {
    handle_pane_scroll(ctx, id, offset)
}

pub(super) fn control_request(
    ctx: &mut Context<AppRoot>,
    envelope: control::ControlEnvelope,
) -> Update {
    crate::ops::control::handle_control_request(ctx, envelope)
}

/// One shared, self-cancelling pulse chain for visible pane frames and inactive marked tabs.
pub(crate) fn arm_alert_pulse(ctx: &mut Context<AppRoot>) {
    if ctx.state.alert_pulse_armed || !alert_pulse_should_run(&ctx.state) {
        return;
    }
    let Some(link) = ctx.state.command_link.clone() else {
        return;
    };
    let half = crate::layout::anim::alert_pulse_half_period(ctx.state.config.animations);
    ctx.state.alert_pulse_armed = true;
    ctx.state.alert_pulse_armed_at = ctx.elapsed();
    ctx.state.alert_pulse_half = half;
    ctx.state.alert_pulse_turns = 0;
    link.send_after(half, crate::Msg::AlertPulseTick);
}

pub(super) fn alert_pulse_tick(ctx: &mut Context<AppRoot>) -> Update {
    if !alert_pulse_should_run(&ctx.state) {
        // Disarming drops every pulse back to its peak, so the view has to let them go.
        let was_armed = ctx.state.alert_pulse_armed;
        ctx.state.alert_pulse_armed = false;
        ctx.state.alert_pulse_calm_phase = false;
        ctx.state.alert_pulse_turns = 0;
        return if was_armed {
            Update::full()
        } else {
            Update::none()
        };
    }
    let now = ctx.elapsed();
    let half = crate::layout::anim::alert_pulse_half_period(ctx.state.config.animations);
    let was_off = ctx.state.alert_pulse_calm_phase;
    let delay = turn_alert_pulse(&mut ctx.state, now, half);
    let command = schedule_alert_pulse_tick(ctx.link(), delay);
    // Borders, content tints and tabs breathe on registry pulses the renderer resolves by the
    // clock, so a turn changes nothing they draw. Only a recording dot's blink lives in the view.
    if ctx.state.alert_pulse_calm_phase != was_off && visible_recording_dot(&ctx.state) {
        Update::full_with_command(command)
    } else {
        Update::command_only(command)
    }
}

/// Bring the chain's phase to where the clock says it is at `now`, and return how long until its
/// next turn falls due.
///
/// The phase is a function of `now - alert_pulse_armed_at` alone. A tick handled late does not
/// push the next one later, which is what keeps the recording dot's blink in step with the
/// registry pulses on the same anchor. A stall of several half periods lands on the phase the clock
/// has reached in one step rather than working through the turns it missed, and a tick that fires
/// a hair early turns nothing and just waits out the remainder.
///
/// A new half period (the animation speed changed) re-anchors the beat so the turns already taken
/// keep their count, and the phase carries on from where it is rather than jumping.
fn turn_alert_pulse(
    state: &mut State,
    now: std::time::Duration,
    half: std::time::Duration,
) -> std::time::Duration {
    let half = half.max(std::time::Duration::from_millis(1));
    if half != state.alert_pulse_half {
        state.alert_pulse_armed_at = now.saturating_sub(half * state.alert_pulse_turns);
        state.alert_pulse_half = half;
    }
    let since = now.saturating_sub(state.alert_pulse_armed_at);
    let due = u32::try_from(since.as_nanos() / half.as_nanos()).unwrap_or(u32::MAX);
    if due > state.alert_pulse_turns {
        state.alert_pulse_turns = due;
        // The calm rate turns every other beat, which keeps it in a fixed ratio to the urgent one.
        state.alert_pulse_calm_phase = (due / 2) % 2 == 1;
    }
    let next = state.alert_pulse_armed_at + half * state.alert_pulse_turns.saturating_add(1);
    next.saturating_sub(now)
}

fn alert_pulse_should_run(state: &State) -> bool {
    let animations = state.config.animations;
    if !animations.enabled || !animations.focus_chrome {
        return false;
    }
    (state.config.pane.alert_border == AlertMode::Pulse && visible_pane_alert_can_pulse(state))
        || visible_link_hover_can_pulse(state)
        || (state.config.workbar.alert.mode == AlertMode::Pulse
            && inactive_tab_marker_can_pulse(state))
        || visible_recording_dot(state)
}

/// A recording dot on screen, which blinks: in a recorded pane's own chrome on the workspace in
/// view, in the chrome of a fullscreen pane covering a recording, on a workspace tab, or in the
/// chip of a UI recording itself.
fn visible_recording_dot(state: &State) -> bool {
    if crate::ops::ui_recording::shows_indicator(state) {
        return true;
    }
    let workspace = state.active_workspace_ref();
    let pane_config = state.active_pane_config();
    let chrome = crate::view::pane_chrome_shows_recording(&pane_config);
    // A fullscreen pane covers everything else, the workbar included, so only its chrome shows.
    if let Some(cover) = crate::view::fullscreen_pane(workspace) {
        return chrome
            && ((cover.terminal.recording && !cover.closing)
                || crate::view::covers_a_recording(state, cover));
    }
    let in_chrome = chrome
        && workspace
            .panes
            .iter()
            .any(|pane| pane.terminal.recording && !pane.closing);
    let on_a_tab = workbar_shows_workspace_tabs(state)
        && (0..state.current().workspaces.len())
            .any(|index| crate::view::workspace_tab_shows_recording(state, index));
    in_chrome || on_a_tab
}

/// Whether the workbar is on screen with a `Workspaces` segment, so a tab marker has a tab to sit on.
fn workbar_shows_workspace_tabs(state: &State) -> bool {
    state.config.pane.show_workbar
        && state
            .config
            .workbar
            .all_items()
            .any(|item| matches!(item.segment, crate::config::WorkbarSegment::Workspaces))
}

fn visible_link_hover_can_pulse(state: &State) -> bool {
    let Some(target) = state.hovered_link_target() else {
        return false;
    };
    let visible = state
        .active_workspace_ref()
        .panes
        .iter()
        .any(|pane| pane.id == target && !pane.closing);
    if !visible {
        return false;
    }
    let color = crate::view::LINK_HOVER_COLOR;
    let frames = state.active_pane_config().border_mode.draws_frames();
    (frames && crate::ops::theme::pane_frame_alert_can_pulse(&state.theme, color))
        || crate::view::pane_content_alert_can_tint(&state.theme, color)
}

fn visible_pane_alert_can_pulse(state: &State) -> bool {
    let workspace = state.active_workspace_ref();
    let focused = workspace.focused_pane.or(state.current().focused_pane);
    let config = &state.active_pane_config();
    let frames = config.border_mode.draws_frames() && config.alert_paint.paints_border();
    let titles =
        config.show_titles && config.titlebar.fills_strip() && config.alert_paint.paints_border();
    if !frames && !titles && !config.alert_paint.paints_content() {
        return false;
    }
    workspace.panes.iter().any(|pane| {
        let focused = focused == Some(pane.id);
        crate::view::pane_alert(pane, focused, config, &state.agent_attention)
            .filter(|(alert, _)| crate::view::pane_alert_breathes(*alert, pane, focused))
            .is_some_and(|(_, color)| {
                if config.alert_paint.paints_content()
                    && crate::view::pane_content_alert_can_tint(&state.theme, color)
                {
                    return true;
                }
                if !crate::ops::theme::pane_frame_alert_can_pulse(&state.theme, color) {
                    return false;
                }
                frames
                    || (titles && !focused && {
                        let (_, peak, trough) =
                            crate::ops::theme::pane_title_colors(&state.theme, false, Some(color));
                        peak != trough
                    })
            })
    })
}

fn inactive_tab_marker_can_pulse(state: &State) -> bool {
    if !workbar_shows_workspace_tabs(state) || !crate::view::has_inactive_marked_workspace(state) {
        return false;
    }
    state
        .current()
        .workspaces
        .iter()
        .enumerate()
        .filter(|(index, _)| *index != state.current().active_workspace)
        .filter_map(|(_, workspace)| {
            crate::view::workspace_marker(
                workspace,
                &state.config.workbar.alert,
                &state.agent_attention,
            )
        })
        .map(|marker| crate::view::workspace_marker_color(marker, &state.config.pane.alert_colors))
        .any(|color| {
            crate::ops::theme::tab_alert_can_pulse(
                &state.theme,
                color,
                state.config.workbar.alert.paint,
            )
        })
}

fn logical_focus_pending_activation(state: &State) -> Option<PaneId> {
    let id = state.focused_pane()?;
    let workspace = state.active_workspace_ref();
    workspace
        .panes
        .iter()
        .any(|pane| pane.id == id && !pane.terminal_active && !pane.closing)
        .then_some(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::pane::chrome::PaneBorderMode;
    use crate::state::{Pane, PaneAlertPaint};
    use tui_lipan::{Color, Style};

    fn blocked_pane(id: PaneId) -> Pane {
        let mut pane = Pane::new(
            id,
            100,
            FloatRect {
                x: 0.0,
                y: 0.0,
                w: 80.0,
                h: 24.0,
            },
        );
        pane.terminal.reported_status = Some(crate::session::protocol::PaneStatus {
            value: "blocked".into(),
            reason: None,
            set_at: 0,
        });
        pane
    }

    fn follow_pane_geometry(state: &mut State, config: crate::config::PaneConfig) {
        let mut layout = crate::layout::shared::shared_layout_from_state(state, (80, 24));
        layout.pane_geometry = crate::layout::shared::SharedPaneGeometry::from_config(config);
        let mut shared = crate::state::SharedSessionState::new(1);
        shared.controller = Some(2);
        shared.canonical_canvas = Some((80, 24));
        shared.last_committed_layout = Some(layout);
        state.current_mut().shared = Some(shared);
    }

    #[test]
    fn follower_border_pulse_uses_controller_frames_and_local_alert_preferences() {
        let mut state = State::new(Config::default(), Theme::default());
        state.config.pane.border_mode = PaneBorderMode::None;
        state.config.pane.show_titles = false;
        state.config.pane.alert_paint = PaneAlertPaint::Border;
        state.config.pane.alert_border = AlertMode::Pulse;
        state.current_mut().workspaces[0]
            .panes
            .push(blocked_pane(2));
        assert!(!alert_pulse_should_run(&state));

        let mut controller = Config::default().pane;
        controller.border_mode = PaneBorderMode::Separate;
        controller.alert_border = AlertMode::Off;
        follow_pane_geometry(&mut state, controller);
        assert!(alert_pulse_should_run(&state));
        state.config.pane.alert_border = AlertMode::Off;
        assert!(!alert_pulse_should_run(&state));
        state.config.pane.alert_border = AlertMode::Pulse;
        controller.border_mode = PaneBorderMode::None;
        follow_pane_geometry(&mut state, controller);
        assert!(
            alert_pulse_should_run(&state),
            "a borderless Bar still breathes"
        );
        controller.show_titles = false;
        follow_pane_geometry(&mut state, controller);
        assert!(!alert_pulse_should_run(&state));
    }

    #[test]
    fn follower_scratch_alert_pulse_uses_only_visible_local_chrome() {
        for (local_border, controller_border, should_pulse) in [
            (PaneBorderMode::Separate, PaneBorderMode::None, true),
            (PaneBorderMode::Separate, PaneBorderMode::Separate, true),
            (PaneBorderMode::None, PaneBorderMode::Separate, false),
        ] {
            let mut state = State::new(Config::default(), Theme::default());
            state.config.pane.border_mode = local_border;
            state.config.pane.show_titles = false;
            state.config.pane.alert_paint = PaneAlertPaint::Border;
            state.config.pane.alert_border = AlertMode::Pulse;
            state.config.workbar.alert.mode = AlertMode::Off;
            let mut controller = Config::default().pane;
            controller.border_mode = controller_border;
            follow_pane_geometry(&mut state, controller);
            state.scratch.panes.push(blocked_pane(99));
            assert!(!visible_pane_alert_can_pulse(&state));
            assert!(!alert_pulse_should_run(&state));

            state.scratch_visible = true;
            assert_eq!(visible_pane_alert_can_pulse(&state), should_pulse);
            assert_eq!(alert_pulse_should_run(&state), should_pulse);

            state.scratch.panes.clear();
            state.current_mut().workspaces[0]
                .panes
                .push(blocked_pane(2));
            assert!(
                !visible_pane_alert_can_pulse(&state),
                "the shared alert is behind scratch"
            );
            assert!(!alert_pulse_should_run(&state));
        }
    }

    #[test]
    fn follower_recording_dot_and_tab_use_controller_chrome() {
        let mut state = State::new(Config::default(), Theme::default());
        state.config.pane.show_titles = true;
        state.config.pane.border_mode = PaneBorderMode::Separate;
        state.config.pane.show_workbar = false;
        state.current_mut().workspaces[0].panes[0]
            .terminal
            .recording = true;
        let mut controller = Config::default().pane;
        controller.show_titles = false;
        controller.border_mode = PaneBorderMode::None;
        follow_pane_geometry(&mut state, controller);
        assert!(!visible_recording_dot(&state));
        assert!(crate::view::workspace_tab_shows_recording(&state, 0));

        controller.show_titles = true;
        state.config.pane.show_titles = false;
        state.config.pane.border_mode = PaneBorderMode::None;
        follow_pane_geometry(&mut state, controller);
        assert!(visible_recording_dot(&state));
        assert!(!crate::view::workspace_tab_shows_recording(&state, 0));

        controller.show_titles = false;
        follow_pane_geometry(&mut state, controller);
        state.config.pane.show_titles = true;
        state.scratch_visible = true;
        let mut scratch = blocked_pane(99);
        scratch.terminal.reported_status = None;
        scratch.terminal.recording = true;
        state.scratch.panes.push(scratch);
        assert!(visible_recording_dot(&state), "scratch chrome stays local");
    }

    #[test]
    fn default_pulse_sleeps_without_alerts_and_arms_for_visible_frame_alerts() {
        let mut state = State::new(Config::default(), Theme::default());
        assert!(!alert_pulse_should_run(&state));
        state.current_mut().workspaces[0]
            .panes
            .push(blocked_pane(2));
        assert!(alert_pulse_should_run(&state));

        // Dividers stay static, but a filled title can still breathe without a frame.
        state.config.pane.border_mode = PaneBorderMode::Dividers;
        assert!(alert_pulse_should_run(&state));
        state.config.pane.alert_paint = PaneAlertPaint::Border;
        assert!(alert_pulse_should_run(&state));
        state.config.pane.titlebar = crate::pane::chrome::PaneTitlebarMode::Inset;
        assert!(!alert_pulse_should_run(&state));
        state.config.pane.border_mode = PaneBorderMode::Separate;
        state.config.animations.focus_chrome = false;
        assert!(!alert_pulse_should_run(&state));
    }

    #[test]
    fn workbar_pulse_can_arm_for_a_background_marker_when_borders_are_off() {
        let mut state = State::new(Config::default(), Theme::default());
        state.config.pane.alert_border = AlertMode::Off;
        state.config.workbar.alert.mode = AlertMode::Pulse;
        let mut pane = blocked_pane(2);
        pane.terminal.reported_status = None;
        pane.terminal.finished_unseen = true;
        state.current_mut().workspaces[1].panes.push(pane);
        assert!(alert_pulse_should_run(&state));

        // `static` keeps the marker and its color but stops the tick; `off` removes the marker
        // outright. Neither may leave a pulse chain running.
        state.config.workbar.alert.mode = AlertMode::Static;
        assert!(!alert_pulse_should_run(&state));
        state.config.workbar.alert.mode = AlertMode::Off;
        assert!(!alert_pulse_should_run(&state));
        state.config.workbar.alert.mode = AlertMode::Pulse;

        state.config.pane.show_workbar = false;
        assert!(!alert_pulse_should_run(&state));
        state.config.pane.show_workbar = true;
        state.config.workbar.left.clear();
        state.config.workbar.center.clear();
        state.config.workbar.right.clear();
        assert!(!alert_pulse_should_run(&state));

        state.config.pane.alert_border = AlertMode::Pulse;
        state.current_mut().workspaces[0].panes.push({
            let mut pane = blocked_pane(3);
            pane.terminal.reported_status = None;
            pane.terminal.finished_unseen = true;
            pane
        });
        assert!(
            alert_pulse_should_run(&state),
            "a visible pane pulse is independent of hidden/absent workspace tabs"
        );

        state.current_mut().workspaces[1].panes.clear();
        state.current_mut().workspaces[0].panes[0]
            .terminal
            .finished_unseen = true;
        state.config.pane.alert_border = AlertMode::Off;
        assert!(!alert_pulse_should_run(&state));
    }

    #[test]
    fn a_recording_in_view_runs_the_pulse_only_while_its_dot_can_blink() {
        let mut state = State::new(Config::default(), Theme::default());
        let mut pane = blocked_pane(2);
        pane.terminal.reported_status = None;
        pane.terminal.recording = true;
        state.current_mut().workspaces[0].panes.push(pane);
        assert!(alert_pulse_should_run(&state));

        state.config.animations.enabled = false;
        assert!(!alert_pulse_should_run(&state), "motion off holds the dot");
        state.config.animations.enabled = true;
        state.config.animations.focus_chrome = false;
        assert!(!alert_pulse_should_run(&state));
        state.config.animations.focus_chrome = true;

        state.config.pane.show_titles = false;
        assert!(alert_pulse_should_run(&state), "the corner dot blinks too");
        state.config.pane.border_mode = PaneBorderMode::Dividers;
        assert!(alert_pulse_should_run(&state), "the tab's dot blinks");
        state.config.workbar.left.clear();
        state.config.workbar.center.clear();
        state.config.workbar.right.clear();
        assert!(
            !alert_pulse_should_run(&state),
            "a workbar without workspace tabs has no dot to blink"
        );
        state.config.workbar = Config::default().workbar;
        state.config.pane.show_titles = true;

        // A fullscreen pane covers the recorded one and the workbar, so its chrome carries the dot.
        let mut cover = blocked_pane(3);
        cover.terminal.reported_status = None;
        cover.fullscreen = true;
        state.current_mut().workspaces[0].panes.push(cover);
        assert!(alert_pulse_should_run(&state), "the cover's dot blinks");
        state.config.pane.show_titles = false;
        state.config.pane.border_mode = PaneBorderMode::Dividers;
        assert!(
            !alert_pulse_should_run(&state),
            "the tab's dot sits under the fullscreen pane"
        );
        state.config.pane = Config::default().pane;
        state.current_mut().workspaces[0].panes.pop();

        let pane = state.current_mut().workspaces[0].panes.pop().unwrap();
        state.current_mut().workspaces[1].panes.push(pane);
        assert!(
            alert_pulse_should_run(&state),
            "another workspace's tab blinks"
        );
        state.config.pane.show_workbar = false;
        assert!(
            !alert_pulse_should_run(&state),
            "no workbar, no tab to blink"
        );
    }

    fn ms(ms: u64) -> std::time::Duration {
        std::time::Duration::from_millis(ms)
    }

    /// A chain armed at `armed_at` on a 100 ms beat, before its first turn.
    fn armed_chain(armed_at: std::time::Duration) -> State {
        let mut state = State::new(Config::default(), Theme::default());
        state.alert_pulse_armed = true;
        state.alert_pulse_armed_at = armed_at;
        state.alert_pulse_half = ms(100);
        state
    }

    /// Each tick handled late still leaves the next due on the original beat, so lateness never
    /// adds up: forty ticks each 10 ms late leave the phase exactly where the clock puts it.
    #[test]
    fn late_ticks_never_push_the_beat_later() {
        let mut state = armed_chain(ms(1_000));
        let mut now = ms(1_000);
        let mut delay = ms(100);
        for turn in 1..=40u32 {
            now += delay + ms(10);
            delay = turn_alert_pulse(&mut state, now, ms(100));
            assert_eq!(state.alert_pulse_turns, turn);
            assert_eq!(
                delay,
                ms(90),
                "turn {turn}: the next is due on the beat, not after it"
            );
        }
        assert!(
            !state.alert_pulse_calm_phase,
            "20 calm turns in: an even one"
        );
    }

    /// A stall of several half periods lands on the phase the clock has reached in one step,
    /// instead of replaying the turns it missed one tick at a time.
    #[test]
    fn a_long_stall_lands_on_the_current_phase_in_one_turn() {
        let mut state = armed_chain(ms(1_000));
        assert_eq!(turn_alert_pulse(&mut state, ms(1_100), ms(100)), ms(100));
        assert_eq!(state.alert_pulse_turns, 1);

        // Stalled for 2.5 half periods past the next deadline.
        let delay = turn_alert_pulse(&mut state, ms(1_450), ms(100));
        assert_eq!(
            state.alert_pulse_turns, 4,
            "straight to the turn the clock is on"
        );
        assert!(!state.alert_pulse_calm_phase);
        assert_eq!(delay, ms(50), "and the next turn is back on the beat");
    }

    /// A tick that fires a hair before its deadline turns nothing and waits out the remainder.
    #[test]
    fn an_early_tick_waits_for_its_deadline() {
        let mut state = armed_chain(ms(1_000));
        assert_eq!(turn_alert_pulse(&mut state, ms(1_099), ms(100)), ms(1));
        assert_eq!(state.alert_pulse_turns, 0);
        turn_alert_pulse(&mut state, ms(1_100), ms(100));
        assert_eq!(state.alert_pulse_turns, 1);
    }

    /// A new animation speed re-anchors the beat at the turn it is on, so the phase carries on
    /// rather than jumping to wherever the new half period would put it from the old anchor.
    #[test]
    fn a_changed_half_period_carries_the_phase_on() {
        let mut state = armed_chain(ms(1_000));
        turn_alert_pulse(&mut state, ms(1_300), ms(100));
        assert_eq!(state.alert_pulse_turns, 3);
        let delay = turn_alert_pulse(&mut state, ms(1_300), ms(400));
        assert_eq!(state.alert_pulse_turns, 3, "no turn is taken or lost");
        assert_eq!(state.alert_pulse_armed_at, ms(100));
        assert_eq!(delay, ms(400), "the next turn is one new half period away");
    }

    #[test]
    fn the_pulse_chain_stops_once_the_last_recording_ends() {
        // Renders the whole app, a view tree deeper than the default test stack holds.
        crate::test_support::on_large_stack(
            the_pulse_chain_stops_once_the_last_recording_ends_body,
        );
    }

    fn the_pulse_chain_stops_once_the_last_recording_ends_body() {
        let mut backend = tui_lipan::TestBackend::new(AppRoot::default());
        let id = {
            let state = backend.state_mut();
            state.config.animations.enabled = true;
            state.config.animations.focus_chrome = true;
            let id = state.focused_pane().expect("a pane");
            crate::pane::lifecycle::find_pane_mut(state, id)
                .unwrap()
                .terminal
                .recording = true;
            state.alert_pulse_armed = true;
            state.alert_pulse_half =
                crate::layout::anim::alert_pulse_half_period(state.config.animations);
            id
        };
        let half = backend.state().alert_pulse_half;
        // Two turns: the phase follows the clock, so each tick needs its half period to pass.
        for _ in 0..2 {
            backend.advance(half);
            backend.dispatch(crate::Msg::AlertPulseTick).unwrap();
        }
        assert!(backend.state().alert_pulse_armed);
        assert!(backend.state().alert_pulse_calm_phase);

        crate::pane::lifecycle::find_pane_mut(backend.state_mut(), id)
            .unwrap()
            .terminal
            .recording = false;
        backend.dispatch(crate::Msg::AlertPulseTick).unwrap();
        let state = backend.state();
        assert!(!state.alert_pulse_armed);
        assert!(!state.alert_pulse_calm_phase);
    }

    #[test]
    fn finish_open_keeps_its_snapshot_until_activation() {
        // Renders the whole app, a view tree deeper than the default test stack holds.
        crate::test_support::on_large_stack(finish_open_keeps_its_snapshot_until_activation_body);
    }

    fn finish_open_keeps_its_snapshot_until_activation_body() {
        let mut backend = tui_lipan::TestBackend::new(AppRoot::default());
        let (id, generation, original) = {
            let state = backend.state_mut();
            let id = state.focused_pane().expect("fresh pane focus");
            state.config.animations.pane_open_style =
                crate::layout::anim::PaneAnimationStyle::Scale;
            state.config.animations.pane_close_style =
                crate::layout::anim::PaneAnimationStyle::Scale;
            state.config.animations.geometry_duration = std::time::Duration::from_millis(300);
            let animations = state.config.animations;
            let pane = crate::pane::lifecycle::find_pane_mut(state, id).expect("fresh pane");
            pane.opening = true;
            pane.begin_open_animation(animations);
            (
                id,
                pane.pty_generation,
                pane.opening_animation.expect("snapshot").spec,
            )
        };

        backend
            .dispatch(crate::Msg::FinishOpen(0, id, generation))
            .expect("finish open");
        {
            let state = backend.state_mut();
            state.config.animations.pane_open_style =
                crate::layout::anim::PaneAnimationStyle::Portal;
            state.config.animations.pane_close_style =
                crate::layout::anim::PaneAnimationStyle::Portal;
            state.config.animations.close_duration = std::time::Duration::from_millis(800);
            let pane = crate::pane::lifecycle::find_pane(state, id).expect("finished pane");
            assert!(!pane.opening);
            assert_eq!(
                crate::layout::anim::pane_animation_for_pane(state.config.animations, pane),
                original
            );
            assert!(crate::layout::anim::pane_opacity_animates(
                state.config.animations,
                pane
            ));
            // A newer pane event, which a repeated open timer must not overwrite.
            state.animation = crate::layout::anim::GeometryAnimation::Close;
        }
        backend
            .dispatch(crate::Msg::FinishOpen(0, id, generation))
            .expect("repeated open timer");
        assert_eq!(
            backend.state().animation,
            crate::layout::anim::GeometryAnimation::Close
        );

        backend
            .dispatch(crate::Msg::ActivatePane(0, id, generation))
            .expect("activate pane");
        let state = backend.state();
        let pane = crate::pane::lifecycle::find_pane(state, id).expect("activated pane");
        assert!(pane.opening_animation.is_none());
        assert_eq!(
            crate::layout::anim::pane_animation_for_pane(state.config.animations, pane).kind,
            crate::layout::anim::PaneAnimationStyle::Portal
        );

        // The user moves to the sidebar; the pane stays its workspace's focused pane.
        backend
            .dispatch(crate::Msg::RunAction(crate::input::Action::FocusSidebar))
            .expect("focus the sidebar");
        assert!(backend.state().sidebar.focused);
        backend
            .dispatch(crate::Msg::ActivatePane(0, id, generation))
            .expect("repeated activation timer");
        assert!(
            backend.state().sidebar.focused,
            "a repeated activation took focus back from the sidebar"
        );
    }

    #[test]
    fn pulse_surfaces_ignore_each_others_nonanimatable_roles() {
        let mut pane_state = State::new(Config::default(), Theme::default());
        pane_state.config.pane.alert_border = AlertMode::Pulse;
        pane_state.config.workbar.alert.mode = AlertMode::Pulse;
        let mut finished = blocked_pane(2);
        finished.terminal.reported_status = None;
        finished.terminal.finished_unseen = true;
        pane_state.current_mut().workspaces[0].panes.push(finished);
        pane_state.current_mut().workspaces[1]
            .panes
            .push(blocked_pane(3));
        pane_state.theme.status.error = Color::Red;
        assert!(alert_pulse_should_run(&pane_state));

        let mut tab_state = State::new(Config::default(), Theme::default());
        tab_state.config.pane.alert_border = AlertMode::Pulse;
        tab_state.config.workbar.alert.mode = AlertMode::Pulse;
        tab_state.current_mut().workspaces[0]
            .panes
            .push(blocked_pane(2));
        let mut finished = blocked_pane(3);
        finished.terminal.reported_status = None;
        finished.terminal.finished_unseen = true;
        tab_state.current_mut().workspaces[1].panes.push(finished);
        tab_state.theme.status.error = Color::Red;
        assert!(alert_pulse_should_run(&tab_state));
    }

    #[test]
    fn equal_or_palette_alert_endpoints_do_not_arm_a_pane_pulse() {
        let mut state = State::new(Config::default(), Theme::default());
        state.config.pane.alert_border = AlertMode::Pulse;
        state.config.pane.alert_paint = PaneAlertPaint::Border;
        state.current_mut().workspaces[0]
            .panes
            .push(blocked_pane(2));
        state.theme.surface.backdrop = Color::rgb(0, 0, 0);
        state.theme.border_active = Color::rgb(255, 255, 255);
        // The alert is just readable at peak. Blending toward the inactive border would
        // put the trough below the contrast threshold, so both endpoints stay at peak.
        state.theme.status.warning = Color::rgb(46, 46, 46);
        state.theme.border = Style::new().fg(state.theme.status.warning);
        assert!(!alert_pulse_should_run(&state));
        // A border with nowhere to fade still leaves a truecolor tint to breathe over the content.
        state.config.pane.alert_paint = PaneAlertPaint::Both;
        assert!(alert_pulse_should_run(&state));

        // A palette colour neither fades on the border nor tints the content.
        state.theme.border = Style::default();
        state.theme.status.error = Color::Red;
        state.theme.status.warning = Color::Yellow;
        assert!(!alert_pulse_should_run(&state));
    }
}
