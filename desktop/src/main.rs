use rozi::config::DesktopMacosOptionAsAlt;
use tui_lipan_desktop::{CaptureOptions, DesktopOptions, MacosOptionAsAlt};

fn main() -> std::process::ExitCode {
    let token = tui_lipan_desktop::launch_activation_token();
    // SAFETY: no other thread has started and the frontend runs on the main thread.
    let result = unsafe {
        rozi::app::run_desktop(token, |app, root, token, option_as_alt| {
            let option_as_alt = match option_as_alt {
                DesktopMacosOptionAsAlt::None => MacosOptionAsAlt::None,
                DesktopMacosOptionAsAlt::Left => MacosOptionAsAlt::Left,
                DesktopMacosOptionAsAlt::Right => MacosOptionAsAlt::Right,
                DesktopMacosOptionAsAlt::Both => MacosOptionAsAlt::Both,
            };
            let mut options = DesktopOptions::default()
                .with_title("rozi")
                .with_app_id("dev.tui_lipan.rozi")
                .with_activation_token(token)
                .with_macos_option_as_alt(option_as_alt);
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
