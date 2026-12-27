use std::io;
use std::path::{Path, PathBuf};

use tui_lipan::App;
use tui_lipan::host::ActivationToken;

use crate::cli::{self, CliArgs, ParsedCli};
use crate::config::{self, DesktopMacosOptionAsAlt, DesktopMacosTitlebar, DesktopSecondInstance};
use crate::platform;
use crate::platform::desktop_instance::Instance;

use super::AppRoot;
use super::entry::{apply_config_path, apply_runtime_arg, client_app, client_root};
use super::startup::StartupPlan;

type Result = std::result::Result<(), Box<dyn std::error::Error>>;

/// Application ID shared by the desktop window and shell shortcuts.
pub const DESKTOP_APP_ID: &str = platform::desktop_identity::APP_ID;

/// Whether rozi-desktop runs from a macOS app bundle, whose own icon the Dock should keep.
pub fn desktop_bundle_supplies_icon() -> bool {
    platform::desktop_identity::bundle_supplies_icon()
}

/// Report a fatal desktop startup error through stderr or a native dialog when stderr is absent.
pub fn report_startup_error(error: &dyn std::fmt::Display) {
    platform::desktop_identity::report_startup_error(error);
}

/// Startup settings applied by the native window host.
pub struct DesktopWindowOptions {
    pub option_as_alt: DesktopMacosOptionAsAlt,
    pub titlebar: DesktopMacosTitlebar,
    pub icon: Option<PathBuf>,
    pub font: tui_lipan::host::WindowFont,
    pub background_opacity: f32,
    pub translucent_cells: config::DesktopTranslucentCells,
    pub window_padding: [u16; 2],
    pub bold_is_bright: bool,
    pub window_size: Option<(u16, u16)>,
}

/// Run the regular Rozi client through a native frontend. The frontend owns its window loop.
///
/// # Safety
///
/// Call on the main thread before other threads are started. Startup reads and modifies the
/// process environment before passing control to the frontend.
pub unsafe fn run_desktop(
    token: Option<ActivationToken>,
    frontend: impl FnOnce(App, AppRoot, Option<ActivationToken>, DesktopWindowOptions) -> Result,
) -> Result {
    platform::login_environment::clear_desktop_activation();
    let mut args = std::env::args().skip(1).collect::<Vec<_>>();
    if !args.is_empty() {
        platform::desktop_identity::attach_cli_console();
    }
    apply_runtime_arg(&mut args)?;
    let new_window = args.first().is_some_and(|arg| arg == "--new-window");
    if new_window {
        args.remove(0);
    }
    #[cfg(feature = "native-pane")]
    let native_app = take_native_app(&mut args)?;
    #[cfg(feature = "native-pane")]
    let new_window = new_window || native_app.is_some();
    let parsed = if args.first().is_some_and(|arg| arg == "--open") {
        ParsedCli::Run(open_path(&args)?)
    } else {
        cli::parse_cli_args(args).map_err(invalid_input)?
    };
    let mut resume = None;
    let cli = match parsed {
        ParsedCli::Run(cli) => cli,
        ParsedCli::ResumeHandoff(id) => {
            resume = Some(id);
            CliArgs::default()
        }
        ParsedCli::Help { .. } | ParsedCli::SessionsHelp => {
            print_help();
            return Ok(());
        }
        ParsedCli::Doctor { config_path } => {
            apply_config_path(config_path);
            cli::doctor::run_desktop();
            return Ok(());
        }
        ParsedCli::Version => {
            cli::print_version();
            return Ok(());
        }
        ParsedCli::ApiDescribe => {
            cli::run_api_describe_cli()?;
            return Ok(());
        }
        _ => {
            return Err(
                invalid_input("use rozi for command-line control and administration").into(),
            );
        }
    };
    apply_config_path(cli.config_path.clone());
    if let Err(error) = crate::platform::install::desktop_from_process().recover_if_managed() {
        return Err(io::Error::other(format!(
            "managed desktop installation recovery failed: {error}"
        ))
        .into());
    }
    platform::server_lifecycle::check_host_supported().map_err(io::Error::other)?;
    platform::desktop_identity::set()?;
    platform::desktop_drop::init();

    if resume.is_some() {
        platform::paths::refresh_desktop_restart_path();
    }
    let bootstrap = platform::paths::find_bootstrap_desktop_companion()?;
    let environment_warning = platform::login_environment::prepare_desktop_environment(&bootstrap)
        .err()
        .map(|err| format!("Could not prepare the desktop environment: {err}"));
    // Re-resolve after the login shell updated PATH so a compatible CLI installed through
    // Homebrew, cargo, mise, or `rozi install` is preferred over the bundled fallback copy.
    let companion = platform::paths::find_desktop_companion().unwrap_or(bootstrap);
    platform::paths::use_desktop_companion(companion);
    #[cfg(target_os = "macos")]
    if let Ok(exe) = std::env::current_exe()
        && let Some(bundle) = platform::desktop_identity::app_bundle_root(&exe)
    {
        platform::paths::record_desktop_bundle_path(
            &platform::paths::PlatformEnv::from_process(),
            &bundle,
        );
    }

    let input_frontend = if cfg!(target_os = "macos") {
        config::InputFrontend::MacosDesktop
    } else {
        config::InputFrontend::Desktop
    };
    let loaded = config::load_client_config(input_frontend);
    let (guard, listener) = match loaded.config.desktop_second_instance {
        DesktopSecondInstance::NewWindow => (None, None),
        DesktopSecondInstance::Focus => {
            let focus_primary = !new_window && resume.is_none() && cli == CliArgs::default();
            match platform::desktop_instance::claim(
                focus_primary,
                token.as_ref().map(ActivationToken::as_str),
            )? {
                Instance::Forwarded => return Ok(()),
                Instance::Primary(guard, listener) => (Some(guard), Some(listener)),
                Instance::Independent => (None, None),
            }
        }
    };

    let mut plan = StartupPlan::resolve(&cli, loaded);
    plan.messages.extend(environment_warning);
    if let Some(id) = resume {
        plan.session = super::relaunch::resume_session(&id, &mut plan.messages);
    }
    // Bring SSH prompts into the client. The startup task prepares the askpass broker before
    // launching an attach, including when the window was opened without a terminal.
    crate::session::remote::askpass::claim_terminal();

    let app = client_app(&plan.config).background(tui_lipan::ScreenBackground::Theme);
    let window = DesktopWindowOptions {
        option_as_alt: plan.config.desktop_macos_option_as_alt,
        titlebar: plan.config.desktop_macos_titlebar,
        icon: plan.config.desktop_icon.clone(),
        font: plan.config.desktop_font.clone(),
        background_opacity: plan.config.desktop_background_opacity,
        translucent_cells: plan.config.desktop_translucent_cells,
        window_padding: plan.config.desktop_window_padding,
        bold_is_bright: plan.config.desktop_bold_is_bright,
        window_size: plan.config.desktop_window_size,
    };
    let handover = crate::state::HandoverSlot::default();
    let mut root = client_root(plan).with_handover(handover.clone());
    #[cfg(feature = "native-pane")]
    {
        root.native_app = native_app;
    }
    root.watch_hangup = false;
    root.desktop_listener = listener;
    let result = frontend(app, root, token, window);
    // Release the primary-instance lock before handing over so the replacement window claims it.
    drop(guard);
    crate::session::remote::askpass::shutdown();
    if result.is_ok()
        && let Some(handover) = handover.take()
    {
        super::relaunch::hand_over_desktop(handover);
    }
    result
}

#[cfg(feature = "native-pane")]
fn take_native_app(args: &mut Vec<String>) -> io::Result<Option<PathBuf>> {
    if args.first().is_none_or(|arg| arg != "--native-app") {
        return Ok(None);
    }
    let path = args
        .get(1)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .ok_or_else(|| {
            invalid_input("--native-app requires an absolute path to a trusted local executable")
        })?;
    args.drain(..2);
    Ok(Some(path))
}

fn print_help() {
    println!(
        "rozi-desktop [--runtime-dir DIR] [--new-window] [TARGET | sessions attach NAME | sessions new NAME]\n\
         rozi-desktop [--runtime-dir DIR] --open PATH\n\
         Use --open to start a session in a directory or in the parent directory of a file."
    );
    #[cfg(feature = "native-pane")]
    println!("rozi-desktop [--runtime-dir DIR] --native-app /path/to/app sessions attach NAME");
}

fn open_path(args: &[String]) -> io::Result<CliArgs> {
    let [_, path] = args else {
        return Err(invalid_input("--open requires exactly one local path"));
    };
    let path = Path::new(path).canonicalize()?;
    let cwd = if path.is_dir() {
        path.as_path()
    } else if path.is_file() {
        path.parent()
            .ok_or_else(|| invalid_input("the file has no parent directory"))?
    } else {
        return Err(invalid_input(
            "--open requires a directory or a regular file",
        ));
    };
    let cwd = cwd
        .to_str()
        .ok_or_else(|| invalid_input("the directory path is not UTF-8"))?;
    let suffix = getrandom::u64().map_err(|error| io::Error::other(error.to_string()))?;
    Ok(CliArgs {
        attach_session: Some(format!("desktop-{suffix:016x}")),
        session_command: cli::SessionCommand::New(cli::NewSession {
            cwd: Some(cwd.to_owned()),
            ..Default::default()
        }),
        ..Default::default()
    })
}

fn invalid_input(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opening_a_file_uses_its_parent_without_launching_it() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("script.sh");
        std::fs::write(
            &file,
            "#!/bin/sh
exit 1
",
        )
        .unwrap();
        let args = ["--open".into(), file.to_str().unwrap().into()];
        let launch = open_path(&args).unwrap();
        let crate::cli::SessionCommand::New(new) = launch.session_command else {
            panic!("expected a new session");
        };
        assert_eq!(
            Path::new(new.cwd.as_deref().unwrap()),
            directory.path().canonicalize().unwrap()
        );
        assert!(new.profile.is_none());
    }
}
