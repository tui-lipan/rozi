//! End-to-end `--remote` transport coverage.
//!
//! Every other remote test stops at a seam — parsed targets, framed preambles, the piped transport
//! in isolation. These drive the whole path at two levels:
//!
//! - [`remote_serve_proxies_a_session_over_pipes`] spawns `--remote-serve` directly with piped
//!   stdio, which is exactly what ssh does to it. Covers autostart, the preamble's `server_started`
//!   flag, the piped transport, and a real attach — and runs everywhere.
//! - [`attaches_to_a_real_session_over_ssh_to_localhost`] adds genuine `ssh`, the one piece the
//!   first cannot approximate. Skipped unless key-based ssh to localhost already works
//!   non-interactively. Set `ROZI_REQUIRE_SSH_TEST=1` to require it, as CI does.
//!
//! `binary_path` is pinned to the test binary so the probe short-circuits and **nothing is ever
//! installed on the host**.

mod common;

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use rozi::config::{RemoteConfig, RemoteHostConfig, RemoteInstallPolicy};
use rozi::session::client::SessionClient;
use rozi::session::protocol::ServerMessage;
use rozi::session::remote::forward::{ForwardEvent, ForwardHost, ForwardSpec, start_forward};
use rozi::session::remote::{connect_remote, parse_remote_target};

use common::unique_session_name;

/// Run `child_test` in a bounded subprocess with `ROZI_REMOTE_BINARY` removed so a developer's
/// ambient upload override can never bypass `binary_path` or `RemoteInstallPolicy::Never` and
/// install onto a host during a test run.
fn run_without_remote_binary_override(
    child_test: &str,
    guard_env: &str,
    extra_env: &[(&str, &str)],
) {
    let logs = tempfile::tempdir().expect("create child log dir");
    let stdout_path = logs.path().join("stdout.log");
    let stderr_path = logs.path().join("stderr.log");
    let stdout_file = std::fs::File::create(&stdout_path).expect("create stdout log");
    let stderr_file = std::fs::File::create(&stderr_path).expect("create stderr log");
    let mut command = std::process::Command::new(std::env::current_exe().expect("test binary"));
    command
        .args(["--exact", child_test, "--nocapture"])
        .env(guard_env, "1")
        .env_remove("ROZI_REMOTE_BINARY")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::from(stdout_file))
        .stderr(std::process::Stdio::from(stderr_file));
    for (key, value) in extra_env {
        command.env(key, value);
    }
    let mut child = command
        .spawn()
        .unwrap_or_else(|err| panic!("spawn {child_test}: {err}"));
    let deadline = Instant::now() + Duration::from_secs(60);
    let status = loop {
        if let Some(status) = child
            .try_wait()
            .unwrap_or_else(|err| panic!("poll {child_test}: {err}"))
        {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "{child_test} timed out\nstdout:\n{}\nstderr:\n{}",
                std::fs::read_to_string(&stdout_path).unwrap_or_default(),
                std::fs::read_to_string(&stderr_path).unwrap_or_default(),
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(
        status.success(),
        "{child_test} failed ({status}):\nstdout:\n{}\nstderr:\n{}",
        std::fs::read_to_string(&stdout_path).unwrap_or_default(),
        std::fs::read_to_string(&stderr_path).unwrap_or_default(),
    );
}

/// Isolate local runtime/state directories (including OpenSSH `ControlPath` sockets) unless the
/// opt-in `ROZI_TEST_REMOTE_ALIAS` test is reading a caller-supplied `ROZI_CONFIG`.
fn isolate_unless_real_remote() {
    if std::env::var_os("ROZI_TEST_REMOTE_ALIAS").is_none() {
        rozi::test_support::isolate_user_dirs();
    }
}

/// Whether `ssh localhost` completes without any prompt. Anything else means "not set up here".
fn localhost_ssh_available() -> bool {
    isolate_unless_real_remote();
    let available = rozi::platform::command::program_exists("ssh")
        && std::process::Command::new("ssh")
            .args([
                "-o",
                "BatchMode=yes",
                "-o",
                "ConnectTimeout=5",
                "-o",
                "StrictHostKeyChecking=yes",
                "localhost",
                "--",
                "true",
            ])
            .output()
            .map(|out| out.status.success())
            .unwrap_or(false);
    assert!(
        available || std::env::var("ROZI_REQUIRE_SSH_TEST").as_deref() != Ok("1"),
        "ROZI_REQUIRE_SSH_TEST=1 requires key-based ssh to localhost and a trusted host key"
    );
    available
}

/// Config pinned to this test's binary for SSH port-forward tests that never start a Rozi server.
fn pinned_config() -> RemoteConfig {
    let mut hosts = HashMap::new();
    hosts.insert(
        "localhost".to_string(),
        RemoteHostConfig {
            binary_path: Some(env!("CARGO_BIN_EXE_rozi").to_string()),
            ..RemoteHostConfig::default()
        },
    );
    RemoteConfig {
        hosts,
        // Belt and braces: even if the pin were ignored, this refuses to mutate the host.
        install: RemoteInstallPolicy::Never,
        connection_timeout_secs: 10,
        ..RemoteConfig::default()
    }
}

/// Isolated directories and wrapped `binary_path` for `ssh localhost` so the remote session server
/// runs in a private temp runtime/state/home root rather than appearing in the developer's live
/// Rozi or writing snapshots into their state directory.
///
/// Unix-only because the `binary_path` wrapper is a POSIX shell script; Windows coverage of the
/// `--remote-serve` proxy path runs through [`remote_serve_proxies_a_session_over_pipes`].
#[cfg(unix)]
struct IsolatedLocalhostRemote {
    root: std::path::PathBuf,
    runtime: std::path::PathBuf,
    config_path: std::path::PathBuf,
    wrapper_path: String,
    session: String,
}

#[cfg(unix)]
impl IsolatedLocalhostRemote {
    fn new(session: String) -> Self {
        use std::os::unix::fs::PermissionsExt;

        let root = common::private_temp_dir();
        let runtime = root.join("run");
        let config_dir = root.join("config");
        let home = root.join("home");
        for dir in [&runtime, &config_dir, &home] {
            rozi::platform::fs_security::ensure_private_dir(dir)
                .expect("create isolated localhost remote dir");
        }
        let config_path = config_dir.join("config.toml");
        std::fs::write(
            &config_path,
            format!(
                "{}[session]\nresurrect = false\n",
                common::isolated_shell_config_prefix()
            ),
        )
        .expect("write isolated localhost remote config");

        let quote = |path: &std::path::Path| {
            let text = path.to_str().expect("isolated remote path is utf-8");
            format!("'{}'", text.replace('\'', "'\\''"))
        };
        let wrapper = root.join("rozi-wrap");
        let mut script = String::from("#!/bin/sh\n");
        for (key, value) in [
            ("HOME", home.as_path()),
            ("XDG_CONFIG_HOME", config_dir.as_path()),
            ("XDG_STATE_HOME", root.join("state").as_path()),
            ("XDG_DATA_HOME", root.join("data").as_path()),
            ("XDG_CACHE_HOME", root.join("cache").as_path()),
            ("XDG_RUNTIME_DIR", runtime.as_path()),
            ("ROZI_CONFIG", config_path.as_path()),
        ] {
            script.push_str(&format!("export {key}={}\n", quote(value)));
        }
        script.push_str(
            "export HISTFILE=''\n\
             unset ROZI_RUNTIME_DIR ZDOTDIR ROZI_ORIG_ZDOTDIR ENV BASH_ENV XDG_DATA_DIRS \
             ROZI_PANE ROZI_SESSION ROZI_SESSION_INSTANCE ROZI_SOCKET ROZI_BIN \
             ROZI_EXTENSION ROZI_EXTENSION_ID ROZI_EXTENSION_GENERATION ROZI_AGENT\n",
        );
        script.push_str(&format!(
            "exec {} \"$@\"\n",
            quote(std::path::Path::new(env!("CARGO_BIN_EXE_rozi")))
        ));
        std::fs::write(&wrapper, script).expect("write isolated localhost wrapper");
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o700))
            .expect("chmod isolated localhost wrapper");
        let wrapper_path = wrapper.to_string_lossy().into_owned();

        Self {
            root,
            runtime,
            config_path,
            wrapper_path,
            session,
        }
    }

    fn kill_session(&self) {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_rozi"));
        command
            .args(["sessions", "kill", &self.session])
            .env("XDG_RUNTIME_DIR", &self.runtime)
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("XDG_CACHE_HOME", self.root.join("cache"))
            .env("XDG_DATA_HOME", self.root.join("data"))
            .env("APPDATA", self.root.join("AppData").join("Roaming"))
            .env("LOCALAPPDATA", self.root.join("AppData").join("Local"))
            .env("ROZI_CONFIG", &self.config_path)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        common::isolate_shell_env(&mut command, &self.root.join("home"));
        let Ok(mut child) = command.spawn() else {
            return;
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if child.try_wait().ok().flatten().is_some() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = child.kill();
        let _ = child.wait();
    }
}

#[cfg(unix)]
impl Drop for IsolatedLocalhostRemote {
    fn drop(&mut self) {
        self.kill_session();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[cfg(unix)]
#[test]
fn attaches_to_a_real_session_over_ssh_to_localhost() {
    if !localhost_ssh_available() {
        eprintln!("skipping: key-based ssh to localhost is not available");
        return;
    }

    // Keep session identity and cleanup ownership in the parent so `lab`'s Drop still kills the
    // detached server and removes its temp root even if the child times out and is force-killed.
    let session = unique_session_name();
    let lab = IsolatedLocalhostRemote::new(session.clone());
    run_without_remote_binary_override(
        "attaches_to_a_real_session_over_ssh_to_localhost_child",
        "ROZI_LOCALHOST_ATTACH_CHILD",
        &[
            ("ROZI_TEST_SESSION", &session),
            ("ROZI_TEST_LOCALHOST_WRAPPER", &lab.wrapper_path),
        ],
    );
}

#[cfg(unix)]
#[test]
fn attaches_to_a_real_session_over_ssh_to_localhost_child() {
    use rozi::session::protocol::PROTOCOL_VERSION;

    if std::env::var_os("ROZI_LOCALHOST_ATTACH_CHILD").is_none() {
        return;
    }
    isolate_unless_real_remote();
    assert!(
        std::env::var_os("ROZI_REMOTE_BINARY").is_none(),
        "ROZI_REMOTE_BINARY must stay unset so connect_remote cannot upload onto localhost"
    );

    let session = std::env::var("ROZI_TEST_SESSION").expect("ROZI_TEST_SESSION");
    let wrapper_path =
        std::env::var("ROZI_TEST_LOCALHOST_WRAPPER").expect("ROZI_TEST_LOCALHOST_WRAPPER");
    let target = parse_remote_target("ssh://localhost").expect("parse target");
    let mut hosts = HashMap::new();
    hosts.insert(
        "localhost".to_string(),
        RemoteHostConfig {
            binary_path: Some(wrapper_path),
            ..RemoteHostConfig::default()
        },
    );
    let config = RemoteConfig {
        hosts,
        // Belt and braces: even if the pin were ignored, this refuses to mutate the host.
        install: RemoteInstallPolicy::Never,
        connection_timeout_secs: 10,
        ..RemoteConfig::default()
    };
    let config = &config;

    // First connect: no server for this name yet, so the proxy must autostart one and say so.
    let (stream, preamble) = connect_remote(&target, &session, config)
        .unwrap_or_else(|err| panic!("remote connect failed: {err}"));
    assert!(
        preamble.server_started,
        "proxy must report that it started the server for a brand-new session"
    );
    assert!(
        preamble.server_nonce.is_some(),
        "a newly started server must carry an identity proof"
    );
    assert!(
        preamble.protocol_max == PROTOCOL_VERSION,
        "remote is this same binary, so it must advertise our protocol range"
    );
    assert_eq!(preamble.rozi_version, env!("CARGO_PKG_VERSION"));

    // A real attach over the pipe: the session protocol does not know it is not a local socket.
    let (tx, _rx) = mpsc::channel();
    let (client, attached) = SessionClient::from_stream_attached_with_proof(
        stream,
        session.clone(),
        tx,
        false,
        rozi::session::protocol::AttachProof::server_nonce(preamble.server_nonce),
    )
    .unwrap_or_else(|err| panic!("attach over the ssh pipe failed: {err}"));
    match &attached {
        ServerMessage::Attached {
            session: name,
            effective_protocol,
            ..
        } => {
            assert_eq!(name, &session);
            assert!(
                *effective_protocol == PROTOCOL_VERSION,
                "same-build negotiation must reach this build's version"
            );
        }
        other => panic!("expected Attached, got {other:?}"),
    }
    assert_eq!(
        client.server_pid(),
        None,
        "a piped/remote connection has no meaningful local peer pid, so the forced\n\
         terminate_server fallback stays unreachable for remote sessions"
    );

    // Second connect to the *same* name must find the server already running. This is the flag
    // `create_only` keys off, replacing the local child-pid identity check that cannot work here.
    let (second, second_preamble) =
        connect_remote(&target, &session, config).expect("second remote connect");
    assert!(
        !second_preamble.server_started,
        "an already-running remote session must not report server_started"
    );
    drop(second);

    client.detach();
    drop(client);
    // Give the proxy a moment to tear down before `lab`'s Drop kills the session out from under it.
    std::thread::sleep(Duration::from_millis(200));
}

/// The proxy half of `--remote`, without needing an sshd.
///
/// `ssh <host> -- rozi --remote-serve <NAME>` is just "run this with piped stdio", so spawning
/// `--remote-serve` directly exercises everything rozi owns: autostart, the preamble and its
/// `server_started` flag, the piped transport, and a real attach over pipes. Only ssh itself is
/// absent — which is what [`attaches_to_a_real_session_over_ssh_to_localhost`] covers when a
/// machine has sshd. Unlike that test, this one runs everywhere, and isolated user directories
/// keep the session server and its state inside a private temp dir.
#[test]
fn remote_serve_proxies_a_session_over_pipes() {
    use std::process::{Command, Stdio};

    let session = unique_session_name();
    let root = common::private_temp_dir();
    let runtime_base = root.join("run");
    let contaminated_runtime = root.join("contaminated-runtime");
    let home = root.join("home");
    for dir in [&runtime_base, &contaminated_runtime, &home] {
        rozi::platform::fs_security::ensure_private_dir(dir).expect("create isolated proxy dir");
    }
    let config_path = root.join("config.toml");
    std::fs::write(
        &config_path,
        format!(
            "{}[session]\nresurrect = false\n",
            common::isolated_shell_config_prefix()
        ),
    )
    .expect("write isolated proxy config");

    let apply_env = |command: &mut Command| {
        // Deliberately seed `ROZI_RUNTIME_DIR` first so this verifies `isolate_shell_env` clears
        // it rather than letting an inherited `--runtime-dir` hijack the proxy's endpoint root.
        command
            .env("ROZI_RUNTIME_DIR", &contaminated_runtime)
            .env("XDG_RUNTIME_DIR", &runtime_base)
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_STATE_HOME", root.join("state"))
            .env("XDG_CACHE_HOME", root.join("cache"))
            .env("XDG_DATA_HOME", root.join("data"))
            .env("APPDATA", root.join("AppData").join("Roaming"))
            .env("LOCALAPPDATA", root.join("AppData").join("Local"))
            .env("ROZI_CONFIG", &config_path);
        common::isolate_shell_env(command, &home);
    };
    let spawn_proxy = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_rozi"));
        command
            .args(["--remote-serve", &session])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        apply_env(&mut command);
        command.spawn().expect("spawn --remote-serve")
    };

    // First proxy: nothing is listening for this name, so it must autostart the server.
    let mut first =
        rozi::platform::ipc::connection_from_child(spawn_proxy()).expect("wrap proxy stdio");
    first
        .set_read_timeout(Some(Duration::from_secs(20)))
        .expect("set read timeout");
    // A closed stream here means the proxy child died before writing anything, and its stderr is
    // owned by the connection wrapper, so report what can actually be checked from here: the
    // runtime path the child had to fit a socket into.
    let preamble = rozi::session::remote::read_preamble(&mut first).unwrap_or_else(|error| {
        panic!(
            "read preamble: {error}\n  runtime base: {} ({} bytes before /rozi/<session>.sock; \
             sun_path caps at 104 on macOS, 108 on Linux)",
            runtime_base.display(),
            runtime_base.as_os_str().len()
        )
    });
    first.set_read_timeout(None).expect("clear read timeout");

    preamble
        .validate_for_client()
        .expect("same-build preamble must validate");
    assert!(
        preamble.server_started,
        "proxy must report starting the server for a brand-new session"
    );
    assert!(
        preamble.server_nonce.is_some(),
        "a newly started server must carry an identity proof"
    );
    assert_eq!(preamble.rozi_version, env!("CARGO_PKG_VERSION"));
    assert_eq!(preamble.platform, std::env::consts::OS);

    // A nonce from a competing create attempt cannot attach to this endpoint.
    let mut raced =
        rozi::platform::ipc::connection_from_child(spawn_proxy()).expect("wrap raced proxy stdio");
    raced
        .set_read_timeout(Some(Duration::from_secs(20)))
        .expect("set read timeout");
    let raced_preamble =
        rozi::session::remote::read_preamble(&mut raced).expect("read raced preamble");
    assert!(!raced_preamble.server_started);
    let (raced_tx, _raced_rx) = mpsc::channel();
    let raced_attach = SessionClient::from_stream_attached_with_proof(
        raced,
        session.clone(),
        raced_tx,
        false,
        rozi::session::protocol::AttachProof::server_nonce(Some(
            "00000000000000000000000000000000".to_string(),
        )),
    );
    let raced_error = match raced_attach {
        Err(error) => error,
        Ok(_) => panic!("a different creator nonce must be rejected"),
    };
    assert!(raced_error.to_string().contains("different server"));

    // The session protocol runs over the pipe exactly as it would over a socket.
    let (tx, _rx) = mpsc::channel();
    let (client, attached) = SessionClient::from_stream_attached_with_proof(
        first,
        session.clone(),
        tx,
        false,
        rozi::session::protocol::AttachProof::server_nonce(preamble.server_nonce),
    )
    .expect("attach over the proxy pipe");
    match &attached {
        ServerMessage::Attached { session: name, .. } => assert_eq!(name, &session),
        other => panic!("expected Attached, got {other:?}"),
    }
    assert_eq!(
        client.server_pid(),
        None,
        "piped connections must not expose a peer pid to the terminate_server fallback"
    );

    // A second proxy to the same name finds the server already up. This flag is what `create_only`
    // keys off remotely, replacing the local child-pid identity check.
    let mut second =
        rozi::platform::ipc::connection_from_child(spawn_proxy()).expect("wrap second proxy stdio");
    second
        .set_read_timeout(Some(Duration::from_secs(20)))
        .expect("set read timeout");
    let second_preamble =
        rozi::session::remote::read_preamble(&mut second).expect("read second preamble");
    assert!(
        !second_preamble.server_started,
        "an already-running session must not report server_started"
    );

    assert_eq!(
        std::fs::read_dir(&contaminated_runtime)
            .expect("read contaminated runtime dir")
            .count(),
        0,
        "inherited ROZI_RUNTIME_DIR must never receive a test session endpoint"
    );
    #[cfg(unix)]
    assert!(
        runtime_base
            .join("rozi")
            .join(format!("session-{session}.sock"))
            .exists(),
        "proxy session endpoint must live inside the isolated runtime dir"
    );

    client.detach();
    drop(client);
    drop(second);

    // Tear the server down inside the private runtime dir rather than the user's real one.
    let mut kill = Command::new(env!("CARGO_BIN_EXE_rozi"));
    kill.args(["sessions", "kill", &session]);
    apply_env(&mut kill);
    let _ = kill.output();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn refuses_to_install_on_the_host_when_the_policy_forbids_it() {
    if !localhost_ssh_available() {
        eprintln!("skipping: key-based ssh to localhost is not available");
        return;
    }

    run_without_remote_binary_override(
        "refuses_to_install_on_the_host_when_the_policy_forbids_it_child",
        "ROZI_REFUSE_INSTALL_CHILD",
        &[],
    );
}

#[test]
fn refuses_to_install_on_the_host_when_the_policy_forbids_it_child() {
    if std::env::var_os("ROZI_REFUSE_INSTALL_CHILD").is_none() {
        return;
    }
    isolate_unless_real_remote();
    assert!(
        std::env::var_os("ROZI_REMOTE_BINARY").is_none(),
        "ROZI_REMOTE_BINARY must stay unset so ensure_remote_binary cannot upload"
    );

    // No `binary_path`, `install = "never"`, and `ROZI_REMOTE_BINARY` unset: probes localhost over
    // real SSH without starting a session server or installing anything onto the host.
    let mut config = RemoteConfig {
        install: RemoteInstallPolicy::Never,
        connection_timeout_secs: 10,
        ..RemoteConfig::default()
    };
    let mut hosts = HashMap::new();
    hosts.insert("localhost".to_string(), RemoteHostConfig::default());
    config.hosts = hosts;

    let target = parse_remote_target("ssh://localhost").expect("parse target");

    // Whether this succeeds depends on whether a real rozi happens to be installed on this
    // machine's PATH. Either outcome is fine — what must never happen is an install.
    if let Err(message) = rozi::session::remote::ensure_remote_binary(&target, &config, true) {
        assert!(
            !message.contains("installed="),
            "install = \"never\" must not have written to the host: {message}"
        );
    }
}

/// Attach to an arbitrary real host, configured out-of-band.
///
/// Point `ROZI_CONFIG` at a `config.toml` holding a `[remote.hosts.<alias>]` entry and set
/// `ROZI_TEST_REMOTE_ALIAS` to that alias. Skipped when unset, so it costs nothing in CI while
/// giving the manual "run it against a real box" pass a repeatable form — including hosts no gated
/// localhost test can stand in for, such as a Windows session server.
///
/// Pin `binary_path` in that config: this test asserts nothing is installed on the host.
/// Parent-owned teardown for [`attaches_to_a_configured_real_remote`] so a timed-out child still
/// kills the test session on the remote host under a bounded SSH deadline.
struct RealRemoteSessionGuard {
    target: rozi::session::remote::RemoteTarget,
    session: String,
    config: RemoteConfig,
}

impl Drop for RealRemoteSessionGuard {
    fn drop(&mut self) {
        let mut teardown = self.config.clone();
        teardown.connection_timeout_secs = teardown.connection_timeout_secs.clamp(1, 10);
        let _ = rozi::session::remote::kill_remote_session(&self.target, &self.session, &teardown);
    }
}

#[test]
fn attaches_to_a_configured_real_remote() {
    let Ok(alias) = std::env::var("ROZI_TEST_REMOTE_ALIAS") else {
        eprintln!("skipping: set ROZI_CONFIG and ROZI_TEST_REMOTE_ALIAS");
        return;
    };

    let config = rozi::config::load_config().config.remote;
    assert!(
        config.hosts.contains_key(&alias),
        "alias `{alias}` is not in the config named by ROZI_CONFIG"
    );
    assert!(
        config.hosts[&alias].binary_path.is_some(),
        "pin binary_path for `{alias}`: this test must never install onto a real host"
    );

    let target = parse_remote_target(&alias).expect("parse alias");
    let session = unique_session_name();
    let _guard = RealRemoteSessionGuard {
        target,
        session: session.clone(),
        config,
    };

    run_without_remote_binary_override(
        "attaches_to_a_configured_real_remote_child",
        "ROZI_REAL_REMOTE_ATTACH_CHILD",
        &[("ROZI_TEST_SESSION", &session)],
    );
}

#[test]
fn attaches_to_a_configured_real_remote_child() {
    if std::env::var_os("ROZI_REAL_REMOTE_ATTACH_CHILD").is_none() {
        return;
    }
    assert!(
        std::env::var_os("ROZI_REMOTE_BINARY").is_none(),
        "ROZI_REMOTE_BINARY must stay unset so connect_remote cannot upload onto the real host"
    );
    let alias = std::env::var("ROZI_TEST_REMOTE_ALIAS").expect("ROZI_TEST_REMOTE_ALIAS");
    let session = std::env::var("ROZI_TEST_SESSION").expect("ROZI_TEST_SESSION");

    let config = rozi::config::load_config().config.remote;
    assert!(
        config.hosts.contains_key(&alias),
        "alias `{alias}` is not in the config named by ROZI_CONFIG"
    );
    assert!(
        config.hosts[&alias].binary_path.is_some(),
        "pin binary_path for `{alias}`: this test must never install onto a real host"
    );

    let target = parse_remote_target(&alias).expect("parse alias");

    let (stream, preamble) =
        connect_remote(&target, &session, &config).expect("connect to configured remote");
    eprintln!(
        "remote: platform={} version={} protocol={}-{} server_started={}",
        preamble.platform,
        preamble.rozi_version,
        preamble.protocol_min,
        preamble.protocol_max,
        preamble.server_started
    );
    assert!(
        preamble.server_started,
        "a fresh session name must autostart a server on the remote"
    );

    let (tx, _rx) = mpsc::channel();
    let (client, attached) =
        SessionClient::from_stream_attached(stream, session.clone(), tx, false)
            .expect("attach over ssh to the configured remote");
    let first_id = match &attached {
        ServerMessage::Attached {
            session: name,
            effective_protocol,
            client_id,
            controller,
            clients,
            ..
        } => {
            eprintln!("attached to `{name}` at protocol {effective_protocol}");
            assert_eq!(name, &session);
            assert!(*effective_protocol >= 12);
            assert_eq!(
                *controller,
                Some(*client_id),
                "the first attacher must hold the layout-control lease"
            );
            assert_eq!(clients.len(), 1, "only one client is attached so far");
            *client_id
        }
        other => panic!("expected Attached, got {other:?}"),
    };

    // A second concurrent client sharing the same session: it attaches as a *follower* (the first
    // client keeps the lease) and both appear in the roster. This is the multi-client sharing path.
    let (second_stream, second_preamble) =
        connect_remote(&target, &session, &config).expect("second concurrent connect");
    assert!(
        !second_preamble.server_started,
        "an already-running session must not report server_started to a second client"
    );
    let (second_client, second_attached) = {
        let (tx2, _rx2) = mpsc::channel();
        SessionClient::from_stream_attached(second_stream, session.clone(), tx2, false)
            .expect("second client attach")
    };
    match &second_attached {
        ServerMessage::Attached {
            client_id,
            controller,
            clients,
            ..
        } => {
            assert_ne!(*client_id, first_id, "the second client gets a distinct id");
            assert_eq!(
                *controller,
                Some(first_id),
                "the lease stays with the first client; the newcomer is a follower"
            );
            assert_eq!(clients.len(), 2, "both clients share the session roster");
        }
        other => panic!("expected Attached for the second client, got {other:?}"),
    }
    second_client.detach();
    drop(second_client);

    // Detach the first client and confirm the server survives for reattach: a fresh connect to the
    // same name must find it already running (server_started == false), then attach cleanly again.
    client.detach();
    drop(client);
    std::thread::sleep(Duration::from_millis(300));

    let (reattach_stream, reattach_preamble) =
        connect_remote(&target, &session, &config).expect("reattach after detach");
    assert!(
        !reattach_preamble.server_started,
        "detach must leave the server running, so reattach finds it up"
    );
    let (reattached_client, reattached) = {
        let (tx3, _rx3) = mpsc::channel();
        SessionClient::from_stream_attached(reattach_stream, session.clone(), tx3, false)
            .expect("reattach over ssh")
    };
    match &reattached {
        ServerMessage::Attached { session: name, .. } => assert_eq!(name, &session),
        other => panic!("expected Attached on reattach, got {other:?}"),
    }
    reattached_client.detach();
    drop(reattached_client);
    std::thread::sleep(Duration::from_millis(300));

    let _ = rozi::session::remote::kill_remote_session(&target, &session, &config);
}

#[test]
fn forwards_http_traffic_over_ssh_to_localhost_and_closes_on_drop() {
    if !localhost_ssh_available() {
        eprintln!("skipping: key-based ssh to localhost is not available");
        return;
    }

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind fixture listener");
    let remote_port = listener.local_addr().expect("fixture addr").port();
    listener
        .set_nonblocking(true)
        .expect("set fixture nonblocking");

    let stop = Arc::new(AtomicBool::new(false));
    let worker_stop = stop.clone();
    let server = std::thread::spawn(move || {
        while !worker_stop.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let mut buf = [0_u8; 1024];
                    let _ = stream.read(&mut buf);
                    let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello");
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });

    let target = parse_remote_target("ssh://localhost").expect("parse target");
    let (tx, rx) = mpsc::channel();
    let handle = start_forward(
        ForwardSpec {
            target,
            connect_host: ForwardHost::Ipv4Loopback.connect_host().to_string(),
            remote_port,
            local_port: 0,
            pin_local_port: false,
        },
        pinned_config().unattended(),
        false,
        move |event| {
            let _ = tx.send(event);
        },
    )
    .expect("start forward");

    let local_port = match rx.recv_timeout(Duration::from_secs(10)) {
        Ok(ForwardEvent::Ready { local_port }) => local_port,
        Ok(ForwardEvent::Reconnecting { error } | ForwardEvent::Failed { error }) => {
            stop.store(true, Ordering::Relaxed);
            let _ = server.join();
            panic!("port forward failed before ready: {error}");
        }
        Ok(ForwardEvent::AuthRequired { error }) => {
            stop.store(true, Ordering::Relaxed);
            let _ = server.join();
            panic!("unexpected auth required over localhost ssh: {error}");
        }
        Err(err) => {
            stop.store(true, Ordering::Relaxed);
            let _ = server.join();
            panic!("timed out waiting for forwarded port: {err}");
        }
    };

    // Because the fixture already occupies `remote_port` on localhost, Rozi must select a distinct
    // ephemeral local port rather than colliding.
    assert_ne!(local_port, remote_port);

    let mut client =
        TcpStream::connect(("127.0.0.1", local_port)).expect("connect through ssh tunnel");
    client
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("set client timeout");
    client
        .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .expect("write HTTP request");
    let mut response = String::new();
    client
        .read_to_string(&mut response)
        .expect("read HTTP response");
    assert!(
        response.starts_with("HTTP/1.1 200 OK"),
        "unexpected response: {response:?}"
    );
    assert!(response.ends_with("hello"), "unexpected body: {response:?}");
    drop(client);

    drop(handle);
    stop.store(true, Ordering::Relaxed);
    let _ = server.join();

    // Dropping ForwardHandle must terminate `ssh -N` and close the local listener.
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if TcpStream::connect(("127.0.0.1", local_port)).is_err() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "local forwarded port {local_port} remained open after ForwardHandle drop"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn port_forward_reports_failure_when_ssh_port_is_unreachable() {
    isolate_unless_real_remote();
    if !rozi::platform::command::program_exists("ssh") {
        eprintln!("skipping: ssh executable is not installed");
        return;
    }

    let listener = TcpListener::bind("127.0.0.1:0").expect("reserve closed port");
    let closed_port = listener.local_addr().expect("closed addr").port();
    drop(listener);

    let target = parse_remote_target(&format!("ssh://127.0.0.1:{closed_port}")).expect("target");
    let (tx, rx) = mpsc::channel();
    let config = RemoteConfig {
        connection_timeout_secs: 2,
        ..pinned_config().unattended()
    };
    let handle = start_forward(
        ForwardSpec {
            target,
            connect_host: ForwardHost::Ipv4Loopback.connect_host().to_string(),
            remote_port: 8080,
            local_port: 0,
            pin_local_port: false,
        },
        config,
        false,
        move |event| {
            let _ = tx.send(event);
        },
    )
    .expect("start forward worker");

    match rx.recv_timeout(Duration::from_secs(5)) {
        Ok(ForwardEvent::Failed { error }) => {
            assert!(!error.is_empty(), "expected non-empty failure reason");
        }
        other => panic!("expected ForwardEvent::Failed, got {other:?}"),
    }
    drop(handle);
}

#[test]
fn port_forward_exact_local_port_fails_when_occupied() {
    if !localhost_ssh_available() {
        eprintln!("skipping: non-interactive ssh localhost is not available");
        return;
    }

    let occupied = TcpListener::bind("127.0.0.1:0").expect("occupy local port");
    let occupied_port = occupied.local_addr().expect("occupied addr").port();

    let target = parse_remote_target("ssh://localhost").expect("parse target");
    let (tx, rx) = mpsc::channel();
    let handle = start_forward(
        ForwardSpec {
            target,
            connect_host: ForwardHost::Localhost.connect_host().to_string(),
            remote_port: 5173,
            local_port: occupied_port,
            pin_local_port: true,
        },
        pinned_config().unattended(),
        false,
        move |event| {
            let _ = tx.send(event);
        },
    );
    match handle {
        Err(_) => {}
        Ok(handle) => {
            match rx.recv_timeout(Duration::from_secs(5)) {
                Ok(ForwardEvent::Failed { error }) => {
                    assert!(
                        error.contains(&occupied_port.to_string()),
                        "expected occupied port {occupied_port} in error: {error}"
                    );
                }
                other => panic!(
                    "explicit occupied local port {occupied_port} must fail rather than falling back, got {other:?}"
                ),
            }
            drop(handle);
        }
    }
}
