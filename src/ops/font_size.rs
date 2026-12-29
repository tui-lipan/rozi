//! The desktop font size: the zoom keys step `[desktop.font] size` and save it once they rest, and
//! its Settings editor previews a draft on the window until the draft is applied or dropped.

use std::time::{Duration, Instant};

use tui_lipan::host::{WindowFont, WindowZoom};
use tui_lipan::prelude::*;

use crate::{AppRoot, Msg};

/// How long the zoom keys rest before the size is written, so holding one saves once.
const SAVE_DELAY: Duration = Duration::from_millis(500);

/// How long clicks and typing rest before a draft previews. A new size moves the dialog, so a
/// button would leave the pointer between two clicks, and typing `72` would show `7` first.
const PREVIEW_DELAY: Duration = Duration::from_millis(300);

/// Apply one zoom step to this window now and save it after [`SAVE_DELAY`]. Other windows follow
/// the saved file.
pub(crate) fn zoom(ctx: &mut Context<AppRoot>, zoom: WindowZoom) -> Update {
    let current = ctx.state.config.desktop_font.points;
    let points = match zoom {
        WindowZoom::In => (current + 1.0).min(WindowFont::MAX_POINTS),
        WindowZoom::Out => (current - 1.0).max(WindowFont::MIN_POINTS),
        WindowZoom::Reset => WindowFont::default().points,
    };
    if points.to_bits() == current.to_bits() {
        return Update::none();
    }
    ctx.state.config.desktop_font.points = points;
    show_size(ctx);
    let changed = Instant::now();
    ctx.state.font_size_unsaved = Some(changed);
    Update::command_only(ctx.link().command_after(SAVE_DELAY, move |link| {
        link.send(Msg::FontSizeRested(changed));
    }))
}

/// Give this window the size in state. Only the size changed, so a font family already reported
/// missing is not reported again.
fn show_size(ctx: &Context<AppRoot>) {
    let applied = ctx
        .link()
        .callback(|result: tui_lipan::host::ServiceResult<Vec<String>>| {
            Msg::DesktopFontApplied(result.map(|_| Vec::new()))
        });
    let host = ctx.host();
    if host.supports_window_font() {
        let _ = host.set_window_font(ctx.state.shown_desktop_font(), applied);
    }
}

/// Preview the draft in the font size editor at once.
pub(crate) fn preview(ctx: &mut Context<AppRoot>) {
    ctx.state.font_size_preview_due = None;
    // An unfinished number keeps the last size that was shown.
    let Some(points) = ctx.state.font_size_draft() else {
        return;
    };
    let shown = ctx.state.shown_desktop_font().points;
    ctx.state.font_size_preview = Some(points);
    if points.to_bits() != shown.to_bits() {
        show_size(ctx);
    }
}

/// Preview the draft in the font size editor after [`PREVIEW_DELAY`] without another change.
pub(crate) fn preview_when_rested(ctx: &mut Context<AppRoot>) -> Update {
    if !ctx.state.editing_font_size() {
        return Update::none();
    }
    let changed = Instant::now();
    ctx.state.font_size_preview_due = Some(changed);
    Update::command_only(ctx.link().command_after(PREVIEW_DELAY, move |link| {
        link.send(Msg::FontSizePreviewRested(changed));
    }))
}

pub(crate) fn preview_rested(ctx: &mut Context<AppRoot>, changed: Instant) -> Update {
    if ctx.state.font_size_preview_due == Some(changed) {
        preview(ctx);
    }
    Update::none()
}

/// Make `points` the configured size, as the editor does when it applies its draft.
pub(crate) fn set(ctx: &mut Context<AppRoot>, points: f32) {
    let shown = ctx.state.shown_desktop_font().points;
    ctx.state.font_size_unsaved = None;
    ctx.state.font_size_preview_due = None;
    ctx.state.font_size_preview = None;
    ctx.state.config.desktop_font.points = points;
    if points.to_bits() != shown.to_bits() {
        show_size(ctx);
    }
}

/// Bring the configured size back once the editor is gone, however it closed.
pub(crate) fn sync_preview(ctx: &mut Context<AppRoot>) {
    if ctx.state.editing_font_size() {
        return;
    }
    ctx.state.font_size_preview_due = None;
    if let Some(points) = ctx.state.font_size_preview.take()
        && points.to_bits() != ctx.state.config.desktop_font.points.to_bits()
    {
        show_size(ctx);
    }
}

/// Save the size unless a later step restarted the wait.
pub(crate) fn rested(ctx: &mut Context<AppRoot>, changed: Instant) -> Update {
    if ctx.state.font_size_unsaved != Some(changed) {
        return Update::none();
    }
    match save_unsaved(&mut ctx.state) {
        Ok(()) => Update::none(),
        Err(error) => {
            crate::pane::pty_events::notify_on(
                ctx,
                crate::state::ToastChannel::PreferenceSave,
                Some("Font size not saved".to_string()),
                error,
            );
            Update::full()
        }
    }
}

/// Write a size the zoom keys changed and nothing has saved yet. Leaving calls this too, so a
/// window closed right after a zoom keeps it.
pub(crate) fn save_unsaved(state: &mut crate::state::State) -> std::result::Result<(), String> {
    if state.font_size_unsaved.take().is_none() {
        return Ok(());
    }
    let (section, key) = crate::state::DesktopSetting::Size.path();
    let points = state.config.desktop_font.points.to_string();
    crate::config::persist_section_values(section, &[(key, &points)]).map(|_| ())
}

#[cfg(test)]
mod tests {
    use tui_lipan::TestBackend;

    use super::*;
    use crate::config::InputFrontend;
    use crate::input::Action;
    use crate::state::{SettingsAction, SettingsNumberEditor};

    fn press(backend: &mut TestBackend<AppRoot>, zoom: WindowZoom) {
        backend
            .dispatch(Msg::RunAction(Action::Zoom(zoom)))
            .unwrap();
    }

    fn saved_points() -> f32 {
        crate::config::load_config().config.desktop_font.points
    }

    #[test]
    fn zoom_keys_change_and_save_the_size_settings_shows() {
        crate::test_support::on_large_stack(|| {
            let _guard = crate::test_support::lock_config_file();
            crate::config::persist_section_values(
                "desktop.font",
                &[("size", "13"), ("ligatures", "true")],
            )
            .unwrap();
            let mut backend = TestBackend::new(AppRoot::default());
            let mut config = crate::config::load_config().config;
            config.input.frontend = InputFrontend::Desktop;
            backend.state_mut().config = config;

            press(&mut backend, WindowZoom::In);
            press(&mut backend, WindowZoom::In);
            assert_eq!(backend.state().config.desktop_font.points, 15.0);
            let editor = SettingsNumberEditor::for_action(
                SettingsAction::DesktopSize,
                &backend.state().config,
            )
            .unwrap();
            assert_eq!(editor.fields[0].input.text(), "15");

            // An unrelated reload before the save must not bring the old size back.
            backend.dispatch(Msg::DesktopSettingsSaved).unwrap();
            assert_eq!(backend.state().config.desktop_font.points, 15.0);

            let changed = backend.state().font_size_unsaved.unwrap();
            backend.dispatch(Msg::FontSizeRested(changed)).unwrap();
            assert_eq!(saved_points(), 15.0);
            assert!(crate::config::load_config().config.desktop_font.ligatures);

            press(&mut backend, WindowZoom::Reset);
            assert_eq!(backend.state().config.desktop_font.points, 12.0);
            // Leaving right after a zoom does not wait for the save delay.
            crate::ops::font_size::save_unsaved(backend.state_mut()).unwrap();
            assert_eq!(saved_points(), 12.0);
        });
    }

    #[test]
    fn clicks_in_the_size_editor_preview_once_they_rest() {
        crate::test_support::on_large_stack(|| {
            let _guard = crate::test_support::lock_config_file();
            let mut backend = TestBackend::new(AppRoot::default());
            backend.state_mut().config.input.frontend = InputFrontend::Desktop;
            backend.state_mut().config.desktop_font.points = 12.0;
            backend.state_mut().show_settings = true;
            backend
                .dispatch(Msg::SettingsActivate(SettingsAction::DesktopSize))
                .unwrap();

            let click = |backend: &mut TestBackend<AppRoot>| {
                backend
                    .dispatch(Msg::SettingsNumberStep {
                        field: 0,
                        direction: 1,
                        select_value: false,
                    })
                    .unwrap();
                backend.state().font_size_preview_due.unwrap()
            };
            let shown =
                |backend: &TestBackend<AppRoot>| backend.state().shown_desktop_font().points;
            let first = click(&mut backend);
            let last = click(&mut backend);
            backend.dispatch(Msg::FontSizePreviewRested(first)).unwrap();
            assert_eq!(shown(&backend), 12.0, "a later click restarts the wait");
            backend.dispatch(Msg::FontSizePreviewRested(last)).unwrap();
            assert_eq!(shown(&backend), 13.0);
            assert_eq!(backend.state().config.desktop_font.points, 12.0);
        });
    }
}
