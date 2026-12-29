//! Manage the permanent entries written by phone pairing. Listing never opens a pairing.
use super::{authorized_keys, edit, ssh_server};
use crate::{
    config::RemoteConfig,
    session::remote::{self, RemoteTarget},
};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct Device {
    pub id: String,
    pub name: String,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct List {
    pub devices: Vec<Device>,
}

pub(super) fn read(keys: &Path) -> Result<Vec<Device>, String> {
    let bytes = match std::fs::read(keys) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("could not read {}: {error}", keys.display())),
    };
    Ok(bytes
        .split(|b| *b == b'\n')
        .filter_map(authorized_keys::device)
        .collect())
}

pub(super) fn revoke(directory: &Path, keys: &Path, id: &str) -> Result<(), String> {
    let mut removed = false;
    edit(directory, keys, |lines| {
        lines.retain(|line| {
            let matched = authorized_keys::device(line).is_some_and(|device| device.id == id);
            removed |= matched;
            !matched
        });
    })
    .map_err(|error| format!("could not change {}: {error}", keys.display()))?;
    removed
        .then_some(())
        .ok_or_else(|| "no paired device with that ID".into())
}

/// A successful revoke returns the remaining rows from the same host.
pub(crate) fn devices(
    target: Option<&RemoteTarget>,
    config: &RemoteConfig,
    file: Option<&Path>,
    remove: Option<&str>,
) -> Result<List, String> {
    if remove.is_some_and(|id| !authorized_keys::is_id(id)) {
        return Err("use the full device ID from `rozi pair list`".into());
    }
    if let Some(target) = target {
        return remote_devices(target, config, remove);
    }
    let keys = file
        .map(Path::to_owned)
        .or_else(ssh_server::keys_file)
        .ok_or("HOME is not set")?;
    if ssh_server::needs_administrator(&keys) {
        return Err("run `rozi pair list` or `rozi pair revoke` as administrator to manage the shared keys file".into());
    }
    if let Some(id) = remove {
        let env = crate::platform::paths::PlatformEnv::from_process();
        let directory = crate::platform::paths::private_state_dir(&env)
            .map_err(|error| error.to_string())?
            .join("pairing");
        std::fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
        revoke(&directory, &keys, id)?;
    }
    Ok(List {
        devices: read(&keys)?,
    })
}

fn remote_devices(
    target: &RemoteTarget,
    config: &RemoteConfig,
    remove: Option<&str>,
) -> Result<List, String> {
    remote::validate_remote_target(target)?;
    let resolved = remote::ResolvedRemote::resolve(target, config);
    let binary = remote::binary::resolve(target, config).map_err(|error| error.message)?;
    remote::validate_remote_executable_token(&binary.path)?;
    let mut command = remote::ssh_base_command(&resolved, config);
    remote::append_ssh_destination(&mut command, &resolved);
    let mut args = vec!["pair"];
    if let Some(id) = remove {
        args.extend(["revoke", id]);
    } else {
        args.push("list");
    }
    args.extend(["--format", "json"]);
    remote::append_remote_rozi_command(&mut command, &binary.path, &args, binary.family);
    let output = remote::run_ssh_command_capturing(
        &mut command,
        None,
        remote::SshDeadline::for_config(config).command(),
        1024 * 1024,
    )
    .map_err(|err| err.to_string())?;
    if output.status != Some(0) {
        let reason = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "could not manage devices on {}: {}",
            target.display_label(),
            reason.trim()
        ));
    }
    let list: List = output
        .stdout
        .split(|b| *b == b'\n')
        .rev()
        .find_map(|line| serde_json::from_slice(line).ok())
        .ok_or("no device list from the remote host")?;
    if list.devices.iter().any(|d| {
        !authorized_keys::is_id(&d.id)
            || d.name.contains(char::is_control)
            || d.name.chars().count() > 64
    }) {
        return Err("invalid device list from the remote host".into());
    }
    Ok(list)
}
