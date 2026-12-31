use tui_lipan::prelude::*;
use tui_lipan::style::ThemeRole;
use tui_lipan::utils::color_contrast::{readable_text_color, readable_text_color_black_or_white};
use tui_lipan::{CaretPalette, CaretShape, TerminalColorPalette, ThemeWatcher};

use crate::config::BadgeColor;
use crate::ops::focus::request_theme_picker_focus;
use crate::state::{AlertPaint, Mode, State, ThemePairSlot, ThemePickerPreview, ensure_rozi_color};
use crate::{AppRoot, Msg, schedule_theme_tick};

/// Resolve the client cursor preference onto a caret palette without mutating the stored theme.
fn resolved_caret_palette(
    mut caret: CaretPalette,
    blink: crate::config::CursorBlink,
    host: Option<tui_lipan::style::TerminalCursorStyle>,
) -> CaretPalette {
    if let Some(blinking) = blink
        .override_blinking()
        .or(host.map(|style| style.blinking))
    {
        // TerminalDefault couples shape and blink. Resolve its shape before overriding blink.
        if caret.shape == CaretShape::TerminalDefault {
            caret.shape = host.map_or(CaretShape::Block, |style| style.shape);
        }
        caret.blinking = blinking;
    }
    caret
}

/// Keep the framework's app-wide theme aligned with `state.theme`, the active cursor-blink
/// policy, and translucent host-background passthrough so toasts, portals, DevTools, and every
/// subtree share one live theme without a root `ThemeProvider`.
pub(crate) fn sync_app_theme(ctx: &mut Context<AppRoot>) {
    let desired_caret = resolved_caret_palette(
        ctx.state.theme.caret,
        ctx.state.config.cursor.blink,
        ctx.host_cursor_style(),
    );
    let original_caret = std::mem::replace(&mut ctx.state.theme.caret, desired_caret);
    let already_synced = *ctx.theme_ref() == ctx.state.theme;
    if !already_synced {
        ctx.set_theme(ctx.state.theme.clone());
    }
    ctx.state.theme.caret = original_caret;

    let passthrough = ctx
        .host_terminal_colors()
        .map(|colors| colors.bg)
        .filter(|bg| ctx.state.theme.surface.backdrop == *bg);
    ctx.set_host_default_background(passthrough);
}

/// Apply the current backdrop policy and terminal pane palette to a freshly resolved theme.
pub(crate) fn apply_resolved_theme(ctx: &mut Context<AppRoot>, theme: Theme) {
    install_theme(ctx, theme, true);
}

/// Paint `theme` after backdrop policy. `retain` keeps the pre-policy theme so a later backdrop
/// or host-color change can reapply policy when the file no longer parses. A picker preview
/// passes `false`: cancelling restores the theme that was active, and the source stays with it.
fn install_theme(ctx: &mut Context<AppRoot>, theme: Theme, retain: bool) {
    if retain {
        ctx.state.theme_source = theme.clone();
    }
    let host_bg = ctx.host_terminal_colors().map(|colors| colors.bg);
    let follow_terminal = ctx.state.config.pane.background_follows_terminal
        && ctx.state.config.input.frontend == crate::config::InputFrontend::Terminal;
    let mut theme = apply_backdrop_policy(theme, host_bg, follow_terminal);
    ctx.state.theme = if ctx.state.config.desktop_effects == crate::config::DesktopEffects::Full {
        apply_default_overlay_chrome(theme)
    } else {
        theme.overlay_chrome = Default::default();
        theme
    };
    apply_terminal_palette_to_state(&mut ctx.state);
}

/// Watch a custom theme file for live reloads; returns `true` when the tick loop needs starting.
pub(crate) fn install_theme_watcher(
    ctx: &mut Context<AppRoot>,
    watch_path: Option<&std::path::Path>,
) -> bool {
    let had_watcher = ctx.state.theme_watcher.is_some();
    ctx.state.theme_watcher = None;
    let Some(path) = watch_path else {
        return false;
    };
    match ThemeWatcher::with_loader(path.to_path_buf(), crate::config::load_custom_theme) {
        Ok(watcher) => {
            ctx.state.theme_watcher = Some(watcher);
            !had_watcher
        }
        Err(err) => {
            crate::pane::pty_events::notify_error(ctx, "Theme watch failed", err.to_string());
            false
        }
    }
}

/// Set rozi's subdued caret default while leaving explicit theme `[caret]` colors intact.
pub(crate) fn apply_default_caret_palette(theme: Theme) -> Theme {
    let accent_color = theme
        .role(ThemeRole::Accent)
        .resolved_fg()
        .filter(|color| !color.is_sentinel());
    if theme.caret.color != accent_color {
        return theme;
    }

    let caret_color = theme
        .role(ThemeRole::Base)
        .resolved_fg()
        .filter(|color| !color.is_sentinel())
        .map(|text| accent_color.map_or(text, |accent| text.blend_toward(accent, 0.40)))
        .or(accent_color);
    theme.caret_color(caret_color)
}

/// Apply the `pane.background_follows_terminal` preference on top of a freshly resolved theme,
/// then concretize its backdrop through the framework theme helper.
///
/// When `follow_terminal` is set, `surface.backdrop` is pinned to the transparency sentinel
/// regardless of what the active theme authored - including a preset or custom file that already
/// set a concrete color - so it always resolves to the host terminal's background. When unset,
/// the theme's own `backdrop` is left as authored (concrete, or a sentinel from a custom file);
/// `Theme::concretize_backdrop` still resolves any sentinel so nothing collapses to black.
/// Default desktop overlay chrome (rounded corners + soft/subtle shadows), under
/// `desktop.effects = "full"`. Ignored on terminal frontends; leaves custom themes that set their
/// own `overlay_chrome` intact.
pub(crate) fn apply_default_overlay_chrome(mut theme: Theme) -> Theme {
    if theme.overlay_chrome == tui_lipan::style::OverlayChromePalette::default() {
        use tui_lipan::style::{OverlayChrome, OverlayShadow};
        theme.overlay_chrome = tui_lipan::style::OverlayChromePalette {
            modal: Some(
                OverlayChrome::rounded(1.0).shadow(
                    OverlayShadow::soft()
                        .opacity(0.62)
                        .blur(2.6)
                        .offset(0.0, 0.75),
                ),
            ),
            popover: Some(
                OverlayChrome::rounded(0.8).shadow(
                    OverlayShadow::soft()
                        .opacity(0.58)
                        .blur(2.0)
                        .offset(0.0, 0.55),
                ),
            ),
            toast: Some(
                OverlayChrome::rounded(0.8).shadow(
                    OverlayShadow::soft()
                        .opacity(0.50)
                        .blur(1.8)
                        .offset(0.0, 0.45),
                ),
            ),
        };
    }
    theme
}

pub(crate) fn apply_backdrop_policy(
    theme: Theme,
    host_bg: Option<Color>,
    follow_terminal: bool,
) -> Theme {
    let mut theme = ensure_rozi_color(apply_default_caret_palette(theme));
    if follow_terminal {
        theme.surface.backdrop = Color::Backdrop;
    }
    theme.surface.backdrop = theme.concretize_backdrop(host_bg);
    theme
}

/// Re-resolve the active theme from `config.theme.name` and reapply the current backdrop
/// policy. Used when flipping `pane.background_follows_terminal` or when host colors change,
/// since the already-resolved `state.theme` may have had its `surface.backdrop` overwritten.
///
/// A custom file that no longer parses keeps the last theme that did. Policy is reapplied to
/// that theme, so an invalid edit does not fall through to Lipan.
pub(crate) fn reapply_active_theme(ctx: &mut Context<AppRoot>) -> Update {
    let configured_name = ctx.state.config.theme.name.clone();
    let resolved = resolve_configured(ctx, &configured_name);
    let theme = theme_to_install(ctx, &resolved, &configured_name);
    let start_tick = sync_theme_watcher(ctx, resolved.watch_path.as_deref());
    apply_resolved_theme(ctx, theme);
    if start_tick {
        Update::full_with_command(schedule_theme_tick(ctx.link()))
    } else {
        Update::full()
    }
}

pub(crate) fn resolve_configured(
    ctx: &Context<AppRoot>,
    name: &str,
) -> crate::config::ResolvedTheme {
    let theme = &ctx.state.config.theme;
    let desktop = matches!(
        ctx.state.config.input.frontend,
        crate::config::InputFrontend::Desktop | crate::config::InputFrontend::MacosDesktop
    )
    .then_some(crate::config::DesktopSystemTheme {
        scheme: ctx.host_color_scheme(),
        dark: theme.dark.as_str(),
        light: theme.light.as_str(),
    });
    crate::config::resolve_theme_with(name, ctx.host_terminal_colors(), desktop)
}

fn sync_theme_watcher(ctx: &mut Context<AppRoot>, watch_path: Option<&std::path::Path>) -> bool {
    let unchanged = match (&ctx.state.theme_watcher, watch_path) {
        (Some(watcher), Some(path)) => watcher.path() == path,
        (None, None) => true,
        _ => false,
    };
    if unchanged {
        false
    } else {
        install_theme_watcher(ctx, watch_path)
    }
}

/// The theme a resolve should paint. A file that no longer parses keeps the cached theme when
/// `configured_name` is the one already active. Naming a different theme that does not parse
/// installs the Lipan fallback, the same as selecting it.
pub(crate) fn theme_to_install(
    ctx: &Context<AppRoot>,
    resolved: &crate::config::ResolvedTheme,
    configured_name: &str,
) -> Theme {
    if resolved.load_failed && configured_name == ctx.state.config.theme.name {
        ctx.state.theme_source.clone()
    } else {
        resolved.theme.clone()
    }
}

pub(crate) fn host_terminal_colors_changed(ctx: &mut Context<AppRoot>) -> Update {
    if ctx.host_terminal_colors().is_none() {
        return Update::none();
    }
    reapply_active_theme(ctx)
}

pub(crate) fn theme_tick(ctx: &mut Context<AppRoot>) -> Update {
    let Some(watcher) = ctx.state.theme_watcher.as_ref() else {
        return Update::none();
    };

    let mut newest_theme = None;
    while let Some(theme) = watcher.try_recv() {
        newest_theme = Some(theme);
    }
    let mut errors = Vec::new();
    while let Some(err) = watcher.try_recv_error() {
        errors.push(err);
    }

    for err in errors {
        ctx.link().send(Msg::ThemeError(err));
    }

    if let Some(theme) = newest_theme {
        apply_resolved_theme(ctx, theme);
        return Update::full_with_command(schedule_theme_tick(ctx.link()));
    }
    Update::command_only(schedule_theme_tick(ctx.link()))
}

pub(crate) fn open_theme_picker(ctx: &mut Context<AppRoot>) -> Update {
    open_theme_picker_for(ctx, ThemePairSlot::Active)
}

pub(crate) fn open_theme_picker_for(ctx: &mut Context<AppRoot>, slot: ThemePairSlot) -> Update {
    if ctx.state.theme_picker_preview.is_none() {
        ctx.state.theme_picker_preview = Some(ThemePickerPreview {
            theme: ctx.state.theme.clone(),
        });
    }
    ctx.state.theme_picker_slot = slot;
    // Open highlighting the configured theme for this slot; from here the highlight is user-owned
    // (see `theme_picker_selected`), so filtering no longer snaps back to this row.
    let current = theme_slot_name(&ctx.state.config.theme, slot);
    ctx.state.theme_picker_selected = picker_choices(ctx.state.theme_picker_slot)
        .iter()
        .position(|choice| choice.id() == current);
    ctx.state.show_theme_picker = true;
    // Opened from Settings' `Theme` row or Quick setup, cancelling returns there; opened
    // standalone (keybinding, palette) it leads back to the pane.
    ctx.state.overlay_return = if ctx.state.show_settings {
        Some(crate::state::OverlayOrigin::Settings)
    } else if ctx
        .state
        .tutorial
        .as_ref()
        .is_some_and(|t| t.stage == crate::state::TutorialStage::Setup)
    {
        Some(crate::state::OverlayOrigin::TutorialSetup)
    } else {
        None
    };
    ctx.state.keybindings = None;
    ctx.state.show_palette = false;
    ctx.state.show_settings = false;
    ctx.state.settings_number_editor = None;
    crate::update::discard_settings_choice(ctx);
    ctx.state.search = None;
    ctx.state.mode = Mode::Normal;
    request_theme_picker_focus(ctx);
    Update::full()
}

pub(crate) fn preview_theme(ctx: &mut Context<AppRoot>, index: Option<usize>) -> Update {
    if !ctx.state.show_theme_picker {
        return Update::none();
    }
    let Some(index) = index else {
        restore_theme_preview(ctx);
        return Update::full();
    };
    let choices = picker_choices(ctx.state.theme_picker_slot);
    let Some(choice) = choices.get(index) else {
        return Update::none();
    };
    // Remember the highlighted row so the palette stays on it across query changes.
    ctx.state.theme_picker_selected = Some(index);
    if ctx.state.theme_picker_preview.is_none() {
        ctx.state.theme_picker_preview = Some(ThemePickerPreview {
            theme: ctx.state.theme.clone(),
        });
    }
    let resolved = resolve_configured(ctx, &choice.id()).theme;
    install_theme(ctx, resolved, false);
    Update::full()
}

fn restore_theme_preview(ctx: &mut Context<AppRoot>) {
    if let Some(preview) = ctx.state.theme_picker_preview.take() {
        ctx.state.theme = preview.theme;
        apply_terminal_palette_to_state(&mut ctx.state);
    }
    ctx.state.theme_picker_selected = None;
}

pub(crate) fn cancel_theme_picker(ctx: &mut Context<AppRoot>) {
    ctx.state.theme_picker_slot = ThemePairSlot::Active;
    restore_theme_preview(ctx);
    ctx.state.show_theme_picker = false;
    ctx.state.commands_dirty = true;
}

/// Picking a theme finishes the errand it was opened for, so it leaves the whole dialog stack —
/// including Settings when it was raised there — rather than stepping back one level into a dialog
/// the user is done with. Cancelling still returns to Settings.
fn close_after_theme_pick(ctx: &mut Context<AppRoot>) -> Update {
    if matches!(
        ctx.state.overlay_return,
        Some(crate::state::OverlayOrigin::TutorialSetup)
    ) {
        return crate::ops::overlay_return::finish(ctx);
    }
    crate::ops::overlay_return::leave(ctx);
    crate::ops::focus::request_current_pane_focus(ctx);
    Update::full()
}

pub(crate) fn select_theme(ctx: &mut Context<AppRoot>, index: usize) -> Update {
    let choices = picker_choices(ctx.state.theme_picker_slot);
    let Some(choice) = choices.get(index) else {
        ctx.state.theme_picker_slot = ThemePairSlot::Active;
        ctx.state.theme_picker_selected = None;
        ctx.state.show_theme_picker = false;
        ctx.state.commands_dirty = true;
        return close_after_theme_pick(ctx);
    };
    let name = choice.id();
    let slot = ctx.state.theme_picker_slot;
    ctx.state.theme_picker_slot = ThemePairSlot::Active;
    if slot != ThemePairSlot::Active {
        return select_paired_theme(ctx, slot, name);
    }
    let resolved = resolve_configured(ctx, &name);
    for warning in &resolved.warnings {
        crate::pane::pty_events::notify_error(ctx, "Theme warning", warning.clone());
    }

    // Watch the active theme's file only when it is a custom file; start the reload tick loop
    // if it was not already running (switching between custom files keeps it running).
    let start_tick = install_theme_watcher(ctx, resolved.watch_path.as_deref());

    ctx.state.config.theme.name = name.clone();
    apply_resolved_theme(ctx, resolved.theme);
    ctx.state.theme_picker_preview = None;
    ctx.state.theme_picker_selected = None;
    ctx.state.show_theme_picker = false;
    ctx.state.commands_dirty = true;
    let closed = close_after_theme_pick(ctx);
    if let Err(err) = crate::config::persist_theme_name(&name) {
        crate::pane::pty_events::notify_error(ctx, "Theme not saved", err);
    }

    if start_tick {
        Update::full_with_command(schedule_theme_tick(ctx.link()))
    } else {
        closed
    }
}

pub(crate) fn picker_choices(slot: ThemePairSlot) -> Vec<crate::config::ThemeChoice> {
    let mut choices = crate::config::theme_choices();
    // The automatic choice cannot be its own dark or light theme.
    if slot != ThemePairSlot::Active {
        choices.retain(|choice| !matches!(choice, crate::config::ThemeChoice::System));
    }
    choices
}

pub(crate) fn theme_slot_name(theme: &crate::config::ThemeConfig, slot: ThemePairSlot) -> &str {
    match slot {
        ThemePairSlot::Active => theme.name.as_str(),
        ThemePairSlot::Dark => theme.dark.as_str(),
        ThemePairSlot::Light => theme.light.as_str(),
    }
}

fn select_paired_theme(ctx: &mut Context<AppRoot>, slot: ThemePairSlot, name: String) -> Update {
    match slot {
        ThemePairSlot::Dark => ctx.state.config.theme.dark.clone_from(&name),
        ThemePairSlot::Light => ctx.state.config.theme.light.clone_from(&name),
        ThemePairSlot::Active => {}
    }
    ctx.state.theme_picker_preview = None;
    ctx.state.theme_picker_selected = None;
    ctx.state.show_theme_picker = false;
    ctx.state.commands_dirty = true;
    ctx.state.settings_selected = Some(match slot {
        ThemePairSlot::Dark => crate::state::SettingsAction::ThemeDark,
        ThemePairSlot::Light => crate::state::SettingsAction::ThemeLight,
        ThemePairSlot::Active => crate::state::SettingsAction::Theme,
    });
    let configured_name = ctx.state.config.theme.name.clone();
    let resolved = resolve_configured(ctx, &configured_name);
    let theme = theme_to_install(ctx, &resolved, &configured_name);
    let start_tick = sync_theme_watcher(ctx, resolved.watch_path.as_deref());
    apply_resolved_theme(ctx, theme);
    for warning in &resolved.warnings {
        crate::pane::pty_events::notify_error(ctx, "Theme warning", warning.clone());
    }
    let key = match slot {
        ThemePairSlot::Dark => "dark",
        ThemePairSlot::Light => "light",
        ThemePairSlot::Active => "name",
    };
    if let Err(err) = crate::config::persist_theme_key(key, &name) {
        crate::pane::pty_events::notify_error(ctx, "Theme not saved", err);
    }
    let restored = crate::ops::overlay_return::finish(ctx);
    if start_tick {
        Update::full_with_command(schedule_theme_tick(ctx.link()))
    } else {
        restored
    }
}

pub(crate) fn apply_terminal_palette_to_state(state: &mut State) -> bool {
    // Bound to a local clone rather than `&state.theme`: the loop below mutably borrows the whole
    // `State` through `current_mut()`, so a live `&state.theme` borrow would conflict.
    let theme_owned = state.theme.clone();
    let theme = &theme_owned;
    let client = state.current().session_client.clone();
    let scratch_client = state.scratch_client();
    let highlight_focused_background = state.config.pane.highlight_focused_background;
    let mut changed = false;
    let active_index = state.current().active_workspace;
    let active_focus = state.current().focused_pane;
    for (index, workspace) in state.current_mut().workspaces.iter_mut().enumerate() {
        let focused_pane = if index == active_index {
            active_focus
        } else {
            workspace.focused_pane
        };
        for pane in &mut workspace.panes {
            let background = pane_frame_background(
                theme,
                focused_pane == Some(pane.id),
                highlight_focused_background,
            );
            let palette = TerminalColorPalette::from_theme(theme, background);
            let pane_changed = pane.terminal.set_palette(palette);
            changed |= pane_changed;
            if pane_changed && let Some(client) = &client {
                client.set_palette(pane.id, pane.pty_generation, false, palette);
            }
        }
    }
    for scratch in &mut state.scratch.panes {
        let focused = state.scratch.focused_pane == Some(scratch.id);
        let palette = TerminalColorPalette::from_theme(
            theme,
            pane_frame_background(theme, focused, highlight_focused_background),
        );
        let pane_changed = scratch.terminal.set_palette(palette);
        changed |= pane_changed;
        if pane_changed && let Some(client) = &scratch_client {
            client.set_palette(scratch.id, scratch.pty_generation, true, palette);
        }
    }
    if let Some(preview) = state.tutorial_preview.as_mut() {
        let focused_pane = preview.focused_pane;
        for pane in &mut preview.panes {
            let focused = focused_pane == Some(pane.id);
            let palette = TerminalColorPalette::from_theme(
                theme,
                pane_frame_background(theme, focused, highlight_focused_background),
            );
            changed |= pane.terminal.set_palette(palette);
        }
    }
    changed
}

pub(crate) fn pane_frame_background(
    theme: &Theme,
    focused: bool,
    highlight_focused_background: bool,
) -> Color {
    if focused && highlight_focused_background {
        theme.surface.panel
    } else {
        theme.surface.backdrop
    }
}

pub(crate) fn pane_focus_color(theme: &Theme) -> Color {
    theme
        .extension::<crate::state::RoziChrome>()
        .and_then(|chrome| chrome.pane_focus)
        .unwrap_or(theme.border_active)
}

pub(crate) fn pane_frame_foreground(
    theme: &Theme,
    focused: bool,
    highlight_focused_border: bool,
) -> Color {
    if focused && highlight_focused_border {
        return pane_focus_color(theme);
    }

    let border = theme
        .border
        .resolved_fg()
        .filter(|color| !color.is_sentinel())
        .or_else(|| {
            theme
                .muted
                .resolved_fg()
                .filter(|color| !color.is_sentinel())
        })
        .unwrap_or(theme.surface.menu);
    let background = theme.surface.backdrop;
    // Soften inactive chrome toward the canvas and limit its contrast relative to focus.
    // Thin strokes need a slightly larger minimum step on a light background.
    if chrome_color_animates(border) && chrome_color_animates(background) {
        let canvas = background.luminance();
        let delta = (border.luminance() - canvas).abs();
        let floor = if background.is_dark() { 0.085 } else { 0.095 };
        let limit = ((pane_focus_color(theme).luminance() - canvas).abs() * 0.38).clamp(0.10, 0.17);
        return if delta < floor {
            let ink = fallback_text_color(background);
            let target = canvas + if background.is_dark() { floor } else { -floor };
            border.blend_toward(
                ink,
                (target - border.luminance()) / (ink.luminance() - border.luminance()),
            )
        } else {
            background.blend_toward(border, (0.85 * delta).clamp(floor, limit) / delta)
        };
    }

    readable_chrome_color(
        border,
        background,
        theme
            .primary
            .resolved_fg()
            .filter(|color| !color.is_sentinel())
            .or_else(|| {
                theme
                    .muted
                    .resolved_fg()
                    .filter(|color| !color.is_sentinel())
            })
            .unwrap_or(Color::Gray),
    )
}

/// Resolve the shared `BadgeColor` vocabulary to its theme role. Workbar badges and pane alerts
/// intentionally use this one mapping so a role means the same thing on both surfaces.
///
/// The `accent` role paints `border_active`. On the Rozi theme that is the chrome rose, so title
/// and session chips match [`crate::state::RoziColor`]. Other presets lighten the active border,
/// and chips stay on that lighter color so they still match a focused pane edge.
pub(crate) fn badge_role_color(theme: &Theme, color: BadgeColor) -> Color {
    match color {
        BadgeColor::Accent => theme.border_active,
        BadgeColor::Info => theme.status.info,
        BadgeColor::Success => theme.status.success,
        BadgeColor::Warning => theme.status.warning,
        BadgeColor::Error => theme.status.error,
        BadgeColor::Neutral => theme.surface.menu,
        BadgeColor::Panel => theme.surface.panel,
    }
}

/// The light on a pane that receives a request or an answer: the theme color furthest from
/// `border_active`, which lights the sending pane. `info` alone would not do, since many themes use
/// their accent for it. Status colors other than `info` are left out, so an arriving message never
/// looks like a blocked, failed or finished agent.
pub(crate) fn handoff_receive_color(theme: &Theme) -> Color {
    let Some(sending) = theme.border_active.to_rgb() else {
        return theme.status.info;
    };
    let distance = |color: Color| {
        color.to_rgb().map(|color| {
            let square = |a: u8, b: u8| u32::from(a.abs_diff(b)).pow(2);
            square(color.0, sending.0) + square(color.1, sending.1) + square(color.2, sending.2)
        })
    };
    let icons = &theme.file_icons;
    [theme.status.info, icons.cyan, icons.blue, icons.purple]
        .into_iter()
        .max_by_key(|color| distance(*color))
        .unwrap_or(theme.status.info)
}

/// Readable peak color for an unfocused pane alert border.
pub(crate) fn pane_frame_alert_foreground(theme: &Theme, color: BadgeColor) -> Color {
    readable_chrome_color(
        badge_role_color(theme, color),
        pane_frame_background(theme, false, false),
        theme.status.warning,
    )
}

/// Readable alert trough, blended partway toward `neutral` so an alert never becomes quiet.
pub(crate) fn alert_trough(peak: Color, neutral: Color, background: Color, blend: f32) -> Color {
    readable_chrome_color(peak.blend_toward(neutral, blend), background, peak)
}

pub(crate) fn pane_frame_alert_trough(theme: &Theme, color: BadgeColor) -> Color {
    let peak = pane_frame_alert_foreground(theme, color);
    alert_trough(
        peak,
        pane_frame_foreground(theme, false, false),
        pane_frame_background(theme, false, false),
        crate::layout::anim::ALERT_PULSE_BLEND,
    )
}

/// Whether a chrome color target is safe to fade. Only truecolor (`Color::Rgb`) targets
/// animate; named/indexed palette colors snap so the terminal palette stays in control.
pub(crate) fn chrome_color_animates(target: Color) -> bool {
    matches!(target, Color::Rgb(..))
}

/// A chrome breathe can move only between distinct truecolor endpoints. Named/indexed palette
/// colors deliberately snap so terminal palette ownership remains intact.
pub(crate) fn chrome_colors_animate(peak: Color, trough: Color) -> bool {
    peak != trough && chrome_color_animates(peak) && chrome_color_animates(trough)
}

pub(crate) fn pane_frame_alert_can_pulse(theme: &Theme, color: BadgeColor) -> bool {
    chrome_colors_animate(
        pane_frame_alert_foreground(theme, color),
        pane_frame_alert_trough(theme, color),
    )
}

/// The peak background of a marked workspace tab: the panel surface tinted toward the alert role.
///
/// Tabs mark on background where pane borders mark on foreground. A pane border *is* a foreground
/// glyph, so colouring it is the only option; a tab is a filled region in a permanently visible bar,
/// where a recoloured glyph is too quiet to catch peripheral vision. Tinting rather than filling
/// keeps it short of the active tab's solid pill.
pub(crate) fn tab_alert_background(theme: &Theme, color: BadgeColor) -> Color {
    theme.surface.panel.blend_toward(
        badge_role_color(theme, color),
        crate::layout::anim::ALERT_TAB_TINT,
    )
}

/// The trough background: the plain panel surface, so the tab breathes between neutral and its role
/// colour. Unlike a pane border, reaching neutral loses nothing - the label is still there and the
/// tint is the whole signal, so only the tint comes and goes.
pub(crate) fn tab_alert_background_trough(theme: &Theme) -> Color {
    theme.surface.panel
}

/// The label colour a marked tab ends the breathe on: what the renderer's contrast policy would
/// pick for the *peak* tint, computed once here instead of per frame.
///
/// Leaving the policy to the renderer re-derives the foreground against whatever the background
/// holds mid-fade, so a label flips white then black as the tint crosses the readability threshold.
/// Resolving against the final background and animating toward that value turns the flip into the
/// same fade the background is already doing. The tab style pairs this with
/// `ContrastPolicy::Off` - without that the renderer would overwrite it again every frame.
pub(crate) fn tab_alert_foreground(theme: &Theme, color: BadgeColor) -> Color {
    tab_strip_fg(theme, tab_alert_background(theme, color))
}

fn label_override(theme: &Theme) -> Option<Color> {
    theme
        .extension::<crate::state::RoziChrome>()
        .and_then(|chrome| chrome.label)
}

/// Filled tabs and badges start with the same foreground and fallback as picker selections.
pub(crate) fn chrome_label_fg(theme: &Theme, background: Color) -> Color {
    let preferred = label_override(theme).unwrap_or(theme.surface.backdrop);
    readable_text_color_black_or_white(Some(preferred), background)
}

/// Inactive tabs keep the strip's hue, including both ends of a pulsing alert.
pub(crate) fn tab_strip_fg(theme: &Theme, background: Color) -> Color {
    let preferred = label_override(theme).unwrap_or(theme.surface.menu);
    readable_text_color(Some(preferred), background)
}

/// The label colour of an unmarked tab, and so the resting end of a marked tab's fade.
pub(crate) fn tab_foreground(theme: &Theme) -> Color {
    tab_strip_fg(theme, tab_alert_background_trough(theme))
}

/// Whether a marked tab's breathe can actually fade, for the channel that moves.
///
/// Derived from the endpoint pairs rather than hardcoding the background, because the two paints
/// move different channels: `background` fades the fill, `text` fades only the label. Requiring the
/// *unmoved* channel to be animatable would disable the breathe for no reason, and checking only the
/// background would let a palette-theme label snap mid-breathe under `text`.
pub(crate) fn tab_alert_can_pulse(theme: &Theme, color: BadgeColor, paint: AlertPaint) -> bool {
    let (peak_fg, peak_bg) = tab_alert_colors(theme, color, paint, true, false);
    let (trough_fg, trough_bg) = tab_alert_colors(theme, color, paint, true, true);
    let channel_ok =
        |peak: Color, trough: Color| peak == trough || chrome_colors_animate(peak, trough);
    (peak_fg != trough_fg || peak_bg != trough_bg)
        && channel_ok(peak_fg, trough_fg)
        && channel_ok(peak_bg, trough_bg)
}

/// The `(foreground, background)` a marked tab paints this frame.
///
/// Returned as a pair rather than two calls because the foreground is only correct *for its own
/// background*: computing them against different ends of the breathe is exactly the mismatch that
/// produces an unreadable label. A static tab rests on the peak, so it takes the peak's foreground.
pub(crate) fn tab_alert_colors(
    theme: &Theme,
    color: BadgeColor,
    paint: AlertPaint,
    pulse: bool,
    trough_phase: bool,
) -> (Color, Color) {
    let resting = (tab_foreground(theme), tab_alert_background_trough(theme));
    if pulse && trough_phase {
        return resting;
    }
    match paint {
        AlertPaint::Background => (
            tab_alert_foreground(theme, color),
            tab_alert_background(theme, color),
        ),
        // The label carries the alert and the tab stays flat, so the colour is read against the
        // untinted panel - the same contrast question, just a different background.
        AlertPaint::Text => (
            readable_text_color(
                Some(badge_role_color(theme, color)),
                tab_alert_background_trough(theme),
            ),
            resting.1,
        ),
    }
}

/// Label and fill endpoints for a Bar or Integrated title. One label color lasts the whole
/// pulse. A bright alert on a midtone theme may need a softer peak to keep both ends readable.
pub(crate) fn pane_title_colors(
    theme: &Theme,
    highlighted: bool,
    alert: Option<BadgeColor>,
) -> (Color, Color, Color) {
    let border = pane_frame_foreground(theme, highlighted, true);
    let base = if highlighted || chrome_color_animates(border) {
        border
    } else {
        theme.surface.element
    };
    if !highlighted
        && chrome_color_animates(base)
        && let Some(ink) = alert.map(|color| pane_frame_alert_foreground(theme, color))
        && chrome_color_animates(ink)
    {
        let trough = base.blend_toward(ink, 0.15);
        for amount in [0.30, 0.25, 0.20, 0.15] {
            let peak = base.blend_toward(ink, amount);
            let fg = pane_title_foreground(theme, false, peak);
            if readable_text_color(Some(fg), trough) == fg {
                return (fg, peak, trough);
            }
        }
    }
    (pane_title_foreground(theme, highlighted, base), base, base)
}

pub(crate) fn pane_title_foreground(theme: &Theme, focused: bool, background: Color) -> Color {
    let fallback = theme
        .primary
        .resolved_fg()
        .filter(|color| !color.is_sentinel())
        .unwrap_or_else(|| fallback_text_color(background));
    if !focused && chrome_color_animates(background) && chrome_color_animates(fallback) {
        return readable_text_color(Some(fallback), background);
    }
    let preferred = if focused {
        theme.surface.backdrop
    } else {
        fallback
    };
    readable_chrome_color(preferred, background, fallback)
}

pub(crate) fn pane_border_title_foreground(
    theme: &Theme,
    focused: bool,
    background: Color,
) -> Color {
    if focused {
        return readable_chrome_color(
            pane_focus_color(theme),
            background,
            theme
                .primary
                .resolved_fg()
                .filter(|color| !color.is_sentinel())
                .unwrap_or_else(|| fallback_text_color(background)),
        );
    }

    pane_title_foreground(theme, false, background)
}

/// The recording marker's colour over `background`: the theme's error colour where it reads, else
/// `fallback`, the text beside it. The glyph and the word carry the marker either way.
pub(crate) fn recording_marker_color(theme: &Theme, background: Color, fallback: Color) -> Color {
    readable_chrome_color(theme.status.error, background, fallback)
}

fn readable_chrome_color(preferred: Color, background: Color, fallback: Color) -> Color {
    let preferred = preferred.resolve(Color::Reset);
    if is_readable_chrome_pair(preferred, background) {
        return preferred;
    }

    let fallback = fallback.resolve(Color::Reset);
    if is_readable_chrome_pair(fallback, background) {
        return fallback;
    }

    fallback_text_color(background)
}

fn is_readable_chrome_pair(foreground: Color, background: Color) -> bool {
    if foreground == Color::Reset || background == Color::Reset {
        return false;
    }
    if foreground == background {
        return false;
    }
    (foreground.luminance() - background.luminance()).abs() >= 0.18
}

fn fallback_text_color(background: Color) -> Color {
    if background.is_dark() {
        Color::White
    } else {
        Color::Black
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::pane::id::PaneId;
    use crate::state::{Pane, ThemePreset};
    use tui_lipan::{FloatRect, HostTerminalColors};

    #[test]
    fn chrome_color_snaps_palette_colors_but_fades_truecolor() {
        // Named/indexed colors must not animate: blending always produces Color::Rgb,
        // which bypasses the terminal palette and flips the hue mid-fade. Truecolor
        // targets are safe to fade.
        assert!(!chrome_color_animates(Color::LightCyan));
        assert!(!chrome_color_animates(Color::Black));
        assert!(!chrome_color_animates(Color::Indexed(14)));
        assert!(chrome_color_animates(Color::Rgb(0, 255, 255)));
    }

    /// Many presets use their accent as `info`, which would light both panes of a handoff alike.
    #[test]
    fn a_receiving_pane_lights_apart_from_a_sending_one_in_every_preset() {
        for name in tui_lipan::style::presets::PRESET_NAMES {
            let theme = tui_lipan::style::presets::preset_by_name(name).unwrap();
            let sending = theme.border_active.to_rgb().unwrap();
            let receiving = handoff_receive_color(&theme).to_rgb().unwrap();
            let apart = u32::from(sending.0.abs_diff(receiving.0))
                + u32::from(sending.1.abs_diff(receiving.1))
                + u32::from(sending.2.abs_diff(receiving.2));
            assert!(apart >= 60, "{name}: {sending:?} and {receiving:?}");
        }
    }

    #[test]
    fn light_theme_chip_ink_is_not_the_canvas() {
        let theme = Theme::ayu_light();
        assert_ne!(
            chrome_label_fg(&theme, theme.border_active),
            theme.surface.backdrop
        );
    }

    /// Both ends of a marked tab's breathe must be readable *on their own background*. The bug this
    /// pins is pairing a foreground with the wrong end: the renderer's own contrast policy is off
    /// for these tabs, so nothing downstream will rescue a mismatched pair.
    #[test]
    fn tab_alert_colors_stay_readable_at_both_ends_of_the_breathe() {
        for preset in ThemePreset::all() {
            let theme = crate::config::resolve_theme(preset.id(), None).theme;
            for role in [BadgeColor::Error, BadgeColor::Success, BadgeColor::Info] {
                for paint in AlertPaint::all().iter().copied() {
                    for (pulse, trough) in
                        [(true, false), (true, true), (false, false), (false, true)]
                    {
                        let (fg, bg) = tab_alert_colors(&theme, role, paint, pulse, trough);
                        assert_eq!(
                            fg,
                            readable_text_color(Some(fg), bg),
                            "{preset:?}/{role:?}/{paint:?} pulse={pulse} trough={trough}: label is \
                             not readable on the background it is painted on"
                        );
                    }
                }
            }
        }
    }

    /// A static tab never reaches the trough, so it must take the peak's foreground rather than the
    /// resting one — the mismatch that would otherwise appear only outside `pulse` mode.
    #[test]
    fn a_static_tab_takes_the_peak_pair() {
        let theme = crate::config::resolve_theme("tokyo-night", None).theme;
        for paint in AlertPaint::all().iter().copied() {
            let peak = tab_alert_colors(&theme, BadgeColor::Error, paint, true, false);
            assert_eq!(
                tab_alert_colors(&theme, BadgeColor::Error, paint, false, false),
                peak
            );
            assert_eq!(
                tab_alert_colors(&theme, BadgeColor::Error, paint, false, true),
                peak
            );
        }
    }

    /// The two paints must move different channels, or `text` would just be a second name for the
    /// background variant.
    #[test]
    fn the_two_paints_move_different_channels() {
        let theme = crate::config::resolve_theme("tokyo-night", None).theme;
        let role = BadgeColor::Error;
        let (bg_fg, bg_bg) = tab_alert_colors(&theme, role, AlertPaint::Background, true, false);
        let (text_fg, text_bg) = tab_alert_colors(&theme, role, AlertPaint::Text, true, false);
        let (rest_fg, rest_bg) = tab_alert_colors(&theme, role, AlertPaint::Background, true, true);

        assert_ne!(bg_bg, rest_bg, "background paint must tint the fill");
        assert_eq!(
            text_bg, rest_bg,
            "text paint must leave the fill at the resting panel colour"
        );
        assert_ne!(text_fg, rest_fg, "text paint must colour the label");
        assert_ne!(text_fg, bg_fg, "the two paints resolve different labels");
    }

    /// The pulse gate must follow the channel each paint actually moves, or `text` would be judged
    /// on a background that never changes.
    #[test]
    fn each_paint_can_pulse_on_its_own_channel() {
        let theme = crate::config::resolve_theme("tokyo-night", None).theme;
        for paint in AlertPaint::all().iter().copied() {
            assert!(
                tab_alert_can_pulse(&theme, BadgeColor::Error, paint),
                "{paint:?} cannot pulse on a truecolor theme"
            );
        }
    }

    fn pane_palette_background(state: &State, id: PaneId) -> Option<Color> {
        state.current().workspaces[0]
            .panes
            .iter()
            .find(|pane| pane.id == id)
            .expect("pane should exist")
            .terminal
            .last_palette
            .as_ref()
            .expect("palette should be cached")
            .background
    }

    fn host_colors() -> HostTerminalColors {
        let ansi = std::array::from_fn(|i| Color::rgb(i as u8, 10 + i as u8, 20 + i as u8));
        HostTerminalColors {
            ansi,
            ansi_reported: HostTerminalColors::ALL_ANSI_REPORTED,
            fg: Color::rgb(230, 231, 232),
            bg: Color::rgb(10, 11, 12),
            cursor: None,
        }
    }

    #[test]
    fn default_caret_palette_blends_text_toward_accent() {
        let theme = Theme::custom(
            Color::rgb(100, 100, 100),
            Color::Black,
            Color::rgb(200, 50, 0),
        );

        let resolved = apply_default_caret_palette(theme);

        assert_eq!(resolved.caret.color, Some(Color::rgb(140, 80, 60)));
    }

    #[test]
    fn explicit_caret_color_is_preserved() {
        let explicit = Color::rgb(12, 34, 56);
        let theme = Theme::custom(Color::White, Color::Black, Color::Cyan).caret_color(explicit);

        let resolved = apply_default_caret_palette(theme);

        assert_eq!(resolved.caret.color, Some(explicit));
    }

    #[test]
    fn terminal_palette_background_respects_focused_background_config() {
        let theme = ThemePreset::parse("one-dark").unwrap().theme();
        let mut state = State::new(Config::default(), theme.clone());
        let scrollback = state.config.scrollback;
        state.current_mut().workspaces[0].panes.push(Pane::new(
            2,
            scrollback,
            FloatRect {
                x: 0.0,
                y: 0.0,
                w: 80.0,
                h: 24.0,
            },
        ));

        state.current_mut().focused_pane = Some(1);
        state.current_mut().workspaces[0].focused_pane = Some(1);
        assert!(apply_terminal_palette_to_state(&mut state));
        assert_eq!(
            pane_palette_background(&state, 1),
            Some(theme.surface.backdrop)
        );
        assert_eq!(
            pane_palette_background(&state, 2),
            Some(theme.surface.backdrop)
        );

        state.config.pane.highlight_focused_background = true;
        assert!(apply_terminal_palette_to_state(&mut state));
        assert_eq!(
            pane_palette_background(&state, 1),
            Some(theme.surface.panel)
        );
        assert_eq!(
            pane_palette_background(&state, 2),
            Some(theme.surface.backdrop)
        );

        state.current_mut().focused_pane = Some(2);
        state.current_mut().workspaces[0].focused_pane = Some(2);
        assert!(apply_terminal_palette_to_state(&mut state));
        assert_eq!(
            pane_palette_background(&state, 1),
            Some(theme.surface.backdrop)
        );
        assert_eq!(
            pane_palette_background(&state, 2),
            Some(theme.surface.panel)
        );
    }

    #[test]
    fn system_theme_terminal_palette_preserves_host_ansi_slots() {
        let colors = host_colors();
        let theme = Theme::from_host_colors(colors);
        let pane_background = Color::rgb(1, 2, 3);

        let palette = TerminalColorPalette::from_theme(&theme, pane_background);

        assert_eq!(palette.foreground, Some(colors.fg));
        assert_eq!(palette.background, Some(pane_background));
        assert_eq!(palette.ansi, colors.ansi);
    }

    #[test]
    fn live_system_palette_change_rebuilds_theme_and_pane_palette() {
        crate::test_support::on_large_stack(|| {
            crate::test_support::isolate_user_dirs();
            let _config_lock = crate::test_support::lock_config_file();
            let first = host_colors();
            let mut second = first;
            second.ansi[4] = Color::rgb(180, 80, 20);

            let mut backend = tui_lipan::TestBackend::new(AppRoot::default());
            let system_index = crate::config::theme_choices()
                .iter()
                .position(|choice| choice.id() == "system")
                .expect("system choice");
            backend
                .dispatch(Msg::SelectTheme(system_index))
                .expect("select system theme");

            assert!(backend.set_host_terminal_colors(first).unwrap());
            let first_theme = backend.state().theme.clone();
            assert!(backend.set_host_terminal_colors(second).unwrap());

            assert_ne!(backend.state().theme, first_theme);
            assert_eq!(
                backend.state().theme,
                apply_default_overlay_chrome(apply_backdrop_policy(
                    Theme::from_host_colors(second),
                    Some(second.bg),
                    false
                ))
            );
            assert_eq!(backend.theme().surface.backdrop, second.bg);
            assert_eq!(
                backend.state().current().workspaces[0].panes[0]
                    .terminal
                    .last_palette
                    .expect("palette should be cached")
                    .ansi,
                second.ansi
            );
        });
    }

    #[test]
    fn host_terminal_palette_background_still_follows_pane_background() {
        let colors = host_colors();
        let theme = Theme::from_host_colors(colors);
        let mut state = State::new(Config::default(), theme.clone());
        state.config.pane.highlight_focused_background = true;

        assert!(apply_terminal_palette_to_state(&mut state));

        assert_eq!(
            pane_palette_background(&state, 1),
            Some(theme.surface.panel)
        );
    }

    #[test]
    fn ansi_inactive_chrome_is_visible_on_black_surfaces() {
        let theme = ThemePreset::ANSI.theme();
        assert_ne!(pane_frame_foreground(&theme, false, false), Color::Black);
        assert_ne!(
            pane_title_foreground(&theme, false, theme.surface.element),
            Color::Black
        );
    }

    #[test]
    fn inactive_title_uses_the_quiet_frame_and_stays_readable_through_alerts() {
        use tui_lipan::utils::color_contrast::{MIN_READABLE_CONTRAST, contrast_ratio};

        for (preset, expected) in [
            (ThemePreset::ROZI, 0x2d314d),
            (ThemePreset::ROZI_LIGHT, 0xd9d6e7),
        ] {
            assert_eq!(
                pane_frame_foreground(&preset.theme(), false, true),
                Color::hex_u24(expected)
            );
        }
        let ansi = ThemePreset::ANSI.theme();
        let (_, peak, trough) = pane_title_colors(&ansi, false, Some(BadgeColor::Warning));
        assert_eq!((peak, trough), (ansi.surface.element, ansi.surface.element));
        for preset in ThemePreset::all() {
            let theme = preset.theme();
            let base = pane_frame_foreground(&theme, false, false);
            if !chrome_color_animates(base) {
                continue;
            }
            let delta = (theme.surface.backdrop.luminance() - base.luminance()).abs();
            let minimum = if theme.surface.backdrop.is_dark() {
                0.083
            } else {
                0.093
            };
            assert!((minimum..=0.172).contains(&delta), "{preset:?}: {delta}");
            assert_eq!(pane_title_colors(&theme, false, None).1, base);
            for alert in [
                None,
                Some(BadgeColor::Error),
                Some(BadgeColor::Warning),
                Some(BadgeColor::Success),
                Some(BadgeColor::Info),
                Some(BadgeColor::Accent),
            ] {
                let (fg, peak, trough) = pane_title_colors(&theme, false, alert);
                for bg in [peak, trough] {
                    assert!(
                        contrast_ratio(fg, bg) >= MIN_READABLE_CONTRAST,
                        "{preset:?} {alert:?}: {fg:?} on {bg:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn focused_border_highlight_is_opt_in() {
        let theme = ThemePreset::parse("one-dark").unwrap().theme();

        assert_eq!(
            pane_frame_foreground(&theme, true, false),
            pane_frame_foreground(&theme, false, false)
        );
        assert_eq!(
            pane_frame_foreground(&theme, true, true),
            theme.border_active
        );
    }

    #[test]
    fn alert_peak_and_trough_are_readable_and_stay_alert_colored() {
        for preset in ThemePreset::all() {
            let theme = preset.theme();
            let background = pane_frame_background(&theme, false, false);
            let error_peak = pane_frame_alert_foreground(&theme, BadgeColor::Error);
            let success_peak = pane_frame_alert_foreground(&theme, BadgeColor::Success);
            for role in [BadgeColor::Error, BadgeColor::Success] {
                let peak = pane_frame_alert_foreground(&theme, role);
                let trough = pane_frame_alert_trough(&theme, role);
                assert!(
                    is_readable_chrome_pair(peak, background),
                    "{preset:?} {role:?}"
                );
                assert!(
                    is_readable_chrome_pair(trough, background),
                    "{preset:?} {role:?}"
                );
                if pane_frame_alert_can_pulse(&theme, role) {
                    assert_ne!(peak, trough, "{preset:?} {role:?}");
                }
            }
            if pane_frame_alert_can_pulse(&theme, BadgeColor::Error)
                && pane_frame_alert_can_pulse(&theme, BadgeColor::Success)
            {
                assert_ne!(error_peak, success_peak, "{preset:?}");
            }
        }
    }

    #[test]
    fn transparent_backdrop_theme_never_paints_panes_black() {
        // Regression: extending nord with `backdrop = "backdrop"` used to force unfocused (and, in
        // spawn animations, freshly created) pane backgrounds to pitch black. After concretizing to
        // the host bg, an unfocused pane must render on that concrete surface, never black.
        let host_bg = Color::rgb(10, 11, 12);
        let mut theme = ThemePreset::parse("nord").unwrap().theme();
        theme.surface.backdrop = Color::Backdrop;
        theme.surface.backdrop = theme.concretize_backdrop(Some(host_bg));

        let mut state = State::new(Config::default(), theme.clone());
        state.current_mut().focused_pane = Some(1);
        state.current_mut().workspaces[0].focused_pane = Some(1);

        assert!(apply_terminal_palette_to_state(&mut state));
        assert_eq!(pane_palette_background(&state, 1), Some(host_bg));
        assert_ne!(pane_palette_background(&state, 1), Some(Color::Black));
    }

    #[test]
    fn concretize_backdrop_pins_transparent_backdrop_to_host_background() {
        // A custom theme that extends a preset with `backdrop = "backdrop"` lands a sentinel with
        // no RGB; it must resolve to the real host terminal bg so terminal palettes, OSC 11 bg
        // queries, and the workbar stop collapsing to pitch black.
        let mut theme = ThemePreset::parse("nord").unwrap().theme();
        theme.surface.backdrop = Color::Backdrop;
        let host_bg = Color::rgb(10, 11, 12);

        let resolved = theme.concretize_backdrop(Some(host_bg));

        assert_eq!(resolved, host_bg);
        assert!(resolved.to_rgb().is_some());
    }

    #[test]
    fn concretize_backdrop_falls_back_to_panel_without_host_colors() {
        let mut theme = ThemePreset::parse("nord").unwrap().theme();
        theme.surface.backdrop = Color::Transparent;
        let panel = theme.surface.panel;

        let resolved = theme.concretize_backdrop(None);

        assert_eq!(resolved, panel);
    }

    #[test]
    fn concretize_backdrop_leaves_concrete_backdrops_untouched() {
        let theme = ThemePreset::parse("nord").unwrap().theme();
        let original = theme.surface.backdrop;

        let resolved = theme.concretize_backdrop(Some(Color::rgb(1, 2, 3)));

        assert_eq!(resolved, original);
    }

    #[test]
    fn backdrop_policy_follow_terminal_overrides_a_concrete_preset_backdrop() {
        // `pane.background_follows_terminal` must win even over a preset's own concrete
        // backdrop, not just an unresolved sentinel from a custom theme file.
        let theme = ThemePreset::parse("nord").unwrap().theme();
        let preset_backdrop = theme.surface.backdrop;
        let host_bg = Color::rgb(10, 11, 12);

        let resolved = apply_backdrop_policy(theme, Some(host_bg), true);

        assert_eq!(resolved.surface.backdrop, host_bg);
        assert_ne!(resolved.surface.backdrop, preset_backdrop);
    }

    #[test]
    fn backdrop_policy_leaves_theme_backdrop_alone_when_not_following() {
        let theme = ThemePreset::parse("nord").unwrap().theme();
        let preset_backdrop = theme.surface.backdrop;

        let resolved = apply_backdrop_policy(theme, Some(Color::rgb(10, 11, 12)), false);

        assert_eq!(resolved.surface.backdrop, preset_backdrop);
    }

    #[test]
    fn backdrop_policy_falls_back_to_panel_when_following_without_host_colors() {
        let theme = ThemePreset::parse("nord").unwrap().theme();
        let panel = theme.surface.panel;

        let resolved = apply_backdrop_policy(theme, None, true);

        assert_eq!(resolved.surface.backdrop, panel);
    }

    #[test]
    fn desktop_frontend_keeps_theme_backdrop_even_when_follow_terminal_is_enabled() {
        crate::test_support::on_large_stack(|| {
            crate::test_support::isolate_user_dirs();
            let _config_lock = crate::test_support::lock_config_file();
            let theme = ThemePreset::parse("nord").unwrap().theme();
            let authored_backdrop = theme.surface.backdrop;
            let mut config = Config::default();
            config.input.frontend = crate::config::InputFrontend::Desktop;
            config.theme.name = "nord".to_owned();
            config.pane.background_follows_terminal = true;
            // The toggles below persist to the shared test config; leave it as it was found.
            let _restore = RestoreFile::new(crate::config::config_path());

            let mut backend =
                tui_lipan::TestBackend::new(AppRoot::configured_for_test_without_control(config));
            assert_eq!(backend.state().theme.surface.backdrop, authored_backdrop);

            backend
                .dispatch(Msg::RunAction(
                    crate::input::Action::ToggleBackgroundFollowsTerminal,
                ))
                .unwrap();
            backend
                .dispatch(Msg::RunAction(
                    crate::input::Action::ToggleBackgroundFollowsTerminal,
                ))
                .unwrap();
            assert!(backend.state().config.pane.background_follows_terminal);
            assert_eq!(backend.state().theme.surface.backdrop, authored_backdrop);
        });
    }

    #[test]
    fn unreadable_chrome_falls_back_to_primary_text() {
        let mut theme = ThemePreset::ANSI.theme();
        theme.border = Style::new().fg(Color::Black);
        theme.muted = Style::new().fg(Color::Black);
        theme.primary = Style::new().fg(Color::Gray).bg(Color::Black);

        assert_eq!(pane_frame_foreground(&theme, false, false), Color::Gray);
        assert_eq!(
            pane_title_foreground(&theme, false, Color::Black),
            Color::Gray
        );
    }

    #[test]
    fn unfocused_title_prefers_primary_text_over_muted() {
        let mut theme = ThemePreset::ANSI.theme();
        theme.primary = Style::new().fg(Color::LightBlue);
        theme.muted = Style::new().fg(Color::Yellow);

        assert_eq!(
            pane_title_foreground(&theme, false, Color::Black),
            Color::LightBlue
        );
    }

    #[test]
    fn focused_border_title_prefers_active_border_color() {
        let mut theme = ThemePreset::ANSI.theme();
        theme.border_active = Color::rgb(220, 170, 45);

        assert_eq!(
            pane_border_title_foreground(&theme, true, Color::Black),
            theme.border_active
        );

        let focus = Color::rgb(135, 202, 190);
        let theme = theme.with_extension(crate::state::RoziChrome {
            pane_focus: Some(focus),
            ..Default::default()
        });
        assert_eq!(pane_frame_foreground(&theme, true, true), focus);
        assert_eq!(
            pane_border_title_foreground(&theme, true, Color::Black),
            focus
        );
    }

    #[test]
    fn invalid_custom_theme_keeps_its_colors_when_backdrop_policy_reapplies() {
        crate::test_support::on_large_stack(|| {
            crate::test_support::isolate_user_dirs();
            let _config_lock = crate::test_support::lock_config_file();
            let path = crate::config::themes_dir().join("keep-me.toml");
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(
                &path,
                "\
extends = \"lipan\"
[accent]
fg = \"#E8A77A\"
[surface]
backdrop = \"#10181A\"
",
            )
            .unwrap();
            let _remove = RemoveFile(path.clone());

            let mut backend = tui_lipan::TestBackend::new(AppRoot::default());
            let index = crate::config::theme_choices()
                .iter()
                .position(|choice| choice.id() == "keep-me")
                .expect("custom theme");
            backend
                .dispatch(Msg::SelectTheme(index))
                .expect("select custom theme");

            let accent = Some(Color::hex_u24(0xE8A77A).into());
            let authored = Color::hex_u24(0x10181A);
            assert_eq!(backend.state().theme.accent.fg, accent);
            assert_eq!(backend.state().theme.surface.backdrop, authored);

            std::fs::write(&path, "nope = true\n").unwrap();
            let host = host_colors();
            assert!(backend.set_host_terminal_colors(host).unwrap());
            assert_eq!(backend.state().theme.accent.fg, accent);
            assert_eq!(backend.state().theme.surface.backdrop, authored);

            backend
                .dispatch(Msg::RunAction(
                    crate::input::Action::ToggleBackgroundFollowsTerminal,
                ))
                .expect("follow the terminal");
            assert_eq!(backend.state().theme.accent.fg, accent);
            assert_eq!(backend.state().theme.surface.backdrop, host.bg);

            backend
                .dispatch(Msg::RunAction(
                    crate::input::Action::ToggleBackgroundFollowsTerminal,
                ))
                .expect("stop following the terminal");
            assert_eq!(backend.state().theme.accent.fg, accent);
            assert_eq!(backend.state().theme.surface.backdrop, authored);
        });
    }

    #[test]
    fn invalid_custom_theme_survives_a_config_reload_until_the_name_changes() {
        crate::test_support::on_large_stack(|| {
            crate::test_support::isolate_user_dirs();
            let _config_lock = crate::test_support::lock_config_file();
            let path = crate::config::themes_dir().join("keep-me.toml");
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(
                &path,
                "\
extends = \"lipan\"
[accent]
fg = \"#E8A77A\"
[surface]
backdrop = \"#10181A\"
",
            )
            .unwrap();
            let _remove = RemoveFile(path.clone());
            let other = crate::config::themes_dir().join("switch-away.toml");
            std::fs::write(&other, "nope = true\n").unwrap();
            let _remove_other = RemoveFile(other);

            let mut backend = tui_lipan::TestBackend::new(AppRoot::default());
            let index = crate::config::theme_choices()
                .iter()
                .position(|choice| choice.id() == "keep-me")
                .expect("custom theme");
            backend
                .dispatch(Msg::SelectTheme(index))
                .expect("select custom theme");

            let accent = Some(Color::hex_u24(0xE8A77A).into());
            let authored = Color::hex_u24(0x10181A);
            assert_eq!(backend.state().theme.accent.fg, accent);
            assert_eq!(backend.state().theme.surface.backdrop, authored);

            std::fs::write(&path, "nope = true\n").unwrap();
            let config_path = crate::config::config_path();
            let mut config = std::fs::read_to_string(&config_path).unwrap();
            config.push_str("\n# reload\n");
            std::fs::write(&config_path, &config).unwrap();
            backend
                .dispatch(Msg::ConfigFileChanged)
                .expect("reload the same theme");
            assert_eq!(backend.state().theme.accent.fg, accent);
            assert_eq!(backend.state().theme.surface.backdrop, authored);

            let switched = config.replace("name = \"keep-me\"", "name = \"switch-away\"");
            assert_ne!(switched, config, "the saved theme name is keep-me");
            std::fs::write(&config_path, switched).unwrap();
            backend
                .dispatch(Msg::ConfigFileChanged)
                .expect("reload a different invalid theme");
            assert_eq!(
                backend.state().theme.accent.fg,
                Some(Color::hex_u24(0xC084FC).into())
            );
            assert_eq!(
                backend.state().theme.surface.backdrop,
                Color::hex_u24(0x04090D)
            );
        });
    }

    struct RemoveFile(std::path::PathBuf);

    /// Put a file back as it was, or remove it if it did not exist.
    struct RestoreFile(std::path::PathBuf, Option<Vec<u8>>);

    impl RestoreFile {
        fn new(path: std::path::PathBuf) -> Self {
            let contents = std::fs::read(&path).ok();
            Self(path, contents)
        }
    }

    impl Drop for RestoreFile {
        fn drop(&mut self) {
            let _ = match &self.1 {
                Some(contents) => std::fs::write(&self.0, contents),
                None => std::fs::remove_file(&self.0),
            };
        }
    }

    impl Drop for RemoveFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    #[test]
    fn disabled_focused_titlebar_keeps_border_title_unfocused() {
        let theme = ThemePreset::ANSI.theme();

        assert_eq!(
            pane_border_title_foreground(&theme, false, Color::Black),
            pane_title_foreground(&theme, false, Color::Black)
        );
    }
}

#[cfg(test)]
mod cursor_tests {
    use super::*;
    use crate::config::CursorBlink;
    use tui_lipan::style::TerminalCursorStyle;

    #[test]
    fn cursor_policy_inherits_host_blink_and_resolves_terminal_default_shape() {
        let host = TerminalCursorStyle {
            shape: CaretShape::Bar,
            blinking: false,
        };
        let caret = Theme::default().caret_blinking(true).caret;
        let inherited = resolved_caret_palette(caret, CursorBlink::Inherit, Some(host));
        assert!(!inherited.blinking);
        assert_eq!(inherited.shape, caret.shape);
        assert!(resolved_caret_palette(caret, CursorBlink::Inherit, None).blinking);
        assert!(!resolved_caret_palette(caret, CursorBlink::Static, None).blinking);
        let terminal_default = Theme::default()
            .caret_shape(CaretShape::TerminalDefault)
            .caret;
        let forced = resolved_caret_palette(terminal_default, CursorBlink::Blinking, Some(host));
        assert!(forced.blinking);
        assert_eq!(forced.shape, CaretShape::Bar);
    }
}
