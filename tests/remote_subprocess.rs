//! Fake SSH boundary tests in isolated child processes, without global PATH mutation.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::process::Command;

#[test]
fn noisy_ssh_completes_the_remote_protocol() {
    run_case("noisy");
}

#[test]
fn successful_remote_restart_relays_recovery_warnings_to_the_cli() {
    run_case("restart_warning");
}

fn run_case(case: &str) {
    let root = tempfile::tempdir().unwrap();
    let ssh = root.path().join("ssh");
    std::fs::write(
        &ssh,
        r#"#!/bin/sh
while [ "$#" -gt 0 ] && [ "$1" != -- ]; do shift; done
shift
shift
case "$ROZI_SSH_CASE:$*" in
  "restart_warning:"*"'sessions' 'restart'"*)
    printf 'rozi: History for pane 2 (editor) could not be read; restoring it with empty history.\n' >&2
    exit 0 ;;
  *"--remote-serve"*)
    # More than the collector cap and a normal pipe buffer. Broken stderr must fail SSH.
    head -c 262144 /dev/zero >&2 || exit 91 ;;
esac
exec /bin/sh -c "$*"
"#,
    )
    .unwrap();
    std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o700)).unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "remote_subprocess_child", "--nocapture"])
        .env("ROZI_SSH_CASE", case)
        .env("ROZI_TEST_BINARY", env!("CARGO_BIN_EXE_rozi"))
        .env(
            "ROZI_TEST_SESSION",
            format!("ssh-fixture-{}", std::process::id()),
        )
        .env("PATH", format!("{}:/usr/bin:/bin", root.path().display()))
        .env("HOME", root.path())
        .env("XDG_CONFIG_HOME", root.path().join("config"))
        .env("XDG_STATE_HOME", root.path().join("state"))
        .env("XDG_CACHE_HOME", root.path().join("cache"))
        .env("XDG_DATA_HOME", root.path().join("data"))
        .env("XDG_RUNTIME_DIR", root.path())
        .env_remove("ROZI_CONFIG")
        .env_remove("ROZI_REMOTE_BINARY")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{case}: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    if case == "restart_warning" {
        assert!(
            output.stderr.is_empty(),
            "the transport must leave presentation to its caller: {output:?}"
        );
    }
}

#[test]
fn remote_subprocess_child() {
    let Ok(case) = std::env::var("ROZI_SSH_CASE") else {
        return;
    };
    use rozi::config::{RemoteConfig, RemoteHostConfig};
    use rozi::session::remote::{connect_remote, parse_remote_target};
    let config = RemoteConfig {
        connection_timeout_secs: if case == "noisy" { 10 } else { 1 },
        hosts: [(
            "fixture".into(),
            RemoteHostConfig {
                binary_path: Some(env!("CARGO_BIN_EXE_rozi").into()),
                ..RemoteHostConfig::default()
            },
        )]
        .into(),
        ..RemoteConfig::default().unattended()
    };
    let target = parse_remote_target("fixture").unwrap();
    let session = std::env::var("ROZI_TEST_SESSION").unwrap();
    if case == "restart_warning" {
        let expected = b"rozi: History for pane 2 (editor) could not be read; restoring it with empty history.\n";
        let stderr =
            rozi::session::remote::restart_remote_session(&target, &session, true, &config)
                .unwrap();
        assert_eq!(stderr, expected, "the transport retains successful stderr");
        let path =
            std::path::PathBuf::from(std::env::var_os("HOME").unwrap()).join("remote-config.toml");
        std::fs::write(
            &path,
            format!(
                "[remote.hosts.fixture]\nbinary_path = {:?}\n",
                env!("CARGO_BIN_EXE_rozi")
            ),
        )
        .unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_rozi"))
            .args(["sessions", "restart", &session, "--remote", "fixture"])
            .env("ROZI_CONFIG", path)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        assert_eq!(
            output.stderr, expected,
            "the invoking CLI prints the remote warning"
        );
        return;
    }
    let result = connect_remote(&target, &session, &config).and_then(|(connection, preamble)| {
        preamble.validate_for_client().unwrap();
        assert!(preamble.server_started);
        let (tx, _rx) = std::sync::mpsc::channel();
        let (client, attached) =
            rozi::session::client::SessionClient::from_stream_attached_with_proof(
                connection,
                session.clone(),
                tx,
                false,
                rozi::session::protocol::AttachProof::server_nonce(preamble.server_nonce),
            )?;
        assert!(matches!(
            attached,
            rozi::session::protocol::ServerMessage::Attached { .. }
        ));
        client.detach();
        Ok(())
    });
    let _ = Command::new(env!("CARGO_BIN_EXE_rozi"))
        .args(["sessions", "kill", &session])
        .output();
    result.unwrap();
}
