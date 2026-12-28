use tui_lipan::prelude::*;
use tui_lipan::{FloatRect, TerminalColorPalette};

use crate::AppRoot;
use crate::layout::anim::GeometryAnimation;
use crate::layout::geometry::{close_rect, workspace_tile_bounds};
use crate::ops::focus::{request_current_pane_focus, request_pane_focus};
use crate::ops::theme::pane_frame_background;
use crate::pane::id::POPUP_PANE_ID;
use crate::pane::lifecycle::{
    PaneSpawnRequest, open_timers_command, pane_env, request_pane_spawn, session_spawn_cwd,
};
use crate::state::{Pane, PaneIdentity};

/// Runs in the session host's `command_shell`. Every shell for Unix reads it alike.
const PAIR_COMMAND: &str = "\"$ROZI_BIN\" pair";

pub(crate) fn popup_rect(bounds: FloatRect, top_gap: f32, width: f32, height: f32) -> FloatRect {
    let bounds = workspace_tile_bounds(bounds, top_gap);
    let width = width.clamp(0.2, 0.95);
    let height = height.clamp(0.2, 0.95);
    let w = (bounds.w * width).round().max(1.0);
    let h = (bounds.h * height).round().max(1.0);
    FloatRect {
        x: bounds.x + (bounds.w - w) / 2.0,
        y: bounds.y + (bounds.h - h) / 2.0,
        w,
        h,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn open(
    ctx: &mut Context<AppRoot>,
    command: String,
    cwd: Option<String>,
    width: Option<f32>,
    height: Option<f32>,
    title: Option<String>,
    keep_open: bool,
    env: Vec<(String, String)>,
) -> std::result::Result<Update, String> {
    if command.trim().is_empty() {
        return Err("popup command must not be empty".to_string());
    }
    let identity = PaneIdentity {
        launch: Some(crate::pane::launch::PaneLaunch::shell(command)),
        cwd,
        keep_open,
        env,
        custom_title: title,
        ..PaneIdentity::default()
    };
    open_with_identity(ctx, identity, width, height)
}

/// Shows the code that lets a phone in, on the machine the session runs on.
pub(crate) fn pair_phone(ctx: &mut Context<AppRoot>) -> Update {
    // Room for the code with its words beside it.
    const SIZE: (f32, f32) = (74.0, 24.0);
    let bounds = workspace_tile_bounds(
        ctx.state
            .canvas_bounds_from_terminal_viewport(ctx.viewport()),
        ctx.state.workspace_top_gap(),
    );
    let identity = PaneIdentity {
        // The server fills the variable in with its own path where this client's does not apply.
        launch: Some(crate::pane::launch::PaneLaunch::shell(
            PAIR_COMMAND.to_string(),
        )),
        custom_title: Some("Pair a phone".to_string()),
        ..PaneIdentity::default()
    };
    let share = |cells: f32, of: f32| Some(cells / of.max(1.0));
    open_with_identity(
        ctx,
        identity,
        share(SIZE.0, bounds.w),
        share(SIZE.1, bounds.h),
    )
    .unwrap_or_else(|error| {
        crate::pane::pty_events::notify_error(ctx, "Popup failed", error);
        Update::full()
    })
}

fn open_with_identity(
    ctx: &mut Context<AppRoot>,
    mut identity: PaneIdentity,
    width: Option<f32>,
    height: Option<f32>,
) -> std::result::Result<Update, String> {
    if ctx.state.popup_is_present() {
        return Err("a popup is already open".to_string());
    }
    // A popup runs where the user is looking unless the caller named a directory.
    identity.cwd = identity.cwd.or_else(|| session_spawn_cwd(&ctx.state));
    let rect = popup_rect(
        ctx.state
            .canvas_bounds_from_terminal_viewport(ctx.viewport()),
        ctx.state.workspace_top_gap(),
        width.unwrap_or(0.6),
        height.unwrap_or(0.6),
    );
    // Not the attachment's counter: that restarts in every session, and a stale timer of an
    // earlier session's popup would then match this one.
    let generation = ctx.state.next_local_pty_generation;
    ctx.state.next_local_pty_generation = generation.saturating_add(1);
    let mut pane = Pane::new_local(POPUP_PANE_ID, ctx.state.config.scrollback, rect);
    pane.pty_generation = generation;
    pane.identity = identity;
    pane.terminal.bind_server_backend(POPUP_PANE_ID, generation);
    let palette = TerminalColorPalette::from_theme(
        &ctx.state.theme,
        pane_frame_background(
            &ctx.state.theme,
            true,
            ctx.state.config.pane.highlight_focused_background,
        ),
    );
    pane.terminal.set_palette(palette);
    pane.opening = true;
    pane.begin_open_animation(ctx.state.config.animations);
    let env = pane_env(
        ctx.state.control_socket_path.as_deref(),
        &pane,
        &ctx.state.current().client_site(),
        &ctx.state.config.environment.forward,
    );
    let identity = pane.identity.clone();
    let (cols, rows) = (pane.terminal.cols, pane.terminal.rows);
    ctx.state.popup_return_focus = ctx.state.focused_pane();
    ctx.state.popup = Some(pane);
    ctx.state.begin_pane_event(GeometryAnimation::Spawn);
    let open_delay = crate::layout::anim::open_delay(ctx.state.config.animations);
    let activate_delay = crate::layout::anim::activation_delay(ctx.state.config.animations);
    request_pane_spawn(
        &mut ctx.state,
        PaneSpawnRequest {
            pane_id: POPUP_PANE_ID,
            local: true,
            generation,
            identity,
            cols,
            rows,
            env,
            palette,
        },
    );
    Ok(Update::full_with_command(open_timers_command(
        ctx.link(),
        crate::pane::lifecycle::LOCAL_PANE_EPOCH,
        POPUP_PANE_ID,
        generation,
        open_delay,
        activate_delay,
    )))
}

pub(crate) fn close(ctx: &mut Context<AppRoot>) -> Update {
    let animations = ctx.state.config.animations;
    let frame_rate = ctx.state.runtime_frame_rate();
    let client = ctx.state.current().session_client.clone();
    let Some(pane) = ctx.state.popup.as_mut().filter(|pane| !pane.closing) else {
        return Update::none();
    };
    let generation = pane.pty_generation;
    if let Some(client) = client {
        client.kill(POPUP_PANE_ID, generation, true);
    }
    pane.opening = false;
    pane.opening_animation = None;
    // Stay described so the popup scales out the way it scaled in; `prune_closed_pane` drops it.
    pane.closing = true;
    pane.begin_close_animation(animations);
    pane.terminal.kill();
    let timeout = crate::layout::anim::retained_pane_timeout_for_pane(animations, pane, frame_rate);
    ctx.state
        .begin_pane_event(crate::layout::anim::GeometryAnimation::Close);
    restore_focus(ctx);
    Update::full_with_command(crate::pane::lifecycle::prune_closed_command(
        ctx.link(),
        crate::pane::lifecycle::LOCAL_PANE_EPOCH,
        POPUP_PANE_ID,
        generation,
        timeout,
    ))
}

pub(crate) fn handle_exit(ctx: &mut Context<AppRoot>) -> Update {
    if let Some(pane) = ctx.state.popup.as_mut()
        && pane.identity.keep_open
    {
        // An exit can beat the debounced resize to the server. A completed popup has no PTY
        // left to resize, but its client-owned screen still has to fill the viewport.
        if let Some((cols, rows)) = pane.popup_viewport {
            pane.terminal.apply_server_resize(cols, rows);
        }
        return Update::full();
    }

    close(ctx)
}

pub(crate) fn report_viewport(
    state: &mut crate::state::State,
    cols: u16,
    rows: u16,
) -> Option<Update> {
    let popup = state.popup.as_mut()?;
    if popup.closing {
        return Some(Update::none());
    }
    popup.popup_viewport = Some((cols, rows));
    if matches!(popup.terminal.status, ManagedTerminalStatus::Exited(_)) {
        return Some(if popup.terminal.apply_server_resize(cols, rows) {
            Update::full()
        } else {
            Update::none()
        });
    }
    None
}

pub(crate) fn dismisses_completed(key: KeyEvent) -> bool {
    key.is(KeyCode::Enter) || key.is(KeyCode::Esc) || key.is(KeyCode::Char(' '))
}

/// Tear down an open popup before detaching or leaving the session. The popup pane is
/// client-local, so nothing else would ever kill its server-side PTY, and its reserved id must
/// not linger in the server pane map across a reattach.
pub(crate) fn kill_if_open(ctx: &mut Context<AppRoot>) {
    if let Some(pane) = ctx.state.popup.take() {
        ctx.state.popup_return_focus = None;
        if let Some(client) = ctx.state.current().session_client.clone() {
            client.kill(POPUP_PANE_ID, pane.pty_generation, true);
        }
    }
}

fn restore_focus(ctx: &mut Context<AppRoot>) -> Update {
    if let Some(previous) = ctx.state.popup_return_focus.take() {
        crate::ops::focus::focus_pane(&mut ctx.state, previous);
        request_pane_focus(ctx, previous);
    } else {
        request_current_pane_focus(ctx);
    }
    Update::full()
}

pub(crate) fn placement(ctx: &Context<AppRoot>) -> Option<(FloatRect, Element)> {
    let pane = ctx.state.popup.as_ref()?;
    // Portal and Scan reveal in place. Off has no collapsed geometry. The kind is the lifecycle
    // snapshot, so a pane_open_style reload does not resize a transition already running.
    let spec = crate::layout::anim::pane_animation_for_pane(ctx.state.config.animations, pane);
    let full_size = matches!(
        spec.kind,
        crate::layout::anim::PaneAnimationStyle::Portal
            | crate::layout::anim::PaneAnimationStyle::Scan
            | crate::layout::anim::PaneAnimationStyle::Particles
            | crate::layout::anim::PaneAnimationStyle::Off
    );
    let target = if (pane.opening || pane.closing) && !full_size {
        close_rect(pane.floating_rect)
    } else {
        pane.floating_rect
    };
    let pane_surface = crate::view::animation::desktop_effects(ctx);
    let key = || format!("rozi-pane-rect-{}", pane.id);
    let config = crate::view::animation::transition_config_for(ctx, pane, false, target);
    let rect = if pane_surface {
        target
    } else {
        ctx.transition(key(), target, config)
    };
    let element = crate::view::pane_element(
        ctx,
        pane,
        rect,
        Some(POPUP_PANE_ID),
        Some("P"),
        crate::view::PaneKind::Popup,
        crate::view::PaneMerge::default(),
        false,
        crate::view::animation::pane_fade(ctx, pane),
    );
    let motion = if spec.kind == crate::layout::anim::PaneAnimationStyle::Particles {
        crate::view::animation::pane_paint_motion(ctx, pane)
    } else {
        crate::layout::anim::PanePaintMotion::Fixed(1.0)
    };
    let (rect, element) = crate::view::pane_particles::particle_pane(
        element,
        rect,
        motion,
        pane.closing,
        u64::from(pane.id),
        "rozi-popup-presentation".into(),
        &ctx.state.theme,
        pane_surface,
        None,
    );
    let element = if pane_surface {
        crate::view::animation::pane_surface(
            element,
            key(),
            config,
            true,
            crate::view::animation::PaneSurfaceStyle::default(),
        )
    } else {
        element
    };
    Some((rect, element))
}

pub(crate) fn backdrop(ctx: &Context<AppRoot>) -> Option<(FloatRect, Element)> {
    ctx.state.popup.as_ref()?;
    let region: Element = MouseRegion::new()
        .capture_click(true)
        .on_mouse_down(ctx.link().callback(|_| crate::Msg::ClosePopup))
        .child(Text::new("").width(Length::Flex(1)).height(Length::Flex(1)))
        .into();
    Some((
        ctx.state
            .canvas_bounds_from_terminal_viewport(ctx.viewport()),
        region.key("rozi-popup-scrim"),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completed_popup_dismiss_keys_are_plain_enter_escape_and_space() {
        let key = |code, mods| KeyEvent::new(code, mods);
        assert!(dismisses_completed(key(KeyCode::Enter, KeyMods::NONE)));
        assert!(dismisses_completed(key(KeyCode::Esc, KeyMods::NONE)));
        assert!(dismisses_completed(key(KeyCode::Char(' '), KeyMods::NONE)));
        assert!(!dismisses_completed(key(KeyCode::Char('x'), KeyMods::NONE)));
        assert!(!dismisses_completed(key(
            KeyCode::Enter,
            KeyMods {
                ctrl: true,
                ..KeyMods::NONE
            }
        )));
    }

    #[test]
    fn popup_rect_is_centered_and_clamped() {
        let rect = popup_rect(
            FloatRect {
                x: 0.0,
                y: 0.0,
                w: 100.0,
                h: 40.0,
            },
            0.0,
            0.6,
            0.5,
        );
        assert_eq!((rect.w, rect.h), (60.0, 20.0));
        assert_eq!((rect.x, rect.y), (20.0, 10.0));
        assert!(
            popup_rect(
                FloatRect {
                    x: 0.0,
                    y: 0.0,
                    w: 100.0,
                    h: 40.0
                },
                0.0,
                2.0,
                2.0
            )
            .w <= 95.0
        );
    }

    #[test]
    fn a_popup_that_exits_before_the_resize_reply_uses_the_full_viewport() {
        crate::test_support::on_large_stack(|| {
            crate::test_support::isolate_user_dirs();
            let mut backend = tui_lipan::TestBackend::new(crate::AppRoot::default());
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 180,
                h: 72,
            });
            let state = backend.state_mut();
            state.config.animations.enabled = false;
            let (client, _outbound) = crate::session::client::SessionClient::test_channel();
            state.current_mut().session_client = Some(client);
            let epoch = state.runtime_epoch;
            let mut popup = crate::state::Pane::new_local(
                POPUP_PANE_ID,
                100,
                FloatRect {
                    x: 20.0,
                    y: 6.0,
                    w: 140.0,
                    h: 60.0,
                },
            );
            popup.pty_generation = 1;
            popup.opening = false;
            popup.terminal_active = true;
            popup.identity.keep_open = true;
            for row in 1..=90 {
                popup
                    .terminal
                    .process_server_output(format!("output line {row}\r\n").as_bytes());
            }
            state.popup = Some(popup);
            backend.render();
            backend
                .pump()
                .expect("report the viewport before any server resize reply");
            let popup = backend.state().popup.as_ref().unwrap();
            assert_eq!(popup.terminal.rows, 32);
            let (_, rows) = popup.popup_viewport.expect("reported popup viewport");
            assert!(rows > 40);

            backend
                .dispatch(crate::Msg::SessionExited {
                    epoch,
                    pane_id: POPUP_PANE_ID,
                    local: true,
                    generation: 1,
                    code: 0,
                })
                .expect("receive the exit before the resize reply");
            let popup = backend.state().popup.as_ref().unwrap();
            assert_eq!(popup.terminal.rows, rows);
            let frame = backend.capture_frame().to_fixed_grid_lines().join("\n");
            assert!(frame.contains("output line 90"), "{frame}");
        });
    }

    /// Off is not a Scale inset. An opening popup is full size and already readable.
    #[test]
    fn an_off_opening_popup_is_full_size_and_visible() {
        crate::test_support::on_large_stack(|| {
            crate::test_support::isolate_user_dirs();
            let mut backend = tui_lipan::TestBackend::new(crate::AppRoot::default());
            let viewport = Rect {
                x: 0,
                y: 0,
                w: 40,
                h: 10,
            };
            backend.set_viewport(viewport);
            let full = FloatRect {
                x: 8.0,
                y: 2.0,
                w: 24.0,
                h: 6.0,
            };
            {
                let state = backend.state_mut();
                state.config.animations.pane_open_style =
                    crate::layout::anim::PaneAnimationStyle::Off;
                state.config.animations.pane_close_style =
                    crate::layout::anim::PaneAnimationStyle::Off;
                state.config.animations.open_delay = std::time::Duration::ZERO;
                state.config.pane.show_titles = false;
                state.config.pane.show_workbar = false;
                let mut popup = crate::state::Pane::new_local(POPUP_PANE_ID, 5_000, full);
                popup.opening = true;
                popup.terminal_active = true;
                popup.begin_open_animation(state.config.animations);
                let _ = popup.terminal.process_server_output(b"OFF-POPUP-LIVE\r\n");
                state.popup = Some(popup);
            }
            backend.render();

            let popup = backend.state().popup.as_ref().expect("opening popup");
            assert!(popup.opening);
            let collapsed = close_rect(full);
            let rect = backend
                .rect_of_key(&crate::view::pane_window_key(POPUP_PANE_ID, 0).into())
                .expect("opening Off popup");
            assert!(
                (f32::from(rect.w) - full.w).abs() < 1.0
                    && (f32::from(rect.h) - full.h).abs() < 1.0,
                "Off popup opened at {rect:?}; full {full:?}, collapsed {collapsed:?}"
            );
            assert!(
                (f32::from(rect.w) - collapsed.w).abs() > 1.0,
                "Off popup used the Scale close rect {rect:?} vs {collapsed:?}"
            );
            let frame = backend.capture_frame();
            let visible = (0..viewport.h).any(|y| {
                let row = frame.row(y);
                let line: String = row.iter().map(|cell| cell.symbol.as_str()).collect();
                let Some(start) = line.find("OFF-POPUP-LIVE") else {
                    return false;
                };
                row.get(start..start + "OFF-POPUP-LIVE".len())
                    .is_some_and(|cells| cells.iter().any(|cell| cell.fg != cell.bg))
            });
            assert!(
                visible,
                "an opening Off popup should already show its content"
            );
        });
    }

    /// A popup keeps the geometry of the snapshot it opened with. Reloading `pane_open_style` to Scale
    /// must not pull an in-flight Portal reveal down to the close inset.
    #[test]
    fn a_portal_popup_keeps_its_full_rect_when_pane_open_style_changes() {
        crate::test_support::on_large_stack(|| {
            crate::test_support::isolate_user_dirs();
            let mut backend = tui_lipan::TestBackend::new(crate::AppRoot::default());
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 40,
                h: 10,
            });
            let full = FloatRect {
                x: 8.0,
                y: 2.0,
                w: 24.0,
                h: 6.0,
            };
            {
                let state = backend.state_mut();
                state.config.animations.pane_open_style =
                    crate::layout::anim::PaneAnimationStyle::Portal;
                state.config.animations.pane_close_style =
                    crate::layout::anim::PaneAnimationStyle::Portal;
                state.config.pane.show_titles = false;
                state.config.pane.show_workbar = false;
                let mut popup = crate::state::Pane::new_local(POPUP_PANE_ID, 5_000, full);
                popup.opening = true;
                popup.terminal_active = true;
                popup.begin_open_animation(state.config.animations);
                state.config.animations.pane_open_style =
                    crate::layout::anim::PaneAnimationStyle::Scale;
                state.config.animations.pane_close_style =
                    crate::layout::anim::PaneAnimationStyle::Scale;
                state.popup = Some(popup);
            }
            backend.render();

            let collapsed = close_rect(full);
            let rect = backend
                .rect_of_key(&crate::view::pane_window_key(POPUP_PANE_ID, 0).into())
                .expect("opening Portal popup");
            assert!(
                (f32::from(rect.w) - full.w).abs() < 1.0
                    && (f32::from(rect.h) - full.h).abs() < 1.0,
                "Portal popup followed the reloaded style: {rect:?}, full {full:?}, collapsed {collapsed:?}"
            );
        });
    }

    /// A popup's timers are not fenced by its session's epoch, so a timer left over from a popup in
    /// another session must never match the one open now.
    #[test]
    fn a_stale_timer_from_another_sessions_popup_leaves_this_popup_alone() {
        crate::test_support::on_large_stack(|| {
            crate::test_support::isolate_user_dirs();
            let mut backend = tui_lipan::TestBackend::new(crate::AppRoot::default());
            let attach = |backend: &mut tui_lipan::TestBackend<crate::AppRoot>, name: &str| {
                let (client, rx) = crate::session::client::SessionClient::test_channel();
                let state = backend.state_mut();
                let current = state.current_mut();
                current.session_name = Some(name.into());
                current.session_attached = true;
                current.connection = crate::state::ConnectionState::Connected;
                current.session_client = Some(client);
                current.pending_session_attach = None;
                rx
            };
            let open = |backend: &mut tui_lipan::TestBackend<crate::AppRoot>| {
                let (reply, response) = std::sync::mpsc::channel();
                let request = serde_json::from_str(r#"{"cmd":"popup","command":"true"}"#).unwrap();
                backend
                    .dispatch(crate::Msg::ControlRequest(
                        crate::control::ControlEnvelope::local(request, reply),
                    ))
                    .expect("open a popup");
                assert!(response.recv().expect("popup reply").ok);
                backend
                    .state()
                    .popup
                    .as_ref()
                    .expect("popup")
                    .pty_generation
            };

            let _first_rx = attach(&mut backend, "first");
            let stale = open(&mut backend);
            // Another session comes forward: its popup goes, its timers cannot be called back.
            {
                let state = backend.state_mut();
                state.popup = None;
                state.attachment = crate::state::Attachment::new();
                state.runtime_epoch = state.mint_attachment_id();
            }
            let _second_rx = attach(&mut backend, "second");
            open(&mut backend);

            backend
                .dispatch(crate::Msg::ActivatePane(
                    crate::pane::lifecycle::LOCAL_PANE_EPOCH,
                    POPUP_PANE_ID,
                    stale,
                ))
                .expect("the first popup's activation fires late");
            let popup = backend.state().popup.as_ref().expect("popup");
            assert!(
                !popup.terminal_active && popup.opening_animation.is_some(),
                "a stale timer activated the new popup"
            );
        });
    }

    /// A popup runs on the session server as a pane of this client's connection, and the server
    /// ends it when that connection goes. Reconnecting must not leave it on screen taking input.
    #[test]
    fn losing_the_session_connection_closes_the_popup() {
        crate::test_support::on_large_stack(|| {
            crate::test_support::isolate_user_dirs();
            let mut backend = tui_lipan::TestBackend::new(crate::AppRoot::default());
            let (client, _rx) = crate::session::client::SessionClient::test_channel();
            let epoch = {
                let state = backend.state_mut();
                let current = state.current_mut();
                current.session_name = Some("dev".into());
                current.session_attached = true;
                current.connection = crate::state::ConnectionState::Connected;
                current.session_client = Some(client);
                current.pending_session_attach = None;
                state.runtime_epoch
            };
            let (reply, response) = std::sync::mpsc::channel();
            let request = serde_json::from_str(r#"{"cmd":"popup","command":"true"}"#).unwrap();
            backend
                .dispatch(crate::Msg::ControlRequest(
                    crate::control::ControlEnvelope::local(request, reply),
                ))
                .expect("open a popup");
            assert!(response.recv().expect("popup reply").ok);
            assert!(backend.state().popup.is_some());

            // `update_level` runs the disconnect and the reconnect it starts, and delivers nothing
            // that reconnect's own attempt sends back.
            backend
                .update_level(crate::Msg::SessionDisconnected {
                    epoch,
                    name: "dev".into(),
                })
                .expect("lose the connection");
            assert_ne!(backend.state().runtime_epoch, epoch, "a reconnect started");
            assert!(
                backend.state().popup.is_none(),
                "the popup outlived the connection that ran it"
            );
        });
    }
}
