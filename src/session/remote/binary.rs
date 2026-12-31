//! One read-only executable resolver for discovery, monitoring, and session commands.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::{RemoteTarget, ResolvedRemote, bootstrap, validate_remote_executable_token};
use crate::config::RemoteConfig;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RemoteBinary {
    pub path: String,
    pub family: bootstrap::RemoteFamily,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ResolveError {
    pub message: String,
    pub retry: bool,
}

impl ResolveError {
    fn stop(message: String) -> Self {
        Self {
            message,
            retry: false,
        }
    }

    fn probe(message: String) -> Self {
        let retry = !crate::session::discovery::ssh_failure_needs_user(&message);
        Self { message, retry }
    }

    pub(crate) fn into_io(self) -> std::io::Error {
        let kind = if self.retry {
            std::io::ErrorKind::Other
        } else if crate::session::discovery::ssh_failure_needs_user(&self.message) {
            std::io::ErrorKind::PermissionDenied
        } else {
            std::io::ErrorKind::Unsupported
        };
        std::io::Error::new(kind, self.message)
    }
}

struct CachedBinary {
    remote: ResolvedRemote,
    binary: RemoteBinary,
    checked: Instant,
}

// What this run has checked. Commands that fail on the host invalidate them, and changed SSH
// settings select a different entry. Bounding the roster avoids retaining every host visited forever.
static CACHE: Mutex<Vec<CachedBinary>> = Mutex::new(Vec::new());
const MAX_AGE: Duration = Duration::from_secs(60);

/// Paths that probes found, kept between runs so a new one can use a host without probing it first.
///
/// Read only through [`assumed`], whose callers fall back to a probe. A day bounds how long a host
/// keeps using a path after a better one was installed beside it.
const RECORDS_FILE: &str = "remote-binaries.json";
const RECORD_MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);
const MAX_ENTRIES: usize = 128;
/// Held while the records are rewritten: hosts connect in parallel, and each replaces the file.
static RECORDS: Mutex<()> = Mutex::new(());

#[derive(serde::Serialize, serde::Deserialize)]
struct Record {
    destination: String,
    path: String,
    family: bootstrap::RemoteFamily,
    /// Unix seconds of the probe.
    probed: u64,
}

/// Names a destination as this release reaches it. An upgraded client prefers another binary, and
/// changed connection settings can mean another machine or account. Hashed, so the file does not
/// list the hosts.
fn record_key(remote: &ResolvedRemote) -> String {
    use sha2::Digest;
    let digest = sha2::Sha256::digest(format!("{}\n{remote:?}", env!("CARGO_PKG_VERSION")));
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn records_path() -> Option<std::path::PathBuf> {
    crate::platform::paths::state_dir_if_available(
        &crate::platform::paths::PlatformEnv::from_process(),
    )
    .map(|dir| dir.join(RECORDS_FILE))
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

fn read_records() -> Vec<Record> {
    records_path()
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// Rewrite the records without `remote`'s, adding `record` in its place. Best effort: a lost write
/// only costs a later run its shortcut.
fn replace_record(remote: &ResolvedRemote, record: Option<Record>) {
    let destination = record_key(remote);
    crate::session::persist_io(|| {
        let _writing = RECORDS.lock().unwrap_or_else(|held| held.into_inner());
        let mut records = read_records();
        let before = records.len();
        records.retain(|entry| entry.destination != destination);
        if record.is_none() && records.len() == before {
            return;
        }
        records.extend(record);
        let excess = records.len().saturating_sub(MAX_ENTRIES);
        records.drain(..excess);
        let env = crate::platform::paths::PlatformEnv::from_process();
        if let Some(path) = records_path()
            && crate::platform::paths::private_state_dir(&env).is_ok()
            && let Ok(text) = serde_json::to_vec(&records)
        {
            let _ = crate::platform::persist::replace_file(&path, &text);
        }
    });
}

/// The path an earlier run found on this host, when this run has not checked one itself.
///
/// It may be gone or replaced by now, so the caller must fall back to a probe when it does not
/// work, and call [`remember`] once it does.
pub(crate) fn assumed(target: &RemoteTarget, config: &RemoteConfig) -> Option<RemoteBinary> {
    // An upload override is meant to replace whatever the host has.
    if cached(target, config).is_some() || std::env::var_os("ROZI_REMOTE_BINARY").is_some() {
        return None;
    }
    let remote = ResolvedRemote::resolve(target, config);
    let destination = record_key(&remote);
    let record = crate::session::persist_io(read_records)
        .into_iter()
        .find(|entry| entry.destination == destination)?;
    let age = unix_now().checked_sub(record.probed)?;
    (age < RECORD_MAX_AGE.as_secs() && validate_remote_executable_token(&record.path).is_ok())
        .then_some(RemoteBinary {
            path: record.path,
            family: record.family,
        })
}

/// Whether a remote command's exit status says its executable was never started, so the command
/// can be sent again without doing anything twice. Only a POSIX shell says so unambiguously.
pub(crate) fn never_started(family: bootstrap::RemoteFamily, status: Option<i32>) -> bool {
    family == bootstrap::RemoteFamily::Posix && matches!(status, Some(126 | 127))
}

pub(super) fn cached(target: &RemoteTarget, config: &RemoteConfig) -> Option<RemoteBinary> {
    cached_matching(target, config, true)
}

/// Last remembered path for this destination, even after the 60s hint expires.
/// A dropped SSH link does not mean the remote executable moved.
pub(crate) fn last_known(target: &RemoteTarget, config: &RemoteConfig) -> Option<RemoteBinary> {
    cached_matching(target, config, false)
}

fn cached_matching(
    target: &RemoteTarget,
    config: &RemoteConfig,
    require_fresh: bool,
) -> Option<RemoteBinary> {
    let remote = ResolvedRemote::resolve(target, config);
    CACHE
        .lock()
        .ok()?
        .iter()
        .rev()
        .find(|entry| {
            entry.remote == remote && (!require_fresh || entry.checked.elapsed() < MAX_AGE)
        })
        .map(|entry| entry.binary.clone())
}

/// [`remember`] a path a probe just selected, for later runs too.
pub(super) fn remember_probed(
    target: &RemoteTarget,
    config: &RemoteConfig,
    path: String,
    family: bootstrap::RemoteFamily,
) -> Result<RemoteBinary, String> {
    let binary = remember(target, config, path, family)?;
    let remote = ResolvedRemote::resolve(target, config);
    let record = Record {
        destination: record_key(&remote),
        path: binary.path.clone(),
        family,
        probed: unix_now(),
    };
    replace_record(&remote, Some(record));
    Ok(binary)
}

/// Note for this run that the binary at `path` works.
pub(crate) fn remember(
    target: &RemoteTarget,
    config: &RemoteConfig,
    path: String,
    family: bootstrap::RemoteFamily,
) -> Result<RemoteBinary, String> {
    validate_remote_executable_token(&path)?;
    let binary = RemoteBinary { path, family };
    let remote = ResolvedRemote::resolve(target, config);
    if let Ok(mut cache) = CACHE.lock() {
        // Expiry only controls whether discovery may reuse a hint. Reconnect deliberately reads
        // stale hints, so refreshing one destination must not discard another destination's last
        // known executable. The roster remains bounded below.
        cache.retain(|entry| entry.remote != remote);
        if cache.len() >= MAX_ENTRIES {
            cache.remove(0);
        }
        cache.push(CachedBinary {
            remote,
            binary: binary.clone(),
            checked: Instant::now(),
        });
    }
    Ok(binary)
}

pub(crate) fn invalidate(target: &RemoteTarget, config: &RemoteConfig) {
    let remote = ResolvedRemote::resolve(target, config);
    if let Ok(mut cache) = CACHE.lock() {
        cache.retain(|entry| entry.remote != remote);
    }
    replace_record(&remote, None);
}

/// Forget the binary after a command through it failed with `status`, unless ssh was what failed.
///
/// An offline host or a refused login says nothing about the rozi there, and a reconnect cannot
/// look its path up again. Any other failure may come from a rozi too old for the command, which
/// exits the way a refused command does, so the next use probes the host.
pub(crate) fn invalidate_after_failure(
    target: &RemoteTarget,
    config: &RemoteConfig,
    status: Option<i32>,
) {
    if status != Some(crate::platform::command::SSH_FAILURE_STATUS) {
        invalidate(target, config);
    }
}

/// Find a compatible executable without ever installing or honoring an upload override.
pub(crate) fn resolve(
    target: &RemoteTarget,
    config: &RemoteConfig,
) -> Result<RemoteBinary, ResolveError> {
    super::validate_remote_target(target).map_err(ResolveError::stop)?;
    let remote = ResolvedRemote::resolve(target, config);
    if let Some(path) = &remote.binary_path {
        validate_remote_executable_token(path).map_err(ResolveError::stop)?;
    }
    if !crate::platform::command::program_exists("ssh") {
        return Err(ResolveError::stop(
            "ssh was not found on PATH (required for --remote)".into(),
        ));
    }
    if let Some(path) = cached(target, config) {
        return Ok(path);
    }
    let report = bootstrap::probe_remote_report(target, config).map_err(ResolveError::probe)?;
    resolve_report(target, config, &report)
}

fn resolve_report(
    target: &RemoteTarget,
    config: &RemoteConfig,
    report: &bootstrap::ProbeReport,
) -> Result<RemoteBinary, ResolveError> {
    match bootstrap::select_compatible(report) {
        bootstrap::ProbeResult::Found { path, .. } => {
            remember_probed(target, config, path, report.remote_family())
                .map_err(ResolveError::stop)
        }
        bootstrap::ProbeResult::Missing { detail } => Err(ResolveError::stop(detail)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_binaries_and_incompatible_protocols_never_retry() {
        let target = RemoteTarget::Alias("missing-binary-fixture".into());
        for output in [
            "".to_string(),
            "candidate=/old\nspeaks_remote=0\n".into(),
            "candidate=/unversioned\nspeaks_remote=1\n".into(),
            format!(
                "candidate=/future\nspeaks_remote=1\nprotocol_min={}\nprotocol_max={}\n",
                crate::session::protocol::PROTOCOL_VERSION + 1,
                crate::session::protocol::PROTOCOL_VERSION + 1
            ),
        ] {
            let report = bootstrap::parse_probe_output(&output);
            let error = resolve_report(&target, &RemoteConfig::default(), &report).unwrap_err();
            assert!(!error.retry, "{error:?}");
            assert_eq!(error.into_io().kind(), std::io::ErrorKind::Unsupported);
        }
    }

    #[test]
    fn cached_paths_follow_connection_settings_and_invalidation() {
        let target = RemoteTarget::Alias("binary-cache-fixture".into());
        let mut config = RemoteConfig::default();
        remember(
            &target,
            &config,
            "/home/u/.local/bin/rozi".into(),
            bootstrap::RemoteFamily::Posix,
        )
        .unwrap();
        assert_eq!(
            cached(&target, &config).map(|binary| binary.path),
            Some("/home/u/.local/bin/rozi".to_string())
        );
        config.hosts.insert(
            "binary-cache-fixture".into(),
            crate::config::RemoteHostConfig {
                user: Some("another-user".into()),
                ..Default::default()
            },
        );
        assert!(cached(&target, &config).is_none());
        config.hosts.clear();
        invalidate(&target, &config);
        assert!(cached(&target, &config).is_none());
        assert!(
            remember(
                &target,
                &config,
                "rozi\nnext".into(),
                bootstrap::RemoteFamily::Posix
            )
            .is_err()
        );
        assert!(cached(&target, &config).is_none());
    }

    #[test]
    fn a_later_run_assumes_a_recent_probe_of_the_same_destination() {
        let _persist = crate::test_support::lock_persisted_state();
        let _restore = crate::test_support::preserve_persisted_state();
        let target = RemoteTarget::Alias("assumed-binary-fixture".into());
        let mut config = RemoteConfig::default();
        // Simulate a new process for this destination without evicting parallel tests' entries.
        let remote = ResolvedRemote::resolve(&target, &config);
        let restart = || CACHE.lock().unwrap().retain(|entry| entry.remote != remote);
        let probe = |config: &RemoteConfig, path: &str| {
            remember_probed(&target, config, path.into(), bootstrap::RemoteFamily::Posix).unwrap()
        };
        let found = probe(&config, "/home/u/.local/bin/rozi");
        assert_eq!(
            assumed(&target, &config),
            None,
            "this run checked it itself"
        );
        restart();
        assert_eq!(assumed(&target, &config), Some(found));

        config.hosts.insert(
            "assumed-binary-fixture".into(),
            crate::config::RemoteHostConfig {
                host: Some("elsewhere".into()),
                ..Default::default()
            },
        );
        assert_eq!(assumed(&target, &config), None, "another machine");
        config.hosts.clear();

        let rewrite = |change: &dyn Fn(&mut Record)| {
            probe(&config, "/home/u/.local/bin/rozi");
            restart();
            crate::session::persist_io(|| {
                let mut records = read_records();
                records.iter_mut().for_each(change);
                let text = serde_json::to_vec(&records).unwrap();
                std::fs::write(records_path().unwrap(), text).unwrap();
            });
        };
        rewrite(&|record| record.probed -= RECORD_MAX_AGE.as_secs() + 1);
        assert_eq!(assumed(&target, &config), None, "too old");
        rewrite(&|record| record.probed += 3600);
        assert_eq!(assumed(&target, &config), None, "from the future");
        rewrite(&|record| record.path = "/bin/rozi\nnext".into());
        assert_eq!(assumed(&target, &config), None, "not one executable");

        probe(&config, "/home/u/.local/bin/rozi");
        restart();
        invalidate(&target, &config);
        assert_eq!(assumed(&target, &config), None, "it did not work");
    }

    #[test]
    fn reconnect_keeps_a_stale_cached_binary() {
        let target = RemoteTarget::Alias("stale-binary-cache-fixture".into());
        let other_target = RemoteTarget::Alias("other-binary-cache-fixture".into());
        let config = RemoteConfig::default();
        remember(
            &target,
            &config,
            "/home/u/.local/bin/rozi".into(),
            bootstrap::RemoteFamily::Posix,
        )
        .unwrap();
        expire(&target, &config);
        assert!(
            cached(&target, &config).is_none(),
            "fresh lookups must still expire"
        );
        remember(
            &other_target,
            &config,
            "/opt/rozi/bin/rozi".into(),
            bootstrap::RemoteFamily::Posix,
        )
        .unwrap();
        assert_eq!(
            last_known(&target, &config).map(|binary| binary.path),
            Some("/home/u/.local/bin/rozi".to_string())
        );
        invalidate(&target, &config);
        invalidate(&other_target, &config);
        assert!(last_known(&target, &config).is_none());
    }

    fn expire(target: &RemoteTarget, config: &RemoteConfig) {
        let remote = ResolvedRemote::resolve(target, config);
        let Ok(mut cache) = CACHE.lock() else {
            return;
        };
        let stale = Instant::now()
            .checked_sub(MAX_AGE + Duration::from_secs(1))
            .expect("monotonic clock can represent a minute ago");
        for entry in cache.iter_mut() {
            if entry.remote == remote {
                entry.checked = stale;
            }
        }
    }
}
