//! Remote SSH session attach (`--remote`).
//!
//! The local client speaks the normal session protocol over a pipe to
//! `ssh … rozi --remote-serve <NAME>`, which proxies to the remote host's local session
//! endpoint. The session server itself is unchanged.

pub mod askpass;
pub(crate) mod binary;
mod bootstrap;
mod connect;
pub mod control;
pub mod files;
pub mod forward;
pub(crate) mod json_transport;
pub(crate) mod key_login;
pub(crate) mod monitor;
pub(crate) mod peer_bridge;
mod preamble;
mod proxy;
pub(crate) use proxy::fresh_server_nonce;
pub(crate) mod ssh_config;
mod target;
pub mod worktrees;

pub use askpass::AskpassKind;
pub(crate) use bootstrap::ensure_remote_binary_in_ui;
pub use bootstrap::{InstallPlan, InstallStep, ensure_remote_binary};
pub(crate) use bootstrap::{
    SshDeadline, SshMultiplexing, append_remote_rozi_command, append_ssh_destination,
    run_ssh_command_capturing, ssh_base_command, ssh_base_command_with,
};
pub use connect::RemoteConnectError;
pub(crate) use connect::connect_remote_within;
pub(crate) use connect::join_budget;
pub use connect::{
    connect_remote, create_remote_detached_session, kill_remote_session, restart_remote_session,
    upgrade_remote_session,
};
pub use key_login::{KeyLoginOutcome, KeyLoginPlan, KeyLoginStep};
pub use preamble::{RemotePreamble, read_preamble};
pub use proxy::run_remote_serve;
pub use target::{
    MAX_PEER_IDENTITY_LEN, RemoteTarget, parse_remote_target, valid_peer_identity,
    valid_peer_remote,
};
pub(crate) use target::{
    TypedTargetError, parse_typed_target, validate_remote_executable_token, validate_remote_target,
};

use crate::config::{RemoteConfig, RemoteHostConfig};

/// Start `rozi <args>` on `target` over a channel of its own, for a connection nobody is waiting
/// on: the host monitor, an extension runtime. Batch mode, so it never raises an SSH prompt, and on
/// Linux the ssh process dies with the thread that started it. Returns the channel and a collector
/// for the ssh process's stderr, which is where a refusal is explained.
pub(crate) fn spawn_rozi_channel(
    target: &RemoteTarget,
    config: &RemoteConfig,
    args: &[&str],
) -> std::io::Result<(
    crate::platform::ipc::IpcConnection,
    std::thread::JoinHandle<String>,
)> {
    let resolved = ResolvedRemote::resolve(target, config);
    let config = config.unattended();
    let binary = binary::resolve(target, &config).map_err(binary::ResolveError::into_io)?;
    let mut command = ssh_base_command(&resolved, &config);
    append_ssh_destination(&mut command, &resolved);
    append_remote_rozi_command(&mut command, &binary.path, args, binary.family);
    command
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    crate::platform::command::kill_on_supervisor_death(&mut command);
    let mut child = command.spawn()?;
    let stderr = connect::spawn_stderr_collector(child.stderr.take().expect("piped stderr"));
    let connection = crate::platform::ipc::connection_from_child(child)?;
    Ok((connection, stderr))
}

/// The name or address that this machine's SSH connects to for `target`.
pub(crate) fn host_name(target: &RemoteTarget, config: &RemoteConfig) -> Option<String> {
    let settings = key_login::SshSettings::read(&ResolvedRemote::resolve(target, config), config)?;
    Some(settings.address).filter(|address| !address.is_empty() && !address.starts_with('-'))
}

/// Format a failed namespaced session command, translating an old remote parser's diagnostics into
/// a version-skew message while preserving stderr for unrelated failures.
pub(crate) fn sessions_command_failure(verb: &str, stderr: &str) -> String {
    let stderr = stderr.trim();
    let parser_rejected_namespace = [
        "unknown flag",
        "unexpected argument",
        "No session or profile named",
    ]
    .iter()
    .any(|marker| stderr.contains(marker));

    if parser_rejected_namespace {
        format!(
            "remote sessions {verb} failed: the remote rozi is older than 0.0.16 and does not understand `rozi sessions {verb}`"
        )
    } else {
        format!("remote sessions {verb} failed: {stderr}")
    }
}

/// What `rozi sessions kill` prints when nothing runs or is saved under `name`. A client killing a
/// session over ssh recognizes the answer by this text, so released wording must not change.
pub(crate) fn session_not_found_message(name: &str) -> String {
    format!("Session `{name}` was not found.")
}

/// Whether a failed remote command is the host's own answer that it has no session `name`, rather
/// than a failure to reach the host or to stop the session.
pub(crate) fn reports_session_not_found(message: &str, name: &str) -> bool {
    message.contains(&session_not_found_message(name))
}

/// Resolved SSH destination after merging CLI target with `[remote]` / `[remote.hosts.*]` config.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedRemote {
    pub alias: Option<String>,
    pub host: String,
    pub user: Option<String>,
    pub port: Option<u16>,
    pub identity_file: Option<String>,
    pub ssh_args: Vec<String>,
    pub binary_path: Option<String>,
}

impl ResolvedRemote {
    pub fn resolve(target: &RemoteTarget, config: &RemoteConfig) -> Self {
        let default_cfg = config
            .default_host
            .as_ref()
            .and_then(|name| config.hosts.get(name));
        let alias_key = match target {
            RemoteTarget::Alias(alias) => Some(alias.as_str()),
            RemoteTarget::Url { .. } => None,
        };
        let host_cfg: Option<&RemoteHostConfig> =
            alias_key.and_then(|alias| config.hosts.get(alias));

        match target {
            RemoteTarget::Alias(alias) => {
                let host = host_cfg
                    .and_then(|h| h.host.clone())
                    .unwrap_or_else(|| alias.clone());
                Self {
                    alias: Some(alias.clone()),
                    host,
                    user: host_cfg
                        .and_then(|h| h.user.clone())
                        .or_else(|| default_cfg.and_then(|h| h.user.clone())),
                    port: host_cfg
                        .and_then(|h| h.port)
                        .or_else(|| default_cfg.and_then(|h| h.port)),
                    identity_file: host_cfg
                        .and_then(|h| h.identity_file.clone())
                        .or_else(|| default_cfg.and_then(|h| h.identity_file.clone())),
                    ssh_args: host_cfg
                        .map(|h| h.ssh_args.clone())
                        .filter(|args| !args.is_empty())
                        .or_else(|| default_cfg.map(|h| h.ssh_args.clone()))
                        .unwrap_or_default(),
                    binary_path: host_cfg
                        .and_then(|h| h.binary_path.clone())
                        .or_else(|| default_cfg.and_then(|h| h.binary_path.clone())),
                }
            }
            RemoteTarget::Url { user, host, port } => {
                // URL fields win; fall back to a matching `[remote.hosts.<host>]` entry, then
                // `[remote] default_host`'s host table, for ssh_args / identity / binary.
                let host_cfg = config.hosts.get(host).or(default_cfg);
                Self {
                    alias: None,
                    host: host.clone(),
                    user: user
                        .clone()
                        .or_else(|| host_cfg.and_then(|h| h.user.clone())),
                    port: port.or_else(|| host_cfg.and_then(|h| h.port)),
                    identity_file: host_cfg.and_then(|h| h.identity_file.clone()),
                    ssh_args: host_cfg.map(|h| h.ssh_args.clone()).unwrap_or_default(),
                    binary_path: host_cfg.and_then(|h| h.binary_path.clone()),
                }
            }
        }
    }

    pub fn ssh_destination(&self) -> String {
        match &self.user {
            Some(user) => format!("{user}@{}", self.host),
            None => self.host.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::sessions_command_failure;

    #[test]
    fn old_remote_parser_errors_become_version_skew_errors() {
        for stderr in [
            "unknown flag `--format`",
            "unexpected argument `list`",
            "No session or profile named `sessions`.",
        ] {
            assert_eq!(
                sessions_command_failure("list", stderr),
                "remote sessions list failed: the remote rozi is older than 0.0.16 and does not understand `rozi sessions list`"
            );
        }
        // An unrelated failure is not version skew: the raw stderr is the useful part.
        assert_eq!(
            sessions_command_failure("kill", " ssh: Connection refused\n"),
            "remote sessions kill failed: ssh: Connection refused"
        );
    }
}
