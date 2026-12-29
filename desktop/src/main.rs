#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

use std::path::PathBuf;
use std::process::Command;

use rozi::config::{DesktopMacosOptionAsAlt, DesktopMacosTitlebar, DesktopTranslucentCells};
use tui_lipan_desktop::{
    CaptureOptions, DesktopOptions, MacosOptionAsAlt, MacosTitlebar, Palette, SystemFonts,
    ThemePalette, TranslucentCells, WindowIcon,
};

/// The Dock draws icons as they are: macOS's has the margin Apple's icon grid leaves around the art.
#[cfg(target_os = "macos")]
const ROZI_ICON: &[u8] = include_bytes!("../../assets/logo-macos.png");
#[cfg(not(target_os = "macos"))]
const ROZI_ICON: &[u8] = include_bytes!("../../assets/logo.png");
/// The icon `rozi.rc` embeds in rozi-desktop.exe.
#[cfg(target_os = "windows")]
const ROZI_ICON_RESOURCE: u16 = 1;

/// Windows draws the executable's icon file at each icon size; elsewhere the PNG is the icon.
fn rozi_icon() -> Result<WindowIcon, tui_lipan_desktop::WindowIconError> {
    #[cfg(target_os = "windows")]
    if let Ok(icon) = WindowIcon::from_resource(ROZI_ICON_RESOURCE) {
        return Ok(icon);
    }
    WindowIcon::from_png(ROZI_ICON)
}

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
            // An app bundle's icon stays, so macOS can draw it in each icon appearance.
            let default_icon = || -> Result<Option<WindowIcon>, _> {
                if rozi::app::desktop_bundle_supplies_icon() {
                    Ok(None)
                } else {
                    rozi_icon().map(Some)
                }
            };
            let icon = match window.icon {
                Some(path) => match WindowIcon::from_path(&path) {
                    Ok(icon) => Some(icon),
                    Err(error) => {
                        root = root.with_startup_warning(format!(
                            "Could not load desktop.icon {}: {error}. Using the Rozi icon.",
                            path.display(),
                        ));
                        default_icon()?
                    }
                },
                None => default_icon()?,
            };
            let fonts = SystemFonts::discover();
            let picker_fonts = fonts.clone();
            root =
                root.with_desktop_font_families(move || picker_fonts.refresh_monospace_families());
            let mut options = DesktopOptions::default()
                .with_system_fonts(fonts)
                .with_title("rozi")
                .with_app_id(rozi::app::DESKTOP_APP_ID)
                .with_open_documents(open_documents)
                .with_activation_token(token)
                .with_macos_option_as_alt(option_as_alt)
                .with_macos_titlebar(titlebar)
                .with_window_font(window.font)
                .with_background_opacity(window.background_opacity)
                .with_translucent_cells(match window.translucent_cells {
                    DesktopTranslucentCells::WindowBackground => TranslucentCells::WindowBackground,
                    DesktopTranslucentCells::Surfaces => TranslucentCells::Surfaces,
                    DesktopTranslucentCells::All => TranslucentCells::All,
                })
                .with_window_padding(window.window_padding[0], window.window_padding[1]);
            if window.bold_is_bright {
                let mut light = Palette::light();
                let mut dark = Palette::dark();
                light.bold_is_bright = true;
                dark.bold_is_bright = true;
                options.palette = ThemePalette::Adaptive { light, dark };
            }
            if let Some(icon) = icon {
                options = options.with_icon(icon);
            }
            let capture = CaptureOptions::from_env();
            if let Some((columns, rows)) = window.window_size {
                options = options.with_cells(columns, rows);
            } else if capture.is_none()
                && let Some(path) = rozi::app::desktop_window_geometry_path()
            {
                options = options.with_window_geometry_file(path);
            }
            if let Some(capture) = capture {
                options = options.with_capture(capture);
            }
            tui_lipan_desktop::run(app, root, options)?;
            Ok(())
        })
    };
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            rozi::app::report_startup_error(error.as_ref());
            std::process::ExitCode::FAILURE
        }
    }
}

fn open_documents(paths: Vec<PathBuf>) {
    let executable = match std::env::current_exe() {
        Ok(executable) => executable,
        Err(error) => {
            eprintln!("rozi-desktop: could not locate the executable: {error}");
            return;
        }
    };
    for path in paths {
        match Command::new(&executable).arg("--open").arg(&path).spawn() {
            Ok(mut child) => {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
            }
            Err(error) => eprintln!("rozi-desktop: could not open {}: {error}", path.display()),
        }
    }
}
