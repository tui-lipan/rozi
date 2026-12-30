use crate::config::{ServiceConfig, ServiceLaunch, expand_path};
use crate::extension_runtime::log::Attached;
use crate::extension_runtime::supervisor::{
    BackoffPolicy, INITIAL_BACKOFF, MAX_FAILURES, RestartOutcome, StopReason, spawn_with_log,
    terminate_with_log,
};
use crate::platform::command::{CommandGroup, ShellEnv};
use crate::state::{DormantReason, DormantService, PendingRestart, RunningService, State};
use crate::{AppRoot, Msg};
use std::time::{Duration, Instant};
use tui_lipan::prelude::*;

/// Whether a dormant service stays dormant across a config reload.
///
/// Exact definition equality is the lifecycle boundary: an unrelated or repeated reload must not
/// revive a crash loop. Editing any material service field drops the old dormant entry and starts
/// one fresh generation with a reset backoff ladder.
pub(crate) fn stays_dormant(dormant: &DormantService, services: &[ServiceConfig]) -> bool {
    services.iter().any(|service| service == &dormant.config)
}

/// Route a service that could not be spawned onto the same ladder a crashed one takes.
///
/// A spawn can fail for reasons that pass: a `cwd` not mounted yet, momentary fork pressure. Going
/// straight to dormant on the first one made startup stricter than mid-session, where the identical
/// failure is retried. `failures` counts this attempt. Returns an actionable message when this
/// attempt leaves the service dormant, so the caller raises it with its own `Context`.
pub(crate) fn record_spawn_failure(
    state: &mut State,
    name: String,
    config: ServiceConfig,
    failures: u32,
    backoff_delay: Duration,
    detail: &str,
) -> Option<String> {
    let hint = log_hint(&config);
    match BackoffPolicy::default().evaluate_spawn_failure(
        config.restart,
        failures,
        backoff_delay,
        Instant::now(),
    ) {
        RestartOutcome::Stop {
            reason: StopReason::NeverRestart,
            ..
        } => {
            let message = format!("`{name}` did not start\n{detail}\nRestart is disabled{hint}");
            state.services.dormant.insert(
                name,
                DormantService {
                    config,
                    reason: DormantReason::NeverRestart,
                },
            );
            Some(message)
        }
        RestartOutcome::Stop {
            reason: StopReason::ExhaustedBackoff | StopReason::NormalExit,
            ..
        } => {
            let message =
                format!("`{name}` did not start after {MAX_FAILURES} attempts\n{detail}{hint}");
            state.services.dormant.insert(
                name,
                DormantService {
                    config,
                    reason: DormantReason::ExhaustedBackoff,
                },
            );
            Some(message)
        }
        RestartOutcome::Restart {
            restart_at,
            next_backoff,
            failures,
            ..
        } => {
            state.services.pending.insert(
                name,
                PendingRestart {
                    config,
                    restart_at,
                    backoff_delay: next_backoff,
                    consecutive_failures: failures,
                },
            );
            None
        }
    }
}

pub(crate) fn spawn_service_child(
    config: &ServiceConfig,
    command_shell: Option<&[String]>,
    control_socket: Option<&std::path::Path>,
) -> std::io::Result<(std::process::Child, CommandGroup, Option<Attached>)> {
    crate::config::prepare_state_dir(&config.env).map_err(std::io::Error::other)?;
    let mut command = service_command(config, command_shell, control_socket)?;
    // An extension's service keeps what it prints in the extension's log; any other service's
    // output is discarded.
    let log = service_log(config);
    spawn_with_log(&mut command, log.as_ref(), false)
}

fn service_command(
    config: &ServiceConfig,
    command_shell: Option<&[String]>,
    control_socket: Option<&std::path::Path>,
) -> std::io::Result<std::process::Command> {
    let mut command = match &config.launch {
        ServiceLaunch::Direct(argv) => {
            let Some((program, args)) = argv.split_first() else {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "direct service argv is empty",
                ));
            };
            let mut command = std::process::Command::new(program);
            command.args(args);
            command
        }
        ServiceLaunch::Shell(command_line) => {
            let runner = crate::platform::command::resolve_command_shell(
                command_shell,
                &ShellEnv::from_process(),
            );
            let mut command = std::process::Command::new(&runner.program);
            command.args(&runner.args);
            command.arg(command_line);
            command
        }
    };
    if let Some(cwd) = &config.cwd {
        let expanded = expand_path(cwd);
        command.current_dir(expanded);
    }
    if let Some(socket) = control_socket {
        command.env("ROZI_SOCKET", socket);
    }
    // A service exists to talk back to rozi, so it is the caller least able to assume a `PATH`
    // install. Config `env` is applied after, so a service can override either.
    if let Some(binary) = crate::platform::paths::current_binary() {
        command.env("ROZI_BIN", binary);
    }
    command.env("ROZI", "1");
    command.env("ROZI_SERVICE", &config.name);
    // A client inside another rozi's pane has that pane's marker. A service is not in a pane.
    command
        .env_remove(crate::pane::TERMINAL_MARKER_ENV)
        .env_remove(crate::pane::LAUNCH_ID_ENV);
    command.env_remove(crate::pane::NATIVE_PANE_ENV);
    command.env_remove(tui_lipan::program_resume::TOKEN_ENV);
    command.envs(&config.env);
    // Rozi never writes to the pipe. It stays open while rozi runs, so a service sees end of file
    // on stdin once rozi is gone, however it went: the portable way to notice an orphaning.
    command.stdin(std::process::Stdio::piped());
    Ok(command)
}

/// The log of a service that belongs to an extension.
fn service_log(config: &ServiceConfig) -> Option<crate::extension_runtime::log::Log> {
    let extension = config.env.get("ROZI_EXTENSION")?;
    let unit = crate::extension_runtime::log::unit_name("service", extension, &config.name);
    crate::extension_runtime::log::open(extension, &unit)
}

/// The line a failure toast ends with to say where the service's output is, for an extension's
/// service; empty for any other.
pub(crate) fn log_hint(config: &ServiceConfig) -> String {
    match config.env.get("ROZI_EXTENSION") {
        Some(extension) => format!("\nSee `rozi extensions logs {extension}`"),
        None => String::new(),
    }
}

/// Stop a service rozi decided to stop: a reload that changed it, the extension being disabled or
/// removed, or rozi quitting. Its log says so, since nothing else would.
pub(crate) fn terminate_service(mut running: RunningService) {
    terminate_with_log(
        &mut running.child,
        &running.group,
        running.log.as_ref(),
        "stopped by rozi",
    );
}

pub(crate) fn terminate_all(state: &mut State) {
    for (_, running) in std::mem::take(&mut state.services.running) {
        terminate_service(running);
    }
    state.services.pending.clear();
    state.services.dormant.clear();
}

/// Kick off services once command link is ready.
pub(crate) fn start_services(ctx: &mut Context<AppRoot>) -> Update {
    let services = ctx.state.config.services.clone();
    if services.is_empty() {
        return Update::none();
    }
    let command_shell = ctx.state.config.command_shell.clone();
    let control_socket = ctx.state.control_socket_path.clone();

    for config in services {
        let name = config.name.clone();
        match spawn_service_child(&config, command_shell.as_deref(), control_socket.as_deref()) {
            Ok((child, group, log)) => {
                ctx.state.services.running.insert(
                    name,
                    RunningService {
                        config,
                        child,
                        group,
                        log,
                        started_at: Instant::now(),
                        backoff_delay: INITIAL_BACKOFF,
                        consecutive_failures: 0,
                    },
                );
            }
            Err(err) => {
                if let Some(message) = record_spawn_failure(
                    &mut ctx.state,
                    name,
                    config,
                    1,
                    INITIAL_BACKOFF,
                    &err.to_string(),
                ) {
                    crate::pane::pty_events::notify_error(ctx, "Service failed", message);
                }
            }
        }
    }

    if !ctx.state.services.running.is_empty() || !ctx.state.services.pending.is_empty() {
        let epoch = ctx.state.services.bump_epoch();
        Update::command_only(ctx.link().command_after(
            Duration::from_secs(1),
            move |link: CommandLink<Msg>| {
                link.send(Msg::ServicesTick { epoch });
            },
        ))
    } else {
        Update::none()
    }
}

/// Reconcile running/pending/dormant services on config reload.
///
/// Arms no tick of its own: the caller already decides whether one is due from the reconciled
/// state, and returning a second `Command` here would double-arm the loop.
pub(crate) fn reconcile_services(ctx: &mut Context<AppRoot>) {
    let new_services = ctx.state.config.services.clone();
    let command_shell = ctx.state.config.command_shell.clone();
    let control_socket = ctx.state.control_socket_path.clone();
    let failures = reconcile_service_set(
        &mut ctx.state,
        new_services,
        command_shell.as_deref(),
        control_socket.as_deref(),
    );
    for message in failures {
        crate::pane::pty_events::notify_error(ctx, "Service failed", message);
    }
}

fn reconcile_service_set(
    state: &mut State,
    new_services: Vec<ServiceConfig>,
    command_shell: Option<&[String]>,
    control_socket: Option<&std::path::Path>,
) -> Vec<String> {
    let mut failures = Vec::new();
    // Invalidate old scheduled ticks. The caller arms the replacement off the new epoch.
    state.services.bump_epoch();

    // 1. Remove/terminate running services that no longer match
    let mut names_to_stop = Vec::new();
    for (name, running) in &state.services.running {
        if !new_services.iter().any(|s| s == &running.config) {
            names_to_stop.push(name.clone());
        }
    }
    for name in names_to_stop {
        if let Some(running) = state.services.running.remove(&name) {
            terminate_service(running);
        }
    }

    // 2. Remove pending services that no longer match
    state
        .services
        .pending
        .retain(|_, p| new_services.iter().any(|s| s == &p.config));

    // 3. Keep exact dormant definitions; a material edit drops the old generation so step 4 can
    //    start its replacement with fresh backoff state.
    state
        .services
        .dormant
        .retain(|_, d| stays_dormant(d, &new_services));

    // 4. Start any new services that are not already running, pending, or dormant
    for config in new_services {
        let name = config.name.clone();
        if state.services.running.contains_key(&name)
            || state.services.pending.contains_key(&name)
            || state.services.dormant.contains_key(&name)
        {
            continue;
        }

        match spawn_service_child(&config, command_shell, control_socket) {
            Ok((child, group, log)) => {
                state.services.running.insert(
                    name,
                    RunningService {
                        config,
                        child,
                        group,
                        log,
                        started_at: Instant::now(),
                        backoff_delay: INITIAL_BACKOFF,
                        consecutive_failures: 0,
                    },
                );
            }
            Err(err) => {
                if let Some(message) =
                    record_spawn_failure(state, name, config, 1, INITIAL_BACKOFF, &err.to_string())
                {
                    failures.push(message);
                }
            }
        }
    }
    failures
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ServiceRestart;
    use crate::extension_runtime::supervisor::MAX_BACKOFF;
    use std::collections::BTreeMap;

    fn shell(command: impl Into<String>) -> ServiceLaunch {
        ServiceLaunch::Shell(command.into())
    }

    #[test]
    fn spawn_and_terminate_service() {
        let config = ServiceConfig {
            name: "test-sleeper".to_string(),
            launch: shell(if cfg!(windows) {
                "ping 127.0.0.1 -n 10"
            } else {
                "sleep 10"
            }),
            cwd: None,
            restart: ServiceRestart::Never,
            env: BTreeMap::new(),
        };

        let (mut child, group, _log) =
            spawn_service_child(&config, None, None).expect("spawn child");
        assert!(child.try_wait().unwrap().is_none());

        group.terminate(&mut child);
        assert!(child.try_wait().unwrap().is_some());
    }

    /// A service is the caller least able to assume a `PATH` install, so it is handed the binary
    /// path outright.
    #[cfg(unix)]
    #[test]
    fn a_service_learns_the_binary_path_and_its_own_name() {
        let out = std::env::temp_dir().join(format!("rozi-svc-env-{}", std::process::id()));
        let _ = std::fs::remove_file(&out);
        let config = ServiceConfig {
            name: "env-probe".to_string(),
            launch: shell(format!(
                "printf '%s\\n%s\\n%s' \"$ROZI_BIN\" \"$ROZI_SERVICE\" \"$ROZI\" > '{}'",
                out.display()
            )),
            cwd: None,
            restart: ServiceRestart::Never,
            env: BTreeMap::new(),
        };

        let (mut child, _group, _log) = spawn_service_child(&config, None, None).expect("spawn");
        child.wait().expect("probe exits");

        let written = std::fs::read_to_string(&out).expect("probe wrote its environment");
        let mut lines = written.lines();
        assert_eq!(
            std::path::Path::new(lines.next().unwrap()),
            std::env::current_exe().unwrap()
        );
        assert_eq!(lines.next(), Some("env-probe"));
        assert_eq!(lines.next(), Some("1"));
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn a_service_is_never_marked_as_running_in_a_pane() {
        let config = ServiceConfig {
            name: "terminal-probe".to_string(),
            launch: ServiceLaunch::Direct(vec!["true".to_string()]),
            cwd: None,
            restart: ServiceRestart::Never,
            env: BTreeMap::new(),
        };
        let command = service_command(&config, None, None).unwrap();
        assert!(
            command
                .get_envs()
                .any(|(key, value)| key == crate::pane::TERMINAL_MARKER_ENV && value.is_none())
        );
    }

    #[cfg(unix)]
    #[test]
    fn extension_service_receives_stable_identity_directory_and_default_cwd() {
        let directory = tempfile::tempdir().unwrap();
        let out = directory.path().join("environment.txt");
        let config = ServiceConfig {
            name: "git-tools.watch".to_string(),
            launch: shell(format!(
                "printf '%s\\n%s\\n%s' \"$ROZI_EXTENSION\" \"$ROZI_EXTENSION_DIR\" \"$PWD\" > '{}'",
                out.display()
            )),
            cwd: Some(directory.path().display().to_string()),
            restart: ServiceRestart::Never,
            env: BTreeMap::from([
                ("ROZI_EXTENSION".to_string(), "git-tools".to_string()),
                (
                    "ROZI_EXTENSION_DIR".to_string(),
                    directory.path().display().to_string(),
                ),
            ]),
        };
        let (mut child, _group, _log) = spawn_service_child(&config, None, None).expect("spawn");
        assert!(child.wait().unwrap().success());
        let values: Vec<_> = std::fs::read_to_string(out)
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect();
        let canonical_directory = std::fs::canonicalize(directory.path())
            .unwrap()
            .display()
            .to_string();
        assert_eq!(
            values,
            [
                "git-tools".to_string(),
                directory.path().display().to_string(),
                canonical_directory,
            ]
        );
    }

    /// `reap_if_exited` answers `None` while the child runs, reaps it once it exits, and is
    /// idempotent afterwards - it must never signal a group id whose pid it has already released.
    #[test]
    fn reap_if_exited_waits_for_the_child_then_reaps_it_once() {
        let config = ServiceConfig {
            name: "test-reaper".to_string(),
            launch: shell(if cfg!(windows) {
                "ping 127.0.0.1 -n 2"
            } else {
                "sleep 0.2"
            }),
            cwd: None,
            restart: ServiceRestart::Never,
            env: BTreeMap::new(),
        };

        let (mut child, group, _log) =
            spawn_service_child(&config, None, None).expect("spawn child");
        assert!(
            group.reap_if_exited(&mut child).expect("peek").is_none(),
            "a live child must not be reaped"
        );

        let status = loop {
            if let Some(status) = group.reap_if_exited(&mut child).expect("reap") {
                break status;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(status.success());

        // Asking again after the pid is released must bail out before signalling anything: on Unix
        // the group id is that pid, and the kernel is free to have handed it to someone else.
        #[cfg(unix)]
        assert!(
            group.reap_if_exited(&mut child).is_err(),
            "a released pid must not reach the kill"
        );
    }

    /// Walks the real ladder rather than restating the formula: a test that recomputes
    /// `(delay * 2).min(cap)` in its own body passes no matter what the restart paths do.
    #[test]
    fn backoff_progression_and_cap() {
        let mut delay = INITIAL_BACKOFF;
        let mut seen = vec![delay];
        for _ in 0..6 {
            delay = BackoffPolicy::default().next_delay(delay);
            seen.push(delay);
        }

        assert_eq!(
            seen,
            [1, 2, 4, 8, 16, 30, 30].map(Duration::from_secs).to_vec()
        );
    }

    /// A spawn that fails goes onto the retry ladder, not straight into dormancy - the ladder is
    /// what makes startup behave like mid-session.
    #[test]
    fn a_failed_spawn_is_retried_until_the_ladder_runs_out() {
        let mut state = State::new(crate::config::Config::default(), Default::default());
        let config = ServiceConfig {
            name: "flaky".to_string(),
            launch: shell("does-not-matter"),
            cwd: None,
            restart: ServiceRestart::OnFailure,
            env: BTreeMap::new(),
        };

        let message = record_spawn_failure(
            &mut state,
            config.name.clone(),
            config.clone(),
            1,
            INITIAL_BACKOFF,
            "permission denied",
        );
        assert!(message.is_none(), "first failure must not give up");
        let pending = state.services.pending.get("flaky").expect("queued a retry");
        assert_eq!(pending.consecutive_failures, 1);
        assert_eq!(
            pending.backoff_delay,
            BackoffPolicy::default().next_delay(INITIAL_BACKOFF)
        );
        assert!(state.services.dormant.is_empty());

        let message = record_spawn_failure(
            &mut state,
            config.name.clone(),
            config.clone(),
            MAX_FAILURES,
            MAX_BACKOFF,
            "permission denied",
        );
        assert!(
            message.is_some_and(|message| message.contains("permission denied")),
            "the exhausted ladder reports the last operating-system error"
        );
        assert_eq!(
            state.services.dormant.get("flaky").map(|d| d.reason),
            Some(DormantReason::ExhaustedBackoff)
        );
    }

    /// Repeating an unchanged reload must not revive either kind of dormant service. A material
    /// edit releases the old crash-loop generation so reconciliation can start a clean one.
    #[test]
    fn unchanged_reload_keeps_dormant_services_and_material_change_releases_them() {
        let mut state = State::new(crate::config::Config::default(), Default::default());
        let config = ServiceConfig {
            name: "looper".to_string(),
            launch: shell("does-not-matter"),
            cwd: None,
            restart: ServiceRestart::OnFailure,
            env: BTreeMap::new(),
        };
        state.services.dormant.insert(
            "looper".to_string(),
            DormantService {
                config: config.clone(),
                reason: DormantReason::ExhaustedBackoff,
            },
        );
        state.services.dormant.insert(
            "finished".to_string(),
            DormantService {
                config: config.clone(),
                reason: DormantReason::NormalExit,
            },
        );

        let services = [config];
        state
            .services
            .dormant
            .retain(|_, d| stays_dormant(d, &services));

        assert!(state.services.dormant.contains_key("looper"));
        assert!(state.services.dormant.contains_key("finished"));

        let mut changed = services[0].clone();
        changed.restart = ServiceRestart::Always;
        state
            .services
            .dormant
            .retain(|_, dormant| stays_dormant(dormant, &[changed.clone()]));
        assert!(state.services.dormant.is_empty());
    }

    /// `restart = "never"` must not be queued by a failed spawn either.
    #[test]
    fn a_never_restart_service_is_not_retried_after_a_failed_spawn() {
        let mut state = State::new(crate::config::Config::default(), Default::default());
        let config = ServiceConfig {
            name: "once".to_string(),
            launch: shell("does-not-matter"),
            cwd: None,
            restart: ServiceRestart::Never,
            env: BTreeMap::new(),
        };

        let message = record_spawn_failure(
            &mut state,
            config.name.clone(),
            config,
            1,
            INITIAL_BACKOFF,
            "permission denied",
        );
        assert!(
            message.is_some_and(|message| {
                message.contains("permission denied") && message.contains("Restart is disabled")
            }),
            "a non-restarting service reports its launch failure immediately"
        );
        assert!(state.services.pending.is_empty());
        assert_eq!(
            state.services.dormant.get("once").map(|d| d.reason),
            Some(DormantReason::NeverRestart)
        );
    }

    fn long_running_service(name: &str) -> ServiceConfig {
        ServiceConfig {
            name: name.to_string(),
            launch: shell(if cfg!(windows) {
                "ping 127.0.0.1 -n 30"
            } else {
                "sleep 30"
            }),
            cwd: None,
            restart: ServiceRestart::OnFailure,
            env: BTreeMap::from([
                ("ROZI_EXTENSION".to_string(), "dashboard".to_string()),
                (
                    "ROZI_EXTENSION_DIR".to_string(),
                    std::env::temp_dir().display().to_string(),
                ),
            ]),
        }
    }

    #[test]
    fn unchanged_extension_service_survives_but_material_change_restarts_once() {
        let mut state = State::new(crate::config::Config::default(), Default::default());
        let original = long_running_service("dashboard.watch");
        assert!(reconcile_service_set(&mut state, vec![original.clone()], None, None).is_empty());
        let first_pid = state.services.running["dashboard.watch"].child.id();

        assert!(reconcile_service_set(&mut state, vec![original.clone()], None, None).is_empty());
        assert_eq!(
            state.services.running["dashboard.watch"].child.id(),
            first_pid,
            "an identical definition keeps the live child"
        );

        let mut changed = original;
        changed
            .env
            .insert("DASHBOARD_MODE".to_string(), "detailed".to_string());
        assert!(reconcile_service_set(&mut state, vec![changed.clone()], None, None).is_empty());
        assert_eq!(state.services.running.len(), 1);
        assert_eq!(state.services.running["dashboard.watch"].config, changed);
        assert_ne!(
            state.services.running["dashboard.watch"].child.id(),
            first_pid,
            "one replacement child owns the changed definition"
        );
        terminate_all(&mut state);
    }

    #[test]
    fn removed_extension_service_stops_and_changed_definition_resets_backoff() {
        let mut state = State::new(crate::config::Config::default(), Default::default());
        let original = long_running_service("dashboard.watch");
        state.services.pending.insert(
            original.name.clone(),
            PendingRestart {
                config: original.clone(),
                restart_at: Instant::now() + MAX_BACKOFF,
                backoff_delay: MAX_BACKOFF,
                consecutive_failures: 4,
            },
        );
        let mut changed = original.clone();
        changed.restart = ServiceRestart::Always;
        assert!(reconcile_service_set(&mut state, vec![changed.clone()], None, None).is_empty());
        let running = &state.services.running["dashboard.watch"];
        assert_eq!(running.config, changed);
        assert_eq!(running.backoff_delay, INITIAL_BACKOFF);
        assert_eq!(running.consecutive_failures, 0);

        assert!(reconcile_service_set(&mut state, Vec::new(), None, None).is_empty());
        assert!(state.services.running.is_empty());
        assert!(state.services.pending.is_empty());
        assert!(state.services.dormant.is_empty());
    }

    /// Write `pid` so the waiting test never reads the file empty: `fs::write` creates the file
    /// before it writes, and the test polls for the file's existence.
    fn publish_pid(path: &std::path::Path, pid: u32) {
        let staged = path.with_extension("tmp");
        std::fs::write(&staged, pid.to_string()).unwrap();
        std::fs::rename(staged, path).unwrap();
    }

    #[test]
    // The helper process is itself terminated as part of the service job/process group. It cannot
    // wait for descendants whose survival is what the parent test is measuring.
    #[allow(clippy::zombie_processes)]
    fn service_process_helper() {
        let Ok(role) = std::env::var("ROZI_TEST_SERVICE_ROLE") else {
            return;
        };
        let root = std::path::PathBuf::from(std::env::var_os("ROZI_TEST_SERVICE_ROOT").unwrap());
        match role.as_str() {
            "probe" => {
                std::fs::write(
                    root.join("probe.txt"),
                    format!(
                        "{}\n{}",
                        std::env::current_dir().unwrap().display(),
                        std::env::var("ROZI_TEST_SERVICE_VALUE").unwrap()
                    ),
                )
                .unwrap();
            }
            "parent" => {
                while !root.join("go").exists() {
                    std::thread::sleep(Duration::from_millis(5));
                }
                let child = std::process::Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "ops::services::tests::service_process_helper",
                        "--nocapture",
                    ])
                    .env("ROZI_TEST_SERVICE_ROLE", "child")
                    .spawn()
                    .unwrap();
                publish_pid(&root.join("child.pid"), child.id());
                loop {
                    std::thread::sleep(Duration::from_secs(60));
                }
            }
            "child" => {
                let child = std::process::Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "ops::services::tests::service_process_helper",
                        "--nocapture",
                    ])
                    .env("ROZI_TEST_SERVICE_ROLE", "leaf")
                    .spawn()
                    .unwrap();
                publish_pid(&root.join("leaf.pid"), child.id());
                loop {
                    std::thread::sleep(Duration::from_secs(60));
                }
            }
            "leaf" => loop {
                std::thread::sleep(Duration::from_secs(60));
            },
            _ => panic!("unknown helper role"),
        }
    }

    #[test]
    fn direct_service_preserves_unicode_space_paths_and_argument_boundaries() {
        let directory = tempfile::Builder::new()
            .prefix("rozi service ünicode ")
            .tempdir()
            .unwrap();
        let executable_name = if cfg!(windows) {
            "probe helper.exe"
        } else {
            "probe helper"
        };
        let executable = directory.path().join(executable_name);
        std::fs::copy(std::env::current_exe().unwrap(), &executable).unwrap();
        let cwd = directory.path().join("working dir 東京");
        std::fs::create_dir(&cwd).unwrap();
        let value = "one argument with spaces 東京";
        let config = ServiceConfig {
            name: "direct-probe".to_string(),
            launch: ServiceLaunch::Direct(vec![
                executable.display().to_string(),
                "--exact".to_string(),
                "ops::services::tests::service_process_helper".to_string(),
                "--nocapture".to_string(),
            ]),
            cwd: Some(cwd.display().to_string()),
            restart: ServiceRestart::Never,
            env: BTreeMap::from([
                ("ROZI_TEST_SERVICE_ROLE".to_string(), "probe".to_string()),
                (
                    "ROZI_TEST_SERVICE_ROOT".to_string(),
                    directory.path().display().to_string(),
                ),
                ("ROZI_TEST_SERVICE_VALUE".to_string(), value.to_string()),
            ]),
        };
        let (mut child, _group, _log) = spawn_service_child(&config, None, None).unwrap();
        assert!(child.wait().unwrap().success());
        let output = std::fs::read_to_string(directory.path().join("probe.txt")).unwrap();
        #[cfg(target_os = "macos")]
        let expected_cwd = std::fs::canonicalize(&cwd).unwrap();
        #[cfg(not(target_os = "macos"))]
        let expected_cwd = cwd;
        assert_eq!(output, format!("{}\n{value}", expected_cwd.display()));
    }

    #[test]
    fn terminating_a_service_kills_its_child_and_grandchild() {
        let directory = tempfile::tempdir().unwrap();
        let config = ServiceConfig {
            name: "tree".to_string(),
            launch: ServiceLaunch::Direct(vec![
                std::env::current_exe().unwrap().display().to_string(),
                "--exact".to_string(),
                "ops::services::tests::service_process_helper".to_string(),
                "--nocapture".to_string(),
            ]),
            cwd: None,
            restart: ServiceRestart::Never,
            env: BTreeMap::from([
                ("ROZI_TEST_SERVICE_ROLE".to_string(), "parent".to_string()),
                (
                    "ROZI_TEST_SERVICE_ROOT".to_string(),
                    directory.path().display().to_string(),
                ),
            ]),
        };
        let (child, group, _log) = spawn_service_child(&config, None, None).unwrap();
        std::fs::write(directory.path().join("go"), "").unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !directory.path().join("child.pid").exists()
            || !directory.path().join("leaf.pid").exists()
        {
            assert!(Instant::now() < deadline, "service tree did not start");
            std::thread::sleep(Duration::from_millis(10));
        }
        let child_pid: u32 = std::fs::read_to_string(directory.path().join("child.pid"))
            .unwrap()
            .parse()
            .unwrap();
        let leaf_pid: u32 = std::fs::read_to_string(directory.path().join("leaf.pid"))
            .unwrap()
            .parse()
            .unwrap();
        terminate_service(RunningService {
            config,
            child,
            group,
            log: None,
            started_at: Instant::now(),
            backoff_delay: INITIAL_BACKOFF,
            consecutive_failures: 0,
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while crate::platform::command::process_is_alive(child_pid)
            || crate::platform::command::process_is_alive(leaf_pid)
        {
            assert!(Instant::now() < deadline, "service descendants survived");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[cfg(unix)]
    fn sleeper(name: &str) -> ServiceConfig {
        ServiceConfig {
            name: name.to_string(),
            launch: shell("sleep 30"),
            cwd: None,
            restart: ServiceRestart::Never,
            env: BTreeMap::new(),
        }
    }

    /// A rozi that dies without running its exit path (`SIGKILL`, an abort) must not leave its
    /// services behind. The kernel ties the service to the spawning thread, so a thread that exits
    /// stands in for the whole process dying.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_service_dies_with_the_thread_that_supervised_it() {
        let mut child = std::thread::spawn(|| {
            let (child, _group, _log) =
                spawn_service_child(&sleeper("orphan"), None, None).unwrap();
            child
        })
        .join()
        .unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < deadline, "service outlived its supervisor");
            std::thread::sleep(Duration::from_millis(10));
        };
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(status.signal(), Some(libc::SIGKILL));
    }

    /// What a service that fails at startup printed is the only trace of why, so an extension's
    /// service keeps it; a service from `config.toml` has no log to keep it in.
    #[cfg(unix)]
    #[test]
    fn an_extension_service_keeps_its_output_in_the_extension_log() {
        // An extension's service is named with its extension's ID in front; its log is not.
        let mut config = sleeper("svclogtool.probe");
        config.launch = shell("echo from-out; echo from-err >&2");
        config
            .env
            .insert("ROZI_EXTENSION".to_string(), "svclogtool".to_string());
        let (mut child, _group, log) = spawn_service_child(&config, None, None).expect("spawn");
        child.wait().expect("probe exits");
        log.expect("an extension's service has a log")
            .finish("exited: exit status: 0");

        let lines = crate::extension_runtime::log::tail("svclogtool", "service.probe", 20).unwrap();
        let position = |needle: &str| {
            lines
                .iter()
                .position(|line| line.contains(needle))
                .unwrap_or_else(|| panic!("{needle} in {lines:?}"))
        };
        assert!(position("started pid") < position("from-out"));
        assert!(position("from-out") < position("exited:"));
        assert!(position("from-err") < position("exited:"));
        assert_eq!(log_hint(&config), "\nSee `rozi extensions logs svclogtool`");

        let plain = sleeper("not-an-extension");
        assert_eq!(log_hint(&plain), "");
        assert!(service_log(&plain).is_none());
    }

    /// A service rozi stops - on a reload, or when its extension goes - leaves no exit of its own
    /// to report, so rozi says it was stopped.
    #[cfg(unix)]
    #[test]
    fn a_service_rozi_stops_says_so_in_its_log() {
        let mut config = sleeper("stoptool.watch");
        config
            .env
            .insert("ROZI_EXTENSION".to_string(), "stoptool".to_string());
        let (child, group, log) = spawn_service_child(&config, None, None).expect("spawn");
        terminate_service(RunningService {
            config,
            child,
            group,
            log,
            started_at: Instant::now(),
            backoff_delay: INITIAL_BACKOFF,
            consecutive_failures: 0,
        });
        let lines = crate::extension_runtime::log::tail("stoptool", "service.watch", 20).unwrap();
        assert!(lines[0].contains("started pid"), "{lines:?}");
        assert!(
            lines.last().unwrap().ends_with("] stopped by rozi"),
            "{lines:?}"
        );
    }

    /// Stdin is the portable signal: it stays open while rozi runs and reaches end of file once
    /// rozi is gone, which closing the write end here simulates.
    #[cfg(unix)]
    #[test]
    fn a_service_sees_end_of_file_on_stdin_once_rozi_is_gone() {
        let directory = tempfile::tempdir().unwrap();
        let marker = directory.path().join("eof");
        let mut config = sleeper("lifeline");
        config.launch = shell("cat >/dev/null; : > \"$ROZI_TEST_MARKER\"");
        config
            .env
            .insert("ROZI_TEST_MARKER".to_string(), marker.display().to_string());
        let (mut child, group, _log) = spawn_service_child(&config, None, None).unwrap();

        std::thread::sleep(Duration::from_millis(100));
        assert!(
            child.try_wait().unwrap().is_none() && !marker.exists(),
            "stdin reached end of file while rozi was still running"
        );

        drop(child.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(5);
        while !marker.exists() {
            assert!(Instant::now() < deadline, "service never saw end of file");
            std::thread::sleep(Duration::from_millis(10));
        }
        group.terminate(&mut child);
    }
}
