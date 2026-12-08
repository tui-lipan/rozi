//! Installation lifecycle for extension directories.
//!
//! Installations use a stable source model and keep Rozi-owned metadata outside the extension
//! payload. Linked checkouts therefore remain user-owned, while Git installs retain the remote and
//! exact checked-out revision needed by a future explicit update command.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::config::extension_store_revision::CONTROL_DIRECTORY;

const INSTALLATION_SCHEMA_VERSION: u32 = 1;
static NEXT_STAGING_ID: AtomicU64 = AtomicU64::new(0);

/// What installing any extension grants, trusted or not, shown wherever one is installed.
pub(crate) const UNSANDBOXED_NOTICE: &str =
    "Runs as you, with no sandbox: it can read and change anything your account can";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum InstallRequest {
    Source(String),
    Link(PathBuf),
    Catalog { source: String, commit: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct InstalledExtension {
    pub(crate) id: String,
    pub(crate) destination: PathBuf,
    pub(crate) kind: InstallKind,
    pub(crate) warning: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InstallKind {
    Local,
    Git,
    Link,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct UpdatedExtension {
    pub(crate) id: String,
    pub(crate) changed: bool,
    pub(crate) warning: Option<String>,
}

/// What a Git installation's remote offers beyond the installed revision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum UpdateCheck {
    Current,
    Available {
        revision: String,
        /// `[extension].version` of the remote manifest, when it declares a usable one.
        version: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RemovedExtension {
    pub(crate) id: String,
    pub(crate) linked: bool,
    pub(crate) warning: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtensionInstallOutcome {
    pub id: String,
    pub warning: Option<String>,
}

impl From<InstalledExtension> for ExtensionInstallOutcome {
    fn from(installed: InstalledExtension) -> Self {
        Self {
            id: installed.id,
            warning: installed.warning,
        }
    }
}

impl From<String> for ExtensionInstallOutcome {
    fn from(id: String) -> Self {
        Self { id, warning: None }
    }
}

impl From<&str> for ExtensionInstallOutcome {
    fn from(id: &str) -> Self {
        Self {
            id: id.to_string(),
            warning: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtensionUpdateOutcome {
    pub changed: bool,
    pub warning: Option<String>,
}

impl From<UpdatedExtension> for ExtensionUpdateOutcome {
    fn from(updated: UpdatedExtension) -> Self {
        Self {
            changed: updated.changed,
            warning: updated.warning,
        }
    }
}

impl From<bool> for ExtensionUpdateOutcome {
    fn from(changed: bool) -> Self {
        Self {
            changed,
            warning: None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct InstallationRecord {
    schema_version: u32,
    id: String,
    source: InstallationSource,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub(crate) enum InstallationSource {
    Local { path: String },
    Git { remote: String, revision: String },
    Link { path: String },
}

enum ResolvedSource {
    Local(PathBuf),
    Git {
        remote: String,
        expected_commit: Option<String>,
    },
    Link(PathBuf),
}

impl InstallationSource {
    pub(crate) fn kind(&self) -> InstallKind {
        match self {
            Self::Local { .. } => InstallKind::Local,
            Self::Git { .. } => InstallKind::Git,
            Self::Link { .. } => InstallKind::Link,
        }
    }
}

pub(crate) fn install(request: InstallRequest) -> Result<InstalledExtension, String> {
    let source = resolve_source(request)?;
    let source_path = match &source {
        ResolvedSource::Local(path) | ResolvedSource::Link(path) => Some(path.as_path()),
        ResolvedSource::Git { .. } => None,
    };
    let source_id = source_path.map(validate_candidate).transpose()?;
    let user = crate::config::read_user_extension_config()?;

    let root = crate::config::extensions_dir_path();
    ensure_storage_root(&root)?;
    reject_scan_errors_and_conflicts(&root, source_id.as_deref())?;

    let control = root.join(CONTROL_DIRECTORY);
    let records = control.join("installations");
    crate::platform::fs_security::ensure_private_dir(&records).map_err(|error| {
        format!(
            "Could not prepare extension metadata storage {}: {error}",
            records.display()
        )
    })?;

    let mut installed = match source {
        ResolvedSource::Local(path) => {
            install_local(&root, &control, &records, &path, &user.disabled)
        }
        ResolvedSource::Git {
            remote,
            expected_commit,
        } => install_git(
            &root,
            &control,
            &records,
            &remote,
            expected_commit.as_deref(),
            &user.disabled,
        ),
        ResolvedSource::Link(path) => {
            let id = source_id.expect("linked source was validated");
            install_link(&root, &records, &path, &id, &user.disabled)
        }
    }?;
    installed.warning = announce_change(&installed.id, "installed");
    Ok(installed)
}

/// Tell every running client that the installed set changed, so each reloads its extensions.
///
/// Bumps the store revision so other clients pick up the change. A bump failure is returned
/// as a warning rather than converting a committed mutation into an apparent error.
fn announce_change(id: &str, done: &str) -> Option<String> {
    crate::config::extension_store_revision::bump()
        .err()
        .map(|error| {
            format!(
                "Extension `{id}` was {done}, but running clients were not told to reload: {error}"
            )
        })
}

pub(crate) fn installation_source(id: &str) -> Option<InstallationSource> {
    read_record(&crate::config::extensions_dir_path(), id)
        .ok()
        .flatten()
        .map(|record| record.source)
}

pub(crate) fn forget_installation_record(id: &str) -> Result<(), String> {
    crate::config::validate_extension_installation_id(id)?;
    remove_record(&crate::config::extensions_dir_path(), id)
}

/// Delete the installation at `path`, one entry of the extensions directory, whatever it declares.
///
/// This is how a caller that already resolved a single entry removes it, including one of several
/// installations that declare the same ID. `label` names it in an error. Returns any notification
/// warning if running clients could not be told to reload.
pub(crate) fn remove_entry(path: &Path, label: &str) -> Result<Option<String>, String> {
    crate::platform::extensions::remove_installation(&crate::config::extensions_dir_path(), path)?;
    Ok(announce_change(label, "removed"))
}

/// Compares a Git installation with its remote HEAD. A moved HEAD is fetched shallowly, without a
/// checkout, only to read the version its manifest now declares.
pub(crate) fn check_update(id: &str) -> Result<UpdateCheck, String> {
    crate::config::validate_extension_installation_id(id)?;
    let root = crate::config::extensions_dir_path();
    let record = required_git_record(&root, id)?;
    let InstallationSource::Git { remote, revision } = record.source else {
        unreachable!("required_git_record returned a non-Git source");
    };
    let installed = root.join(id);
    if git_revision(&installed)? != revision {
        return Err(format!(
            "Extension `{id}` no longer matches its recorded installed revision"
        ));
    }
    let head = remote_head(&remote)?;
    if head == revision {
        return Ok(UpdateCheck::Current);
    }
    // The version only labels the update. A remote that moved but will not serve its manifest
    // still has an update, which the picker then names by commit.
    let version = remote_manifest_version(&root, &remote).unwrap_or(None);
    Ok(UpdateCheck::Available {
        revision: head,
        version,
    })
}

pub(crate) fn update(id: &str) -> Result<UpdatedExtension, String> {
    crate::config::validate_extension_installation_id(id)?;
    let root = crate::config::extensions_dir_path();
    ensure_storage_root(&root)?;
    let record = required_git_record(&root, id)?;
    let InstallationSource::Git {
        remote,
        revision: installed_revision,
    } = record.source
    else {
        unreachable!("required_git_record returned a non-Git source");
    };
    let destination = root.join(id);
    if git_revision(&destination)? != installed_revision {
        return Err(format!(
            "Extension `{id}` no longer matches its recorded installed revision"
        ));
    }
    reject_dirty_checkout(&destination, id)?;

    let control = root.join(CONTROL_DIRECTORY);
    let staging = staging_path(&control)?;
    if let Err(error) = clone_git(&remote, &staging) {
        cleanup_staging(&staging);
        return Err(error);
    }
    let new_revision = match git_revision(&staging) {
        Ok(revision) => revision,
        Err(error) => {
            cleanup_staging(&staging);
            return Err(error);
        }
    };
    if let Err(error) = validate_installed_candidate(&staging, id) {
        cleanup_staging(&staging);
        return Err(error);
    }
    if new_revision == installed_revision {
        cleanup_staging(&staging);
        return Ok(UpdatedExtension {
            id: id.to_string(),
            changed: false,
            warning: None,
        });
    }

    replace_git_installation(
        &root,
        &control,
        &destination,
        staging,
        InstallationRecord {
            schema_version: INSTALLATION_SCHEMA_VERSION,
            id: id.to_string(),
            source: InstallationSource::Git {
                remote,
                revision: new_revision,
            },
        },
    )?;
    let warning = announce_change(id, "updated");
    Ok(UpdatedExtension {
        id: id.to_string(),
        changed: true,
        warning,
    })
}

/// Git installations named by their records, and records that could not be read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ListedGitInstallations {
    /// Git installation ids, in id order.
    pub(crate) ids: Vec<String>,
    /// `(label, error)` for a record that could not be read, in label order.
    pub(crate) failures: Vec<(String, String)>,
}

/// Lists Git installations from their records, not from a manifest scan.
///
/// `--all` updates this list. A checkout whose `extension.toml` cannot be scanned still has a
/// record, and omitting it would report that there was nothing to update. A record that cannot
/// be read is a failure, not an absence.
pub(crate) fn list_git_installations() -> Result<ListedGitInstallations, String> {
    let root = crate::config::extensions_dir_path();
    let records = root.join(CONTROL_DIRECTORY).join("installations");
    let entries = match fs::read_dir(&records) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ListedGitInstallations::default());
        }
        Err(error) => {
            return Err(format!(
                "Could not list extension installation records {}: {error}",
                records.display()
            ));
        }
    };
    let mut ids = std::collections::BTreeSet::new();
    let mut failures = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                failures.push((
                    records.display().to_string(),
                    format!("Could not list extension installation records: {error}"),
                ));
                continue;
            }
        };
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            failures.push((
                path.display().to_string(),
                "Extension installation record name is not valid UTF-8".to_string(),
            ));
            continue;
        };
        let Some(id) = name.strip_suffix(".toml").filter(|id| !id.is_empty()) else {
            continue;
        };
        match read_record(&root, id) {
            Ok(Some(record)) if matches!(record.source, InstallationSource::Git { .. }) => {
                ids.insert(record.id);
            }
            Ok(_) => {}
            Err(error) => failures.push((id.to_string(), error)),
        }
    }
    failures.sort_by(|left, right| left.0.cmp(&right.0));
    Ok(ListedGitInstallations {
        ids: ids.into_iter().collect(),
        failures,
    })
}

/// Whether an installation declares `id`, valid or not.
pub(crate) fn is_installed(id: &str) -> bool {
    crate::config::scan_extensions()
        .entries()
        .iter()
        .any(|entry| entry.id.as_deref() == Some(id))
}

/// Delete `id`'s state directory on this machine. `Ok(false)` when it had none.
pub(crate) fn purge_state(id: &str) -> Result<bool, String> {
    crate::config::validate_extension_installation_id(id)?;
    crate::platform::paths::remove_extension_state_dir(
        &crate::platform::paths::PlatformEnv::from_process(),
        id,
    )
    .map_err(|error| format!("Could not delete the state of `{id}`: {error}"))
}

pub(crate) fn remove(id: &str) -> Result<RemovedExtension, String> {
    crate::config::validate_extension_installation_id(id)?;
    let user = crate::config::read_user_extension_config()?;
    let root = crate::config::extensions_dir_path();
    ensure_storage_root(&root)?;
    let scan = crate::config::scan_extensions();
    if let Some(error) = scan.root_errors.first() {
        return Err(error.clone());
    }
    let matches = scan
        .entries()
        .into_iter()
        .filter(|entry| entry.id.as_deref() == Some(id))
        .collect::<Vec<_>>();
    let entry = match matches.as_slice() {
        [] => return Err(format!("Extension `{id}` is not installed")),
        [entry] => entry,
        _ => {
            return Err(format!(
                "Extension id `{id}` is declared by multiple installations; remove the conflict in {} first",
                root.display()
            ));
        }
    };
    let path = crate::platform::extensions::resolve_installation_path(&root, &entry.path)?;
    let linked = fs::symlink_metadata(&path)
        .map_err(|error| format!("Could not inspect extension {}: {error}", path.display()))?
        .file_type()
        .is_symlink();

    crate::platform::extensions::remove_installation(&root, &path)?;
    // The installation is gone whatever happens to its bookkeeping, so clients hear of it either way.
    let cleanup_warning = forget_removed(&root, id, user.disabled).err();
    let notify_warning = announce_change(id, "removed");
    let warning = match (notify_warning, cleanup_warning) {
        (Some(notify), Some(cleanup)) => Some(format!("{notify}\n{cleanup}")),
        (Some(w), None) | (None, Some(w)) => Some(w),
        (None, None) => None,
    };

    Ok(RemovedExtension {
        id: id.to_string(),
        linked,
        warning,
    })
}

/// The bookkeeping that outlives a removed installation: its source record and any disabled entry.
fn forget_removed(root: &Path, id: &str, disabled: Vec<String>) -> Result<(), String> {
    remove_record(root, id)?;
    if disabled.iter().any(|candidate| candidate.trim() == id) {
        let disabled = disabled
            .into_iter()
            .filter(|candidate| candidate.trim() != id)
            .collect::<Vec<_>>();
        crate::config::persist_extensions_disabled(&disabled).map_err(|error| {
            format!("Extension `{id}` was removed, but its disabled config entry remains: {error}")
        })?;
    }
    Ok(())
}

fn ensure_storage_root(root: &Path) -> Result<(), String> {
    let data_root = root
        .parent()
        .ok_or_else(|| format!("Extension storage has no parent: {}", root.display()))?;
    for directory in [data_root, root] {
        crate::platform::fs_security::ensure_private_dir(directory).map_err(|error| {
            format!(
                "Could not prepare extension storage {}: {error}",
                directory.display()
            )
        })?;
    }
    Ok(())
}

fn install_local(
    root: &Path,
    control: &Path,
    records: &Path,
    source: &Path,
    disabled: &[String],
) -> Result<InstalledExtension, String> {
    let staging = staging_path(control)?;
    if let Err(error) = crate::platform::extensions::copy_directory(source, &staging) {
        cleanup_staging(&staging);
        return Err(error);
    }
    let path = utf8_path(source, "Local extension source")?;
    finish_managed_install(
        root,
        records,
        staging,
        InstallationSource::Local { path },
        InstallKind::Local,
        disabled,
    )
}

fn install_git(
    root: &Path,
    control: &Path,
    records: &Path,
    remote: &str,
    expected_commit: Option<&str>,
    disabled: &[String],
) -> Result<InstalledExtension, String> {
    let staging = staging_path(control)?;
    let cloned = match expected_commit {
        Some(commit) => clone_git_at_commit(remote, &staging, commit),
        None => clone_git(remote, &staging),
    };
    if let Err(error) = cloned {
        cleanup_staging(&staging);
        return Err(error);
    }
    let revision = match git_revision(&staging) {
        Ok(revision) => revision,
        Err(error) => {
            cleanup_staging(&staging);
            return Err(error);
        }
    };
    finish_managed_install(
        root,
        records,
        staging,
        InstallationSource::Git {
            remote: remote.to_string(),
            revision,
        },
        InstallKind::Git,
        disabled,
    )
}

fn install_link(
    root: &Path,
    records: &Path,
    source: &Path,
    id: &str,
    disabled: &[String],
) -> Result<InstalledExtension, String> {
    reject_destination_conflict(root, records, id)?;
    let destination = root.join(id);
    crate::platform::extensions::create_directory_link(source, &destination)?;
    if let Err(error) = validate_installed_candidate(&destination, id) {
        let _ = crate::platform::extensions::remove_installation(root, &destination);
        return Err(error);
    }
    let record = InstallationRecord {
        schema_version: INSTALLATION_SCHEMA_VERSION,
        id: id.to_string(),
        source: InstallationSource::Link {
            path: utf8_path(source, "Linked extension source")?,
        },
    };
    complete_install(
        root,
        records,
        destination,
        record,
        InstallKind::Link,
        disabled,
    )
}

fn finish_managed_install(
    root: &Path,
    records: &Path,
    staging: PathBuf,
    source: InstallationSource,
    kind: InstallKind,
    disabled: &[String],
) -> Result<InstalledExtension, String> {
    let id = match validate_candidate(&staging) {
        Ok(id) => id,
        Err(error) => {
            cleanup_staging(&staging);
            return Err(error);
        }
    };
    reject_scan_errors_and_conflicts(root, Some(&id)).inspect_err(|_| cleanup_staging(&staging))?;
    reject_destination_conflict(root, records, &id).inspect_err(|_| cleanup_staging(&staging))?;
    let destination = root.join(&id);
    fs::rename(&staging, &destination).map_err(|error| {
        cleanup_staging(&staging);
        format!(
            "Could not move extension into {}: {error}",
            destination.display()
        )
    })?;
    if let Err(error) = validate_installed_candidate(&destination, &id) {
        let _ = crate::platform::extensions::remove_installation(root, &destination);
        return Err(error);
    }
    let record = InstallationRecord {
        schema_version: INSTALLATION_SCHEMA_VERSION,
        id,
        source,
    };
    complete_install(root, records, destination, record, kind, disabled)
}

fn complete_install(
    root: &Path,
    records: &Path,
    destination: PathBuf,
    record: InstallationRecord,
    kind: InstallKind,
    disabled: &[String],
) -> Result<InstalledExtension, String> {
    let id = record.id.clone();
    if let Err(error) = write_record(records, &record) {
        let _ = crate::platform::extensions::remove_installation(root, &destination);
        return Err(error);
    }
    if disabled.iter().any(|candidate| candidate.trim() == id) {
        let enabled = disabled
            .iter()
            .filter(|candidate| candidate.trim() != id)
            .cloned()
            .collect::<Vec<_>>();
        if let Err(error) = crate::config::persist_extensions_disabled(&enabled) {
            let _ = remove_record(root, &id);
            let _ = crate::platform::extensions::remove_installation(root, &destination);
            return Err(format!("Could not enable extension `{id}`: {error}"));
        }
    }
    Ok(InstalledExtension {
        id,
        destination,
        kind,
        warning: None,
    })
}

fn resolve_source(request: InstallRequest) -> Result<ResolvedSource, String> {
    match request {
        InstallRequest::Catalog { source, commit } => {
            if !is_git_url(&source) {
                return Err(format!(
                    "Invalid catalog extension source `{source}`: expected an HTTPS or SSH Git URL"
                ));
            }
            let commit = validate_catalog_commit(&commit)?;
            Ok(ResolvedSource::Git {
                remote: source,
                expected_commit: Some(commit),
            })
        }
        InstallRequest::Link(path) => {
            canonical_directory(&path, "Linked extension source").map(ResolvedSource::Link)
        }
        InstallRequest::Source(source) => {
            let path = Path::new(&source);
            match fs::symlink_metadata(path) {
                Ok(_) => {
                    canonical_directory(path, "Local extension source").map(ResolvedSource::Local)
                }
                // `InvalidFilename` alongside `NotFound` because a remote URL is not merely a path
                // that does not exist: on Windows `https://host/repo.git` is invalid path *syntax*,
                // and the OS answers `ERROR_INVALID_NAME` rather than "no such file". Read as a
                // failure to inspect the source, that refused every Git install on that platform
                // while the same command worked on Linux and macOS.
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidFilename
                    ) =>
                {
                    if is_git_url(&source) {
                        Ok(ResolvedSource::Git {
                            remote: source,
                            expected_commit: None,
                        })
                    } else {
                        Err(format!(
                            "Invalid extension source `{source}`: expected an existing local directory, an HTTPS Git URL, or an SSH Git URL"
                        ))
                    }
                }
                Err(error) => Err(format!(
                    "Could not inspect extension source {}: {error}",
                    path.display()
                )),
            }
        }
    }
}

fn canonical_directory(path: &Path, label: &str) -> Result<PathBuf, String> {
    let canonical = path
        .canonicalize()
        .map_err(|error| format!("Could not resolve {label} {}: {error}", path.display()))?;
    if !canonical.is_dir() {
        return Err(format!("{label} is not a directory: {}", path.display()));
    }
    utf8_path(&canonical, label)?;
    Ok(canonical)
}

fn is_git_url(source: &str) -> bool {
    if let Ok(url) = url::Url::parse(source)
        && matches!(url.scheme(), "https" | "ssh")
    {
        return url.host_str().is_some()
            && url.path() != "/"
            && !url.path().is_empty()
            && url.fragment().is_none();
    }
    let Some((user, host_and_path)) = source.split_once('@') else {
        return false;
    };
    let Some((host, path)) = host_and_path.split_once(':') else {
        return false;
    };
    !user.is_empty()
        && !host.is_empty()
        && !path.is_empty()
        && !source.chars().any(char::is_whitespace)
}

fn validate_candidate(path: &Path) -> Result<String, String> {
    let candidate = crate::config::check_extension(path);
    let info = candidate.info;
    if info.status != crate::config::ExtensionStatus::Loaded {
        let reason = if info.errors.is_empty() {
            info.status.as_str().to_string()
        } else {
            info.errors.join("; ")
        };
        return Err(format!(
            "Extension source {} is not installable: {reason}",
            path.display()
        ));
    }
    info.id
        .ok_or_else(|| format!("Extension source {} has no extension id", path.display()))
}

fn validate_installed_candidate(path: &Path, expected_id: &str) -> Result<(), String> {
    let actual_id = validate_candidate(path)?;
    if actual_id != expected_id {
        return Err(format!(
            "Installed extension id changed from `{expected_id}` to `{actual_id}`"
        ));
    }
    Ok(())
}

fn reject_scan_errors_and_conflicts(root: &Path, id: Option<&str>) -> Result<(), String> {
    let scan = crate::config::scan_extensions();
    if let Some(error) = scan.root_errors.first() {
        return Err(error.clone());
    }
    if let Some(id) = id
        && let Some(existing) = scan
            .entries()
            .into_iter()
            .find(|entry| entry.id.as_deref() == Some(id))
    {
        return Err(format!(
            "Extension id `{id}` is already installed at {}",
            existing.path
        ));
    }
    let metadata = root.join(CONTROL_DIRECTORY);
    if fs::symlink_metadata(&metadata).is_ok() && !metadata.is_dir() {
        return Err(format!(
            "Unsafe extension metadata destination: {} is not a directory",
            metadata.display()
        ));
    }
    Ok(())
}

fn reject_destination_conflict(root: &Path, records: &Path, id: &str) -> Result<(), String> {
    crate::config::validate_extension_installation_id(id)?;
    for path in [root.join(id), records.join(format!("{id}.toml"))] {
        match fs::symlink_metadata(&path) {
            Ok(_) => {
                return Err(format!(
                    "Extension installation destination already exists: {}",
                    path.display()
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!(
                    "Could not inspect installation destination {}: {error}",
                    path.display()
                ));
            }
        }
    }
    Ok(())
}

fn staging_path(control: &Path) -> Result<PathBuf, String> {
    let staging_root = control.join("staging");
    crate::platform::fs_security::ensure_private_dir(&staging_root).map_err(|error| {
        format!(
            "Could not prepare extension staging directory {}: {error}",
            staging_root.display()
        )
    })?;
    for _ in 0..100 {
        let sequence = NEXT_STAGING_ID.fetch_add(1, Ordering::Relaxed);
        let path = staging_root.join(format!("{}-{sequence}", std::process::id()));
        if !path.exists() {
            return Ok(path);
        }
    }
    Err("Could not allocate a unique extension staging directory".to_string())
}

fn cleanup_staging(path: &Path) {
    if fs::symlink_metadata(path).is_ok() {
        let _ = fs::remove_dir_all(path);
    }
}

fn clone_git(remote: &str, destination: &Path) -> Result<(), String> {
    let mut command = Command::new("git");
    command.arg("clone").arg("--").arg(remote).arg(destination);
    let output = non_interactive_git(&mut command)
        .output()
        .map_err(|error| format!("Could not run `git clone`: {error}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "Could not clone Git extension from `{remote}`: {}",
            command_failure(&output)
        ))
    }
}

fn clone_git_at_commit(remote: &str, destination: &Path, commit: &str) -> Result<(), String> {
    let mut clone = Command::new("git");
    clone
        .arg("clone")
        .arg("--no-checkout")
        .arg("--")
        .arg(remote)
        .arg(destination);
    let output = non_interactive_git(&mut clone)
        .output()
        .map_err(|error| format!("Could not run `git clone`: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "Could not clone Git extension from `{remote}`: {}",
            command_failure(&output)
        ));
    }

    let output = Command::new("git")
        .arg("-C")
        .arg(destination)
        .args(["checkout", "--detach", "--force", commit, "--"])
        .output()
        .map_err(|error| format!("Could not check out catalog extension commit: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "Could not check out catalog extension commit `{commit}`: {}",
            command_failure(&output)
        ));
    }
    let actual = git_revision(destination)?;
    if actual != commit {
        return Err(format!(
            "Catalog extension commit changed from `{commit}` to `{actual}` during installation"
        ));
    }
    Ok(())
}

fn remote_head(remote: &str) -> Result<String, String> {
    let mut command = Command::new("git");
    command
        .args(["ls-remote", "--exit-code", "--"])
        .arg(remote)
        .arg("HEAD");
    let output = non_interactive_git(&mut command)
        .output()
        .map_err(|error| format!("Could not run `git ls-remote`: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "Could not check Git extension remote `{remote}`: {}",
            command_failure(&output)
        ));
    }
    let stdout = String::from_utf8(output.stdout)
        .map_err(|_| "Git returned a non-UTF-8 remote revision".to_string())?;
    let revision = stdout
        .split_whitespace()
        .next()
        .ok_or_else(|| format!("Git remote `{remote}` did not report HEAD"))?;
    validate_git_revision(revision, "remote")
}

/// Longest remote version shown, in characters. Matches the discovery index's `version` bound.
const MAX_REMOTE_VERSION_CHARS: usize = 64;

fn remote_manifest_version(root: &Path, remote: &str) -> Result<Option<String>, String> {
    let staging = staging_path(&root.join(CONTROL_DIRECTORY))?;
    let manifest = shallow_manifest(remote, &staging);
    cleanup_staging(&staging);
    Ok(manifest_version(&manifest?))
}

fn shallow_manifest(remote: &str, destination: &Path) -> Result<String, String> {
    let mut clone = Command::new("git");
    clone
        .args(["clone", "--quiet", "--depth", "1", "--no-checkout", "--"])
        .arg(remote)
        .arg(destination);
    let output = non_interactive_git(&mut clone)
        .output()
        .map_err(|error| format!("Could not run `git clone`: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "Could not fetch Git extension from `{remote}`: {}",
            command_failure(&output)
        ));
    }
    let output = Command::new("git")
        .arg("-C")
        .arg(destination)
        .args(["show", "HEAD:extension.toml"])
        .output()
        .map_err(|error| format!("Could not run `git show`: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "Could not read the remote extension manifest: {}",
            command_failure(&output)
        ));
    }
    String::from_utf8(output.stdout)
        .map_err(|_| "The remote extension manifest is not UTF-8".to_string())
}

fn manifest_version(manifest: &str) -> Option<String> {
    let manifest: toml::Table = manifest.parse().ok()?;
    let version = manifest.get("extension")?.get("version")?.as_str()?.trim();
    (!version.is_empty()
        && version.chars().count() <= MAX_REMOTE_VERSION_CHARS
        && !version.chars().any(char::is_control))
    .then(|| version.to_string())
}

fn non_interactive_git(command: &mut Command) -> &mut Command {
    command.env("GIT_TERMINAL_PROMPT", "0")
}

fn reject_dirty_checkout(repository: &Path, id: &str) -> Result<(), String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repository)
        .args(["status", "--porcelain", "--untracked-files=all"])
        .output()
        .map_err(|error| format!("Could not inspect Git extension `{id}`: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "Could not inspect Git extension `{id}`: {}",
            command_failure(&output)
        ));
    }
    if output.stdout.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "Git extension `{id}` has local changes; refusing to replace its managed checkout"
        ))
    }
}

fn git_revision(repository: &Path) -> Result<String, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repository)
        .args(["rev-parse", "--verify", "HEAD"])
        .output()
        .map_err(|error| format!("Could not inspect cloned Git revision: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "Could not inspect cloned Git revision: {}",
            command_failure(&output)
        ));
    }
    let revision = String::from_utf8(output.stdout)
        .map_err(|_| "Git returned a non-UTF-8 revision".to_string())?
        .trim()
        .to_string();
    validate_git_revision(&revision, "installed")
}

fn validate_git_revision(revision: &str, label: &str) -> Result<String, String> {
    if revision.len() >= 40
        && revision
            .chars()
            .all(|character| character.is_ascii_hexdigit())
    {
        Ok(revision.to_string())
    } else {
        Err(format!(
            "Git returned an invalid {label} revision `{revision}`"
        ))
    }
}

fn validate_catalog_commit(commit: &str) -> Result<String, String> {
    if commit.len() == 40
        && commit
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        Ok(commit.to_string())
    } else {
        Err(format!("Invalid catalog extension commit `{commit}`"))
    }
}

fn command_failure(output: &std::process::Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stderr = stderr.trim();
    if stderr.is_empty() {
        output.status.code().map_or_else(
            || "process terminated by a signal".to_string(),
            |code| format!("exit status {code}"),
        )
    } else {
        stderr.to_string()
    }
}

fn utf8_path(path: &Path, label: &str) -> Result<String, String> {
    path.to_str()
        .map(str::to_string)
        .ok_or_else(|| format!("{label} path is not valid UTF-8: {}", path.display()))
}

fn required_git_record(root: &Path, id: &str) -> Result<InstallationRecord, String> {
    crate::config::validate_extension_installation_id(id)?;
    let record = read_record(root, id)?
        .ok_or_else(|| format!("Extension `{id}` is not a Rozi-managed Git installation"))?;
    if matches!(record.source, InstallationSource::Git { .. }) {
        Ok(record)
    } else {
        Err(format!(
            "Extension `{id}` is not a Rozi-managed Git installation"
        ))
    }
}

fn read_record(root: &Path, id: &str) -> Result<Option<InstallationRecord>, String> {
    let path = record_path(root, id);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(format!(
                "Could not inspect extension source metadata {}: {error}",
                path.display()
            ));
        }
    };
    if !metadata.file_type().is_file() {
        return Err(format!(
            "Extension source metadata is not a regular file: {}",
            path.display()
        ));
    }
    let text = fs::read_to_string(&path).map_err(|error| {
        format!(
            "Could not read extension source metadata {}: {error}",
            path.display()
        )
    })?;
    let record: InstallationRecord = toml::from_str(&text).map_err(|error| {
        format!(
            "Could not parse extension source metadata {}: {error}",
            path.display()
        )
    })?;
    if record.schema_version != INSTALLATION_SCHEMA_VERSION {
        return Err(format!(
            "Unsupported extension source metadata schema {} in {}",
            record.schema_version,
            path.display()
        ));
    }
    if record.id != id {
        return Err(format!(
            "Extension source metadata {} belongs to `{}` instead of `{id}`",
            path.display(),
            record.id
        ));
    }
    Ok(Some(record))
}

fn replace_git_installation(
    root: &Path,
    control: &Path,
    destination: &Path,
    staging: PathBuf,
    record: InstallationRecord,
) -> Result<(), String> {
    let backup = staging_path(control).inspect_err(|_| cleanup_staging(&staging))?;
    fs::rename(destination, &backup).map_err(|error| {
        cleanup_staging(&staging);
        format!(
            "Could not preserve the current extension checkout {}: {error}",
            destination.display()
        )
    })?;
    if let Err(error) = fs::rename(&staging, destination) {
        let rollback = fs::rename(&backup, destination);
        cleanup_staging(&staging);
        return match rollback {
            Ok(()) => Err(format!(
                "Could not replace extension checkout {}: {error}",
                destination.display()
            )),
            Err(rollback_error) => Err(format!(
                "Could not replace extension checkout {}: {error}; restoring the previous checkout also failed: {rollback_error}",
                destination.display()
            )),
        };
    }
    if let Err(error) = replace_record(root, &record) {
        let _ = crate::platform::extensions::remove_installation(root, destination);
        return match fs::rename(&backup, destination) {
            Ok(()) => Err(error),
            Err(rollback_error) => Err(format!(
                "{error}; restoring the previous checkout also failed: {rollback_error}"
            )),
        };
    }
    cleanup_staging(&backup);
    Ok(())
}

fn replace_record(root: &Path, record: &InstallationRecord) -> Result<(), String> {
    let path = record_path(root, &record.id);
    let records = path
        .parent()
        .ok_or_else(|| format!("Extension metadata path has no parent: {}", path.display()))?;
    let temporary = unique_path(records, &format!(".{}.new", record.id))?;
    let backup = unique_path(records, &format!(".{}.old", record.id))?;
    let text = toml::to_string(record)
        .map_err(|error| format!("Could not encode extension source metadata: {error}"))?;
    crate::platform::fs_security::write_private_file(&temporary, text.as_bytes()).map_err(
        |error| {
            format!(
                "Could not write extension source metadata {}: {error}",
                temporary.display()
            )
        },
    )?;
    if let Err(error) = fs::rename(&path, &backup) {
        let _ = fs::remove_file(&temporary);
        return Err(format!(
            "Could not preserve extension source metadata {}: {error}",
            path.display()
        ));
    }
    if let Err(error) = fs::rename(&temporary, &path) {
        let rollback = fs::rename(&backup, &path);
        let _ = fs::remove_file(&temporary);
        return match rollback {
            Ok(()) => Err(format!(
                "Could not replace extension source metadata {}: {error}",
                path.display()
            )),
            Err(rollback_error) => Err(format!(
                "Could not replace extension source metadata {}: {error}; restoring the previous record also failed: {rollback_error}",
                path.display()
            )),
        };
    }
    let _ = fs::remove_file(backup);
    Ok(())
}

fn unique_path(parent: &Path, prefix: &str) -> Result<PathBuf, String> {
    for _ in 0..100 {
        let sequence = NEXT_STAGING_ID.fetch_add(1, Ordering::Relaxed);
        let path = parent.join(format!("{prefix}-{}-{sequence}", std::process::id()));
        if fs::symlink_metadata(&path).is_err() {
            return Ok(path);
        }
    }
    Err(format!(
        "Could not allocate a temporary path in {}",
        parent.display()
    ))
}

fn write_record(records: &Path, record: &InstallationRecord) -> Result<(), String> {
    let text = toml::to_string(record)
        .map_err(|error| format!("Could not encode extension source metadata: {error}"))?;
    let path = records.join(format!("{}.toml", record.id));
    crate::platform::fs_security::write_private_file(&path, text.as_bytes()).map_err(|error| {
        format!(
            "Could not write extension source metadata {}: {error}",
            path.display()
        )
    })
}

fn record_path(root: &Path, id: &str) -> PathBuf {
    root.join(CONTROL_DIRECTORY)
        .join("installations")
        .join(format!("{id}.toml"))
}

fn remove_record(root: &Path, id: &str) -> Result<(), String> {
    let path = record_path(root, id);
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!(
            "Could not remove extension source metadata {}: {error}",
            path.display()
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(repository: &Path, arguments: &[&str]) -> std::process::Output {
        Command::new("git")
            .arg("-C")
            .arg(repository)
            .args(arguments)
            .output()
            .unwrap()
    }

    #[test]
    fn git_source_detection_accepts_https_and_ssh_forms_only() {
        for source in [
            "https://github.com/user/extension.git",
            "ssh://git@github.com/user/extension.git",
            "git@github.com:user/extension.git",
        ] {
            assert!(is_git_url(source), "rejected {source}");
        }
        for source in [
            "http://github.com/user/extension.git",
            "ftp://github.com/user/extension.git",
            "github.com/user/extension",
            "git@github.com:",
        ] {
            assert!(!is_git_url(source), "accepted {source}");
        }
    }

    #[test]
    fn git_metadata_round_trips_the_remote_and_revision() {
        let record = InstallationRecord {
            schema_version: INSTALLATION_SCHEMA_VERSION,
            id: "git-tools".to_string(),
            source: InstallationSource::Git {
                remote: "git@github.com:user/git-tools.git".to_string(),
                revision: "0123456789012345678901234567890123456789".to_string(),
            },
        };
        let text = toml::to_string(&record).unwrap();
        let decoded: InstallationRecord = toml::from_str(&text).unwrap();
        assert_eq!(decoded, record);
    }

    #[test]
    fn catalog_commits_are_exact_lowercase_object_ids() {
        let valid = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(validate_catalog_commit(valid).unwrap(), valid);
        for invalid in [
            "main",
            "HEAD",
            "0123456",
            "A123456789abcdef0123456789abcdef01234567",
        ] {
            assert!(
                validate_catalog_commit(invalid).is_err(),
                "accepted {invalid}"
            );
        }
    }

    #[test]
    fn catalog_clone_checks_out_the_indexed_commit() {
        let source = tempfile::tempdir().unwrap();
        assert!(git(source.path(), &["init", "--quiet"]).status.success());
        assert!(
            git(source.path(), &["config", "user.name", "Rozi test"])
                .status
                .success()
        );
        assert!(
            git(
                source.path(),
                &["config", "user.email", "test@example.invalid"]
            )
            .status
            .success()
        );
        fs::write(source.path().join("value"), "first").unwrap();
        assert!(git(source.path(), &["add", "value"]).status.success());
        assert!(
            git(source.path(), &["commit", "--quiet", "-m", "first"])
                .status
                .success()
        );
        let first = git_revision(source.path()).unwrap();
        fs::write(source.path().join("value"), "second").unwrap();
        assert!(
            git(source.path(), &["commit", "--quiet", "-am", "second"])
                .status
                .success()
        );

        let parent = tempfile::tempdir().unwrap();
        let destination = parent.path().join("clone");
        clone_git_at_commit(source.path().to_str().unwrap(), &destination, &first).unwrap();
        assert_eq!(git_revision(&destination).unwrap(), first);
        assert_eq!(
            fs::read_to_string(destination.join("value")).unwrap(),
            "first"
        );
    }

    #[test]
    fn shallow_manifest_reads_the_remote_head_without_a_checkout() {
        let source = tempfile::tempdir().unwrap();
        assert!(git(source.path(), &["init", "--quiet"]).status.success());
        assert!(
            git(source.path(), &["config", "user.name", "Rozi test"])
                .status
                .success()
        );
        assert!(
            git(
                source.path(),
                &["config", "user.email", "test@example.invalid"]
            )
            .status
            .success()
        );
        let manifest = "[extension]\nid = \"git-tools\"\nversion = \"0.2.2\"\n";
        fs::write(source.path().join("extension.toml"), manifest).unwrap();
        assert!(
            git(source.path(), &["add", "extension.toml"])
                .status
                .success()
        );
        assert!(
            git(source.path(), &["commit", "--quiet", "-m", "release"])
                .status
                .success()
        );

        let parent = tempfile::tempdir().unwrap();
        let destination = parent.path().join("probe");
        let read = shallow_manifest(source.path().to_str().unwrap(), &destination).unwrap();
        assert_eq!(read, manifest);
        assert!(!destination.join("extension.toml").exists());
        assert_eq!(manifest_version(&read).as_deref(), Some("0.2.2"));
    }

    #[test]
    fn manifest_version_rejects_values_unfit_for_a_picker_row() {
        assert_eq!(
            manifest_version("[extension]\nversion = \" 1.0.0 \"\n").as_deref(),
            Some("1.0.0")
        );
        for manifest in [
            "[extension]\nid = \"git-tools\"\n",
            "[extension]\nversion = \"\"\n",
            "[extension]\nversion = 2\n",
            "[extension]\nversion = \"1.0\\u001b[31m\"\n",
            "version = \"1.0.0\"\n",
            "not toml",
        ] {
            assert_eq!(manifest_version(manifest), None, "accepted {manifest:?}");
        }
        let long = format!("[extension]\nversion = \"{}\"\n", "9".repeat(65));
        assert_eq!(manifest_version(&long), None);
    }
}
