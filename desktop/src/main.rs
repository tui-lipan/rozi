#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

use rozi::config::{DesktopMacosOptionAsAlt, DesktopMacosTitlebar};
use tui_lipan_desktop::{
    CaptureOptions, DesktopOptions, MacosOptionAsAlt, MacosTitlebar, WindowIcon,
};

const ROZI_ICON: &[u8] = include_bytes!("../../assets/logo.png");

fn main() -> std::process::ExitCode {
    let token = tui_lipan_desktop::launch_activation_token();
    // SAFETY: no other thread has started and the frontend runs on the main thread.
    let result = unsafe {
        rozi::app::run_desktop(token, |app, mut root, token, window| {
            let option_as_alt = match window.option_as_alt {
                DesktopMacosOptionAsAlt::None => MacosOptionAsAlt::None,
                DesktopMacosOptionAsAlt::Left => MacosOptionAsAlt::Left,
                DesktopMacosOptionAsAlt::Right => MacosOptionAsAlt::Right,
                DesktopMacosOptionAsAlt::Both => MacosOptionAsAlt::Both,
            };
            let titlebar = match window.titlebar {
                DesktopMacosTitlebar::Themed => MacosTitlebar::Themed,
                DesktopMacosTitlebar::Native => MacosTitlebar::Native,
            };
            let icon = match window.icon {
                Some(path) => match WindowIcon::from_path(&path) {
                    Ok(icon) => icon,
                    Err(error) => {
                        root = root.with_startup_warning(format!(
                            "Could not load desktop.icon {}: {error}. Using the Rozi icon.",
                            path.display(),
                        ));
                        WindowIcon::from_png(ROZI_ICON)?
                    }
                },
                None => WindowIcon::from_png(ROZI_ICON)?,
            };
            let mut options = DesktopOptions::default()
                .with_title("rozi")
                .with_app_id(rozi::app::DESKTOP_APP_ID)
                .with_activation_token(token)
                .with_macos_option_as_alt(option_as_alt)
                .with_macos_titlebar(titlebar)
                .with_icon(icon)
                .with_window_font(window.font);
            if let Some(capture) = CaptureOptions::from_env() {
                options = options.with_capture(capture);
            }
            tui_lipan_desktop::run(app, root, options)?;
            Ok(())
        })
    };
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("rozi-desktop: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}
