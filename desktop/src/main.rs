use tui_lipan_desktop::{CaptureOptions, DesktopOptions};

fn main() -> std::process::ExitCode {
    let token = tui_lipan_desktop::launch_activation_token();
    // SAFETY: no other thread has started and the frontend runs on the main thread.
    let result = unsafe {
        rozi::app::run_desktop(token, |app, root, token| {
            let mut options = DesktopOptions::default()
                .with_title("rozi")
                .with_app_id("dev.tui_lipan.rozi")
                .with_activation_token(token);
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
