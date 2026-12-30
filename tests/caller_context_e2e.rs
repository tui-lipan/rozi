//! Verify the real CLI against detached session servers, with an unusable inherited UI socket.
mod common;

use std::process::{Command, Output};

use rozi::control::{ControlCommand, ControlRequest};
use rozi::platform::paths::PlatformEnv;
use rozi::session::headless::run_session_control;
use rozi::session::server::ServerSettings;

use crate::common::spawn_listener;

static DISCOVERY_UIS: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn request(command: ControlCommand) -> ControlRequest {
    ControlRequest {
        command,
        source_pane: None,
        source_session: None,
        extension: None,
        caller_context: None,
        credential: None,
    }
}

fn cli() -> Command {
    let env = PlatformEnv::from_process();
    let mut cli = Command::new(env!("CARGO_BIN_EXE_rozi"));
    for (key, value) in [
        ("XDG_CONFIG_HOME", env.xdg_config_home),
        ("XDG_STATE_HOME", env.xdg_state_home),
        ("XDG_CACHE_HOME", env.xdg_cache_home),
        ("XDG_DATA_HOME", env.xdg_data_home),
        ("XDG_RUNTIME_DIR", env.xdg_runtime_dir),
        ("APPDATA", env.appdata),
        ("LOCALAPPDATA", env.local_appdata),
    ] {
        cli.env(key, value.unwrap());
    }
    for key in [
        "ROZI",
        "ROZI_PANE",
        "ROZI_PANE_UUID",
        "ROZI_SESSION_INSTANCE",
        "ROZI_CONFIG",
        "ROZI_EXTENSION",
        "ROZI_EXTENSION_CREDENTIAL",
        "ROZI_SOCKET",
    ] {
        cli.env_remove(key);
    }
    common::isolate_shell_env(&mut cli, &env.home.unwrap());
    cli
}

fn data(output: Output) -> serde_json::Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["ok"], true, "{value}");
    value["data"].clone()
}

#[test]
fn caller_identity_and_here_work_without_a_ui_and_reject_stale_hints() {
    rozi::test_support::isolate_user_dirs();
    // These tests share one runtime directory. A parallel sweep can hold the pane's pipe or, on
    // Windows, observe it as missing and the next `--here` then reports a stale session.
    let _discovery = DISCOVERY_UIS.lock().unwrap();
    let outside = data(
        cli()
            .args(["context", "--format", "json"])
            .output()
            .unwrap(),
    );
    assert_eq!(outside["inside_rozi"], false);
    assert_eq!(outside["status"], "outside");
    let server = spawn_listener(ServerSettings::default());
    let spawned = data(
        cli()
            .args(["--session", server.session(), "split"])
            .output()
            .unwrap(),
    );
    let panes = run_session_control(server.session(), request(ControlCommand::ListPanes))
        .unwrap()
        .data
        .unwrap();
    let pane = &panes[0];
    let id = spawned["id"].to_string();
    let instance = pane["reference"]["session_instance"].as_str().unwrap();
    let caller = || {
        let mut command = cli();
        command
            .env("ROZI", "1")
            .env("ROZI_PANE", &id)
            .env("ROZI_SESSION_INSTANCE", instance)
            .env("ROZI_SOCKET", "nonexistent-caller-ui.sock");
        command
    };
    let context = data(
        caller()
            .args(["context", "--format", "json"])
            .output()
            .unwrap(),
    );
    assert_eq!(context["inside_rozi"], true);
    assert_eq!(context["status"], "verified");
    assert_eq!(context["pane"], pane["reference"]);
    assert_eq!(context["session"]["name"], server.session());
    assert_eq!(context["ui"]["available"], false);
    let listed = data(caller().args(["--here", "list-panes"]).output().unwrap());
    assert_eq!(listed[0]["reference"], context["pane"]);
    let absent_socket = data(
        caller()
            .env_remove("ROZI_SOCKET")
            .args(["context"])
            .output()
            .unwrap(),
    );
    assert_eq!(absent_socket["status"], "verified");
    data(caller().args(["--here", "split"]).output().unwrap());
    let own_capture = data(caller().args(["--here", "capture-pane"]).output().unwrap());
    assert_eq!(
        own_capture["id"], pane["id"],
        "an omitted pane target means the caller in a many-pane session"
    );
    let explicit_self = data(
        caller()
            .args(["capture-pane", "--target", "self"])
            .output()
            .unwrap(),
    );
    assert_eq!(explicit_self["id"], pane["id"]);
    // A vanished transfer route cannot fall back to the original, still live pane.
    let retired = caller()
        .env("ROZI_PANE_UUID", "feed".repeat(8))
        .args(["capture-pane", "--target", "self"])
        .output()
        .unwrap();
    assert!(!retired.status.success());
    assert!(String::from_utf8_lossy(&retired.stderr).contains("no longer registered"));
    // An explicit session command has no dependence on that retired caller.
    let directed = data(
        caller()
            .env("ROZI_PANE_UUID", "feed".repeat(8))
            .args([
                "--session",
                server.session(),
                "capture-pane",
                "--target",
                &id,
            ])
            .output()
            .unwrap(),
    );
    assert_eq!(directed["id"], pane["id"]);
    let recordings = tempfile::tempdir().unwrap();
    let recording = data(
        caller()
            .current_dir(recordings.path())
            .args(["--here", "record", "start", "--output", "caller.rozirec"])
            .output()
            .unwrap(),
    );
    assert_eq!(recording["pane"], pane["id"]);
    assert!(recordings.path().join("caller.rozirec").exists());
    data(
        caller()
            .args(["--here", "record", "stop"])
            .output()
            .unwrap(),
    );
    // Another server has the same numeric pane id. Caller routing must stay in this instance.
    let other = spawn_listener(ServerSettings::default());
    data(
        cli()
            .args(["--session", other.session(), "split"])
            .output()
            .unwrap(),
    );
    let listed = data(caller().args(["--here", "list-panes"]).output().unwrap());
    assert_eq!(listed[0]["session"], server.session());
    assert!(
        !caller()
            .args([
                "--session",
                other.session(),
                "pane",
                "close",
                "--target",
                "self"
            ])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(
        !cli()
            .args(["capture-pane", "--target", "self"])
            .output()
            .unwrap()
            .status
            .success()
    );
    let stale = data(
        caller()
            .env("ROZI_PANE", u32::MAX.to_string())
            .args(["context"])
            .output()
            .unwrap(),
    );
    assert_eq!(stale["status"], "stale-pane");
    assert_eq!(stale["pane"], serde_json::Value::Null);
    let refused = caller()
        .env("ROZI_PANE", u32::MAX.to_string())
        .args(["--here", "list-panes"])
        .output()
        .unwrap();
    assert!(!refused.status.success());
    let stale = data(
        caller()
            .env("ROZI_SESSION_INSTANCE", "retired-instance")
            .args(["context"])
            .output()
            .unwrap(),
    );
    assert_eq!(stale["status"], "stale-session");
    let incomplete = data(
        cli()
            .env("ROZI_PANE", &id)
            .args(["context"])
            .output()
            .unwrap(),
    );
    assert_eq!(incomplete["status"], "incomplete");
}

#[cfg(unix)]
#[test]
fn here_prompt_returns_the_exact_agent_outcome_and_terminal_from_the_server() {
    let _discovery = DISCOVERY_UIS.lock().unwrap();
    use rozi::control::{AgentWaitCondition, CaptureRender};
    use rozi::session::protocol::AgentState;
    use std::time::{Duration, Instant};
    rozi::test_support::isolate_user_dirs();
    use rozi::agent_detection::{
        AgentCatalog, AgentMatchSpec, AgentOrigin, AgentSpec, build_definitions,
    };
    let mut warnings = Vec::new();
    let definitions = build_definitions(
        vec![AgentSpec {
            id: Some("turn-test".into()),
            base: Some(false),
            r#match: AgentMatchSpec {
                names: vec!["sh".into(), "dash".into(), "bash".into()],
                paths: Vec::new(),
            },
            ..AgentSpec::default()
        }],
        AgentOrigin::Config,
        &[],
        &mut warnings,
    );
    assert!(warnings.is_empty(), "{warnings:?}");
    let server = spawn_listener(ServerSettings {
        agents: std::sync::Arc::new(AgentCatalog::with_definitions(definitions)),
        ..ServerSettings::default()
    });
    let spawned = data(
        cli()
            .args([
                "--session",
                server.session(),
                "split",
                "--argv",
                "sh",
                "-c",
                "while IFS= read -r line; do printf 'REPLY:%s\\n' \"$line\"; done",
            ])
            .output()
            .unwrap(),
    );
    let id = spawned["id"].as_u64().unwrap() as u32;
    let deadline = Instant::now() + crate::common::io_timeout();
    let detected = loop {
        let agents = run_session_control(server.session(), request(ControlCommand::AgentsList))
            .unwrap()
            .data
            .unwrap();
        if let Some(agent) = agents.as_array().unwrap().first() {
            break agent["ref"].clone();
        }
        assert!(Instant::now() < deadline, "test child was not detected");
        std::thread::sleep(Duration::from_millis(10));
    };
    let instance = detected["pane"]["session_instance"].as_str().unwrap();
    let report = |state: AgentState, reason: Option<&str>, seq: u64| {
        let mut command = cli();
        command
            .env("ROZI_PANE", id.to_string())
            .env("ROZI_SESSION_INSTANCE", instance)
            .args([
                "--here",
                "agents",
                "report",
                "--agent",
                "turn-test",
                "--integration",
                "transaction-test",
                "--state",
                state.as_str(),
                "--seq",
                &seq.to_string(),
            ]);
        if let Some(reason) = reason {
            command.args(["--reason", reason]);
        }
        data(command.output().unwrap());
    };
    report(AgentState::Idle, None, 1);
    let listed = run_session_control(server.session(), request(ControlCommand::AgentsList))
        .unwrap()
        .data
        .unwrap();
    let reference = &listed[0]["ref"];
    let mut prompt = cli();
    prompt
        .env("ROZI_PANE", id.to_string())
        .env(
            "ROZI_SESSION_INSTANCE",
            reference["pane"]["session_instance"].as_str().unwrap(),
        )
        .args([
            "--here",
            "agents",
            "prompt",
            "--ref",
            &reference.to_string(),
            "--wait",
            "turn",
            "--timeout",
            "30s",
            "--capture",
            "text",
            "hello-transaction",
        ]);
    let answer = std::thread::spawn(move || prompt.output().unwrap());
    let deadline = Instant::now() + crate::common::io_timeout();
    loop {
        let capture = run_session_control(
            server.session(),
            request(ControlCommand::CapturePane {
                target: Some(id),
                scrollback: None,
                render: CaptureRender::Text,
                scale: None,
                wait: None,
                image_pixels: false,
            }),
        )
        .unwrap()
        .data
        .unwrap();
        if capture["text"]
            .as_str()
            .unwrap()
            .contains("REPLY:hello-transaction")
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "prompt did not reach the child: {capture}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    report(AgentState::Blocked, Some("Plan approval required"), 2);
    let result = data(answer.join().unwrap());
    assert_eq!(result["ref"], *reference);
    assert_eq!(
        result["condition"],
        serde_json::to_value(AgentWaitCondition::Turn).unwrap()
    );
    assert_eq!(result["agent"]["state"], "blocked");
    assert_eq!(result["agent"]["reason"], "Plan approval required");
    assert_eq!(result["result"]["kind"], "terminal");
    assert!(
        result["result"]["capture"]["text"]
            .as_str()
            .unwrap()
            .contains("REPLY:hello-transaction")
    );
    data(
        cli()
            .env("ROZI_PANE", id.to_string())
            .env("ROZI_SESSION_INSTANCE", instance)
            .args([
                "--here",
                "agents",
                "release",
                "--integration",
                "transaction-test",
                "--seq",
                "3",
            ])
            .output()
            .unwrap(),
    );
}

/// A UI transport stub verifies CLI routing; component tests exercise the real UI handler and
/// server tests cover attachment authority. Keep all IPC behind the platform transport helpers.
fn caller_ui_stub(
    caller: rozi::session::protocol::PaneRef,
    displayed: bool,
    refuse: bool,
) -> (
    rozi::platform::ipc::IpcEndpoint,
    std::thread::JoinHandle<()>,
) {
    use rozi::platform::ipc::EndpointRegistry;
    use std::io::{BufRead, BufReader, Write};
    let endpoint = EndpointRegistry::extension_bridge_endpoint(
        &rozi::control::runtime_dir().unwrap(),
        &common::unique_session_name(),
    );
    let listener = endpoint.bind().unwrap().into_listener();
    let thread = std::thread::spawn(move || {
        for probe in [true, false]
            .into_iter()
            .take(if displayed { 2 } else { 1 })
        {
            let mut stream = listener.accept().unwrap();
            stream.set_read_timeout(Some(common::io_timeout())).unwrap();
            stream
                .set_write_timeout(Some(common::io_timeout()))
                .unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            let request: ControlRequest = serde_json::from_str(&line).unwrap();
            let response = if probe {
                assert_eq!(request.command, ControlCommand::Context);
                serde_json::json!({"ok": true, "data": {
                    "displayed_session": if displayed { caller.session_instance.as_str() } else { "another-session" },
                    "held_sessions": [caller.session_instance]
                }})
            } else {
                assert!(matches!(request.command, ControlCommand::NewPane { .. }));
                assert_eq!(request.caller_context.as_deref(), Some(&caller));
                assert_eq!(request.source_pane, Some(caller.pane_id));
                if refuse {
                    serde_json::json!({"ok": false, "code": "out-of-scope", "error": "UI switched sessions"})
                } else {
                    serde_json::json!({"ok": true, "data": {"id": 999, "accepted": true, "pty_ready": true}})
                }
            };
            writeln!(stream, "{response}").unwrap();
        }
    });
    (endpoint, thread)
}

#[test]
fn here_prefers_its_displayed_ui_and_falls_back_only_before_a_mutation() {
    rozi::test_support::isolate_user_dirs();
    let _discovery = DISCOVERY_UIS.lock().unwrap();
    for (displayed, refuse) in [(true, false), (true, true), (false, false)] {
        let server = spawn_listener(ServerSettings::default());
        data(
            cli()
                .args(["--session", server.session(), "split"])
                .output()
                .unwrap(),
        );
        let panes = run_session_control(server.session(), request(ControlCommand::ListPanes))
            .unwrap()
            .data
            .unwrap();
        let caller: rozi::session::protocol::PaneRef =
            serde_json::from_value(panes[0]["reference"].clone()).unwrap();
        // When displayed, the UI holds the server's controller lease. Direct splits must fail.
        let _controller = if displayed {
            let controller =
                common::attach_client(server.endpoint(), server.session(), "caller-ui");
            let direct = cli()
                .args(["--session", server.session(), "split"])
                .output()
                .unwrap();
            let reply: serde_json::Value = serde_json::from_slice(&direct.stdout).unwrap();
            assert_eq!(reply["code"], "not-controller");
            Some(controller)
        } else {
            None
        };
        let (endpoint, ui) = caller_ui_stub(caller.clone(), displayed, refuse);
        let output = cli()
            .env("ROZI_SOCKET", endpoint.path())
            .env("ROZI_PANE", caller.pane_id.to_string())
            .env("ROZI_SESSION_INSTANCE", caller.session_instance.as_str())
            .args([
                "--here",
                "split",
                "--keep-open",
                "--argv",
                env!("CARGO_BIN_EXE_rozi"),
                "--version",
            ])
            .output()
            .unwrap();
        ui.join().unwrap();
        endpoint.remove_stale();
        if refuse {
            assert!(!output.status.success());
            let reply: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(
                reply["code"], "out-of-scope",
                "a submitted mutation must not retry headlessly"
            );
        } else {
            let accepted = data(output);
            assert_eq!(accepted["id"] == 999, displayed);
        }
        let panes = run_session_control(server.session(), request(ControlCommand::ListPanes))
            .unwrap()
            .data
            .unwrap();
        assert_eq!(
            panes.as_array().unwrap().len(),
            if displayed { 1 } else { 2 }
        );
    }
}

#[cfg(unix)]
#[test]
fn a_headless_created_pane_discovers_a_later_ui_despite_missing_or_stale_sockets() {
    use rozi::session::discovery::{DiscoveredSession, DiscoveredSessionStatus};
    use rozi::{AppRoot, Msg};
    use std::time::{Duration, Instant};
    use tui_lipan::TestBackend;

    rozi::test_support::isolate_user_dirs();
    rozi::test_support::on_deeper_stack(|| {
        let _discovery = DISCOVERY_UIS.lock().unwrap();
        struct Ui(TestBackend<AppRoot>);
        impl Drop for Ui {
            fn drop(&mut self) {
                let _ = self.0.dispatch(Msg::RunAction(rozi::input::Action::Quit));
            }
        }
        let files = tempfile::tempdir().unwrap();
        let ready = files.path().join("ready");
        let go = files.path().join("go");
        let result = files.path().join("result");
        let server = spawn_listener(ServerSettings::default());
        // Give the child isolated user directories, but let the headless spawn policy supply its
        // real pane/session identity and omit ROZI_SOCKET. Its environment predates the UI.
        let mut argv = vec!["env".to_string()];
        for (key, value) in cli().get_envs() {
            if let Some(value) = value {
                argv.push(format!(
                    "{}={}",
                    key.to_str().unwrap(),
                    value.to_str().unwrap()
                ));
            }
        }
        argv.extend([
                "sh".into(),
                "-c".into(),
                r#"unset ROZI_CONFIG ROZI_EXTENSION ROZI_EXTENSION_CREDENTIAL
printf '%s' "${ROZI_SOCKET-unset}" > "$2"
while [ ! -f "$3" ]; do sleep 0.02; done
"$1" --here split --keep-open --argv "$1" --version > "$4.tmp" 2> "$4.err"
ROZI_SOCKET="$4.dead-socket" "$1" --here split --keep-open --argv "$1" --version > "$4.stale" 2> "$4.stale.err"
mv "$4.tmp" "$4"
"#
                .into(),
                "caller".into(),
                env!("CARGO_BIN_EXE_rozi").into(),
                ready.to_string_lossy().into_owned(),
                go.to_string_lossy().into_owned(),
                result.to_string_lossy().into_owned(),
            ]);
        let spawned = run_session_control(
            server.session(),
            request(ControlCommand::NewPane {
                command: None,
                argv: Some(argv),
                local_cwd: None,
                cwd: None,
                title: None,
                keep_open: true,
                focus: false,
                workspace: None,
                size: None,
                target: None,
                split_ratio: None,
                direction: None,
            }),
        )
        .unwrap();
        assert!(spawned.ok, "{spawned:?}");
        let deadline = Instant::now() + common::io_timeout();
        while !ready.exists() {
            assert!(Instant::now() < deadline, "headless caller did not start");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(std::fs::read_to_string(&ready).unwrap(), "unset");
        let mut ui = Ui(TestBackend::new(rozi::test_support::configured_app()));
        while ui.0.state().command_link.is_none() {
            ui.0.pump().unwrap();
            assert!(Instant::now() < deadline);
        }
        ui.0.dispatch(Msg::SidebarSessionActivate(DiscoveredSession {
            name: server.session().into(),
            status: DiscoveredSessionStatus::Running {
                terminal_engine: None,
                panes: 1,
                clients: 0,
                has_layout: true,
                effective_protocol: None,
                rozi_version: None,
            },
            origin: Default::default(),
            ephemeral: false,
            host: None,
            remote_target: None,
        }))
        .unwrap();
        loop {
            ui.0.pump().unwrap();
            let attachment = ui.0.state().current();
            if attachment.session_attached
                && attachment.session_name.as_deref() == Some(server.session())
            {
                break;
            }
            assert!(Instant::now() < deadline, "UI did not attach");
            std::thread::sleep(Duration::from_millis(10));
        }
        // The UI holds layout authority, so the session hands it the split rather than refusing.
        let mut direct = cli();
        direct.args(["--session", server.session(), "split"]);
        let direct = std::thread::spawn(move || direct.output().unwrap());
        while !direct.is_finished() {
            ui.0.render();
            ui.0.pump().unwrap();
            assert!(
                Instant::now() < deadline,
                "the relayed split did not complete"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let reply = data(direct.join().unwrap());
        assert_eq!(reply["accepted"], true, "{reply}");
        std::fs::write(&go, "go").unwrap();
        while !result.exists() {
            ui.0.render();
            ui.0.pump().unwrap();
            assert!(Instant::now() < deadline, "caller split did not complete");
            std::thread::sleep(Duration::from_millis(10));
        }
        let output = std::fs::read_to_string(&result).unwrap();
        let reply: serde_json::Value = serde_json::from_str(&output).expect(&output);
        assert_eq!(reply["ok"], true, "{reply}");
        let stale_output = std::fs::read_to_string(result.with_extension("stale")).unwrap();
        let stale_reply: serde_json::Value =
            serde_json::from_str(&stale_output).expect(&stale_output);
        assert_eq!(stale_reply["ok"], true, "{stale_reply}");
        let panes =
            run_session_control(server.session(), request(ControlCommand::ListPanes)).unwrap();
        // The caller, its two splits, and the split the session handed the UI.
        assert_eq!(panes.data.unwrap().as_array().unwrap().len(), 4);
    });
}

/// A server started from inside a pane inherits that pane's rozi environment. None of it may reach
/// the panes the server spawns: their identity, socket, and binary come from the spawn policy alone.
/// An exported integration marker also belongs to that starting shell, not the new pane's shell.
#[cfg(unix)]
#[test]
fn server_panes_never_inherit_the_starting_panes_rozi_environment() {
    rozi::test_support::isolate_user_dirs();
    let planted = [
        ("ROZI_PANE", "4242"),
        ("ROZI_PANE_UUID", "planted-id"),
        ("ROZI_SESSION_INSTANCE", "planted-instance"),
        ("ROZI_SOCKET", "/planted/ui.sock"),
        ("ROZI_BIN", "/planted/rozi"),
        ("ROZI_EXTENSION", "planted-extension"),
        ("ROZI_EXTENSION_CREDENTIAL", "planted-credential"),
        ("ROZI_SHELL_INTEGRATION_LOADED", "1"),
        ("SSH_CONNECTION", "192.0.2.1 5000 192.0.2.2 22"),
        ("SSH_CLIENT", "192.0.2.1 5000 22"),
        ("SSH_TTY", "/dev/pts/planted"),
    ];
    let mut command = cli();
    for (key, value) in planted {
        command.env(key, value);
    }
    let env = headless_pane_environment("inherited-env", command);
    assert_eq!(env["ROZI_PANE_UUID"].len(), 32);
    assert_eq!(env.get("ROZI").map(String::as_str), Some("1"));
    for (key, value) in planted {
        assert_ne!(
            env.get(key).map(String::as_str),
            Some(value),
            "{key} leaked into the pane"
        );
    }
    // A headless pane has no UI, so it names none rather than the one that started its server. Its
    // `rozi` is the server's own.
    assert_eq!(
        env.get("ROZI_BIN").map(std::path::PathBuf::from),
        Some(std::path::PathBuf::from(env!("CARGO_BIN_EXE_rozi")))
    );
    for key in [
        "ROZI_SOCKET",
        "ROZI_EXTENSION",
        "ROZI_EXTENSION_CREDENTIAL",
        "ROZI_SHELL_INTEGRATION_LOADED",
        "SSH_CONNECTION",
        "SSH_CLIENT",
        "SSH_TTY",
    ] {
        assert!(!env.contains_key(key), "{key} is set in a headless pane");
    }
}

/// Codex runs each tool command with colour off, `cat` pagers and a pinned locale. A server started
/// from one must not pass them on, or agents in its panes draw without colour. A user's own
/// `NO_COLOR` still reaches every pane.
#[cfg(unix)]
#[test]
fn server_panes_drop_a_codex_tool_calls_overrides_but_keep_a_users_no_color() {
    rozi::test_support::isolate_user_dirs();
    let codex = [
        ("CODEX_CI", "1"),
        ("CODEX_THREAD_ID", "planted-thread"),
        ("NO_COLOR", "1"),
        ("PAGER", "cat"),
        ("LC_ALL", "C.UTF-8"),
    ];
    let mut command = cli();
    command.envs(codex);
    let env = headless_pane_environment("codex-env", command);
    for (key, _) in codex {
        assert!(!env.contains_key(key), "{key} leaked into the pane");
    }

    let mut command = cli();
    command.env_remove("CODEX_CI").env("NO_COLOR", "1");
    let env = headless_pane_environment("user-no-color", command);
    assert_eq!(env.get("NO_COLOR").map(String::as_str), Some("1"));
}

/// A server can outlive the desktop it started from, so a pane gets the desktop running on the host
/// now, never the server's copy, and a display whose socket is gone does not count.
#[cfg(target_os = "linux")]
#[test]
fn server_panes_get_the_hosts_current_desktop_rather_than_the_servers_copy() {
    rozi::test_support::isolate_user_dirs();
    let runtime = tempfile::tempdir().unwrap();
    std::fs::write(runtime.path().join("wayland-live"), "").unwrap();
    let env = headless_pane_environment(
        "live-desktop",
        command_with_stub_systemctl(
            runtime.path(),
            &format!(
                "printf '%s\\n' HOME=/stub DISPLAY=:9999 WAYLAND_DISPLAY=wayland-live \\
                 XDG_CURRENT_DESKTOP=Live XDG_RUNTIME_DIR={}",
                runtime.path().display()
            ),
        ),
    );
    assert_eq!(
        env.get("WAYLAND_DISPLAY").map(String::as_str),
        Some("wayland-live")
    );
    assert_eq!(
        env.get("XDG_CURRENT_DESKTOP").map(String::as_str),
        Some("Live")
    );
    assert!(!env.contains_key("DISPLAY"), "X11 socket is gone: {env:?}");
    assert!(
        !env.contains_key("XDG_SESSION_TYPE"),
        "the server's session type leaked: {env:?}"
    );
    assert_ne!(env.get("HOME").map(String::as_str), Some("/stub"));
}

/// With no desktop to report, a pane has no display at all, which its programs can detect. The
/// variables that belong to the user rather than the desktop still come through.
#[cfg(target_os = "linux")]
#[test]
fn server_panes_have_no_display_when_the_host_reports_no_desktop() {
    rozi::test_support::isolate_user_dirs();
    let stub = tempfile::tempdir().unwrap();
    let env = headless_pane_environment(
        "no-desktop",
        command_with_stub_systemctl(stub.path(), "exit 1"),
    );
    for key in ["DISPLAY", "WAYLAND_DISPLAY", "XDG_CURRENT_DESKTOP"] {
        assert!(!env.contains_key(key), "{key} leaked: {env:?}");
    }
    assert!(env.contains_key("XDG_RUNTIME_DIR"), "{env:?}");
}

/// A CLI command for a server that has a stale desktop and finds `script` as its `systemctl`.
#[cfg(target_os = "linux")]
fn command_with_stub_systemctl(dir: &std::path::Path, script: &str) -> Command {
    use std::os::unix::fs::PermissionsExt;

    let stub = dir.join("systemctl");
    std::fs::write(&stub, format!("#!/bin/sh\n{script}\n")).unwrap();
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = std::env::var_os("PATH").unwrap();
    let mut search = vec![dir.to_path_buf()];
    search.extend(std::env::split_paths(&path));

    let mut command = cli();
    command
        .env("PATH", std::env::join_paths(search).unwrap())
        .env("DISPLAY", ":98")
        .env("WAYLAND_DISPLAY", "wayland-stale")
        .env("XDG_CURRENT_DESKTOP", "Stale")
        .env("XDG_SESSION_TYPE", "stale");
    command
}

/// A shell pane a script opens with no UI gets the same shell integration a UI's pane does, so its
/// prompts are marked and `agents` and capture waits can see them.
#[cfg(unix)]
#[test]
fn a_headless_shell_pane_runs_with_shell_integration() {
    use std::time::{Duration, Instant};

    rozi::test_support::isolate_user_dirs();
    let server = spawn_listener(ServerSettings {
        shell: vec!["/bin/bash".to_string()],
        shell_integration: rozi::config::ShellIntegrationMode::Auto,
        ..ServerSettings::default()
    });
    let spawned = run_session_control(
        server.session(),
        request(ControlCommand::NewPane {
            command: None,
            argv: None,
            local_cwd: None,
            cwd: None,
            title: None,
            keep_open: false,
            focus: false,
            workspace: None,
            size: None,
            target: None,
            split_ratio: None,
            direction: None,
        }),
    )
    .unwrap();
    assert!(spawned.ok, "{spawned:?}");
    let id = spawned.data.unwrap()["id"].as_u64().unwrap() as u32;

    let typed = run_session_control(
        server.session(),
        request(ControlCommand::SendText {
            target: Some(id),
            text: "echo loaded=${ROZI_SHELL_INTEGRATION_LOADED:-no}\n".to_string(),
            wait: None,
            capture: None,
            scale: None,
        }),
    )
    .unwrap();
    assert!(typed.ok, "{typed:?}");

    let deadline = Instant::now() + common::io_timeout();
    loop {
        let capture = run_session_control(
            server.session(),
            request(ControlCommand::CapturePane {
                target: Some(id),
                scrollback: None,
                render: rozi::control::CaptureRender::Text,
                scale: None,
                wait: None,
                image_pixels: false,
            }),
        )
        .unwrap()
        .data
        .unwrap();
        let text = capture["text"].as_str().unwrap_or_default().to_string();
        if text.contains("loaded=1") {
            break;
        }
        assert!(!text.contains("loaded=no"), "no shell integration:\n{text}");
        assert!(
            Instant::now() < deadline,
            "the pane never answered:\n{text}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Start a real server from `command` and report the environment of a pane it opens with no UI.
#[cfg(unix)]
fn headless_pane_environment(
    label: &str,
    mut command: Command,
) -> std::collections::HashMap<String, String> {
    use std::time::{Duration, Instant};

    struct Server(std::process::Child);
    impl Drop for Server {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let files = tempfile::tempdir().unwrap();
    let session = format!("{label}-{}", std::process::id());
    command
        .args(["--server", &session])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let _server = Server(command.spawn().unwrap());

    let deadline = Instant::now() + common::io_timeout();
    while run_session_control(&session, request(ControlCommand::ListPanes)).is_err() {
        assert!(Instant::now() < deadline, "session server did not start");
        std::thread::sleep(Duration::from_millis(10));
    }
    new_pane_environment(&session, None, &files.path().join("env"))
}

/// A request that opens a pane reporting its environment to `dump`.
#[cfg(unix)]
fn dump_environment_request(
    caller: Option<rozi::session::protocol::PaneRef>,
    dump: &std::path::Path,
) -> ControlRequest {
    ControlRequest {
        caller_context: caller.map(Box::new),
        ..request(ControlCommand::NewPane {
            command: None,
            argv: Some(vec![
                "sh".into(),
                "-c".into(),
                r#"env > "$1.tmp" && mv "$1.tmp" "$1""#.into(),
                "pane".into(),
                dump.to_string_lossy().into_owned(),
            ]),
            local_cwd: None,
            cwd: None,
            title: None,
            keep_open: true,
            focus: false,
            workspace: None,
            size: None,
            target: None,
            split_ratio: None,
            direction: None,
        })
    }
}

/// Open a pane through direct session control and read back its environment.
#[cfg(unix)]
fn new_pane_environment(
    session: &str,
    caller: Option<rozi::session::protocol::PaneRef>,
    dump: &std::path::Path,
) -> std::collections::HashMap<String, String> {
    use std::time::{Duration, Instant};

    let deadline = Instant::now() + common::io_timeout();
    let spawned = run_session_control(session, dump_environment_request(caller, dump)).unwrap();
    assert!(spawned.ok, "{spawned:?}");
    while !dump.exists() {
        assert!(
            Instant::now() < deadline,
            "pane did not report its environment"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    std::fs::read_to_string(dump)
        .unwrap()
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect()
}

/// `--here` from a remote pane reaches the server directly, so the new pane has no client to take a
/// connection from. It is that pane's child, and a program in it must see the same SSH context its
/// parent saw. Only that one value carries over, and only from a caller the server has verified.
#[cfg(unix)]
#[test]
fn a_verified_caller_passes_on_its_ssh_connection_and_nothing_else() {
    use rozi::platform::command::{ShellEnv, resolve_launch_argv};
    use rozi::session::protocol::{ClientMessage, Frame, PaneRef, ServerMessage, WirePalette};
    use tui_lipan::TerminalColorPalette;

    const CONNECTION: &str = "192.0.2.1 5000 192.0.2.2 22";
    rozi::test_support::isolate_user_dirs();
    let files = tempfile::tempdir().unwrap();
    let server = spawn_listener(ServerSettings::default());
    let (mut client, _) = common::attach_client(server.endpoint(), server.session(), "ssh client");
    let (shell, command_shell) = resolve_launch_argv(
        None,
        None,
        &ShellEnv::from_process(),
        rozi::platform::command::LoginShell::Never,
    );
    client.write_control(&ClientMessage::SpawnPane {
        placement: Some(common::spawn_placement(0, &[(7, 1)])),
        local: false,
        pane_id: 7,
        generation: 1,
        launch: None,
        cwd: None,
        cols: 80,
        rows: 24,
        keep_open: false,
        env: vec![
            ("SSH_CONNECTION".to_string(), CONNECTION.to_string()),
            ("SSH_CLIENT".to_string(), "192.0.2.1 5000 22".to_string()),
            ("CALLER_ONLY".to_string(), "1".to_string()),
        ],
        title: None,
        palette: WirePalette::from(TerminalColorPalette::default()),
        shell,
        command_shell,
        cell_width: 0,
        cell_height: 0,
        spawn_env: None,
        agent_resume: None,
    });
    common::read_until(&mut client, |frame| {
        matches!(
            frame,
            Frame::Control(ServerMessage::SpawnResult { ok: true, .. })
        )
    });
    // Direct session control needs layout control to be free.
    client.write_control(&ClientMessage::Detach);
    drop(client);
    let deadline = std::time::Instant::now() + common::io_timeout();
    let pane_count = |session: &str| {
        run_session_control(session, request(ControlCommand::ListPanes))
            .unwrap()
            .data
            .unwrap()
            .as_array()
            .unwrap()
            .len()
    };
    let probe = files.path().join("free");
    while !run_session_control(server.session(), dump_environment_request(None, &probe))
        .unwrap()
        .ok
    {
        assert!(std::time::Instant::now() < deadline, "layout stayed held");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    let panes = run_session_control(server.session(), request(ControlCommand::ListPanes))
        .unwrap()
        .data
        .unwrap();
    let caller: PaneRef = panes
        .as_array()
        .unwrap()
        .iter()
        .find(|pane| pane["reference"]["pane_id"] == 7)
        .map(|pane| serde_json::from_value(pane["reference"].clone()).unwrap())
        .expect("the caller pane survives the detach");

    let child = new_pane_environment(
        server.session(),
        Some(caller.clone()),
        &files.path().join("child"),
    );
    assert_eq!(
        child.get("SSH_CONNECTION").map(String::as_str),
        Some(CONNECTION)
    );
    for key in ["SSH_CLIENT", "CALLER_ONLY"] {
        assert!(!child.contains_key(key), "{key} came from the caller");
    }

    let unrelated = new_pane_environment(server.session(), None, &files.path().join("unrelated"));
    for key in ["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY"] {
        assert!(!unrelated.contains_key(key), "no caller, yet {key} is set");
    }

    let before = pane_count(server.session());
    let stale_dump = files.path().join("stale");
    let refused = run_session_control(
        server.session(),
        dump_environment_request(
            Some(PaneRef {
                generation: caller.generation + 1,
                ..caller
            }),
            &stale_dump,
        ),
    )
    .unwrap();
    assert!(
        !refused.ok,
        "a replaced caller must be refused: {refused:?}"
    );
    assert_eq!(pane_count(server.session()), before);
    assert!(!stale_dump.exists());
}

/// Discoverable control endpoints accept liveness connections as well as context probes.
struct DiscoveryUi {
    endpoint: rozi::platform::ipc::IpcEndpoint,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    mutations: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl DiscoveryUi {
    fn new(caller: &rozi::session::protocol::PaneRef, displayed: bool, id: u32) -> Self {
        Self::with_control(caller, displayed, false, id)
    }

    fn with_control(
        caller: &rozi::session::protocol::PaneRef,
        displayed: bool,
        controls_layout: bool,
        id: u32,
    ) -> Self {
        use std::io::{BufRead, BufReader, Write};
        use std::sync::{
            Arc,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        };
        let endpoint = rozi::platform::ipc::EndpointRegistry::control_endpoint(
            &rozi::control::runtime_dir().unwrap(),
            id,
        );
        let listener = endpoint.bind().unwrap().into_listener();
        let stop = Arc::new(AtomicBool::new(false));
        let mutations = Arc::new(AtomicUsize::new(0));
        let worker_stop = stop.clone();
        let worker_mutations = mutations.clone();
        let caller = caller.clone();
        let thread = std::thread::spawn(move || {
            while !worker_stop.load(Ordering::SeqCst) {
                let mut stream = listener.accept().unwrap();
                if worker_stop.load(Ordering::SeqCst) {
                    break;
                }
                // `is_live` connects and drops. macOS refuses a receive timeout on that
                // already-closed socket (`EINVAL`) and the worker used to die, so later
                // probes never saw a UI. A closed probe is not a request.
                let _ = stream.set_read_timeout(Some(common::io_timeout()));
                let _ = stream.set_write_timeout(Some(common::io_timeout()));
                let Ok(cloned) = stream.try_clone() else {
                    continue;
                };
                let mut line = String::new();
                if BufReader::new(cloned).read_line(&mut line).unwrap_or(0) == 0 {
                    continue;
                }
                let request: ControlRequest = serde_json::from_str(&line).unwrap();
                let response = if request.command == ControlCommand::Context {
                    serde_json::json!({"ok":true,"data":{
                        "displayed_session": if displayed {caller.session_instance.as_str()} else {"another-session"},
                        "held_sessions":[caller.session_instance],
                        "controls_layout": controls_layout
                    }})
                } else {
                    assert!(displayed, "an unrelated UI must never receive a mutation");
                    // `--here` proves the caller; a plain command names only its session.
                    if let Some(context) = request.caller_context.as_deref() {
                        assert_eq!(context, &caller);
                    }
                    assert_eq!(
                        request.source_session.as_ref(),
                        Some(&caller.session_instance)
                    );
                    assert!(matches!(
                        request.command,
                        ControlCommand::NewPane { .. }
                            | ControlCommand::PaneReveal { .. }
                            | ControlCommand::Focus { .. }
                    ));
                    worker_mutations.fetch_add(1, Ordering::SeqCst);
                    match request.command {
                        ControlCommand::PaneReveal { .. } => {
                            serde_json::json!({"ok":true,"data":{"changed":false,"workspace":1}})
                        }
                        ControlCommand::Focus { .. } => serde_json::json!({"ok":true}),
                        _ => serde_json::json!({"ok":true,"data":{"id":999}}),
                    }
                };
                writeln!(stream, "{response}").unwrap();
            }
        });
        Self {
            endpoint,
            stop,
            mutations,
            thread: Some(thread),
        }
    }

    fn mutations(&self) -> usize {
        self.mutations.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl Drop for DiscoveryUi {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = self.endpoint.connect();
        self.thread.take().unwrap().join().unwrap();
        self.endpoint.remove_stale();
    }
}

#[test]
fn here_discovers_a_unique_displayed_session_among_multiple_uis() {
    rozi::test_support::isolate_user_dirs();
    let _discovery = DISCOVERY_UIS.lock().unwrap();
    let server = spawn_listener(ServerSettings::default());
    data(
        cli()
            .args(["--session", server.session(), "split"])
            .output()
            .unwrap(),
    );
    let panes = run_session_control(server.session(), request(ControlCommand::ListPanes))
        .unwrap()
        .data
        .unwrap();
    let caller: rozi::session::protocol::PaneRef =
        serde_json::from_value(panes[0]["reference"].clone()).unwrap();
    let _controller = common::attach_client(server.endpoint(), server.session(), "controller");
    let matching = DiscoveryUi::new(&caller, true, 1000000001);
    let unrelated = DiscoveryUi::new(&caller, false, 1000000002);
    let ask = || {
        let mut command = cli();
        command
            .env("ROZI_PANE", caller.pane_id.to_string())
            .env("ROZI_SESSION_INSTANCE", caller.session_instance.as_str())
            .args(["--here", "split"]);
        command
    };
    for socket in [
        None,
        Some("dead-ui.sock".as_ref()),
        Some(unrelated.endpoint.path()),
    ] {
        let mut command = ask();
        if let Some(path) = socket {
            command.env("ROZI_SOCKET", path);
        }
        assert_eq!(data(command.output().unwrap())["id"], 999);
    }
    assert_eq!(matching.mutations(), 3);
    assert_eq!(unrelated.mutations(), 0);
    // `pane reveal` and `focus` also reach the unique matching UI when no ROZI_SOCKET is set.
    let target = caller.pane_id.to_string();
    for args in [
        vec!["--here", "pane", "reveal", "--target", target.as_str()],
        vec!["--here", "focus", target.as_str()],
    ] {
        let output = cli()
            .env("ROZI_PANE", caller.pane_id.to_string())
            .env("ROZI_SESSION_INSTANCE", caller.session_instance.as_str())
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }
    assert_eq!(matching.mutations(), 5);
    assert_eq!(unrelated.mutations(), 0);
    // No inherited preference and two matching UIs is ambiguous. Neither may get a mutation.
    let duplicate = DiscoveryUi::new(&caller, true, 1000000003);
    let ambiguous = ask().output().unwrap();
    assert!(!ambiguous.status.success());
    let reply: serde_json::Value = serde_json::from_slice(&ambiguous.stdout).unwrap();
    assert_eq!(reply["code"], "unsupported");
    assert!(reply["error"].as_str().unwrap().contains("no usable UI"));
    for args in [
        vec!["--here", "pane", "reveal", "--target", target.as_str()],
        vec!["--here", "focus", target.as_str()],
    ] {
        let output = cli()
            .env("ROZI_PANE", caller.pane_id.to_string())
            .env("ROZI_SESSION_INSTANCE", caller.session_instance.as_str())
            .args(args)
            .output()
            .unwrap();
        assert!(!output.status.success());
        let reply: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(reply["code"], "unsupported", "{reply}");
    }
    assert_eq!(matching.mutations(), 5);
    assert_eq!(duplicate.mutations(), 0);
    // An inherited UI that still matches remains the preferred attachment.
    assert_eq!(
        data(
            ask()
                .env("ROZI_SOCKET", matching.endpoint.path())
                .output()
                .unwrap()
        )["id"],
        999
    );
    assert_eq!(matching.mutations(), 6);
    assert_eq!(duplicate.mutations(), 0);

    let controller = DiscoveryUi::with_control(&caller, true, true, 1000000004);
    for socket in [None, Some(matching.endpoint.path())] {
        let mut command = ask();
        if let Some(path) = socket {
            command.env("ROZI_SOCKET", path);
        }
        assert_eq!(data(command.output().unwrap())["id"], 999);
    }
    assert_eq!(controller.mutations(), 2);
    assert_eq!(matching.mutations(), 6, "a split must reach the controller");
    assert_eq!(duplicate.mutations(), 0);
}

/// A plain pane command, with no `--here`, goes where `ROZI_SOCKET` points, and that UI is not
/// always there: a pane a server restored or restarted with no UI attached has no `ROZI_SOCKET`,
/// and the UI that opened a pane may have quit while another took the session over. Either way the
/// UI showing the pane's session is the one meant, however many other UIs are running.
#[test]
fn a_pane_command_reaches_the_ui_showing_its_session_when_its_own_ui_is_missing() {
    rozi::test_support::isolate_user_dirs();
    let _discovery = DISCOVERY_UIS.lock().unwrap();
    let server = spawn_listener(ServerSettings::default());
    data(
        cli()
            .args(["--session", server.session(), "split"])
            .output()
            .unwrap(),
    );
    let panes = run_session_control(server.session(), request(ControlCommand::ListPanes))
        .unwrap()
        .data
        .unwrap();
    let caller: rozi::session::protocol::PaneRef =
        serde_json::from_value(panes[0]["reference"].clone()).unwrap();
    let matching = DiscoveryUi::new(&caller, true, 1000000011);
    let unrelated = DiscoveryUi::new(&caller, false, 1000000012);
    let ask = || {
        let mut command = cli();
        command
            .env("ROZI_PANE", caller.pane_id.to_string())
            .env("ROZI_SESSION_INSTANCE", caller.session_instance.as_str())
            .arg("split");
        command
    };
    let dead = rozi::control::runtime_dir()
        .unwrap()
        .join("control-1000000019.sock");
    for socket in [None, Some(dead.as_path())] {
        let mut command = ask();
        if let Some(path) = socket {
            command.env("ROZI_SOCKET", path);
        }
        assert_eq!(data(command.output().unwrap())["id"], 999, "{socket:?}");
    }
    assert_eq!(matching.mutations(), 2);
    assert_eq!(unrelated.mutations(), 0);
    // Two UIs showing the session and nothing to choose between them stays an error.
    let duplicate = DiscoveryUi::new(&caller, true, 1000000013);
    let ambiguous = ask().output().unwrap();
    assert!(!ambiguous.status.success());
    assert!(
        String::from_utf8_lossy(&ambiguous.stderr).contains("multiple live rozi sockets"),
        "{}",
        String::from_utf8_lossy(&ambiguous.stderr)
    );
    assert_eq!(matching.mutations(), 2);
    assert_eq!(duplicate.mutations(), 0);
}

#[test]
fn here_explains_authority_held_by_an_attachment_without_a_local_ui() {
    use rozi::session::protocol::{ClientMessage, Frame, ServerMessage};
    rozi::test_support::isolate_user_dirs();
    let _discovery = DISCOVERY_UIS.lock().unwrap();
    let server = spawn_listener(ServerSettings::default());
    data(
        cli()
            .args(["--session", server.session(), "split"])
            .output()
            .unwrap(),
    );
    let panes = run_session_control(server.session(), request(ControlCommand::ListPanes))
        .unwrap()
        .data
        .unwrap();
    let caller: rozi::session::protocol::PaneRef =
        serde_json::from_value(panes[0]["reference"].clone()).unwrap();
    // Model the session side of an SSH attachment: an attached controller, no shared filesystem,
    // and no control endpoint on the session host. No socket forwarding or authority delegation.
    let mut controller = common::TestConnection::connect(server.endpoint());
    let mut attach = common::attach_message(server.session(), "UI on another host");
    if let ClientMessage::Attach {
        shares_filesystem, ..
    } = &mut attach
    {
        *shares_filesystem = false;
    }
    controller.write_control(&attach);
    common::read_until(&mut controller, |frame| {
        matches!(frame, Frame::Control(ServerMessage::Attached { .. }))
    });
    let ask = || {
        let mut command = cli();
        command
            .env("ROZI_PANE", caller.pane_id.to_string())
            .env("ROZI_SESSION_INSTANCE", caller.session_instance.as_str());
        command
    };
    let assert_refusal = |output: Output, recovery: &str| {
        assert!(!output.status.success());
        let reply: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(reply["code"], "unsupported", "{reply}");
        let error = reply["error"].as_str().unwrap();
        assert!(
            error.contains("could not hand the request to the UI"),
            "{error}"
        );
        assert!(error.contains(recovery), "{error}");
    };
    assert_refusal(
        ask().args(["--here", "split"]).output().unwrap(),
        "detach the controlling UI",
    );
    let named = cli()
        .args(["--session", server.session(), "split"])
        .output()
        .unwrap();
    let named: serde_json::Value = serde_json::from_slice(&named.stdout).unwrap();
    assert_eq!(
        named["code"], "not-controller",
        "ordinary named-session errors retain their meaning"
    );
    controller.write_control(&ClientMessage::SetInputLock { locked: true });
    common::read_until(&mut controller, |frame| {
        matches!(
            frame,
            Frame::Control(ServerMessage::ClientsChanged {
                input_locked: true,
                ..
            })
        )
    });
    assert_refusal(
        ask()
            .args(["--here", "send-text", "must not arrive"])
            .output()
            .unwrap(),
        "unlock input",
    );
    let target = caller.pane_id.to_string();
    for args in [
        vec!["--here", "pane", "reveal", "--target", target.as_str()],
        vec!["--here", "focus", target.as_str()],
    ] {
        let output = ask().args(args).output().unwrap();
        assert!(!output.status.success());
        let reply: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(reply["code"], "unsupported", "{reply}");
        assert!(
            reply["error"]
                .as_str()
                .unwrap()
                .contains("no unique rozi window on this host"),
            "{reply}"
        );
    }
    let capture = data(ask().args(["--here", "capture-pane"]).output().unwrap());
    assert_eq!(capture["id"], caller.pane_id);
    assert_eq!(
        data(ask().args(["--here", "list-panes"]).output().unwrap())
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

/// A pane no UI serves - a guest's, a restored or headless one - publishes to its own session:
/// `rozi publish` finds it by `ROZI_SESSION_INSTANCE`, its rows reach the session, an attached
/// client's activation reaches the publisher, and closing the stream withdraws them.
#[cfg(unix)]
#[test]
fn a_pane_with_no_ui_publishes_to_its_session_and_hears_activations() {
    use std::io::{BufRead, Write};
    use std::time::{Duration, Instant};

    use rozi::session::protocol::{
        Capabilities, ClientMessage, Frame, MIN_SUPPORTED_PROTOCOL, PROTOCOL_VERSION, RowKey,
        ServerMessage,
    };

    let _discovery = DISCOVERY_UIS.lock().unwrap();
    rozi::test_support::isolate_user_dirs();
    let server = spawn_listener(ServerSettings::default());
    let spawned = data(
        cli()
            .args([
                "--session",
                server.session(),
                "split",
                "--argv",
                "sleep",
                "60",
            ])
            .output()
            .unwrap(),
    );
    let pane = spawned["id"].as_u64().unwrap();
    let pane_info = |server: &crate::common::ListenerGuard| {
        let panes = run_session_control(server.session(), request(ControlCommand::ListPanes))
            .unwrap()
            .data
            .unwrap();
        panes
            .as_array()
            .unwrap()
            .iter()
            .find(|info| info["id"].as_u64() == Some(pane))
            .cloned()
            .unwrap()
    };
    let reference = pane_info(&server)["reference"].clone();
    let instance = reference["session_instance"].as_str().unwrap().to_string();
    let generation = reference["generation"].as_u64().unwrap();

    // A UI named with `--socket` is the only endpoint: one that does not answer is an error, never
    // a reason to publish somewhere else.
    let named = cli()
        .env("ROZI_PANE", pane.to_string())
        .env("ROZI_SESSION_INSTANCE", &instance)
        .args(["--socket", "/nonexistent/rozi.sock", "publish"])
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert_eq!(named.status.code(), Some(2), "{named:?}");

    // The UI the pane inherited is gone, as it is for a restored pane: the session takes over.
    let mut publisher = cli()
        .env("ROZI_PANE", pane.to_string())
        .env("ROZI_SESSION_INSTANCE", &instance)
        .env("ROZI_SOCKET", "/nonexistent/rozi.sock")
        .args(["publish", "--kind", "agent", "--name", "jobs"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit())
        .spawn()
        .unwrap();
    let mut rows_in = publisher.stdin.take().unwrap();
    writeln!(
        rows_in,
        r#"{{"rows":[{{"id":"job-1","title":"Build","status":"working","active":false}}]}}"#
    )
    .unwrap();
    let listed = |server: &crate::common::ListenerGuard| {
        run_session_control(server.session(), request(ControlCommand::AgentsList))
            .unwrap()
            .data
            .unwrap()
            .to_string()
            .contains("job-1")
    };
    let deadline = Instant::now() + common::io_timeout();
    while !listed(&server) {
        assert!(
            Instant::now() < deadline,
            "the publisher's rows never reached the session"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    let mut client = common::TestConnection::connect(server.endpoint());
    client.write_control(&ClientMessage::Attach {
        capabilities: Some(Capabilities::current()),
        session: server.session().to_string(),
        protocol_version: PROTOCOL_VERSION,
        min_protocol_version: MIN_SUPPORTED_PROTOCOL,
        label: "activator".into(),
        read_only: false,
        shares_filesystem: true,
        expected_server_nonce: None,
        handoff_token: None,
        window: None,
    });
    common::read_until(&mut client, |frame| {
        matches!(frame, Frame::Control(ServerMessage::Attached { .. }))
    });
    client.write_control(&ClientMessage::ActivatePublishedRow {
        pane_id: pane as u32,
        generation,
        row: RowKey::new("0/publish:jobs", "job-1"),
    });
    let mut activations = std::io::BufReader::new(publisher.stdout.take().unwrap());
    let mut line = String::new();
    activations.read_line(&mut line).unwrap();
    assert_eq!(line.trim(), r#"{"activate":"job-1"}"#);

    // The publisher goes away; its rows go with it.
    drop(rows_in);
    assert!(publisher.wait().unwrap().success());
    let deadline = Instant::now() + common::io_timeout();
    while listed(&server) {
        client.drain_available();
        assert!(
            Instant::now() < deadline,
            "the publisher's rows outlived it"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A controller on another host gets a pane's layout writes from the session server, and the
/// caller gets its answer, through `--here` and `--session`. Models the session side of an SSH
/// attachment: a controller that negotiated the relay, no shared filesystem, and no control
/// endpoint on the session host.
#[test]
fn a_controller_on_another_host_answers_a_panes_layout_writes() {
    use rozi::control::ControlResponse;
    use rozi::session::protocol::{Capabilities, ClientMessage, Frame, ServerMessage};

    rozi::test_support::isolate_user_dirs();
    let _discovery = DISCOVERY_UIS.lock().unwrap();
    let server = spawn_listener(ServerSettings::default());
    data(
        cli()
            .args(["--session", server.session(), "split"])
            .output()
            .unwrap(),
    );
    let panes = run_session_control(server.session(), request(ControlCommand::ListPanes))
        .unwrap()
        .data
        .unwrap();
    let caller: rozi::session::protocol::PaneRef =
        serde_json::from_value(panes[0]["reference"].clone()).unwrap();
    let cwd = std::env::current_dir().unwrap();
    let mut controller = common::TestConnection::connect(server.endpoint());
    let mut attach = common::attach_message(server.session(), "UI on another host");
    if let ClientMessage::Attach {
        shares_filesystem,
        capabilities,
        ..
    } = &mut attach
    {
        *shares_filesystem = false;
        *capabilities = Some(Capabilities::current());
    }
    controller.write_control(&attach);
    common::read_until(&mut controller, |frame| {
        matches!(frame, Frame::Control(ServerMessage::Attached { .. }))
    });
    let ask = |args: &[&str]| {
        let mut command = cli();
        command.current_dir(&cwd);
        command
            .env("ROZI_PANE", caller.pane_id.to_string())
            .env("ROZI_SESSION_INSTANCE", caller.session_instance.as_str())
            .args(args);
        std::thread::spawn(move || command.output().unwrap())
    };
    for args in [
        &["--here", "split", "--argv", "true"][..],
        &["--session", server.session(), "split", "--argv", "true"][..],
    ] {
        let running = ask(args);
        let mut relayed = None;
        common::read_until(&mut controller, |frame| {
            if let Frame::Control(ServerMessage::RelayedControl { relay_id, request }) = frame {
                relayed = Some((*relay_id, request.clone()));
                true
            } else {
                false
            }
        });
        let (relay_id, request) = relayed.unwrap();
        let ControlCommand::NewPane {
            argv,
            cwd: asked_in,
            local_cwd,
            ..
        } = &request.command
        else {
            panic!("expected the split, got {request:?}");
        };
        assert_eq!(argv.as_deref(), Some(&["true".to_string()][..]));
        assert_eq!(local_cwd, &None);
        assert_eq!(
            asked_in.as_deref().map(std::path::Path::new),
            Some(cwd.as_path()),
            "the directory on the session's host"
        );
        let here = args[0] == "--here";
        assert_eq!(
            request.caller_context.map(|verified| verified.pane_id),
            here.then_some(caller.pane_id),
            "only --here names and verifies the calling pane"
        );
        controller.write_control(&ClientMessage::RelayedControlResult {
            relay_id,
            response: ControlResponse::ok(
                serde_json::json!({"id": 9, "accepted": true, "pty_ready": true}),
            ),
        });
        let answer = data(running.join().unwrap());
        assert_eq!(answer["id"], 9, "{answer}");
    }
}
