use tui_lipan::prelude::*;

use crate::AppRoot;
use crate::config::UserCommandAction;
use crate::pane::id::PaneId;
use crate::state::PaneIdentity;

pub(crate) fn execute(ctx: &mut Context<AppRoot>, action: &UserCommandAction) -> Update {
    execute_with_env(ctx, action, Vec::new())
}

/// Run a user command with extra environment for this spawn only.
///
/// `env` is how a caller hands an untrusted value — a filename from the file tree, say — to a
/// command line without ever putting it *in* that command line. The command references it as
/// `"$VAR"`, which the shell expands as a single word rather than re-parsing for command syntax.
/// `Send` ignores it: it starts no process, it only types text into an existing one.
pub(crate) fn execute_with_env(
    ctx: &mut Context<AppRoot>,
    action: &UserCommandAction,
    env: Vec<(String, String)>,
) -> Update {
    execute_with_env_from_pane(ctx, action, env, None)
}

pub(crate) fn execute_with_env_from_pane(
    ctx: &mut Context<AppRoot>,
    action: &UserCommandAction,
    mut env: Vec<(String, String)>,
    source: Option<PaneId>,
) -> Update {
    // Popups always use the current session server; run panes use it outside the scratchpad.
    // A remote server must never receive this client's state directory.
    let remote_pane = ctx.state.current().remote_host.is_some()
        && match action {
            UserCommandAction::Run { .. } => !ctx.state.scratch_visible,
            UserCommandAction::Popup { .. } => true,
            _ => false,
        };
    if remote_pane {
        env.retain(|(key, _)| key != crate::config::STATE_DIR_ENV);
    } else if !matches!(action, UserCommandAction::Send(_))
        && let Err(update) = prepare_client_command_env(ctx, &env)
    {
        return update;
    }
    let (spawn_cwd, local_cwd) = match source {
        Some(id) => {
            let local_cwd = source_local_cwd(&ctx.state, id);
            let spawn_cwd = if remote_pane {
                source_host_cwd(&ctx.state, id)
            } else {
                local_cwd.clone()
            };
            (spawn_cwd, local_cwd)
        }
        None => (
            if remote_pane {
                crate::pane::lifecycle::session_spawn_cwd(&ctx.state)
            } else {
                crate::pane::lifecycle::focused_spawn_cwd(&ctx.state)
            },
            crate::pane::lifecycle::focused_local_cwd(&ctx.state),
        ),
    };
    match action {
        // `Exec` needs no session: it starts no PTY, so there is nothing for a session to own.
        UserCommandAction::Exec { .. } | UserCommandAction::ExecDirect { .. } => {}
        UserCommandAction::Run { .. } | UserCommandAction::Popup { .. } => {
            if let Some(update) = crate::ops::session::ensure_session_for_pty(
                ctx,
                crate::state::PendingSessionAction::UserCommand {
                    action: action.clone(),
                    env: env.clone(),
                },
            ) {
                return update;
            }
        }
        UserCommandAction::Send(_) => {}
    }
    match action {
        UserCommandAction::Run { command, keep_open } => {
            let identity = PaneIdentity {
                launch: Some(crate::pane::launch::PaneLaunch::shell(command.clone())),
                keep_open: *keep_open,
                // `cargo build` means "build the project I am looking at"; without this the command
                // runs wherever the session server was started.
                cwd: spawn_cwd,
                env,
                ..PaneIdentity::default()
            };
            if ctx.state.scratch_visible {
                // Beside the pane it was started from, as in a workspace.
                let beside = source
                    .filter(|id| crate::scratchpad::contains(&ctx.state, *id))
                    .or(ctx.state.scratch.focused_pane);
                return crate::pane::lifecycle::spawn_pane_in_scratch(ctx, beside, identity).1;
            }
            // Beside the pane it was started from, which need not be the focused one.
            crate::pane::lifecycle::spawn_interactive_pane(
                ctx,
                ctx.state.current().active_workspace,
                source,
                identity,
            )
            .1
        }
        UserCommandAction::Send(text) => {
            let Some(id) = source.or_else(|| ctx.state.focused_pane()) else {
                return Update::full();
            };
            if let Err(err) =
                crate::pane::pty_events::send_pane_bytes(ctx, id, text.as_bytes().to_vec())
            {
                crate::pane::pty_events::notify_error(ctx, "Command failed", err);
            }
            Update::full()
        }
        UserCommandAction::Exec { command } => exec_shell(ctx, command, env, local_cwd),
        UserCommandAction::ExecDirect { argv } => exec_direct(ctx, argv, env, local_cwd),
        UserCommandAction::Popup { command, keep_open } => crate::ops::popup::open(
            ctx,
            command.clone(),
            spawn_cwd,
            None,
            None,
            None,
            *keep_open,
            env,
        )
        .unwrap_or_else(|error| {
            crate::pane::pty_events::notify_error(ctx, "Popup failed", error);
            Update::full()
        }),
    }
}

pub(crate) fn launch_directory(
    state: &crate::state::State,
    source: Option<PaneId>,
) -> Option<String> {
    match (source, state.current().remote_host.is_some()) {
        (Some(id), true) => source_host_cwd(state, id),
        (Some(id), false) => source_local_cwd(state, id),
        (None, true) => crate::pane::lifecycle::session_spawn_cwd(state),
        (None, false) => crate::pane::lifecycle::focused_spawn_cwd(state),
    }
}

/// Open beside the source pane, independently of the selected project.
pub(crate) fn open_in_session(
    ctx: &mut Context<AppRoot>,
    launch: crate::pane::launch::PaneLaunch,
    source: Option<PaneId>,
    cwd: Option<String>,
) -> Update {
    let state = &ctx.state;
    let identity = PaneIdentity {
        launch: Some(launch),
        cwd,
        ..PaneIdentity::default()
    };
    let workspace = state.current().active_workspace;
    crate::pane::lifecycle::spawn_interactive_pane(ctx, workspace, source, identity).1
}

/// Pane `id`'s directory, if it is one on this machine. A scratch pane runs here whatever session is
/// on screen.
fn source_local_cwd(state: &crate::state::State, id: PaneId) -> Option<String> {
    if state.current().remote_host.is_some() && !crate::scratchpad::contains(state, id) {
        return None;
    }
    crate::pane::lifecycle::find_pane(state, id)?
        .local_cwd_ref()
        .map(str::to_string)
}

/// Pane `id`'s directory on the remote host of the session on screen. A scratch pane has none there.
fn source_host_cwd(state: &crate::state::State, id: PaneId) -> Option<String> {
    if crate::scratchpad::contains(state, id) {
        return None;
    }
    crate::pane::lifecycle::find_pane(state, id)?
        .server_cwd_ref()
        .map(str::to_string)
}

/// Prepare any extension state directory advertised in `env`, notifying on failure.
pub(crate) fn prepare_client_command_env(
    ctx: &mut Context<AppRoot>,
    env: &[(String, String)],
) -> std::result::Result<(), Update> {
    if let Err(error) =
        crate::config::prepare_state_dir(env.iter().map(|(key, value)| (key, value)))
    {
        crate::pane::pty_events::notify_error(ctx, "Command failed", error);
        return Err(Update::full());
    }
    Ok(())
}

/// Run a client-side `Exec` or `ExecDirect` command with an already-resolved environment and cwd.
pub(crate) fn execute_client_exec(
    ctx: &mut Context<AppRoot>,
    action: &UserCommandAction,
    env: Vec<(String, String)>,
    cwd: Option<String>,
) -> Update {
    if let Err(update) = prepare_client_command_env(ctx, &env) {
        return update;
    }
    match action {
        UserCommandAction::Exec { command } => exec_shell(ctx, command, env, cwd),
        UserCommandAction::ExecDirect { argv } => exec_direct(ctx, argv, env, cwd),
        _ => Update::none(),
    }
}

/// Run an `exec` command detached: no pane, no popup. An extension's output goes to its log; any
/// other command's is discarded.
///
/// Spawned like a hook - one thread, `command_shell`, no input - but unlike a hook it is waited
/// on, so a non-zero exit can raise a toast. A binding that quietly does nothing when its command
/// is missing is indistinguishable from a binding that is not wired up at all.
fn exec_shell(
    ctx: &mut Context<AppRoot>,
    command: &str,
    env: Vec<(String, String)>,
    cwd: Option<String>,
) -> Update {
    let runner = crate::platform::command::resolve_command_shell(
        ctx.state.config.command_shell.as_deref(),
        &crate::platform::command::ShellEnv::from_process(),
    );
    let mut argv = vec![runner.program];
    argv.extend(runner.args);
    argv.push(command.to_string());
    exec_argv(
        ctx,
        argv,
        crate::config::truncate_for_label(command),
        env,
        cwd,
    )
}

fn exec_direct(
    ctx: &mut Context<AppRoot>,
    argv: &[String],
    env: Vec<(String, String)>,
    cwd: Option<String>,
) -> Update {
    exec_argv(
        ctx,
        argv.to_vec(),
        crate::config::truncate_for_label(&argv.join(" ")),
        env,
        cwd,
    )
}

/// The variables that let an extension's client-side process call this client.
pub(crate) fn client_endpoint_env(state: &crate::state::State) -> Vec<(String, String)> {
    let mut env = Vec::new();
    if let Some(path) = state.control_socket_path.as_deref() {
        env.push(("ROZI_SOCKET".to_string(), path.display().to_string()));
    }
    if let Some(path) = crate::platform::paths::current_binary() {
        env.push(("ROZI_BIN".to_string(), path.display().to_string()));
    }
    env
}

/// A command the client runs outside any pane. A client inside another rozi's pane has that pane's
/// `ROZI_TERMINAL`, which does not describe this process.
fn detached_command(
    program: &str,
    args: &[String],
    environment: Vec<(String, String)>,
) -> std::process::Command {
    let mut process = std::process::Command::new(program);
    process
        .args(args)
        .env_remove(crate::pane::TERMINAL_MARKER_ENV)
        .env_remove(crate::pane::LAUNCH_ID_ENV)
        .env_remove(crate::pane::NATIVE_PANE_ENV)
        .env_remove(tui_lipan::program_resume::TOKEN_ENV)
        .envs(environment)
        .stdin(std::process::Stdio::null());
    process
}

fn exec_argv(
    ctx: &mut Context<AppRoot>,
    argv: Vec<String>,
    label: String,
    env: Vec<(String, String)>,
    cwd: Option<String>,
) -> Update {
    let Some((program, args)) = argv.split_first() else {
        crate::pane::pty_events::notify_error(
            ctx,
            "Command failed",
            "direct command argv is empty",
        );
        return Update::none();
    };
    // The cwd belongs to the machine running the process. This one runs here, on the client, so it
    // gets the focused pane's directory only when that pane is local too. Under `--remote` the
    // pane's path names a directory on the session host; handed to a local spawn it would either
    // fail or, where the same path exists here, run in the wrong directory without a word.
    let mut environment = vec![
        (
            "ROZI_SOURCE_PANE".to_string(),
            ctx.state
                .focused_pane()
                .map(|id| id.to_string())
                .unwrap_or_default(),
        ),
        (
            "ROZI_SOURCE_SESSION".to_string(),
            ctx.state
                .current()
                .session_instance
                .as_ref()
                .map(|instance| instance.as_str().to_string())
                .unwrap_or_default(),
        ),
        ("ROZI".to_string(), "1".to_string()),
        (
            "ROZI_PANE".to_string(),
            ctx.state
                .focused_pane()
                .map(|id| id.to_string())
                .unwrap_or_default(),
        ),
        (
            "ROZI_REMOTE_HOST".to_string(),
            ctx.state.current().remote_host.clone().unwrap_or_default(),
        ),
    ];
    if env.iter().any(|(key, _)| key == "ROZI_EXTENSION") {
        environment.push((
            crate::config::SESSION_NAME_ENV.to_string(),
            ctx.state.current().session_name.clone().unwrap_or_default(),
        ));
    }
    environment.extend(client_endpoint_env(&ctx.state));
    // Per-spawn additions last so a caller-supplied value wins, matching `pane_env`.
    environment.extend(env);

    let Some(link) = ctx.state.command_link.clone() else {
        return Update::none();
    };
    let program = program.clone();
    let args = args.to_vec();
    let overflow_link = link.clone();
    let overflow_label = label.clone();
    let command_palette_handoff = ctx
        .state
        .command_palette_handoff
        .as_ref()
        .map(|handoff| handoff.epoch);
    // An extension's commands keep their output in its log; a `config.toml` command has none.
    let extension = environment
        .iter()
        .find(|(key, _)| key == "ROZI_EXTENSION")
        .map(|(_, id)| id.clone());
    if !crate::jobs::try_spawn(move || {
        let log = extension
            .as_deref()
            .and_then(|id| crate::extension_runtime::log::open(id, "commands"));
        let mut process = detached_command(&program, &args, environment);
        crate::extension_runtime::log::Log::route(&mut process, log.as_ref());
        if let Some(cwd) = cwd {
            process.current_dir(cwd);
        }
        let failure = match process.spawn() {
            Ok(mut child) => {
                let attached = log.as_ref().map(|log| {
                    log.note(&format!("started pid {}: {label}", child.id()));
                    log.attach(&mut child)
                });
                match child.wait() {
                    Ok(status) => {
                        let outcome = match status.code() {
                            Some(code) => format!("exited with status {code}"),
                            None => "was terminated by a signal".to_string(),
                        };
                        // After the command's last output, which the log may still be reading.
                        if let Some(attached) = &attached {
                            attached.finish(&outcome);
                        }
                        (!status.success()).then(|| format!("`{label}` {outcome}"))
                    }
                    Err(err) => Some(format!("`{label}` could not be waited on: {err}")),
                }
            }
            Err(err) => {
                if let Some(log) = &log {
                    log.note(&format!("could not start {label}: {err}"));
                }
                Some(format!("`{label}` could not start: {err}"))
            }
        };
        if let Some(mut message) = failure {
            if let (Some(_), Some(id)) = (&log, &extension) {
                message.push_str(&format!("; see `rozi extensions logs {id}`"));
            }
            link.send(crate::Msg::UserCommandFailed { message });
        }
        if let Some(epoch) = command_palette_handoff {
            link.send(crate::Msg::CommandPaletteHandoffFinished { epoch });
        }
    }) {
        overflow_link.send(crate::Msg::UserCommandFailed {
            message: format!(
                "`{overflow_label}` was not started; too many detached commands are already running"
            ),
        });
        if let Some(epoch) = command_palette_handoff {
            overflow_link.send(crate::Msg::CommandPaletteHandoffFinished { epoch });
        }
    }
    Update::none()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use tui_lipan::TestBackend;

    fn settled_backend() -> TestBackend<AppRoot> {
        let mut backend = TestBackend::new(AppRoot::default());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while backend.state().command_link.is_none() {
            assert!(std::time::Instant::now() < deadline, "no command link");
            backend.pump().expect("settle the mount");
            std::thread::yield_now();
        }
        backend
    }

    /// Run `exec` from a pane whose directory is `pane_cwd` and return the directory the command
    /// actually started in.
    fn exec_cwd(remote: bool, pane_cwd: &str) -> String {
        let scratch = tempfile::tempdir().unwrap();
        let out = scratch.path().join("pwd");
        let mut backend = settled_backend();
        {
            let state = backend.state_mut();
            if remote {
                state.current_mut().remote_host = Some("pc".to_string());
            }
            let focused = state.current().workspaces[0].panes[0].id;
            state.current_mut().focused_pane = Some(focused);
            state.current_mut().workspaces[0].focused_pane = Some(focused);
            state.current_mut().workspaces[0].panes[0].terminal.cwd = Some(pane_cwd.to_string());
        }
        backend
            .state_mut()
            .config
            .commands
            .push(crate::config::NamedCommand {
                id: "probe".to_string(),
                label: None,
                action: UserCommandAction::Exec {
                    command: format!("pwd -P > '{}'", out.display()),
                },
                category: "Test".to_string(),
                env: Vec::new(),
                default_key: None,
                hidden: false,
            });
        let index = backend.state().config.commands.len() - 1;
        backend
            .dispatch(crate::Msg::RunAction(
                crate::input::Action::RunNamedCommand(index),
            ))
            .expect("run the command");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let _ = backend.pump();
            if let Ok(text) = std::fs::read_to_string(&out)
                && text.ends_with('\n')
            {
                return text.trim_end().to_string();
            }
            assert!(std::time::Instant::now() < deadline, "exec never ran");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    /// A client with a remote session on screen at `/srv/app`, and the scratchpad open over it on a
    /// pane in `scratch_cwd`, which is a directory of this machine.
    fn remote_with_scratchpad(scratch_cwd: &str) -> (TestBackend<AppRoot>, PaneId) {
        let mut backend = settled_backend();
        let state = backend.state_mut();
        state.config.animations.enabled = false;
        state.current_mut().session_attached = true;
        state.current_mut().remote_host = Some("pc".to_string());
        let focused = state.current().workspaces[0].panes[0].id;
        state.current_mut().workspaces[0].focused_pane = Some(focused);
        state.current_mut().workspaces[0].panes[0].terminal.cwd = Some("/srv/app".to_string());
        let id = 101;
        let mut pane = crate::state::Pane::new_local(id, 100, tui_lipan::FloatRect::default());
        pane.terminal.cwd = Some(scratch_cwd.to_string());
        state.scratch.panes.push(pane);
        crate::layout::tiling::append_tiled_window(&mut state.scratch, id);
        state.next_scratch_pane_id = 102;
        state.scratch.focused_pane = Some(id);
        state.scratch_visible = true;
        (backend, id)
    }

    /// Right-click scratch pane `id` and choose a contributed row that runs `action`.
    fn choose(backend: &mut TestBackend<AppRoot>, id: PaneId, action: UserCommandAction) {
        use crate::config::{LinkAction, MenuContent, MenuContribution, MenuTarget};
        use crate::ops::context_menu::{ContextMenuMsg, contributed::action_id};

        backend.state_mut().config.context_menus = vec![MenuContribution {
            id: "config:0".into(),
            label: "Probe".into(),
            on: vec![MenuTarget::Pane],
            content: MenuContent::Action(LinkAction::Inline(action)),
            hidden: false,
        }];
        for msg in [
            ContextMenuMsg::Pane { id, anchor: (5, 5) },
            ContextMenuMsg::Activate(action_id(0, 0).into()),
        ] {
            backend
                .dispatch(crate::Msg::ContextMenu(msg))
                .expect("context menu");
        }
    }

    /// The scratchpad runs here whatever session is on screen, so what it starts here keeps its
    /// directory, and what it starts on the session's host must not be given it.
    #[test]
    fn a_scratch_panes_directory_stays_on_this_machine_under_a_remote_session() {
        crate::test_support::on_large_stack(|| {
            let scratch = tempfile::tempdir().unwrap();
            let here = canonical(scratch.path());

            let (mut backend, id) = remote_with_scratchpad(&here);
            let out = scratch.path().join("pwd");
            choose(
                &mut backend,
                id,
                UserCommandAction::Exec {
                    command: format!("pwd -P > '{}'", out.display()),
                },
            );
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            loop {
                let _ = backend.pump();
                if let Ok(text) = std::fs::read_to_string(&out)
                    && text.ends_with('\n')
                {
                    assert_eq!(text.trim_end(), here);
                    break;
                }
                assert!(std::time::Instant::now() < deadline, "exec never ran");
                std::thread::sleep(std::time::Duration::from_millis(10));
            }

            let (mut backend, id) = remote_with_scratchpad(&here);
            choose(
                &mut backend,
                id,
                UserCommandAction::Run {
                    command: "true".to_string(),
                    keep_open: false,
                },
            );
            let state = backend.state();
            let opened = state.scratch.panes.last().expect("a scratch pane");
            assert_ne!(opened.id, id);
            assert_eq!(opened.identity.cwd.as_deref(), Some(here.as_str()));

            let (mut backend, id) = remote_with_scratchpad(&here);
            choose(
                &mut backend,
                id,
                UserCommandAction::Popup {
                    command: "true".to_string(),
                    keep_open: false,
                },
            );
            let popup = backend.state().popup.as_ref().expect("a popup");
            assert_eq!(popup.identity.cwd.as_deref(), Some("/srv/app"));
        });
    }

    fn canonical(path: &std::path::Path) -> String {
        std::fs::canonicalize(path).unwrap().display().to_string()
    }

    #[test]
    fn remote_extension_popups_never_send_the_client_state_directory() {
        for scratch_visible in [false, true] {
            crate::test_support::on_large_stack(move || {
                let mut backend = settled_backend();
                let state = backend.state_mut();
                state.current_mut().session_attached = true;
                state.current_mut().remote_host = Some("pc".to_string());
                // Queue the wire request while the remote attachment reconnects.
                state.current_mut().pending_session_attach =
                    Some(crate::state::PendingSessionAttach {
                        epoch: 1,
                        request: crate::state::AttachRequest::new(
                            "remote",
                            crate::state::AttachMode::Reconnect,
                        )
                        .on_host(Some(
                            crate::session::remote::RemoteTarget::Alias("pc".into()),
                        )),
                        client: None,
                        left: None,
                        parked_epoch: None,
                    });
                state.scratch_visible = scratch_visible;
                state.config.commands.push(crate::config::NamedCommand {
                    id: "extension.popup".to_string(),
                    label: None,
                    action: UserCommandAction::Popup {
                        command: "echo popup".to_string(),
                        keep_open: false,
                    },
                    category: "Test".to_string(),
                    env: vec![
                        ("ROZI_EXTENSION".to_string(), "extension".to_string()),
                        (
                            crate::config::STATE_DIR_ENV.to_string(),
                            "/client/state".to_string(),
                        ),
                    ],
                    default_key: None,
                    hidden: false,
                });
                let index = state.config.commands.len() - 1;
                backend
                    .dispatch(crate::Msg::RunAction(
                        crate::input::Action::RunNamedCommand(index),
                    ))
                    .unwrap();
                let request = backend
                    .state()
                    .current()
                    .pending_spawns
                    .iter()
                    .find(|request| request.pane_id == crate::pane::id::POPUP_PANE_ID)
                    .expect("popup spawn queued for the remote server");
                assert!(
                    request
                        .env
                        .iter()
                        .any(|(key, value)| key == "ROZI_EXTENSION" && value == "extension")
                );
                assert!(
                    !request
                        .env
                        .iter()
                        .any(|(key, _)| key == crate::config::STATE_DIR_ENV)
                );
            });
        }
    }

    /// A local pane's directory is a directory here, so a client-run command starts in it.
    #[test]
    fn a_detached_command_is_never_marked_as_running_in_a_pane() {
        let command = detached_command("true", &[], Vec::new());
        assert!(
            command
                .get_envs()
                .any(|(key, value)| key == crate::pane::TERMINAL_MARKER_ENV && value.is_none())
        );
    }

    #[test]
    fn exec_from_a_local_pane_starts_in_its_directory() {
        crate::test_support::on_large_stack(|| {
            let project = tempfile::tempdir().unwrap();
            let cwd = exec_cwd(false, &project.path().display().to_string());
            assert_eq!(cwd, canonical(project.path()));
        });
    }

    /// A remote pane's directory does not exist here. The command still runs - on the client, in
    /// the client's own directory - instead of failing to start over a path from another machine.
    #[test]
    fn exec_from_a_remote_pane_whose_directory_is_missing_here_still_runs_on_the_client() {
        crate::test_support::on_large_stack(|| {
            let cwd = exec_cwd(true, "/nonexistent/rozi/remote/project");
            assert_eq!(cwd, canonical(&std::env::current_dir().unwrap()));
        });
    }

    /// The dangerous case: the remote path happens to exist on the client too. Running there would
    /// look right and act on the wrong machine's files, so the client must not adopt it.
    #[test]
    fn exec_from_a_remote_pane_never_adopts_a_path_that_also_exists_here() {
        crate::test_support::on_large_stack(|| {
            let same_path = tempfile::tempdir().unwrap();
            let cwd = exec_cwd(true, &same_path.path().display().to_string());
            assert_ne!(cwd, canonical(same_path.path()));
            assert_eq!(cwd, canonical(&std::env::current_dir().unwrap()));
        });
    }

    #[test]
    fn an_extension_command_leaves_its_output_and_exit_in_the_extension_log() {
        crate::test_support::on_large_stack(|| {
            let mut backend = settled_backend();
            backend
                .state_mut()
                .config
                .commands
                .push(crate::config::NamedCommand {
                    id: "logtool.fail".to_string(),
                    label: None,
                    action: UserCommandAction::ExecDirect {
                        argv: ["sh", "-c", "echo said-out; echo said-err >&2; exit 3"]
                            .map(String::from)
                            .to_vec(),
                    },
                    category: "Test".to_string(),
                    env: vec![("ROZI_EXTENSION".to_string(), "logtool".to_string())],
                    default_key: None,
                    hidden: false,
                });
            let index = backend.state().config.commands.len() - 1;
            backend
                .dispatch(crate::Msg::RunAction(
                    crate::input::Action::RunNamedCommand(index),
                ))
                .expect("run the command");
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            loop {
                let _ = backend.pump();
                let lines = crate::extension_runtime::log::tail("logtool", "commands", 20).unwrap();
                let has = |needle: &str| lines.iter().any(|line| line.contains(needle));
                if has("exited with status 3") {
                    // The exit is the last line: everything the command printed came before it.
                    assert!(
                        lines.last().unwrap().ends_with("] exited with status 3"),
                        "{lines:?}"
                    );
                    assert!(has("said-out") && has("said-err"), "{lines:?}");
                    assert!(has("started pid"), "{lines:?}");
                    return;
                }
                assert!(std::time::Instant::now() < deadline, "{lines:?}");
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        });
    }

    #[test]
    fn a_config_command_leaves_no_extension_log() {
        crate::test_support::on_large_stack(|| {
            let scratch = tempfile::tempdir().unwrap();
            let out = scratch.path().join("ran");
            let mut backend = settled_backend();
            backend
                .state_mut()
                .config
                .commands
                .push(crate::config::NamedCommand {
                    id: "plain".to_string(),
                    label: None,
                    action: UserCommandAction::Exec {
                        command: format!("echo noise; touch '{}'", out.display()),
                    },
                    category: "Test".to_string(),
                    env: Vec::new(),
                    default_key: None,
                    hidden: false,
                });
            let index = backend.state().config.commands.len() - 1;
            backend
                .dispatch(crate::Msg::RunAction(
                    crate::input::Action::RunNamedCommand(index),
                ))
                .expect("run the command");
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while !out.exists() {
                let _ = backend.pump();
                assert!(std::time::Instant::now() < deadline, "never ran");
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            let logs = crate::platform::paths::extension_log_dir(
                &crate::platform::paths::PlatformEnv::from_process(),
                "plain",
            );
            assert!(!logs.exists(), "{logs:?}");
        });
    }
}
