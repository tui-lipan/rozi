//! The zoom keys step `[desktop.font] size`, the value Settings edits, and save it once they rest.

use std::time::{Duration, Instant};

use tui_lipan::host::{WindowFont, WindowZoom};
use tui_lipan::prelude::*;

use crate::{AppRoot, Msg};

/// How long the zoom keys rest before the size is written, so holding one saves once.
const SAVE_DELAY: Duration = Duration::from_millis(500);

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
    // Only the size changed, so a font family already reported missing is not reported again.
    let applied = ctx
        .link()
        .callback(|result: tui_lipan::host::ServiceResult<Vec<String>>| {
            Msg::DesktopFontApplied(result.map(|_| Vec::new()))
        });
    let host = ctx.host();
    if host.supports_window_font() {
        let _ = host.set_window_font(ctx.state.config.desktop_font.clone(), applied);
    }
    let changed = Instant::now();
    ctx.state.font_size_unsaved = Some(changed);
    Update::command_only(ctx.link().command(move |link| {
        link.send_after(SAVE_DELAY, Msg::FontSizeRested(changed));
    }))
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
}
