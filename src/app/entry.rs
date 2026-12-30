use std::io::Write;
use std::time::Duration;

use tui_lipan::prelude::*;
use tui_lipan::{
    ChordMismatchPolicy, CopyFeedback, CopyFeedbackEffect, CopyOnSelect, CursorTrailFill,
    CursorTrailMotion, CursorTrailTrigger, KeyDispatchPolicy, PasteSource, RightClickAction,
    TerminalKeyPolicy,
};

use crate::config::Config;
use crate::{cli, config, control, ops, platform};

use super::{AppRoot, exit_report, startup::StartupPlan};

/// The trail `[animations.cursor_trail]` asks for, or `None` when it, or animations as a whole,
/// are off.
pub(crate) fn cursor_trail(config: &Config, theme: &Theme) -> Option<CursorTrail> {
    use crate::layout::anim::{
        CursorTrailColor, CursorTrailMode, CursorTrailMotionStyle, CursorTrailStyle,
    };

    let animations = &config.animations;
    let settings = animations.cursor_trail;
    let trigger = match settings.mode {
        _ if !animations.enabled => return None,
        CursorTrailMode::Off => return None,
        CursorTrailMode::Focus => CursorTrailTrigger::FocusChange,
        // AppRoot::on_focus_changed skips the focus move for JumpsOnly.
        CursorTrailMode::Jump | CursorTrailMode::JumpsOnly => CursorTrailTrigger::jump(),
    };
    let mut trail = CursorTrail::new()
        .trigger(trigger)
        .motion(match settings.motion {
            CursorTrailMotionStyle::Spring => CursorTrailMotion::Spring(settings.spring),
            CursorTrailMotionStyle::Glide => CursorTrailMotion::Glide {
                duration: settings.glide_duration,
            },
        })
        .fill(match settings.style {
            CursorTrailStyle::Tint => CursorTrailFill::Tint,
            CursorTrailStyle::Smear | CursorTrailStyle::Sparks => CursorTrailFill::Solid,
        })
        .opacity(settings.opacity)
        .taper(settings.taper)
        .settle(settings.settle)
        .max_length(settings.max_length)
        .glyphs(settings.glyphs)
        .particles((settings.style == CursorTrailStyle::Sparks).then_some(settings.particle));
    // `Cursor` leaves the color to the framework: the program's cursor color, then the
    // terminal's.
    match settings.color {
        CursorTrailColor::Cursor => {}
        CursorTrailColor::Accent => {
            if !matches!(
                theme.border_active,
                Color::Reset | Color::Backdrop | Color::Transparent
            ) {
                trail = trail.color(theme.border_active);
            }
        }
        CursorTrailColor::Rgb(r, g, b) => trail = trail.color(Color::Rgb(r, g, b)),
    }
    Some(trail)
}

/// Hand the runtime the trail the current config and theme ask for. Both change in many places
/// (reloads, theme files, Settings, profiles), so the post-update sync calls this rather than
/// each of them.
pub(crate) fn sync_cursor_trail(ctx: &mut Context<super::AppRoot>) {
    let trail = cursor_trail(&ctx.state.config, &ctx.state.theme);
    if ctx.cursor_trail() != trail {
        ctx.set_cursor_trail(trail);
    }
}

struct TerminalHostServices;

impl tui_lipan::host::HostServices for TerminalHostServices {
    fn notify(
        &mut self,
        notification: &tui_lipan::host::Notification,
        reply: tui_lipan::host::Reply,
    ) {
        crate::platform::notifications::notify(&notification.title, &notification.body);
        reply.answer(Ok(()));
    }

    fn open_url(&mut self, url: &str, reply: tui_lipan::host::Reply) {
        reply.answer(
            tui_lipan::utils::open_url(url)
                .map_err(|error| tui_lipan::host::ServiceError::Failed(error.to_string())),
        );
    }
}

pub(crate) fn clipboard_config(config: &Config) -> ClipboardConfig {
    // OSC52 always targets the *local* terminal emulator that hosts this client. Under `--remote`
    // that is what we want: copy from a remote pane reaches the local clipboard. Disabling
    // `enable_osc52` drops OSC52 without redirecting copies to the remote host.
    ClipboardConfig {
        copy_on_mouse_select: match config.clipboard.copy_on_select {
            config::CopyOnSelect::Disabled => CopyOnSelect::Disabled,
            config::CopyOnSelect::PrimarySelection => CopyOnSelect::PrimarySelection,
            config::CopyOnSelect::Clipboard => CopyOnSelect::Clipboard,
            config::CopyOnSelect::Both => CopyOnSelect::Both,
        },
        middle_click_paste: match config.clipboard.middle_click_paste {
            config::MiddleClickPaste::Disabled => PasteSource::Disabled,
            config::MiddleClickPaste::PrimarySelection => PasteSource::PrimarySelection,
            config::MiddleClickPaste::Clipboard => PasteSource::Clipboard,
        },
        right_click_action: match config.clipboard.right_click {
            // The pane's own context-menu handler takes this click; see `view::pane`.
            config::RightClickClipboardAction::ContextMenu
            | config::RightClickClipboardAction::Disabled => RightClickAction::Disabled,
            config::RightClickClipboardAction::PasteClipboard => RightClickAction::PasteClipboard,
            config::RightClickClipboardAction::CopyOrPaste => RightClickAction::CopyOrPaste,
        },
        enable_osc52: config.clipboard.enable_osc52,
        copy_feedback: copy_feedback(config),
        ..ClipboardConfig::default()
    }
}

/// The copy highlight, with moving effects held to a plain flash while animations are off.
fn copy_feedback(config: &Config) -> CopyFeedback {
    let effect = match config.clipboard.copy_feedback {
        config::CopyFeedback::Off => CopyFeedbackEffect::Off,
        config::CopyFeedback::Flash => CopyFeedbackEffect::Flash,
        _ if !config.animations.enabled => CopyFeedbackEffect::Flash,
        config::CopyFeedback::Fade => CopyFeedbackEffect::Fade,
        config::CopyFeedback::Scan => CopyFeedbackEffect::Scan,
        config::CopyFeedback::Pulse => CopyFeedbackEffect::Pulse,
    };
    CopyFeedback::new(effect)
        .on_select(config.clipboard.copy_feedback_on_select)
        .clear_selection(config.clipboard.clear_selection_after_copy)
}

/// How long a copy highlight that rozi starts itself stays on screen; zero when there is none.
pub(crate) fn clipboard_copy_feedback_duration(config: &Config) -> Duration {
    let feedback = copy_feedback(config);
    if feedback.is_visible() {
        feedback.duration
    } else {
        Duration::ZERO
    }
}

/// Point config loading at `--config <PATH>` before any command reads it.
///
/// Every entry point that loads config goes through here, so a server, a remote `sessions list`,
/// and the UI all honour the same flag rather than the UI alone.
pub(super) fn apply_config_path(path: Option<String>) {
    if let Some(path) = path {
        unsafe {
            std::env::set_var("ROZI_CONFIG", path);
        }
    }
}

pub(super) fn apply_runtime_arg(args: &mut Vec<String>) -> std::io::Result<()> {
    if args.first().is_some_and(|arg| arg == "--runtime-dir") {
        let path = args
            .get(1)
            .filter(|path| !path.is_empty() && !path.starts_with("--"))
            .ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "--runtime-dir requires a directory",
                )
            })?;
        crate::platform::paths::select_runtime_dir(std::path::Path::new(path))?;
        args.drain(..2);
    }
    Ok(())
}

pub fn run() -> Result<()> {
    // Ahead of argument parsing: `ssh` re-executes this binary as its askpass helper with a prompt
    // where rozi expects a subcommand. The environment it was handed says so unambiguously, and
    // only `session::remote::askpass::configure` ever sets it.
    if let Some(helper) = crate::session::remote::askpass::helper_invocation() {
        helper.run();
    }

    let mut args = std::env::args().skip(1).collect::<Vec<_>>();
    apply_runtime_arg(&mut args)?;
    let parsed = match cli::parse_cli_args(args.clone()) {
        Ok(parsed) => parsed,
        Err(message) => {
            eprintln!("{message}");
            eprintln!("{}", cli::usage_hint(&args));
            std::process::exit(1);
        }
    };

    // Pure extension diagnostics, namespace help, and the built-in skill do not need a runnable
    // terminal host or a healthy managed binary. Keeping them first makes them useful while
    // repairing either.
    let parsed = match parsed {
        cli::ParsedCli::Extensions(command) => match command {
            cli::ExtensionsCommand::List {
                json,
                verbose,
                config_path,
            } => {
                apply_config_path(config_path);
                return cli::run_list_extensions_cli(json, verbose);
            }
            cli::ExtensionsCommand::New { id } => {
                return cli::run_new_extension_cli(&id);
            }
            cli::ExtensionsCommand::Runtime => {
                return crate::extension_runtime::server::serve(
                    std::io::stdin(),
                    std::io::stdout(),
                )
                .map_err(Into::into);
            }
            cli::ExtensionsCommand::Check { path, json } => {
                if !cli::run_check_extension_cli(&path, json)? {
                    std::process::exit(1);
                }
                return Ok(());
            }
            cli::ExtensionsCommand::Install {
                source,
                link,
                config_path,
            } => {
                apply_config_path(config_path);
                return cli::run_install_extension_cli(&source, link);
            }
            cli::ExtensionsCommand::Remove {
                id,
                purge,
                config_path,
            } => {
                apply_config_path(config_path);
                return cli::run_remove_extension_cli(&id, purge);
            }
            cli::ExtensionsCommand::Update { id, config_path } => {
                apply_config_path(config_path);
                return cli::run_update_extension_cli(id.as_deref());
            }
            cli::ExtensionsCommand::Logs { id, unit, lines } => {
                return cli::run_logs_extension_cli(&id, unit.as_deref(), lines);
            }
        },
        cli::ParsedCli::ExtensionsDeploy(command) => {
            apply_config_path(command.config_path.clone());
            return cli::run_deploy_extension_cli(command);
        }
        cli::ParsedCli::ExtensionsHelp => {
            cli::print_extensions_help();
            return Ok(());
        }
        cli::ParsedCli::ExtensionsCheckHelp => {
            cli::print_extensions_check_help();
            return Ok(());
        }
        cli::ParsedCli::ExtensionsInstallHelp => {
            cli::print_extensions_install_help();
            return Ok(());
        }
        cli::ParsedCli::ExtensionsRemoveHelp => {
            cli::print_extensions_remove_help();
            return Ok(());
        }
        cli::ParsedCli::ExtensionsUpdateHelp => {
            cli::print_extensions_update_help();
            return Ok(());
        }
        cli::ParsedCli::WorktreesHelp => {
            cli::print_worktrees_help();
            return Ok(());
        }
        cli::ParsedCli::PortsHelp => {
            cli::print_ports_help();
            return Ok(());
        }
        cli::ParsedCli::SessionsHelp => {
            cli::print_sessions_help();
            return Ok(());
        }
        cli::ParsedCli::AgentsHelp => {
            cli::print_agents_help();
            return Ok(());
        }
        cli::ParsedCli::RecordHelp => {
            cli::print_record_help();
            return Ok(());
        }
        cli::ParsedCli::SkillHelp => {
            cli::print_skill_help();
            return Ok(());
        }
        cli::ParsedCli::Skill(command) => {
            if let Err(message) = cli::run_skill_cli(command) {
                eprintln!("rozi: {message}");
                std::process::exit(1);
            }
            return Ok(());
        }
        // Ahead of recovery on purpose. Both print and exit without consulting the managed layout,
        // and they are what someone runs to work out why an installation is unhappy - a misconfigured
        // one must not be able to take them down with it.
        cli::ParsedCli::Help { advanced } => {
            cli::print_help(advanced);
            return Ok(());
        }
        cli::ParsedCli::Doctor { config_path } => {
            apply_config_path(config_path);
            cli::doctor::run();
            return Ok(());
        }
        cli::ParsedCli::Pair(pair) => {
            apply_config_path(pair.config_path.clone());
            if let Err(message) = cli::run_pair_cli(pair) {
                eprintln!("rozi: {message}");
                std::process::exit(1);
            }
            return Ok(());
        }
        cli::ParsedCli::PairList { json, config_path } => {
            apply_config_path(config_path);
            cli::run_pair_list_cli(json);
            return Ok(());
        }
        cli::ParsedCli::PairServe { also } => {
            if let Err(message) = cli::run_pair_serve_cli(also) {
                eprintln!("rozi: {message}");
                std::process::exit(1);
            }
            return Ok(());
        }
        cli::ParsedCli::PairAccept { ticket, keys } => {
            if let Err(message) = cli::run_pair_accept_cli(&ticket, &keys) {
                eprintln!("rozi: {message}");
                std::process::exit(1);
            }
            return Ok(());
        }
        cli::ParsedCli::PairHold { ticket, public } => {
            if let Err(message) = cli::run_pair_hold_cli(ticket, &public) {
                eprintln!("rozi: {message}");
                std::process::exit(1);
            }
            return Ok(());
        }
        cli::ParsedCli::Version => {
            cli::print_version();
            return Ok(());
        }
        cli::ParsedCli::ResumeProgram(payload) => {
            let Some(argv) = crate::pane::launch::decode_held_program(&payload) else {
                eprintln!("rozi: not a command Rozi held for this pane");
                std::process::exit(2);
            };
            // As the shell's foreground job, in its environment, with every argument as reported.
            let (program, args) = argv.split_first().expect("decoded commands are not empty");
            let args: Vec<_> = args.iter().map(std::ffi::OsString::from).collect();
            match crate::platform::relaunch::replace_process(std::path::Path::new(program), &args) {
                Ok(code) => std::process::exit(code),
                Err(error) => {
                    eprintln!("rozi: {program}: {error}");
                    std::process::exit(127);
                }
            }
        }
        cli::ParsedCli::ReleaseNotes(version) => {
            ops::release_notes::print_embedded(version.as_ref());
            return Ok(());
        }
        // Runs inside the user's login shell while rozi reads its environment, so it prints
        // whatever state the host's installation is in.
        cli::ParsedCli::PrintEnvironment { nonce } => {
            crate::platform::login_environment::print_environment(&nonce)?;
            return Ok(());
        }
        cli::ParsedCli::ApiDescribe => return cli::run_api_describe_cli(),
        cli::ParsedCli::ApiSchema => return cli::run_api_schema_cli(),
        cli::ParsedCli::ApiCommands => return cli::run_api_commands_cli(),
        cli::ParsedCli::ApiCommand(id) => return cli::run_api_command_cli(&id),
        parsed => parsed,
    };

    // Control clients only bridge one request to an already-running UI. Managed-installation
    // recovery verifies retained binaries and can take hundreds of milliseconds; doing that before
    // every `run-action` makes editor edge navigation visibly stall without making the request any
    // safer. The serving UI already passed recovery when it started.
    let parsed = match parsed {
        cli::ParsedCli::Control(command) => {
            apply_config_path(command.config_path.clone());
            return cli::run_control_cli(command);
        }
        cli::ParsedCli::AgentAnswer(command, options) => {
            apply_config_path(command.config_path.clone());
            return cli::run_agent_answer(command, options);
        }
        cli::ParsedCli::AgentLaunch { control, agent } => {
            apply_config_path(control.config_path.clone());
            return cli::run_agent_launch(control, &agent);
        }
        cli::ParsedCli::Publish(command) => return cli::run_publish_cli(command),
        cli::ParsedCli::Subscribe(command) => return cli::run_subscribe_cli(command),
        cli::ParsedCli::Pick(command) => return cli::run_pick_cli(command),
        cli::ParsedCli::Prompt(command) => return cli::run_prompt_cli(command),
        cli::ParsedCli::Record(command) => return cli::run_record_cli(command),
        cli::ParsedCli::InstallDesktop => {
            if let Err(message) = crate::platform::install::install_desktop() {
                eprintln!("rozi: installation failed: {message}");
                std::process::exit(1);
            }
            println!("Open Rozi from your application launcher.");
            return Ok(());
        }
        parsed => parsed,
    };

    // Reconcile a managed pointer before commands can update or start the application. This keeps
    // updater recovery ahead of ConPTY checks, endpoints, sessions, and the TUI.
    if let Err(message) = cli::recover_managed_installation() {
        eprintln!("rozi: {message}");
        std::process::exit(1);
    }

    let parsed = match parsed {
        cli::ParsedCli::Install => {
            if let Err(message) = cli::run_install_cli() {
                eprintln!("rozi: {message}");
                std::process::exit(1);
            }
            return Ok(());
        }
        cli::ParsedCli::Update(command) => {
            if let Err(message) = cli::run_update_cli(command) {
                eprintln!("rozi: {message}");
                std::process::exit(1);
            }
            return Ok(());
        }
        parsed => parsed,
    };

    // Runtime/session commands receive the host support check. Pure installation and extension
    // diagnostics above intentionally remain usable on a host that cannot launch the TUI.
    if let Err(reason) = platform::server_lifecycle::check_host_supported() {
        eprintln!("rozi: {reason}");
        std::process::exit(1);
    }

    let mut resume = None;
    let cli = match parsed {
        cli::ParsedCli::Server {
            name,
            fresh,
            config_path,
            startup_nonce,
            resurrect,
            cwd,
        } => {
            apply_config_path(config_path);
            return cli::run_server_cli(&name, fresh, startup_nonce, resurrect, cwd.as_deref());
        }
        cli::ParsedCli::RemoteServe { name, autostart } => {
            return cli::run_remote_serve_cli(&name, autostart);
        }
        cli::ParsedCli::RemoteCall { name } => {
            return cli::run_remote_call_cli(&name);
        }
        cli::ParsedCli::RemoteControl { name } => {
            return cli::run_remote_control_cli(&name);
        }
        cli::ParsedCli::RemotePeerBridge { peer } => {
            return cli::run_remote_peer_bridge_cli(&peer);
        }
        cli::ParsedCli::RemoteWorktrees => return cli::run_remote_worktrees_cli(),
        cli::ParsedCli::RemoteReadFile => return cli::run_remote_read_file_cli(),
        cli::ParsedCli::Worktrees(command) => {
            apply_config_path(command.config_path.clone());
            match cli::run_worktrees_cli(command) {
                Ok(Some(launch)) => launch,
                Ok(None) => return Ok(()),
                Err(message) => {
                    eprintln!("rozi: {message}");
                    std::process::exit(1);
                }
            }
        }
        cli::ParsedCli::Sessions(command) => match command {
            cli::SessionsCommand::Watch { config_path } => {
                apply_config_path(config_path);
                return crate::session::remote::monitor::serve(
                    std::io::stdin(),
                    &mut std::io::stdout().lock(),
                    crate::session::remote::monitor::IDLE_LIMIT,
                    || std::process::exit(0),
                )
                .map_err(Into::into);
            }
            cli::SessionsCommand::List {
                format,
                remote,
                config_path,
            } => {
                apply_config_path(config_path);
                return cli::run_list_sessions_cli(format, remote.as_deref());
            }
            cli::SessionsCommand::NewDetached {
                name,
                cwd,
                resurrect,
                remote,
                config_path,
            } => {
                apply_config_path(config_path);
                return cli::run_new_detached_session_cli(
                    &name,
                    resurrect,
                    remote.as_deref(),
                    cwd.as_deref(),
                );
            }
            cli::SessionsCommand::Restart {
                name,
                resurrect,
                remote,
                config_path,
            } => {
                apply_config_path(config_path);
                return cli::run_restart_session_cli(&name, resurrect, remote.as_deref());
            }
            cli::SessionsCommand::Upgrade {
                name,
                remote,
                config_path,
            } => {
                apply_config_path(config_path);
                return cli::run_upgrade_session_cli(&name, remote.as_deref());
            }
            cli::SessionsCommand::Kill {
                name,
                remote,
                config_path,
            } => {
                apply_config_path(config_path);
                return cli::run_kill_session_cli(&name, remote.as_deref());
            }
        },
        cli::ParsedCli::Run(args) => args,
        cli::ParsedCli::ResumeHandoff(id) => {
            resume = Some(id);
            cli::CliArgs::default()
        }
        cli::ParsedCli::Control(_)
        | cli::ParsedCli::AgentAnswer(..)
        | cli::ParsedCli::AgentLaunch { .. }
        | cli::ParsedCli::Publish(_)
        | cli::ParsedCli::Subscribe(_)
        | cli::ParsedCli::Pick(_)
        | cli::ParsedCli::Prompt(_)
        | cli::ParsedCli::Record(_)
        | cli::ParsedCli::RecordHelp
        | cli::ParsedCli::Help { .. }
        | cli::ParsedCli::Version
        | cli::ParsedCli::ResumeProgram(_)
        | cli::ParsedCli::Doctor { .. }
        | cli::ParsedCli::Pair(_)
        | cli::ParsedCli::PairList { .. }
        | cli::ParsedCli::PairServe { .. }
        | cli::ParsedCli::PairAccept { .. }
        | cli::ParsedCli::PairHold { .. }
        | cli::ParsedCli::ReleaseNotes(_)
        | cli::ParsedCli::ApiDescribe
        | cli::ParsedCli::PrintEnvironment { .. }
        | cli::ParsedCli::ApiSchema
        | cli::ParsedCli::ApiCommands
        | cli::ParsedCli::ApiCommand(_)
        | cli::ParsedCli::Skill(_)
        | cli::ParsedCli::SkillHelp
        | cli::ParsedCli::SessionsHelp
        | cli::ParsedCli::WorktreesHelp
        | cli::ParsedCli::PortsHelp
        | cli::ParsedCli::AgentsHelp
        | cli::ParsedCli::Extensions(_)
        | cli::ParsedCli::ExtensionsDeploy(_)
        | cli::ParsedCli::ExtensionsHelp
        | cli::ParsedCli::ExtensionsCheckHelp
        | cli::ParsedCli::ExtensionsInstallHelp
        | cli::ParsedCli::ExtensionsRemoveHelp
        | cli::ParsedCli::ExtensionsUpdateHelp
        | cli::ParsedCli::Install
        | cli::ParsedCli::InstallDesktop
        | cli::ParsedCli::Update(_) => unreachable!("early CLI command returned above"),
    };

    apply_config_path(cli.config_path.clone());

    use_native_key_names();
    let mut plan = StartupPlan::resolve(&cli, config::load_config());
    if let Some(id) = resume {
        plan.session = super::relaunch::resume_session(&id, &mut plan.messages);
    }

    let app = client_app(&plan.config)
        .terminal_host_services(TerminalHostServices)
        .live_host_terminal_colors(true)
        .require_utf8(true);

    // Probe / prompt / install before the TUI takes stdin (install = "prompt"). Sessions does all of
    // that itself, except the prompts of an ssh too old to hand them over.
    let interactive = std::io::IsTerminal::is_terminal(&std::io::stdin());
    let in_sessions = interactive
        && plan.connects_in_sessions()
        && (plan.config.remote.batch_mode
            || crate::session::remote::askpass::ssh_redirects_prompts());
    if let Some(target) = plan.remote()
        && !in_sessions
        && let Err(err) =
            crate::session::remote::ensure_remote_binary(target, &plan.config.remote, interactive)
    {
        eprintln!("rozi: {err}");
        std::process::exit(1);
    }
    // From here the TUI owns the terminal: an ssh prompt goes through the in-app dialog or, with no
    // broker to carry it, is refused rather than drawn over the UI.
    crate::session::remote::askpass::claim_terminal();

    let handover = crate::state::HandoverSlot::default();
    let outcome = app
        .mount(client_root(plan).with_handover(handover.clone()))
        .exit_view(crate::view::exit::exit_view)
        .run();
    // The terminal is ours to write to again.
    exit_report::flush();
    // The control socket has a guard the app owns; the askpass endpoint is reached from worker
    // threads with no such owner, so it is retired here.
    crate::session::remote::askpass::shutdown();
    // The UI has torn down and given the terminal back, which is the only moment it can pass to
    // the build a relaunch chose.
    if outcome.is_ok()
        && let Some(handover) = handover.take()
    {
        super::relaunch::hand_over(handover);
    }
    if outcome.is_err() && tui_lipan::style::host_renders_utf8() == Some(false) {
        // Refused before the session started, so there is nothing to clean up and nothing more
        // useful to say than why.
        let _ = writeln!(std::io::stderr(), "rozi: {NO_UTF8_TERMINAL}");
        std::process::exit(1);
    }
    outcome
}

/// Show Option and Cmd in key labels on macOS. Only the UI does this, before it loads the config:
/// CLI output keeps one spelling on every system.
pub(super) fn use_native_key_names() {
    tui_lipan::set_modifier_names(tui_lipan::ModifierNames::native());
}

pub(crate) fn desktop_client_app(config: &Config) -> App {
    client_app(config).background(tui_lipan::ScreenBackground::Theme)
}

pub(super) fn client_app(config: &Config) -> App {
    App::new()
        .pane_policy(tui_lipan::host::PanePolicy {
            notifications: true,
            bell: true,
            ..Default::default()
        })
        .toast_placement(ToastPlacement::BottomEnd)
        .toast_margin((1, 2, 1, 1))
        .clipboard_config(clipboard_config(config))
        // Read once at startup: the runner turns this into its poll interval, so a live config
        // reload cannot move it. Detaching and reattaching picks up a new value.
        .frame_rate(config.frame_rate)
        .mouse(true)
        .dismiss_hover_on_key(true)
        .scroll_wheel_multiplier(config.input.scroll_multiplier)
        // Leader chords (`ctrl-a c`) and WM-modifier chords (`alt-c`) are executable command
        // shortcuts (see `commands/`), not a framework keymap file - resolve them ahead of
        // focused widgets/terminal passthrough so they win regardless of what has focus.
        .key_dispatch_policy(KeyDispatchPolicy::AppCommandsFirst)
        .terminal_key_policy(TerminalKeyPolicy::AppCommandsThenTerminal)
        // Pressing the prefix is an explicit entry into rozi's command state, so the next key
        // belongs to rozi whatever it turns out to be: it runs a binding, cancels with Esc, is
        // forwarded by the explicit `<prefix> <prefix>` command, or - being unbound - does nothing.
        // The default policy instead replays an unbound key into the pane, which makes a mistyped
        // chord type a stray character into the shell.
        .chord_mismatch_policy(ChordMismatchPolicy::CancelOnly)
        // How long the prefix is held before the which-key strip appears. Only that strip reads the
        // delayed signal; the PREFIX badge, the withheld caret, and prefix mouse gestures all stay
        // on the instant `command_chord_pending`.
        .command_chord_reveal_delay(config.input.which_key.reveal_delay())
        // Ctrl-q is unbound: rozi's own `quit`/`detach` commands own client lifecycle exits.
        .global_quit(None)
}

pub(super) fn client_root(mut plan: StartupPlan) -> AppRoot {
    let (control_listener, control_guard) = match control::bind_control_socket() {
        Ok((listener, guard)) => (Some(listener), Some(guard)),
        Err(err) => {
            plan.messages
                .push(format!("Control socket unavailable: {err}"));
            (None, None)
        }
    };

    AppRoot::new(
        plan.config,
        plan.profile,
        plan.messages,
        control_listener,
        control_guard,
        plan.session,
    )
    .with_startup_cwd(plan.cwd)
}

/// What a terminal without UTF-8 is told instead of getting a UI it cannot draw.
const NO_UTF8_TERMINAL: &str = "this terminal does not display UTF-8 text, so rozi's interface \
would come out garbled. Run rozi in a terminal emulator with UTF-8 support.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_macos_paste_shortcuts_deliver_bracketed_text_and_raw_pane_keys() {
        use crate::session::client::{ClientOutbound, SessionClient};
        use tui_lipan::{ClipboardError, ClipboardProvider, TestBackend};

        struct Clipboard;
        impl ClipboardProvider for Clipboard {
            fn read_clipboard_text(&mut self) -> std::result::Result<String, ClipboardError> {
                Ok("clipboard sample".into())
            }

            fn write_clipboard_text(&mut self, _: &str) -> std::result::Result<(), ClipboardError> {
                Ok(())
            }
        }

        crate::test_support::on_large_stack(|| {
            crate::test_support::isolate_user_dirs();
            let mut root = AppRoot::default();
            root.config.input.frontend = crate::config::InputFrontend::MacosDesktop;
            let app = client_app(&root.config).clipboard_provider(Clipboard);
            let mut backend = TestBackend::new_with_app(app, root, ());
            let (client, rx) = SessionClient::test_channel();
            let state = backend.state_mut();
            state.current_mut().session_client = Some(client);
            let pane = &mut state.current_mut().workspaces[0].panes[0];
            pane.opening = false;
            pane.terminal_active = true;
            pane.terminal.process_server_output(b"\x1b[?2004h");
            let terminal_key = pane.keys.terminal.clone();
            backend.render();
            assert!(backend.focus_key(&terminal_key));

            for mods in [KeyMods::SUPER, KeyMods::CTRL, KeyMods::ALT] {
                backend
                    .send_key(KeyEvent::new(KeyCode::Char('v'), mods))
                    .unwrap();
            }
            backend
                .send_key(KeyEvent::new(KeyCode::Char('a'), KeyMods::CTRL))
                .unwrap();
            backend
                .send_key(KeyEvent::new(KeyCode::Char('v'), KeyMods::NONE))
                .unwrap();

            let bytes = rx
                .try_iter()
                .filter_map(|msg| match msg {
                    ClientOutbound::PaneInput { bytes, .. } => Some(bytes),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(
                bytes,
                [
                    b"\x1b[200~clipboard sample\x1b[201~".as_slice(),
                    b"\x16",
                    b"\x1bv",
                    b"\x1b[200~clipboard sample\x1b[201~",
                ]
            );
        });
    }

    #[test]
    fn clipboard_policy_maps_to_framework_config() {
        let mut config = Config::default();
        config.clipboard.copy_on_select = config::CopyOnSelect::Both;
        config.clipboard.middle_click_paste = config::MiddleClickPaste::Clipboard;
        config.clipboard.right_click = config::RightClickClipboardAction::CopyOrPaste;
        config.clipboard.enable_osc52 = false;

        let runtime = clipboard_config(&config);
        assert_eq!(runtime.copy_on_mouse_select, CopyOnSelect::Both);
        assert_eq!(runtime.middle_click_paste, PasteSource::Clipboard);
        assert_eq!(runtime.right_click_action, RightClickAction::CopyOrPaste);
        assert!(!runtime.enable_osc52);
    }

    #[test]
    fn copy_feedback_maps_to_framework_config() {
        let mut config = Config::default();
        let runtime = clipboard_config(&config).copy_feedback;
        assert_eq!(runtime.effect, CopyFeedbackEffect::Flash);
        assert!(!runtime.on_select);
        assert!(!runtime.clear_selection);

        config.clipboard.copy_feedback = config::CopyFeedback::Scan;
        config.clipboard.copy_feedback_on_select = true;
        config.clipboard.clear_selection_after_copy = true;
        let runtime = clipboard_config(&config).copy_feedback;
        assert_eq!(runtime.effect, CopyFeedbackEffect::Scan);
        assert_eq!(
            runtime.duration,
            CopyFeedbackEffect::Scan.default_duration()
        );
        assert!(runtime.on_select);
        assert!(runtime.clear_selection);
        assert_eq!(clipboard_copy_feedback_duration(&config), runtime.duration);
    }

    #[test]
    fn copy_feedback_holds_still_while_animations_are_off() {
        let mut config = Config::default();
        config.animations.enabled = false;
        for (setting, expected) in [
            (config::CopyFeedback::Fade, CopyFeedbackEffect::Flash),
            (config::CopyFeedback::Scan, CopyFeedbackEffect::Flash),
            (config::CopyFeedback::Pulse, CopyFeedbackEffect::Flash),
            (config::CopyFeedback::Off, CopyFeedbackEffect::Off),
        ] {
            config.clipboard.copy_feedback = setting;
            assert_eq!(
                clipboard_config(&config).copy_feedback.effect,
                expected,
                "{setting:?}"
            );
        }
        assert_eq!(clipboard_copy_feedback_duration(&config), Duration::ZERO);
    }

    #[test]
    fn mouse_policy_preserves_framework_primary_capability() {
        let expected = ClipboardConfig::default().enable_primary_selection;

        let mut primary = Config::default();
        primary.clipboard.copy_on_select = config::CopyOnSelect::PrimarySelection;
        primary.clipboard.middle_click_paste = config::MiddleClickPaste::PrimarySelection;

        let mut regular = Config::default();
        regular.clipboard.copy_on_select = config::CopyOnSelect::Clipboard;
        regular.clipboard.middle_click_paste = config::MiddleClickPaste::Disabled;

        assert_eq!(
            clipboard_config(&primary).enable_primary_selection,
            expected
        );
        assert_eq!(
            clipboard_config(&regular).enable_primary_selection,
            expected
        );
    }
}
