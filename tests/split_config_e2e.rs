//! Panes the actual CLI opens on a session server, as the server's and its own config say.
mod common;

use rozi::control::{ControlCommand, ControlRequest};
use rozi::platform::paths::PlatformEnv;
use rozi::session::headless::run_session_control;
use rozi::session::server::ServerSettings;

/// The CLI in `dir`, seeing the same private directories as the server in this process.
fn cli(dir: &std::path::Path) -> std::process::Command {
    let env = PlatformEnv::from_process();
    let mut cli = std::process::Command::new(env!("CARGO_BIN_EXE_rozi"));
    cli.current_dir(dir)
        .env("ROZI_CONFIG", dir.join("ambient.toml"))
        .env("XDG_CONFIG_HOME", env.xdg_config_home.as_ref().unwrap())
        .env("XDG_STATE_HOME", env.xdg_state_home.as_ref().unwrap())
        .env("XDG_CACHE_HOME", env.xdg_cache_home.as_ref().unwrap())
        .env("XDG_DATA_HOME", env.xdg_data_home.as_ref().unwrap())
        .env("XDG_RUNTIME_DIR", env.xdg_runtime_dir.as_ref().unwrap())
        .env("APPDATA", env.appdata.as_ref().unwrap())
        .env("LOCALAPPDATA", env.local_appdata.as_ref().unwrap())
        .env_remove("ROZI_SOCKET")
        .env_remove("ROZI_PANE")
        .env_remove("ROZI_SESSION_INSTANCE")
        .env_remove("ROZI_EXTENSION")
        .env_remove("ROZI_EXTENSION_CREDENTIAL");
    common::isolate_shell_env(&mut cli, env.home.as_ref().unwrap());
    cli
}

/// Pane `id` as the session server lists it.
fn listed_pane(session: &str, id: &serde_json::Value) -> serde_json::Value {
    let response = run_session_control(
        session,
        ControlRequest {
            command: ControlCommand::ListPanes,
            source_pane: None,
            source_session: None,
            extension: None,
            caller_context: None,
            credential: None,
        },
    )
    .unwrap();
    assert!(response.ok, "{response:?}");
    let panes = response.data.unwrap();
    panes
        .as_array()
        .unwrap()
        .iter()
        .find(|pane| &pane["id"] == id)
        .unwrap()
        .clone()
}

/// The session's host decides what can start, from its config as it is now, and `launch` opens it
/// in the caller's directory as `split` would.
#[test]
fn agents_launch_opens_what_the_servers_config_offers() {
    rozi::test_support::isolate_user_dirs();
    let root = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    std::fs::write(root.join("ambient.toml"), "cwd = \".\"\n").unwrap();
    let server = common::spawn_listener(ServerSettings::default());
    let _config = rozi::test_support::lock_config_file();
    let config = rozi::config::config_path();
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(
        &config,
        "[agent_launch]\nagents = [\"claude\"]\n\
         custom = [{ label = \"Review\", command = \"echo reviewing\" }]\n",
    )
    .unwrap();

    let run = |args: &[&str]| {
        let output = cli(&root)
            .args(["--session", server.session(), "agents"])
            .args(args)
            .output()
            .unwrap();
        let reply: serde_json::Value =
            serde_json::from_slice(&output.stdout).unwrap_or_else(|_| panic!("{output:?}"));
        (output.status.success(), reply)
    };
    let (ok, listed) = run(&["available"]);
    assert!(ok, "{listed}");
    let agents = listed["data"]["agents"].as_array().unwrap();
    assert_eq!(agents.last().unwrap()["id"], "custom:Review");

    let (ok, opened) = run(&["launch", "custom:Review", "--keep-open"]);
    assert!(ok, "{opened}");
    let pane = listed_pane(server.session(), &opened["data"]["id"]);
    assert_eq!(pane["command"], "echo reviewing");
    assert_eq!(
        std::fs::canonicalize(pane["cwd"].as_str().unwrap()).unwrap(),
        root
    );

    let (ok, refused) = run(&["launch", "codex"]);
    assert!(!ok, "{refused}");
    let error = refused["error"].as_str().unwrap();
    assert!(error.contains("`custom:Review`"), "{error}");

    // Change the model after discovery. A detached launch must read the new arguments from the
    // session host and preserve each one literally. The stand-in prints its argv and stays open.
    #[cfg(unix)]
    {
        let save_model = |model: &str| {
            let text = format!(
                r#"
                [[agents]]
                id = "probe"
                match = {{ names = ["rozi-probe"] }}
                launch = ["sh"]

                [agent_launch]
                agents = ["probe"]
                args.probe = ["-c", 'printf "<%s>" "$@"; read answer', "probe", "--model", "{model}", "$HOME path"]
                "#
            );
            std::fs::write(&config, text).unwrap();
        };
        save_model("first");
        let (ok, listed) = run(&["available", "--format", "json"]);
        assert!(ok, "{listed}");
        let probe = &listed["data"]["agents"][0];
        assert_eq!(probe["id"], "probe");
        let argv = probe["argv"].as_array().unwrap();
        assert_eq!(&argv[4..], ["--model", "first", "$HOME path"]);

        save_model("second");
        let (ok, opened) = run(&["launch", "probe"]);
        assert!(ok, "{opened}");
        let captured = cli(&root)
            .args([
                "--session",
                server.session(),
                "capture-pane",
                "--target",
                &opened["data"]["id"].to_string(),
                "--wait-for",
                "<--model><second><$HOME path>",
                "--timeout",
                &format!("{}s", common::io_timeout().as_secs()),
            ])
            .output()
            .unwrap();
        assert!(captured.status.success(), "{captured:?}");
    }
    std::fs::remove_file(config).unwrap();
}

#[test]
fn split_uses_explicit_config_before_cwd_fallback_and_preserves_cwd_override() {
    rozi::test_support::isolate_user_dirs();
    let root = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    let configured = root.join("configured directory");
    let explicit = root.join("explicit directory");
    std::fs::create_dir(&configured).unwrap();
    std::fs::create_dir(&explicit).unwrap();
    std::fs::write(
        root.join("custom.toml"),
        format!(
            "cwd = {}\n",
            toml::Value::String(configured.to_string_lossy().into_owned())
        ),
    )
    .unwrap();
    std::fs::write(root.join("ambient.toml"), "cwd = \".\"\n").unwrap();
    let server = common::spawn_listener(ServerSettings::default());

    for override_cwd in [false, true] {
        let mut cli = cli(&root);
        cli.args([
            "--config",
            "custom.toml",
            "--session",
            server.session(),
            "split",
        ]);
        if override_cwd {
            cli.args(["--cwd", "explicit directory"]);
        }
        let output = cli.output().unwrap();
        assert!(
            output.status.success(),
            "stdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let spawned: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(spawned["data"]["pty_ready"], true);
        let pane = listed_pane(server.session(), &spawned["data"]["id"]);
        let expected = if override_cwd { &explicit } else { &configured };
        // Windows may report a DOS path while canonicalize returns its verbatim form.
        // Compare the resolved directories rather than their display spelling.
        assert_eq!(
            std::fs::canonicalize(pane["cwd"].as_str().unwrap()).unwrap(),
            expected.canonicalize().unwrap()
        );
    }
}
