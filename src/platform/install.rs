//! Thin rozi adapters over `relswap::install`.
//!
//! Path policy (`PlatformEnv` / XDG) stays here; the durable activation engine lives in `relswap`.

use std::sync::Arc;

use crate::platform::paths::{self, PlatformEnv};
use crate::release_app::{ROZI, ROZI_DESKTOP};
use relswap::{Installation, NoFaultInjector, ProgressObserver, UreqDownloader};

mod desktop;
pub(crate) use desktop::{
    DesktopRollback, adopt_existing as adopt_existing_desktop,
    finalize_activation as finalize_desktop_activation, install as install_desktop,
    is_installed as is_desktop_installed, plan_rollback as plan_desktop_rollback,
    seed_version as desktop_seed_version,
};

/// Production constructor using the platform's managed data and command paths.
pub fn from_platform_env(env: &PlatformEnv) -> Installation<UreqDownloader> {
    Installation::new(
        &ROZI,
        paths::data_dir(env),
        paths::managed_command_path(env),
        UreqDownloader::new(),
        NoFaultInjector,
    )
}

/// Production constructor using the process environment snapshot.
pub fn from_process() -> Installation<UreqDownloader> {
    from_platform_env(&PlatformEnv::from_process())
}

/// A managed installation whose downloads report progress to `observer`.
///
/// Same engine and same transport as [`from_platform_env`] - only the reporting differs. That is
/// the point of taking this from `relswap` rather than implementing `Downloader` here: a local
/// implementation would also own a copy of relswap's TLS, redirect, and timeout policy, and
/// getting `RootCerts::PlatformVerifier` wrong in such a copy is what broke every managed install
/// in 0.0.3.
pub fn from_platform_env_with_progress(
    env: &PlatformEnv,
    observer: Arc<dyn ProgressObserver>,
) -> Installation<UreqDownloader> {
    Installation::new(
        &ROZI,
        paths::data_dir(env),
        paths::managed_command_path(env),
        UreqDownloader::with_progress(observer),
        NoFaultInjector,
    )
}

/// Progress-reporting constructor using the process environment snapshot.
pub fn from_process_with_progress(
    observer: Arc<dyn ProgressObserver>,
) -> Installation<UreqDownloader> {
    from_platform_env_with_progress(&PlatformEnv::from_process(), observer)
}

/// Production constructor for the managed `rozi-desktop` installation.
///
/// Adoption is enabled so an existing macOS `.app` bundle (from a DMG) or Windows MSI-owned
/// launcher (`%LOCALAPPDATA%\rozi-desktop\bin\rozi-desktop.exe`) can transition into managed
/// updates without replacing unrelated files.
pub fn desktop_from_platform_env(env: &PlatformEnv) -> Installation<UreqDownloader> {
    Installation::new(
        &ROZI_DESKTOP,
        paths::desktop_data_dir(env),
        paths::resolve_desktop_command_path(env),
        UreqDownloader::new(),
        NoFaultInjector,
    )
    .with_adopt_existing(true)
}

/// Production constructor for the managed `rozi-desktop` installation from process environment.
pub fn desktop_from_process() -> Installation<UreqDownloader> {
    desktop_from_platform_env(&PlatformEnv::from_process())
}

/// Progress-reporting constructor for the managed `rozi-desktop` installation.
pub fn desktop_from_platform_env_with_progress(
    env: &PlatformEnv,
    observer: Arc<dyn ProgressObserver>,
) -> Installation<UreqDownloader> {
    Installation::new(
        &ROZI_DESKTOP,
        paths::desktop_data_dir(env),
        paths::resolve_desktop_command_path(env),
        UreqDownloader::with_progress(observer),
        NoFaultInjector,
    )
    .with_adopt_existing(true)
}

/// Progress-reporting constructor for `rozi-desktop` using the process environment snapshot.
pub fn desktop_from_process_with_progress(
    observer: Arc<dyn ProgressObserver>,
) -> Installation<UreqDownloader> {
    desktop_from_platform_env_with_progress(&PlatformEnv::from_process(), observer)
}

/// Versions currently in use by this process or by running local session servers.
///
/// Returns `None` when discovery fails or when any running local session server could not report
/// its version (for example, it was busy or predates version reporting), signalling the caller to
/// skip pruning rather than risk deleting a version still in use.
pub(crate) fn in_use_versions() -> Option<Vec<semver::Version>> {
    let mut keep = Vec::new();
    if let Ok(running) = semver::Version::parse(env!("CARGO_PKG_VERSION")) {
        keep.push(running);
    }
    let sessions = crate::session::discovery::discover_sessions().ok()?;
    for session in sessions {
        match session.status {
            crate::session::discovery::DiscoveredSessionStatus::Running {
                rozi_version: Some(version),
                ..
            } => {
                let parsed = semver::Version::parse(version.trim()).ok()?;
                if !keep.contains(&parsed) {
                    keep.push(parsed);
                }
            }
            crate::session::discovery::DiscoveredSessionStatus::Running {
                rozi_version: None,
                ..
            }
            | crate::session::discovery::DiscoveredSessionStatus::Busy
            | crate::session::discovery::DiscoveredSessionStatus::Unknown => {
                return None;
            }
            crate::session::discovery::DiscoveredSessionStatus::Restorable
            | crate::session::discovery::DiscoveredSessionStatus::Unreadable
            | crate::session::discovery::DiscoveredSessionStatus::LastSeen { .. } => {}
        }
    }
    Some(keep)
}

/// Remove retained versions that are neither active, previous, nor used by any running server.
pub(crate) fn prune_unused_versions(installation: &Installation<UreqDownloader>) {
    let Some(keep) = in_use_versions() else {
        return;
    };
    let _ = installation.prune_versions(&keep);
}

/// Phrases a failed download carries when the machine simply is not online. `relswap` reports
/// every download failure as one string, so this is the only way to tell "offline" from a bad
/// response.
const OFFLINE_MARKERS: &[&str] = &[
    "name resolution",
    "lookup address",
    "failed to lookup",
    "network is unreachable",
    "connection refused",
    "connection reset",
    "timed out",
    "no route to host",
];

/// What went wrong, for a person: being offline reads as an instruction instead of a stack of
/// nested library errors; anything else keeps its detail.
pub fn describe_error(error: &InstallError) -> String {
    if let InstallError::Release(relswap::ReleaseError::Download(detail)) = error {
        let detail = detail.to_ascii_lowercase();
        if OFFLINE_MARKERS.iter().any(|marker| detail.contains(marker)) {
            return "could not reach the release server - check your internet connection and try again"
                .to_string();
        }
    }
    error.to_string()
}

/// Like [`describe_error`], with macOS App Management permission guidance when modifying an app
/// bundle in `/Applications` is denied.
pub fn describe_desktop_error(error: &InstallError) -> String {
    #[cfg(target_os = "macos")]
    if let InstallError::Io(io_error) = error
        && io_error.kind() == std::io::ErrorKind::PermissionDenied
    {
        return "macOS blocked modifying the app bundle from this process - run Update rozi inside the Rozi app or grant App Management access to your terminal"
            .to_string();
    }
    describe_error(error)
}

pub use relswap::{
    ActivationBoundary, ActivationResult, CheckResult, FaultInjector, FaultPoint, InstallError,
    InstallState, LauncherMetadata, LauncherOwnership, Manager, PendingActivation, VersionState,
};
