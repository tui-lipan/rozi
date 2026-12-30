pub(crate) mod agent_names;
pub(crate) mod agent_requests;
pub(crate) mod agents;
pub(crate) mod animation;
mod context_menu;
pub(crate) mod exit;
pub(crate) mod keys_display;
mod minimized_tray;
mod overlays;
pub(crate) use context_menu::capitalized;
mod minimap;
pub(crate) use overlays::{GIT_DIFF_CONTENT, PANE_PREVIEW_KEYS};
pub(crate) mod pairing_code;
mod pane;
pub(crate) mod pane_particles;
mod pane_reveal;
mod session_wave;
pub(crate) mod sidebar;
pub(crate) mod vocabulary;
mod which_key;
mod widget_keys;
pub(crate) mod workbar;
mod workspace;

pub(crate) use pane::{
    LINK_HOVER_COLOR, PaneKind, PaneMerge, covers_a_recording, fullscreen_pane, has_pane_alert,
    pane_alert, pane_alert_breathes, pane_chrome_shows_recording, pane_content_alert_can_tint,
    pane_element, recording_dot_off_phase, selection_for_render,
};
pub(crate) use sidebar::body_focus_key as sidebar_focus_key;
#[cfg(test)]
pub use widget_keys::pane_window_key;
pub(crate) use widget_keys::scripted;
pub use widget_keys::{
    agent_conversations_key, agent_conversations_transcript_key, agent_peers_key, agent_picker_key,
    askpass_input_key, collaboration_key, dialog_answer_key, extension_detail_key,
    extension_install_input_key, extensions_key, follow_prompt_key, help_filter_key,
    host_form_input_key, keybinding_capture_key, layout_picker_key, palette_key, pane_body_key,
    pane_id_from_window_key, pane_terminal_key, peer_form_input_key, peer_identity_input_key,
    phone_pairing_keys_key, pick_key, pick_prompt_input_key, port_form_input_key,
    ports_overlay_key, profile_picker_key, recording_mark_input_key, release_notes_key,
    rename_input_key, rename_session_input_key, save_profile_key, search_input_key,
    session_picker_key, settings_choice_key, settings_number_field_key, settings_number_slider_key,
    settings_palette_key, sharing_key, sidebar_body_key, sidebar_region_key, theme_picker_key,
    welcome_key, worktree_form_input_key, worktree_picker_key,
};
pub(crate) use workbar::{
    UiRecordingChip, ui_recording_chip, ui_recording_label, workspace_tab_shows_recording,
};
pub(crate) use workbar::{has_inactive_marked_workspace, workspace_marker, workspace_marker_color};
pub(crate) use workspace::{
    LayerPanes, WorkspaceLayer, render_workspace_panes, settled_active_pane_rects,
    workspace_page_boxes,
};

use tui_lipan::prelude::*;
use tui_lipan::{DescriptionPlacement, FloatRect, SearchEntry, SearchMatchMode};

use crate::AppRoot;
use crate::layout::geometry::{empty_workspace_rect, viewport_bounds};
use crate::state::WORKBAR_HEIGHT;

pub(crate) use overlays::{
    DIALOG_AFFIRM, DIALOG_REFUSE, neighbor_keybinding_id, preferred_shortcut,
    settings_query_selection,
};

use overlays::{
    agent_peers_overlay, agent_picker_overlay, askpass_overlay, collaboration_overlay,
    extension_detail_overlay, extension_install_progress_overlay, extension_install_prompt_overlay,
    extensions_overlay, follow_prompt_overlay, help_overlay, keybinding_editor_dialog_overlay,
    layout_picker_overlay, palette_overlay, pick_overlay, pick_prompt_overlay, ports_overlay,
    profile_picker_overlay, reconnecting_overlay, recording_mark_overlay, rename_overlay,
    rename_session_overlay, save_profile_overlay, search_overlay, session_picker_overlay,
    settings_choice_overlay, settings_number_overlay, settings_overlay, sharing_overlay,
    theme_picker_overlay, worktree_overlay,
};
pub(crate) use workbar::{
    connecting_workspace_panel, empty_workspace_panel, launcher_panel, workbar,
};

/// Consistent work-status colours in the picker and sidebar.
/// How far a surface lifts under the pointer or the keyboard cursor. One constant across the
/// sidebar and the workbar so the two never drift to different hover weights.
pub(crate) const HOVER_LIFT: f32 = 0.08;

/// The hover lift as a *transform* rather than a color.
///
/// `ColorTransform::Elevate` is the relative form of `Color::elevate_by`, so it lands on the same
/// color as an absolute lift while composing with whatever background the target already carries.
/// That matters wherever an element paints its own background - an alerting workspace tab, a
/// selected row - because an absolute hover color would replace the signal instead of lifting it.
pub(crate) fn hover_lift() -> ColorTransform {
    ColorTransform::elevate(HOVER_LIFT)
}

/// Scrolling controls shared by workspaces, sidebar tabs, and picker tabs.
pub(crate) fn scrolling_tab_bar(theme: &Theme, strip: Color) -> DraggableTabBar {
    DraggableTabBar::new()
        .overflow_left_label(|_| std::sync::Arc::from("❮ "))
        .overflow_right_label(|_| std::sync::Arc::from(" ❯"))
        .overflow_style(Style::new().fg(theme.border_active))
        .overflow_hover_style(
            Style::new()
                .fg(theme.border_active)
                .bg(strip.elevate_by(0.08)),
        )
}

/// Workspace tabs may override the fill shared by all tab bars.
fn active_tab_style(theme: &Theme, workspace: bool) -> Style {
    let fill = theme
        .extension::<crate::state::RoziChrome>()
        .and_then(|chrome| {
            if workspace {
                chrome.workspace_active.or(chrome.tab_active)
            } else {
                chrome.tab_active
            }
        })
        .unwrap_or(theme.border_active);
    Style::new()
        .fg(crate::ops::theme::chrome_label_fg(theme, fill))
        .contrast_policy(ContrastPolicy::BlackOrWhite)
        .bg(fill)
        .bold()
}

pub(crate) const STRIP_LIFT: f32 = 0.05;

pub(crate) fn strip_background(theme: &Theme, follow_terminal: bool, host: Color) -> Color {
    if follow_terminal {
        theme.surface.element
    } else {
        host.elevate_by(STRIP_LIFT)
    }
}

/// Whether the workspace is covered by a panel rather than showing its panes: a relaunch bringing
/// sessions back, or a first connect to a remote session. The panes a new session is seeded with
/// have no screen until the host answers, which can take the whole SSH timeout.
pub(crate) fn workspace_is_covered(state: &crate::state::State) -> bool {
    crate::ops::relaunch::covering_activity(state).is_some()
        || (state.current().connection == crate::state::ConnectionState::Connecting
            && state.current().remote_target.is_some()
            && state.current().pending_session_attach.is_some())
}

fn workspace_empty_panel(ctx: &Context<AppRoot>) -> Element {
    let theme = &ctx.state.theme;
    if let Some(activity) = crate::ops::relaunch::covering_activity(&ctx.state) {
        return workbar::restoring_workspace_panel(&activity, theme);
    }
    let connecting = matches!(
        ctx.state.current().connection,
        crate::state::ConnectionState::Connecting | crate::state::ConnectionState::Reconnecting
    ) && ctx.state.current().pending_session_attach.is_some();
    if connecting {
        connecting_workspace_panel(
            ctx.state.current().remote_host.as_deref(),
            ctx.state.current().connection == crate::state::ConnectionState::Reconnecting,
            theme,
        )
    } else if ctx.state.is_launcher() {
        launcher_panel(ctx, theme)
    } else {
        empty_workspace_panel(&ctx.state.config.input, theme)
    }
}

/// The session's own content: workbar and workspace pages, over the backdrop.
fn session_content(
    ctx: &Context<AppRoot>,
    content_viewport: Rect,
    viewport_changed: bool,
) -> Element {
    let theme = &ctx.state.theme;
    let mut canvas = Canvas::new()
        .style(Style::new().bg(theme.surface.backdrop))
        .height(Length::Flex(1));

    if ctx.state.config.pane.show_workbar {
        let workbar_rect = if ctx.state.config.pane.workbar_at_bottom {
            FloatRect {
                x: 0.0,
                y: f32::from(content_viewport.h.saturating_sub(WORKBAR_HEIGHT)),
                w: f32::from(content_viewport.w),
                h: f32::from(WORKBAR_HEIGHT),
            }
        } else {
            FloatRect {
                x: 0.0,
                y: 0.0,
                w: f32::from(content_viewport.w),
                h: f32::from(WORKBAR_HEIGHT),
            }
        };
        canvas = canvas.child_at(workbar_rect.to_rect(), workbar(ctx, content_viewport.w));
    }

    workspace::workspace_pages(ctx, canvas, viewport_changed)
}

pub fn render(ctx: &Context<AppRoot>) -> Element {
    let theme = &ctx.state.theme;
    let viewport = ctx.viewport();
    // Sampled before anything derives geometry, because the columns the sidebar reserves are a
    // function of it and the whole pane layout follows from those. Sampled every frame (even while
    // hidden) so the transition is seeded at the value the config asks for - a sidebar configured
    // visible starts settled rather than sliding in at launch.
    let sidebar_progress = ctx.transition::<f32>(
        "rozi-sidebar-progress",
        if ctx.state.sidebar.shown[0] { 1.0 } else { 0.0 },
        crate::layout::anim::sidebar_transition(ctx.state.config.animations),
    );
    ctx.state.sidebar_slide.set(sidebar_progress);
    let right_progress = ctx.transition::<f32>(
        "rozi-sidebar-right-progress",
        if ctx.state.sidebar.shown[1] { 1.0 } else { 0.0 },
        crate::layout::anim::sidebar_transition(ctx.state.config.animations),
    );
    ctx.state.sidebar.right_slide.set(right_progress);

    let content_viewport = ctx.state.content_viewport(viewport);
    let top_offset = ctx.state.content_top_offset();
    ctx.state.last_viewport.set(Some(viewport));
    let viewport_changed = ctx
        .state
        .last_content_viewport
        .replace(Some(content_viewport))
        .is_some_and(|previous| previous != content_viewport);
    // Dock deployment and overlay visibility are separate: floating-only scratch has no dock to
    // animate, but remains a focused overlay with the same backdrop treatment.
    let scratch_progress = crate::scratchpad::scratch_progress(ctx);
    let scratch_backdrop_progress = crate::scratchpad::backdrop_progress(ctx);
    // Centered modal dialogs dim the workspace behind them the same way the scratchpad does, so
    // the dialog reads as the focused layer. The scrollback search is excluded: it scrolls the
    // panes to reveal matches, so they must stay readable.
    let reconnecting = ctx.state.current().connection
        == crate::state::ConnectionState::Reconnecting
        && ctx
            .state
            .current()
            .pending_session_attach
            .as_ref()
            .is_some_and(|pending| pending.request.is_reconnect());
    let offline = ctx.state.current().connection == crate::state::ConnectionState::Unreachable
        && ctx.state.current().session_name.is_some()
        && ctx.state.current().pending_session_attach.is_none();
    let picker_dialog_open = ctx.state.has_modal_overlay();
    // Offline and reconnect chrome yield to another overlay (Sessions, a password prompt) so those
    // stay reachable. Once it closes, the connection overlay returns if it still applies.
    let show_offline = offline && !picker_dialog_open;
    let show_reconnecting = reconnecting && !picker_dialog_open;
    let dialog_open = show_reconnecting || show_offline || picker_dialog_open;
    let dim_transition = if crate::ops::control::ui_screenshot_waiting(&ctx.state) {
        crate::layout::anim::instant_transition()
    } else {
        animation::scratch_transition_config(ctx)
    };
    // Keep the panes visible while Settings previews their individual dim levels.
    // A dialog with a backdrop of its own (or GPU-composited modal backdrop on multi-surface
    // desktop hosts) dims the screen itself without repainting surface 0.
    let gpu_modal_backdrop = dialog_open && animation::host_composited_modal_backdrop(ctx);
    let dialog_backdrop = dialog_open
        && !gpu_modal_backdrop
        && ctx.state.unfocused_dim_preview().is_none()
        && !ctx.state.tutorial_previews_workspace()
        && !ctx.state.dialog_owns_backdrop();
    let previous_dim = ctx.state.dialog_dim_snapshot.get();
    let dialog_snapshot = crate::layout::anim::DimSnapshot::for_target(
        previous_dim,
        dialog_backdrop,
        ctx.elapsed(),
        dim_transition,
    );
    ctx.state.dialog_dim_snapshot.set(Some(dialog_snapshot));
    let dialog_dim_progress = dialog_snapshot.progress(ctx.elapsed());
    // The workspace layer dims for whichever focused layer is most deployed; the dims never
    // compound.
    let workspace_dimmed = dialog_backdrop || crate::scratchpad::backdrop_shown(&ctx.state);
    let (was_workspace_dimmed, was_dialog_open) = ctx
        .state
        .dim_targets
        .replace((workspace_dimmed, dialog_backdrop));
    // Agent conversations replaces this dim with its own backdrop in the same frame, already at
    // the visibility the dialog it replaced had reached. Easing this one out would leave both on
    // and the backdrop would blink.
    let release_to_owner = ctx.state.dialog_owns_backdrop();
    let dim = |progress: f32, dimmed: bool, was_dimmed: bool| animation::Fade {
        current: crate::scratchpad::backdrop_dim(progress),
        target: crate::scratchpad::backdrop_dim(if dimmed { 1.0 } else { 0.0 }),
        transition: dim_transition,
        // A dim eases from wherever it is, so it never restarts; it is only handed over.
        stage: if dimmed == was_dimmed || (release_to_owner && !dimmed && was_dimmed) {
            crate::layout::anim::FadeStage::Running
        } else {
            crate::layout::anim::FadeStage::Handoff
        },
    };
    let workspace_dim = dim(
        scratch_backdrop_progress.max(dialog_dim_progress),
        workspace_dimmed,
        was_workspace_dimmed,
    );
    let dialog_dim = dim(dialog_dim_progress, dialog_backdrop, was_dialog_open);
    // A session switch resolves the workbar and panes in place over the backdrop. The sidebar is
    // composed outside this layer and stays put: it navigates between sessions, so it is the
    // anchor while the thing it navigates changes. Sampled before the workbar, panes, and sidebar
    // are built: it also decides whether their focus chrome snaps on this frame.
    let reveal = animation::session_reveal(ctx);
    // Before the panes are built: a pane's flash is read back from here.
    let flash = animation::screenshot_flash(ctx);
    ctx.state.screenshot.flash_frame.set(flash);
    let ui_flash = match flash {
        Some((crate::state::ScreenshotTarget::Ui, strength)) => Some((
            animation::screenshot_flash_color(theme),
            animation::Fade::flash(strength, ctx.state.screenshot.flash_stage.get()),
        )),
        _ => None,
    };
    // Keyed anew on every change of attachment so a switch replaces the whole layer, and the
    // outgoing one is retained frozen beneath its successor (see `animation::session_layer_exit`).
    // A fresh attach still in its grace period draws nothing, so the previous session's last
    // picture stands in for it.
    let holding = crate::ops::session::holding_previous_view(&ctx.state);
    // The dim layer around the session content is new on a switch, and when a hold gives way to
    // the content: a new `Animated` takes the opacity it is given at once, so it starts where the
    // dim is and is handed where the dim ends on the next frame. Switching from the picker is the
    // usual case, and its backdrop is still undimming.
    let content_dim = {
        let shown = (!holding).then_some(ctx.state.runtime_epoch);
        let (previous, previous_stage) = ctx.state.session_dim_layer.get();
        let mounted = shown.is_some() && previous != shown;
        if mounted && workspace_dim.current != workspace_dim.target {
            ctx.link().send(crate::Msg::SchedulePaintRefresh(
                std::time::Duration::from_nanos(
                    1_000_000_000 / u64::from(ctx.state.runtime_frame_rate().max(1)),
                ),
            ));
        }
        let stage = match crate::layout::anim::FadeStage::next(mounted, previous_stage) {
            crate::layout::anim::FadeStage::Running => workspace_dim.stage,
            stage => stage,
        };
        ctx.state.session_dim_layer.set((shown, stage));
        animation::Fade {
            stage,
            ..workspace_dim
        }
    };
    // The flash waits for the reveal, as it waits for a dim.
    let content_fade = animation::layer_fade(
        content_dim,
        animation::scrim(ctx),
        ui_flash.filter(|_| reveal.opacity.current >= 1.0),
    );
    let animations = ctx.state.config.animations;
    let exit = animation::session_layer_exit(animations);
    let empty = || -> Element { Canvas::new().height(Length::Flex(1)).into() };
    // The session content, dimmed for any dialog or the scratchpad.
    // No height of its own: it fills whatever holds it. Directly inside the reveal's `Animated`, a
    // `Flex` height would be measured as the content's natural height rather than filled.
    let dimmed_content = || -> Animated {
        content_fade.apply(Animated::new(session_content(
            ctx,
            content_viewport,
            viewport_changed,
        )))
    };
    // The dim and the reveal each take a layer: they run on their own timelines, the picker's
    // backdrop undimming well before the session it opened has resolved in, and one `Animated`
    // runs one transition. The retained outgoing layer carries its own dim inside it, so it is not
    // dimmed twice. Every level is recursion the whole view tree carries, so these two are all.
    let portal = crate::layout::anim::session_portal_enabled(animations);
    let session_layer: Element = if portal || crate::layout::anim::session_wave_enabled(animations)
    {
        // The portal and the wave composite the dimmed content over the retained outgoing layer.
        let content = if holding {
            empty()
        } else {
            dimmed_content().into()
        };
        let scope = if portal {
            pane_reveal::session_portal_scope(
                content,
                reveal.portal,
                pane_reveal::SessionPortalRing::from_theme(theme),
            )
        } else {
            session_wave::session_wave_scope(
                content,
                reveal.portal,
                session_wave::SessionWavePalette::from_theme(theme),
            )
        };
        Animated::new(scope)
            .height(Length::Flex(1))
            .transition(crate::layout::anim::instant_transition())
            .auto_exit(exit)
            .into()
    } else {
        let layer = if holding {
            Animated::new(empty()).transition(crate::layout::anim::instant_transition())
        } else {
            let layer = Animated::new(dimmed_content());
            if reveal.opacity.current < 1.0 {
                layer.visibility(
                    true,
                    VisibilityAnimation::new().enter(reveal.opacity.transition),
                )
            } else {
                // Removing visibility also snaps an in-flight reveal when animations are disabled.
                layer
            }
        };
        layer.height(Length::Flex(1)).auto_exit(exit).into()
    };
    let layer_key = {
        let (epoch, key) = ctx.state.session_layer_key.get();
        let key = if epoch == ctx.state.runtime_epoch {
            key
        } else {
            key + 1
        };
        ctx.state
            .session_layer_key
            .set((ctx.state.runtime_epoch, key));
        key
    };
    // Alone in its own stack so a retained layer has no live sibling to be ordered against and
    // lands beneath the live one; in the root stack it would sit above it, over the new session.
    let workspace_layer: Element = ZStack::new()
        .child(session_layer.key(format!("rozi-session-view-{layer_key}")))
        .key("rozi-session-views");
    let mut root = ZStack::new()
        // The always-mounted popup host is intentionally empty while no popup is open. Let an
        // empty host miss fall through to the workspace instead of making it a pointer shield.
        .passthrough(!ctx.state.popup_is_present())
        .style(theme.primary.patch(Style::new().bg(theme.surface.backdrop)))
        .child(workspace_layer);

    // The scratchpad renders above the dimmed workspace: a transparent catcher swallows clicks
    // meant for the dimmed panes and dismisses the scratchpad when clicked; the dropdown slides
    // up from the bottom. Modal dialogs stack above the scratchpad, so it dims by the dialog
    // progress alone (its own progress dims only the workspace beneath it).
    let scratch_scrim = crate::scratchpad::scratch_backdrop(ctx, scratch_backdrop_progress);
    // Drawn last so the drag handle sits above the dropdown's top edge and captures the resize drag.
    let scratch_resize = crate::scratchpad::scratch_resize_strip(ctx, scratch_progress);
    // Mounted while the dropdown is retracting (progress still above zero) *and* from the frame
    // the toggle lands on: the slide transition reads ~0.0 on that first frame, so gating on the
    // scrim alone would hold the whole layer back a frame and leave `scratch_panes`' own
    // still-hidden check unreachable.
    let scratch_pane_closing = ctx.state.scratch.panes.iter().any(|pane| pane.closing);
    if scratch_scrim.is_some()
        || (ctx.state.scratch_visible && !ctx.state.scratch.panes.is_empty())
        || scratch_pane_closing
    {
        // Passthrough, because a blocking canvas offers a press to its topmost child only. That is
        // the pane layer, which spans the whole viewport, so a press outside the dropdown missed
        // it, never reached the scrim, and landed on the workspace pane beneath.
        let mut scratch_canvas = Canvas::new().height(Length::Flex(1)).passthrough(true);
        if let Some((rect, element)) = scratch_scrim {
            scratch_canvas =
                scratch_canvas.child_at(canvas_rect_to_root(rect, top_offset).to_rect(), element);
        }
        scratch_canvas = crate::scratchpad::scratch_panes(
            ctx,
            scratch_canvas,
            scratch_progress,
            viewport_changed,
        );
        if let Some((rect, element)) = scratch_resize {
            scratch_canvas =
                scratch_canvas.child_at(canvas_rect_to_root(rect, top_offset).to_rect(), element);
        }
        // Always wrapped, so the dim's own `Animated` is there to run the fade when a dialog opens.
        let scratch_layer = animation::LayerFade::new(dialog_dim, animation::scrim(ctx)).apply(
            Animated::new(Element::from(scratch_canvas).semantic_name("Scratchpad")),
        );
        root = root.child(scratch_layer);
    }

    {
        let mut popup_canvas = Canvas::new().height(Length::Flex(1)).passthrough(true);
        if let Some((rect, element)) = crate::ops::popup::backdrop(ctx) {
            popup_canvas =
                popup_canvas.child_at(canvas_rect_to_root(rect, top_offset).to_rect(), element);
        }
        if let Some((rect, element)) = crate::ops::popup::placement(ctx) {
            popup_canvas =
                popup_canvas.child_at(canvas_rect_to_root(rect, top_offset).to_rect(), element);
        }
        let popup_host: Element =
            popup_canvas.key(format!("rozi-popup-host-{}", ctx.state.runtime_epoch));
        root = root.child(popup_host);
    }

    // Non-modal live-practice coach HUD: floats in a corner over live panes and stays below
    // which-key and modal overlays so commands, mouse drags, and pickers work uninterrupted.
    if let Some((rect, element)) = overlays::tutorial_coach_layer(ctx, content_viewport) {
        let element: Element = if ctx.host_surface_limit() > 1 {
            Animated::new(element)
                .transition(crate::layout::anim::instant_transition())
                .promote_surface(true)
                .surface_chrome(theme.overlay_chrome.popover)
                .key("rozi-tutorial-coach-surface")
        } else {
            element
        };
        root = root.child(
            Canvas::new()
                .height(Length::Flex(1))
                .passthrough(true)
                .child_at(rect, element)
                .key("rozi-tutorial-coach"),
        );
    }

    // Above the panes so it is never covered, below the modal overlays so it never competes with
    // one - and passthrough, because it is chrome that must not eat a click meant for a pane.
    if let Some((rect, element)) = which_key::layer(ctx, content_viewport) {
        let element: Element = if ctx.host_surface_limit() > 1 {
            Animated::new(element)
                .transition(crate::layout::anim::instant_transition())
                .promote_surface(true)
                .surface_chrome(theme.overlay_chrome.popover)
                .key("rozi-which-key-surface")
        } else {
            element
        };
        root = root.child(
            Canvas::new()
                .height(Length::Flex(1))
                .passthrough(true)
                .child_at(rect, element)
                .key("rozi-which-key"),
        );
    }

    // With neither a workbar nor a title to carry it, the UI recording chip takes the top-right
    // corner. Passthrough like the which-key layer: it is chrome and must not eat a click meant for
    // a pane.
    if ui_recording_chip(&ctx.state) == Some(UiRecordingChip::Overlay)
        && let Some(label) = ui_recording_label(&ctx.state)
    {
        let width = unicode_width::UnicodeWidthStr::width(label.as_str()) as u16;
        let color = theme.status.error;
        root = root.child(
            Canvas::new()
                .height(Length::Flex(1))
                .passthrough(true)
                .child_at(
                    Rect {
                        x: i16::try_from(viewport.w.saturating_sub(width)).unwrap_or(i16::MAX),
                        y: 0,
                        w: width.min(viewport.w),
                        h: 1,
                    },
                    Text::new(label).style(
                        Style::new()
                            .fg(crate::ops::theme::chrome_label_fg(theme, color))
                            .bg(color),
                    ),
                )
                .key("rozi-ui-recording-chip"),
        );
    }

    // Overlays portal to the root regardless of where they are attached.
    if ctx.state.show_palette {
        root = root.child(palette_overlay(ctx));
    }
    // A tab's settings stack on Sidebar tabs like a Settings choice: each layer, the choice list
    // included, sits one row lower and dims everything beneath it.
    if ctx.state.sidebar_manager.is_some() {
        root = root.child(overlays::sidebar_manager_overlay(ctx));
    }
    if ctx.state.tab_settings.is_some() {
        root = root.child(overlays::tab_settings_overlay(ctx));
    }
    if ctx
        .state
        .tab_settings
        .as_ref()
        .is_some_and(|picker| picker.choosing.is_some())
    {
        root = root.child(overlays::tab_setting_choice_overlay(ctx));
    }
    if ctx
        .state
        .tab_settings
        .as_ref()
        .is_some_and(|picker| picker.prompt.is_some())
    {
        root = root.child(overlays::tab_setting_prompt_overlay(ctx));
    }
    if ctx.state.show_settings {
        root = root.child(settings_overlay(ctx));
    }
    if ctx.state.show_settings && ctx.state.settings_number_editor.is_some() {
        root = root.child(settings_number_overlay(ctx));
    }
    if ctx.state.show_settings && ctx.state.settings_choice.is_some() {
        root = root.child(settings_choice_overlay(ctx));
    }
    // The report replaces the picker rather than stacking on it, like every other nested dialog
    // (see `ops::overlay_return`). Its query lives in state, so the way back finds it unchanged.
    if ctx
        .state
        .extensions
        .as_ref()
        .is_some_and(|state| state.detail.is_none() && state.catalog_detail.is_none())
    {
        root = root.child(extensions_overlay(ctx));
    }
    if ctx
        .state
        .extensions
        .as_ref()
        .is_some_and(|state| state.detail.is_some() || state.catalog_detail.is_some())
    {
        root = root.child(extension_detail_overlay(ctx));
    }
    if ctx
        .state
        .extensions
        .as_ref()
        .and_then(|state| state.install_prompt.as_ref())
        .is_some()
    {
        root = root.child(extension_install_prompt_overlay(ctx));
    }
    root = root.child(extension_install_progress_overlay(ctx));
    if let Some(keybindings) = ctx.state.keybindings.as_ref() {
        root = root.child(help_overlay(ctx, keybindings));
    }
    if ctx
        .state
        .keybindings
        .as_ref()
        .is_some_and(|keybindings| keybindings.stage != crate::state::KeybindingEditorStage::List)
    {
        root = root.child(keybinding_editor_dialog_overlay(ctx));
    }
    if ctx.state.show_theme_picker {
        root = root.child(theme_picker_overlay(ctx));
    }
    if ctx.state.show_layout_picker {
        root = root.child(layout_picker_overlay(ctx));
    }
    if ctx.state.tutorial_modal_open() {
        root = root.child(overlays::welcome_overlay(ctx));
    }
    if let Some(sub) = overlays::tutorial_setup_sub_overlay(ctx) {
        root = root.child(sub);
    }
    // The pick list is not drawn while a stacked prompt is up; cancelling restores it from
    // `restore_query`.
    if ctx.state.show_pick
        && ctx
            .state
            .pick
            .as_ref()
            .is_none_or(|pick| pick.prompt.is_none())
    {
        root = root.child(pick_overlay(ctx));
    }
    // Above the picker, which stays mounted underneath so cancelling returns to its list.
    if ctx
        .state
        .pick
        .as_ref()
        .is_some_and(|pick| pick.prompt.is_some())
    {
        root = root.child(pick_prompt_overlay(ctx));
    }
    if ctx.state.search.is_some() {
        root = root.child(search_overlay(ctx));
    }
    if ctx.state.rename.is_some() {
        root = root.child(rename_overlay(ctx));
    }
    if ctx.state.rename_session.is_some() {
        root = root.child(rename_session_overlay(ctx));
    }
    if ctx.state.save_profile_prompt.is_some() {
        root = root.child(save_profile_overlay(ctx));
    }
    if ctx.state.recording_mark.is_some() {
        root = root.child(recording_mark_overlay(ctx));
    }
    if let Some(editor) = ctx.state.launcher_editor.as_ref() {
        root = root.child(overlays::launcher_overlay(ctx, editor));
    } else if let Some(picker) = ctx.state.launcher_picker.as_ref() {
        root = root.child(overlays::launcher_picker(ctx, picker));
    }
    if ctx.state.show_profile_picker {
        root = root.child(profile_picker_overlay(ctx));
    }
    if let Some(diff) = ctx.state.git_diff.as_ref() {
        root = root.child(overlays::git_diff_overlay(ctx, diff));
    }
    if ctx.state.worktree_picker.is_some() && ctx.state.launcher_picker.is_none() {
        root = root.child(worktree_overlay(ctx));
    }
    if ctx.state.show_session_picker && !ctx.state.defer_startup_picker {
        root = root.child(session_picker_overlay(ctx));
    }
    if ctx.state.ports_overlay.is_some() {
        root = root.child(ports_overlay(ctx));
    }
    if ctx.state.agent_picker.is_some() {
        root = root.child(agent_picker_overlay(ctx));
    }
    if let Some(preview) = &ctx.state.pane_preview {
        root = root.child(overlays::pane_preview_overlay(ctx, preview));
    }
    if ctx.state.linked.visible {
        root = root.child(overlays::linked::grid(ctx));
        if ctx.state.linked.picking {
            root = root.child(overlays::linked::picker(ctx));
        }
    }
    if ctx.state.agent_conversations.is_some() {
        root = root.child(overlays::agent_conversations_overlay(ctx));
    }
    if ctx.state.agent_peers_overlay.is_some() {
        root = root.child(agent_peers_overlay(ctx));
    }
    if ctx.state.collaboration.is_some() {
        root = root.child(collaboration_overlay(ctx));
    }
    if let Some(picker) = &ctx.state.transfer {
        root = root.child(overlays::transfer_overlay(ctx, picker));
    }
    if ctx.state.sharing.is_some() {
        root = root.child(sharing_overlay(ctx));
    }
    if let Some(picker) = &ctx.state.saved_picker {
        root = root.child(overlays::saved::overlay(ctx, picker));
    }
    if ctx.state.phone_pairing.is_some() {
        root = root.child(overlays::phone_pairing_overlay(ctx));
    }
    if ctx.state.follow_prompt.is_some() {
        root = root.child(follow_prompt_overlay(ctx));
    }
    if ctx.state.show_release_notes {
        root = root.child(overlays::release_notes_overlay(ctx));
    }
    // Side by side: the update's card becomes the relaunch dialog under one key.
    if ctx.state.self_update.visible() {
        root = root.child(overlays::self_update_overlay(ctx));
    }
    if ctx.state.relaunch.dialog.is_some() {
        root = root.child(overlays::relaunch_overlay(ctx));
    }
    if show_reconnecting || show_offline {
        root = root.child(reconnecting_overlay(ctx));
    }
    if let Some(menu) = ctx.state.context_menu.as_ref() {
        root = root.child(context_menu::context_menu_overlay(ctx, menu));
    }
    // Last, so its own backdrop fades every dialog already on screen: an ssh prompt arrives on
    // ssh's schedule, over whatever the user had open, and returns them to it.
    if ctx.state.askpass.is_some() {
        root = root.child(askpass_overlay(ctx));
    } else if ctx.state.task_card_visible() {
        root = root.child(overlays::task_card_overlay(ctx));
    }

    let content: Element = root.into();
    // Grows and shrinks with the slide, so the pane column resizes to make room rather than being
    // pushed off the far edge of the screen.
    sidebar::docking_shell(ctx, viewport, content, dialog_dim, ui_flash)
}

/// The canvas bounds to render the active workspace into. A follower returns the controller's
/// canonical canvas centered in its own viewport (letterboxed; the origin may be negative when the
/// canonical canvas is larger than the local one, clipping at the viewport edges). The controller
/// and local/unattached sessions return their own full canvas.
pub(crate) fn follower_letterbox_bounds(state: &crate::state::State, viewport: Rect) -> FloatRect {
    let local = state.canvas_bounds_from_terminal_viewport(viewport);
    let Some((cols, rows)) = state.follower_canonical_canvas() else {
        return local;
    };
    let w = f32::from(cols.max(1));
    let h = f32::from(rows.max(1));
    FloatRect {
        // Terminal geometry has to share one whole-cell origin. An odd size difference produces a
        // half-cell mathematical centre; leaving that fraction here makes each pane's independent
        // `FloatRect::to_rect` round on a different side of zero. A split crossing the viewport
        // edge can then lose its border, while another split gains an extra gap cell.
        x: local.x + ((local.w - w) / 2.0).round(),
        y: local.y + ((local.h - h) / 2.0).round(),
        w,
        h,
    }
}

/// The root-space rect a fullscreen pane of the active workspace fills. A follower centers the
/// controller's whole content area (canvas plus workbar rows) the same way
/// [`follower_letterbox_bounds`] centers its canvas, so a pane keeps the controller's terminal size
/// and stays centered when it goes fullscreen. Everyone else fills their own content area.
pub(crate) fn follower_fullscreen_bounds(state: &crate::state::State, viewport: Rect) -> FloatRect {
    let local = viewport_bounds(state.content_viewport(viewport));
    let Some((cols, rows)) = state.follower_canonical_canvas() else {
        return local;
    };
    let w = f32::from(cols.max(1));
    let h = f32::from(rows.max(1).saturating_add(state.canonical_workbar_rows()));
    FloatRect {
        x: local.x + ((local.w - w) / 2.0).round(),
        y: local.y + ((local.h - h) / 2.0).round(),
        w,
        h,
    }
}

pub(crate) fn integrated_scrollbar_config() -> ScrollbarConfig {
    ScrollbarConfig::new()
        .variant(ScrollbarVariant::Integrated)
        .thumb('▐')
}

pub(crate) fn modal_scrollbar_config(theme: &Theme) -> ScrollbarConfig {
    integrated_scrollbar_config()
        .thumb_style(Style::new().fg(theme.border_active))
        .thumb_focus_style(Style::new().fg(theme.border_active))
}

pub(crate) fn picker_selection_cap_glyphs(config: &crate::config::Config) -> (String, String) {
    config
        .effective_cap_style(config.pane.picker_selection_style)
        .chars()
        .map(|(left, right)| (left.into(), right.into()))
        .unwrap_or_default()
}

/// Keep the overlay's default focus color unless the theme styles focused inputs.
fn input_focus_style(theme: &Theme) -> Style {
    Style::new()
        .fg(theme.border_active)
        .patch(theme.role(tui_lipan::style::ThemeRole::InputFocusContent))
}

fn picker_selection_fill(theme: &Theme) -> Color {
    theme
        .extension::<crate::state::RoziChrome>()
        .and_then(|chrome| chrome.picker_selection)
        .unwrap_or(theme.border_active)
}

/// Resolve the row and its end caps together, including an armed action's warning color.
struct PickerSelection {
    row: Style,
    cap: Style,
}

fn picker_selection(theme: &Theme, pending_accent: Option<Color>) -> PickerSelection {
    let (fill, ink) = match pending_accent {
        Some(color) => (
            color,
            tui_lipan::utils::color_contrast::readable_text_color(None, color),
        ),
        None => (picker_selection_fill(theme), theme.surface.backdrop),
    };
    PickerSelection {
        row: Style::new()
            .fg(ink)
            .bg(fill)
            .bold()
            .contrast_policy(ContrastPolicy::BlackOrWhite),
        cap: Style::new().fg(fill).bg(theme.surface.element),
    }
}

pub(crate) fn shared_search_palette<T: Clone + PartialEq>(
    ctx: &Context<AppRoot>,
    height: Length,
    highlight_matches: bool,
) -> SearchPalette<T> {
    let theme = &ctx.state.theme;
    let selection = picker_selection(theme, None);
    let (selection_left, selection_right) = picker_selection_cap_glyphs(&ctx.state.config);
    let input_style = theme.primary.patch(Style::new().bg(theme.surface.element));

    let palette = SearchPalette::<T>::new()
        .item_key(|item| {
            if item.aliases.is_empty() {
                item.label.clone()
            } else {
                std::sync::Arc::from(format!(
                    "{}\0{}",
                    item.label,
                    item.aliases
                        .iter()
                        .map(|alias| alias.as_ref())
                        .collect::<Vec<_>>()
                        .join("\0")
                ))
            }
        })
        .height(height)
        // Every rozi palette is a type-to-filter picker: the query input owns focus and the
        // input's key interceptor drives list navigation, so a focusable list only adds a second
        // tab stop that focus can get stuck on (and that reopening restores to). It is also
        // invisible - `list_unfocused_selection_style` below deliberately matches
        // `list_selection_style`, so a focused list looks identical to an unfocused one.
        .list_focusable(false)
        .match_mode(SearchMatchMode::Hybrid)
        .input_border(false)
        .input_prefix("")
        .input_padding((0, 1))
        .input_style(input_style)
        .input_divider_style(fg_only(&theme.border))
        .input_divider_join_frame(false)
        .input_focus_style(
            Style::new()
                .bg(theme.surface.element)
                .patch(input_focus_style(theme)),
        )
        .input_placeholder_style(fg_only(&theme.muted))
        .list_border(false)
        .list_scrollbar(true)
        .list_scrollbar_config(modal_scrollbar_config(theme))
        .list_selection_full_width(true)
        .list_selection_symbol(selection_left)
        .list_selection_symbol_right(selection_right)
        .list_selection_symbol_style(selection.cap)
        .list_unselected_symbol("")
        .list_selection_style(selection.row)
        .list_unfocused_selection_style(selection.row)
        .list_item_hover_style(Style::new().bg(theme.surface.element.elevate_by(0.08)))
        .list_item_horizontal_padding((0, 1))
        .list_header_horizontal_padding((0, 1))
        .item_style(fg_only(&theme.primary))
        .active_item_style(search_palette_active_item_style())
        .active_description_style(fg_only(&theme.accent))
        .header_style(rozi_fg(theme).bold())
        .description_style(fg_only(&theme.muted))
        .description_placement(DescriptionPlacement::Right)
        .primary_truncate_description_first(true)
        .primary_description_gap(crate::view::overlays::PICKER_DESCRIPTION_GAP)
        .empty_text_style(fg_only(&theme.muted));

    if highlight_matches {
        palette.match_style(search_palette_item_match_style(theme))
    } else {
        palette
    }
}

/// Flatten `(category, items)` buckets with one non-selectable blank row between adjacent groups.
pub(crate) fn search_entries_with_groups<T>(
    groups: impl IntoIterator<Item = (impl Into<std::sync::Arc<str>>, Vec<SearchEntry<T>>)>,
) -> Vec<SearchEntry<T>> {
    let mut entries = Vec::new();
    for (index, (category, items)) in groups.into_iter().enumerate() {
        if index > 0 {
            entries.push(SearchEntry::spacer());
        }
        entries.push(SearchEntry::header(category));
        entries.extend(items);
    }
    entries
}

#[cfg(test)]
mod grouped_search_tests {
    use super::search_entries_with_groups;
    use tui_lipan::SearchEntry;

    #[test]
    fn custom_highlights_preserve_workspace_and_warning_priority() {
        use crate::state::{RoziChrome, ThemePreset};
        use tui_lipan::Color;

        let theme = ThemePreset::ROZI.theme().with_extension(RoziChrome {
            workspace_active: Some(Color::Yellow),
            tab_active: Some(Color::Cyan),
            picker_selection: Some(Color::Blue),
            ..Default::default()
        });
        assert_eq!(
            super::active_tab_style(&theme, true).resolved_bg(),
            Some(Color::Yellow)
        );
        assert_eq!(
            super::active_tab_style(&theme, false).resolved_bg(),
            Some(Color::Cyan)
        );
        let warning = super::picker_selection(&theme, Some(theme.status.error));
        assert_eq!(warning.row.resolved_bg(), Some(theme.status.error));
        assert_eq!(warning.cap.resolved_fg(), Some(theme.status.error));
    }

    #[test]
    fn grouped_search_entries_have_one_spacer_between_groups() {
        let entries = search_entries_with_groups([
            ("General", vec![SearchEntry::item("Theme", 1)]),
            ("Panes", vec![SearchEntry::item("Border", 2)]),
            ("Alerts", vec![SearchEntry::item("Bell", 3)]),
        ]);

        assert!(matches!(entries[0], SearchEntry::Header(_)));
        assert!(matches!(entries[2], SearchEntry::Spacer));
        assert!(matches!(entries[3], SearchEntry::Header(_)));
        assert!(matches!(entries[5], SearchEntry::Spacer));
        assert!(matches!(entries[6], SearchEntry::Header(_)));
        assert_eq!(
            entries
                .iter()
                .filter(|entry| matches!(entry, SearchEntry::Spacer))
                .count(),
            2
        );
    }

    #[test]
    fn reconnecting_with_retained_panes_shows_progress_modal() {
        crate::test_support::on_large_stack(|| {
            let mut backend = tui_lipan::TestBackend::new(crate::AppRoot::default());
            backend.set_viewport(tui_lipan::Rect {
                x: 0,
                y: 0,
                w: 100,
                h: 30,
            });
            let state = backend.state_mut();
            state.current_mut().session_name = Some("dev".into());
            state.current_mut().connection = crate::state::ConnectionState::Reconnecting;
            state.current_mut().pending_session_attach = Some(crate::state::PendingSessionAttach {
                epoch: state.runtime_epoch,
                request: crate::state::AttachRequest::new(
                    "dev",
                    crate::state::AttachMode::Reconnect,
                ),
                client: None,
                left: None,
                parked_epoch: None,
            });
            backend.render();

            let frame = backend.capture_frame().to_fixed_grid();
            assert!(frame.contains("Session · dev"));
            assert!(frame.contains("Reconnecting…"));
            assert!(
                frame.contains("sessions"),
                "reconnecting overlay must advertise Esc → Sessions, got:\n{frame}"
            );
        });
    }

    #[test]
    fn connection_modal_spacing_and_escape_flow() {
        crate::test_support::on_large_stack(|| {
            use crate::state::{ConnectionState, PendingSessionAttach};
            use tui_lipan::core::event::{MouseButton, MouseEvent, MouseKind};
            use tui_lipan::{KeyCode, KeyEvent, KeyMods, Rect};

            for (connection, lost, label) in [
                (ConnectionState::Unreachable, true, "Session lost"),
                (ConnectionState::Unreachable, false, "Offline"),
                (ConnectionState::Reconnecting, false, "Reconnecting…"),
                (ConnectionState::Reconnecting, true, "Recreating…"),
            ] {
                for (w, h) in [(42, 12), (100, 30)] {
                    let mut backend = tui_lipan::TestBackend::new(crate::AppRoot::default());
                    backend.set_viewport(Rect { x: 0, y: 0, w, h });
                    let state = backend.state_mut();
                    state.config.animations.enabled = false;
                    state.show_session_picker = false;
                    state.session_picker = None;
                    state.current_mut().session_name = Some("test".into());
                    state.current_mut().remote_target = Some(
                        crate::session::remote::RemoteTarget::Alias("workbox".into()),
                    );
                    state.current_mut().remote_host = Some("workbox".into());
                    state.current_mut().connection = connection;
                    state.current_mut().remote_session_lost = lost;
                    let epoch = state.runtime_epoch;
                    state.current_mut().pending_session_attach = (connection
                        == ConnectionState::Reconnecting)
                        .then(|| PendingSessionAttach {
                            epoch,
                            request: crate::state::AttachRequest::new(
                                "test",
                                crate::state::AttachMode::Reconnect,
                            )
                            .on_host(Some(
                                crate::session::remote::RemoteTarget::Alias("workbox".into()),
                            )),
                            client: None,
                            left: None,
                            parked_epoch: None,
                        });
                    backend.render();
                    let frame = backend.capture_frame().to_fixed_grid();
                    let rows: Vec<_> = frame.lines().collect();
                    let status = rows
                        .iter()
                        .position(|row| row.contains('│') && row.contains(label))
                        .unwrap();
                    let hints = rows
                        .iter()
                        .position(|row| row.contains("sessions Esc"))
                        .unwrap();
                    assert_eq!(hints, status + 2, "one blank row above hints:\n{frame}");
                    let border = rows[hints].find('│').unwrap();
                    let hint_text = &rows[hints][border + '│'.len_utf8()..];
                    assert!(
                        hint_text.starts_with(if connection == ConnectionState::Unreachable {
                            if lost {
                                " recreate Enter"
                            } else {
                                " reconnect Enter"
                            }
                        } else {
                            " sessions Esc"
                        }),
                        "one column before hints:\n{frame}"
                    );
                    assert!(
                        rows[hints + 1].contains('╰'),
                        "no blank row below hints:\n{frame}"
                    );

                    let escape = KeyEvent::new(KeyCode::Esc, KeyMods::NONE);
                    if w == 100 {
                        let start = rows[hints].find("sessions Esc").unwrap();
                        let x = rows[hints][..start].chars().count() as u16;
                        for kind in [
                            MouseKind::Down(MouseButton::Left),
                            MouseKind::Up(MouseButton::Left),
                        ] {
                            backend
                                .send_mouse(MouseEvent {
                                    x,
                                    y: hints as u16,
                                    kind,
                                    mods: KeyMods::NONE,
                                })
                                .unwrap();
                        }
                    } else {
                        assert!(backend.send_key(escape).unwrap());
                    }
                    assert!(
                        backend.state().show_session_picker,
                        "Esc or its hint opens Sessions"
                    );
                    backend.render();
                    assert!(backend.send_key(escape).unwrap());
                    assert!(!backend.state().show_session_picker);
                    assert!(
                        backend.state().is_launcher(),
                        "second Esc leaves the launcher"
                    );
                    let parked = backend
                        .state()
                        .background
                        .values()
                        .find(|attachment| attachment.session_name.as_deref() == Some("test"))
                        .expect("offline screens retained in background");
                    assert_eq!(parked.connection, ConnectionState::Unreachable);
                    assert_eq!(parked.remote_session_lost, lost);
                    assert!(parked.pending_session_attach.is_none());
                    backend.render();
                    assert!(
                        !backend
                            .capture_frame()
                            .to_fixed_grid()
                            .contains("Session · test")
                    );
                    if connection == ConnectionState::Reconnecting {
                        crate::session::bootstrap::finish_cancelled_remote_attach(epoch);
                    }
                }
            }
        });
    }

    #[test]
    fn ssh_askpass_covers_the_reconnecting_overlay() {
        crate::test_support::on_large_stack(|| {
            let mut backend = tui_lipan::TestBackend::new(crate::AppRoot::default());
            backend.state_mut().config.animations.picker =
                crate::layout::anim::PickerAnimationStyle::Off;
            backend.set_viewport(tui_lipan::Rect {
                x: 0,
                y: 0,
                w: 100,
                h: 30,
            });
            let state = backend.state_mut();
            state.current_mut().session_name = Some("dev".into());
            state.current_mut().connection = crate::state::ConnectionState::Reconnecting;
            state.current_mut().pending_session_attach = Some(crate::state::PendingSessionAttach {
                epoch: state.runtime_epoch,
                request: crate::state::AttachRequest::new(
                    "dev",
                    crate::state::AttachMode::Reconnect,
                )
                .on_host(Some(crate::session::remote::RemoteTarget::Alias(
                    "workbox".into(),
                ))),
                client: None,
                left: None,
                parked_epoch: None,
            });
            state.askpass = Some(crate::state::AskpassState::new(
                crate::state::AskpassPrompt {
                    id: 1,
                    session: "reconnect".into(),
                    attach_epoch: Some(state.runtime_epoch),
                    connect_epoch: None,
                    kind: crate::session::remote::AskpassKind::Secret,
                    prompt: "user@workbox's password:".into(),
                    error: None,
                },
            ));
            backend.render();

            let frame = backend.capture_frame().to_fixed_grid();
            assert!(
                frame.contains("SSH · user@workbox's password"),
                "askpass must be visible above reconnect chrome, got:\n{frame}"
            );
            assert!(
                !frame.contains("reconnecting"),
                "reconnect overlay must yield to askpass, got:\n{frame}"
            );
        });
    }

    #[test]
    fn unreachable_remote_session_shows_offline_modal() {
        crate::test_support::on_large_stack(|| {
            let mut backend = tui_lipan::TestBackend::new(crate::AppRoot::default());
            backend.set_viewport(tui_lipan::Rect {
                x: 0,
                y: 0,
                w: 100,
                h: 30,
            });
            let state = backend.state_mut();
            state.show_session_picker = false;
            state.session_picker = None;
            state.current_mut().session_name = Some("dev".into());
            state.current_mut().remote_host = Some("workbox".into());
            state.current_mut().pending_session_attach = None;
            state.current_mut().connection = crate::state::ConnectionState::Unreachable;
            backend.render();

            let frame = backend.capture_frame().to_fixed_grid();
            assert!(
                frame.contains("Session · dev"),
                "expected offline session modal, got:\n{frame}"
            );
            assert!(
                frame.contains("offline"),
                "expected offline token, got:\n{frame}"
            );
            assert!(
                frame.contains("reconnect"),
                "expected reconnect hint, got:\n{frame}"
            );
        });
    }

    /// The modal's top-left corner glyph and its title cell, on the row carrying `title`.
    fn modal_corner_and_title_fg(
        frame: &tui_lipan::capture::CapturedFrame,
        title: &str,
    ) -> (tui_lipan::Color, tui_lipan::Color) {
        let lines = frame.to_fixed_grid_lines();
        let (row, line) = lines
            .iter()
            .enumerate()
            .find(|(_, line)| line.contains(title))
            .unwrap_or_else(|| panic!("expected {title:?}, got:\n{}", lines.join("\n")));
        let corner = line.chars().position(|ch| ch != ' ').expect("modal corner");
        let title_byte = line.find(title).expect("modal title");
        let title_col = line[..title_byte].chars().count();
        (
            frame.cell(corner as u16, row as u16).fg,
            frame.cell(title_col as u16, row as u16).fg,
        )
    }

    #[test]
    fn lost_remote_session_modal_uses_error_chrome() {
        crate::test_support::on_large_stack(|| {
            let mut backend = tui_lipan::TestBackend::new(crate::AppRoot::default());
            backend.set_viewport(tui_lipan::Rect {
                x: 0,
                y: 0,
                w: 100,
                h: 30,
            });
            let state = backend.state_mut();
            state.show_session_picker = false;
            state.session_picker = None;
            state.current_mut().session_name = Some("dev".into());
            state.current_mut().remote_host = Some("workbox".into());
            state.current_mut().pending_session_attach = None;
            state.current_mut().connection = crate::state::ConnectionState::Unreachable;
            let error = state.theme.status.error;
            backend.render();

            let frame = backend.capture_frame();
            let (corner, title) = modal_corner_and_title_fg(&frame, "Session · dev");
            assert_ne!(corner, error, "an offline session keeps the shared chrome");
            assert_ne!(title, error, "an offline session keeps the shared chrome");

            backend.state_mut().current_mut().remote_session_lost = true;
            backend.render();

            let frame = backend.capture_frame();
            assert!(
                frame.to_fixed_grid().contains("Session lost"),
                "expected lost status, got:\n{}",
                frame.to_fixed_grid()
            );
            let (corner, title) = modal_corner_and_title_fg(&frame, "Session · dev");
            assert_eq!(corner, error, "a lost session's border reads as an error");
            assert_eq!(title, error, "a lost session's title reads as an error");
        });
    }
}

fn search_palette_active_item_style() -> Style {
    Style::new()
        .fg(Color::Yellow)
        .bold()
        .contrast_policy(ContrastPolicy::BlackOrWhite)
}

fn search_palette_item_match_style(theme: &Theme) -> Style {
    Style::new().fg(theme.status.info).bold()
}

/// Shared modal chrome for every overlay: a configured picker border, a chrome-colored title, and
/// the surface-element background fill so overlays read as solid panels over the workspace.
/// Content owns its padding: shared hint rows already supply their own inset and no bottom gap.
pub(crate) fn overlay_border_style(ctx: &Context<AppRoot>) -> BorderStyle {
    ctx.state.config.pane.picker_border_style.to_border_style()
}

/// Attach the GPU-composited backdrop dim to a modal on multi-surface desktop hosts so surface 0
/// does not repaint cells when opening or closing the dialog. It dims text as well as
/// backgrounds, as a terminal host's merged dim does.
pub(crate) fn with_desktop_modal_backdrop(ctx: &Context<AppRoot>, modal: Modal) -> Modal {
    if animation::host_composited_modal_backdrop(ctx) {
        modal.backdrop_style(desktop_modal_backdrop())
    } else {
        modal
    }
}

/// How a desktop host darkens everything behind a dialog.
pub(crate) fn desktop_modal_backdrop() -> Style {
    Style::new().dim_by(0.35)
}

/// Keep the theme's border color. Ask the renderer to adjust only the label against the
/// dialog surface, unless its style already specifies a contrast policy.
fn modal_title_style(style: Style) -> Style {
    style
        .bold()
        .contrast_policy(style.contrast_policy.unwrap_or(ContrastPolicy::Wcag))
}

pub(crate) fn styled_modal(ctx: &Context<AppRoot>, title: &str, width: u16) -> Modal {
    let theme = &ctx.state.theme;
    let modal = Modal::new()
        .title(title.to_string())
        .title_style(modal_title_style(rozi_chrome(theme)))
        .width(Length::Px(width))
        .border_style(overlay_border_style(ctx))
        .frame_style(Style::new().bg(theme.surface.element))
        .padding(0);
    with_desktop_modal_backdrop(ctx, modal)
}

/// Recolor a modal's chrome (border and title) to the error accent so the whole dialog reads as a
/// failure or an armed action. The modal captures focus when it opens, so `focus_style` repeats
/// the accent or the theme focus role repaints the border.
pub(crate) fn error_modal_chrome(theme: &Theme, modal: Modal) -> Modal {
    status_modal_chrome(theme, modal, theme.status.error)
}

/// A modal whose frame and title wear a status colour, whether or not anything in it has focus:
/// the card itself is the news, such as an update that just finished.
pub(crate) fn status_modal_chrome(theme: &Theme, modal: Modal, color: Color) -> Modal {
    let frame = Style::new().bg(theme.surface.element).fg(color);
    modal
        .frame_style(frame)
        .focus_style(frame)
        .title_style(modal_title_style(Style::new().fg(color)))
}

/// Shared cap for command-palette-shaped overlays (`OverlayPalette`, theme picker, install
/// prompt). Nested cards pass this to [`nested_action_palette_modal`] so they sit one row below.
pub(crate) const ACTION_PALETTE_MAX_HEIGHT_PERCENT: u16 = 65;

/// The command palette / theme picker modal: shared chrome, content-sized, no inner padding
/// (the `SearchPalette` manages its own). The modal hugs its content so filtering to a few
/// matches shrinks it, but is capped at 65% of the viewport (the inner list scrolls past that);
/// `reserve_height` keeps the modal's top edge fixed as it shrinks below the cap instead of
/// re-centering, so the palette does not drift while you type.
pub(crate) fn action_palette_modal(ctx: &Context<AppRoot>, title: &str) -> Modal {
    action_palette_modal_with_width(ctx, title, 60)
}

/// A card stacked on a list overlay (Change keybinding / Reset all on Keybindings, Terminal
/// padding on Settings, Install extension on Extensions). See [`stack_modal`].
pub(crate) fn nested_action_palette_modal(
    ctx: &Context<AppRoot>,
    title: &str,
    parent_reserve_percent: u16,
) -> Modal {
    stack_modal(
        ctx,
        action_palette_modal(ctx, title),
        parent_reserve_percent,
        1,
    )
}

/// Layer `modal` over the overlay it was opened from, `layers` cards above the list overlay at the
/// bottom of the stack. Every layered modal goes through here, so none can skip either half:
///
/// - Placement: portals pin their top at `(viewport - reserve_height) / 2`, so two fewer reserved
///   rows per layer drop the card's top one row below the one beneath instead of sharing it.
/// - Backdrop: everything already on screen recedes once more, so the card in front is the one that
///   reads as active.
pub(crate) fn stack_modal(
    ctx: &Context<AppRoot>,
    modal: Modal,
    parent_reserve_percent: u16,
    layers: u16,
) -> Modal {
    stack_preview_modal(ctx, modal, parent_reserve_percent, layers)
        .backdrop_style(receding_backdrop(ctx))
}

/// [`stack_modal`] without the backdrop, for the one kind of layered card that must not dim: an
/// editor whose job is to preview its value live on the panes behind it, such as Unfocused dim or a
/// Quick setup theme. A tint would change exactly what the user is judging.
pub(crate) fn stack_preview_modal(
    ctx: &Context<AppRoot>,
    modal: Modal,
    parent_reserve_percent: u16,
    layers: u16,
) -> Modal {
    modal.reserve_height(stacked_reserve(ctx, parent_reserve_percent, layers))
}

/// How far a dialog behind another one recedes: the same half-strength Settings fades by behind
/// the padding editor, so a stack of two dialogs reads the same wherever it occurs.
const BACKDROP_RECESSION: f32 = 0.5;

/// The backdrop of a dialog stacked on another one: everything already on screen beneath it fades
/// once more. Desktop hosts can composite the dim directly.
pub(crate) fn receding_backdrop(ctx: &Context<AppRoot>) -> Style {
    if animation::host_composited_modal_backdrop(ctx) {
        desktop_modal_backdrop()
    } else {
        receding_tint(&ctx.state.theme)
    }
}

/// Everything beneath faded by [`BACKDROP_RECESSION`] toward the theme's scrim.
pub(crate) fn receding_tint(theme: &Theme) -> Style {
    Style::new().tint_by(theme.scrim(None), BACKDROP_RECESSION)
}

/// The reserved height that pins a card `layers` rows below the top of the list overlay at the
/// bottom of the stack, whose band is `parent_reserve_percent`: two rows fewer per layer.
fn stacked_reserve(ctx: &Context<AppRoot>, parent_reserve_percent: u16, layers: u16) -> Length {
    let parent_band = Length::Percent(parent_reserve_percent).resolve(ctx.viewport().h, 0);
    Length::Px(parent_band.saturating_sub(2 * layers))
}

pub(crate) fn action_palette_modal_with_width(
    ctx: &Context<AppRoot>,
    title: &str,
    width: u16,
) -> Modal {
    styled_modal(ctx, title, width)
        .animation(animation::picker_animation_for_ctx(ctx))
        .height(Length::Auto)
        .max_height(Length::Percent(ACTION_PALETTE_MAX_HEIGHT_PERCENT))
        .reserve_height(Length::Percent(ACTION_PALETTE_MAX_HEIGHT_PERCENT))
        .padding(0)
}

pub(crate) fn canvas_rect_to_root(rect: FloatRect, top_chrome: u16) -> FloatRect {
    FloatRect {
        y: rect.y + f32::from(top_chrome),
        ..rect
    }
}

/// Persistent Rozi chrome: headers, directory names, section titles.
pub(crate) fn rozi_chrome(theme: &Theme) -> Style {
    crate::state::rozi_style(theme)
}

/// [`rozi_chrome`] reduced to a foreground, for text drawn over a surface fill.
pub(crate) fn rozi_fg(theme: &Theme) -> Style {
    fg_only(&rozi_chrome(theme))
}

/// A theme `Style` reduced to just its foreground, so text paints over the modal fill
/// instead of carrying the role's own background (which would draw a stray colored block).
pub(crate) fn fg_only(style: &Style) -> Style {
    style
        .fg
        .map(|paint| Style::new().fg(paint.color()))
        .unwrap_or_default()
}

#[cfg(test)]
mod pane_layer_tests {
    use crate::AppRoot;
    use crate::layout::anim::PaneAnimationStyle;
    use crate::layout::model::{LayoutKind, SplitAxis};
    use crate::layout::tiling::DwindleTree;
    use crate::state::{Pane, SharedSessionState};
    use tui_lipan::TestBackend;
    use tui_lipan::{FloatRect, Rect};

    fn smaller_follower_backend(
        pane_count: u32,
        layout_kind: LayoutKind,
        tile_tree: Option<DwindleTree>,
        canonical_canvas: (u16, u16),
    ) -> TestBackend<AppRoot> {
        crate::test_support::isolate_user_dirs();
        let mut backend = TestBackend::new(AppRoot::default());
        backend.set_viewport(Rect {
            x: 0,
            y: 0,
            w: 80,
            h: 24,
        });
        {
            let state = backend.state_mut();
            state.config.animations.enabled = false;
            state.config.pane.show_workbar = false;
            state.config.pane.show_titles = false;

            let workspace = &mut state.current_mut().workspaces[0];
            workspace.layout_kind = layout_kind;
            workspace.panes.clear();
            workspace.tile_tree = tile_tree;
            for id in 1..=pane_count {
                let mut pane = Pane::new(id, 100, FloatRect::default());
                pane.opening = false;
                pane.terminal_active = true;
                workspace.panes.push(pane);
            }
            workspace.focused_pane = Some(2);
            state.current_mut().focused_pane = Some(2);

            let mut shared = SharedSessionState::new(1);
            shared.controller = Some(2);
            shared.canonical_canvas = Some(canonical_canvas);
            state.current_mut().shared = Some(shared);
        }
        backend
    }

    fn border_columns(line: &str, glyph: char) -> Vec<usize> {
        line.chars()
            .enumerate()
            .filter_map(|(column, found)| (found == glyph).then_some(column))
            .collect()
    }

    /// Full-app view tests need more stack space than the default test thread provides.

    #[test]
    fn a_closing_pane_is_drawn_above_the_neighbour_taking_its_space() {
        // Renders the whole app, a view tree deeper than the default test stack holds.
        crate::test_support::on_large_stack(
            a_closing_pane_is_drawn_above_the_neighbour_taking_its_space_body,
        );
    }

    fn a_closing_pane_is_drawn_above_the_neighbour_taking_its_space_body() {
        for style in [
            PaneAnimationStyle::Scale,
            PaneAnimationStyle::Slide,
            PaneAnimationStyle::Portal,
            PaneAnimationStyle::Scan,
        ] {
            for border_mode in [
                crate::pane::chrome::PaneBorderMode::Separate,
                crate::pane::chrome::PaneBorderMode::Merged,
                crate::pane::chrome::PaneBorderMode::Dividers,
                crate::pane::chrome::PaneBorderMode::None,
            ] {
                crate::test_support::isolate_user_dirs();
                let mut backend = TestBackend::new(AppRoot::default());
                backend.set_viewport(Rect {
                    x: 0,
                    y: 0,
                    w: 100,
                    h: 30,
                });
                let (closing, survivor) = {
                    let state = backend.state_mut();
                    state.config.animations.pane_open_style = style;
                    state.config.animations.pane_close_style = style;
                    state.config.pane.border_mode = border_mode;
                    state.config.animations.geometry_duration =
                        std::time::Duration::from_millis(900);
                    state.config.confirm.close_pane = false;
                    let mut neighbour = Pane::new(2, 100, FloatRect::default());
                    neighbour.opening = false;
                    neighbour.opening_animation = None;
                    let workspace = state.active_workspace_mut();
                    workspace.panes.push(neighbour);
                    crate::layout::tiling::append_tiled_window(workspace, 2);
                    workspace.panes[0].opening = false;
                    workspace.panes[0].opening_animation = None;
                    let key = |pane: &Pane| super::pane_window_key(pane.id, pane.pty_generation);
                    (key(&workspace.panes[0]), key(&workspace.panes[1]))
                };
                backend.render();
                backend.advance(std::time::Duration::from_millis(1000));
                backend.render();

                backend
                    .dispatch(crate::Msg::RunAction(crate::input::Action::Close))
                    .expect("close the focused pane");
                backend.advance(std::time::Duration::from_millis(300));
                backend.render();

                let order = |key: &str| {
                    backend
                        .capture_ui_snapshot()
                        .widgets
                        .iter()
                        .position(|widget| widget.key.as_ref().is_some_and(|k| k.as_ref() == key))
                };
                let closing_at = order(&closing)
                    .unwrap_or_else(|| panic!("{style:?}: the closing pane is still rendered"));
                let survivor_at = order(&survivor)
                    .unwrap_or_else(|| panic!("{style:?}: the surviving pane is still rendered"));
                assert!(
                    closing_at > survivor_at,
                    "{style:?}: the closing pane must paint after the tile taking its space, \
                 got closing at {closing_at} and survivor at {survivor_at}"
                );
            }
        }
    }

    #[test]
    fn a_smaller_follower_keeps_a_split_border_on_the_viewport_edge() {
        // Renders the whole app, a view tree deeper than the default test stack holds.
        crate::test_support::on_large_stack(
            a_smaller_follower_keeps_a_split_border_on_the_viewport_edge_body,
        );
    }

    fn a_smaller_follower_keeps_a_split_border_on_the_viewport_edge_body() {
        // The narrow first pane is clipped just left of the follower. With the canonical origin
        // snapped to -28, pane 2's left frame lands exactly on local column zero.
        let mut backend = smaller_follower_backend(
            2,
            LayoutKind::Dwindle,
            Some(DwindleTree::Split {
                axis: SplitAxis::Horizontal,
                ratio: 0.1,
                first: Box::new(DwindleTree::Leaf(1)),
                second: Box::new(DwindleTree::Leaf(2)),
            }),
            (135, 25),
        );

        backend.render();
        let lines = backend.capture_frame().to_fixed_grid_lines();
        assert_eq!(
            lines[12].chars().next(),
            Some('│'),
            "the clipped split border drifted off the viewport edge:\n{}",
            lines.join("\n")
        );

        let bounds = super::follower_letterbox_bounds(
            backend.state(),
            Rect {
                x: 0,
                y: 0,
                w: 80,
                h: 24,
            },
        );
        assert_eq!((bounds.x, bounds.y), (-28.0, -1.0));
    }

    #[test]
    fn a_smaller_follower_keeps_equal_gaps_between_visible_columns() {
        // Renders the whole app, a view tree deeper than the default test stack holds.
        crate::test_support::on_large_stack(
            a_smaller_follower_keeps_equal_gaps_between_visible_columns_body,
        );
    }

    fn a_smaller_follower_keeps_equal_gaps_between_visible_columns_body() {
        let mut backend = smaller_follower_backend(3, LayoutKind::Columns, None, (135, 25));

        backend.render();
        let lines = backend.capture_frame().to_fixed_grid_lines();
        let borders = border_columns(&lines[12], '│');
        let gap_widths = borders
            .windows(2)
            .map(|pair| pair[1] - pair[0])
            .filter(|distance| *distance <= 3)
            .collect::<Vec<_>>();
        assert_eq!(
            gap_widths,
            vec![2, 2],
            "expected two visible pane gaps:\n{}",
            lines.join("\n")
        );
    }

    #[test]
    fn a_smaller_follower_keeps_visible_border_segments_without_reframing_clipped_edges() {
        // Renders the whole app, a view tree deeper than the default test stack holds.
        crate::test_support::on_large_stack(
            a_smaller_follower_keeps_visible_border_segments_without_reframing_clipped_edges_body,
        );
    }

    fn a_smaller_follower_keeps_visible_border_segments_without_reframing_clipped_edges_body() {
        let mut backend = smaller_follower_backend(
            3,
            LayoutKind::Dwindle,
            Some(DwindleTree::Split {
                axis: SplitAxis::Horizontal,
                ratio: 0.5,
                first: Box::new(DwindleTree::Leaf(1)),
                second: Box::new(DwindleTree::Split {
                    axis: SplitAxis::Vertical,
                    ratio: 0.5,
                    first: Box::new(DwindleTree::Leaf(2)),
                    second: Box::new(DwindleTree::Leaf(3)),
                }),
            }),
            (95, 31),
        );

        backend.render();
        let lines = backend.capture_frame().to_fixed_grid_lines();
        let message = || {
            format!(
                "visible border segments were erased or clipped panes were reframed:\n{}",
                lines.join("\n")
            )
        };
        assert!(
            lines.iter().all(|line| line.starts_with(' ')),
            "{}",
            message()
        );
        assert!(lines[11].contains("│ ╰"), "{}", message());
        assert!(lines[11].ends_with('─'), "{}", message());
        assert!(lines[12].contains("│ ╭"), "{}", message());
        assert!(lines[12].ends_with('─'), "{}", message());
        let verticals = border_columns(&lines[13], '│');
        assert_eq!(verticals, vec![38, 40], "{}", message());
    }
}
