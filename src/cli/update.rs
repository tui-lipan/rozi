//! Managed-installation subcommands: `install`, `update`, and the startup recovery a managed
//! binary runs before anything else.

use super::args::UpdateCommand;
use super::output::{OutputStyles, OutputTone};
use crate::platform::install::InstallError;
use crate::platform::install_source::InstallSource;

pub(crate) fn recover_managed_installation() -> std::result::Result<(), String> {
    crate::platform::install::from_process()
        .recover_if_managed()
        .map(|_| ())
        .map_err(|error| format!("managed installation recovery failed: {error}"))
}

pub(crate) fn run_install_cli() -> std::result::Result<(), String> {
    let styles = OutputStyles::detect();
    let installation = crate::platform::install::from_process();
    let result = installation
        .install()
        .map_err(|error| format!("installation failed: {error}"))?;
    if result.changed {
        println!(
            "{} rozi {}",
            styles.paint("Installed", OutputTone::Success),
            styles.paint(&format!("v{}", result.version), OutputTone::Accent)
        );
    } else {
        println!(
            "rozi {} is already installed and verified",
            styles.paint(&format!("v{}", result.version), OutputTone::Accent)
        );
    }
    println!(
        "{}  {}",
        styles.paint("Command", OutputTone::Muted),
        installation.command_path().display()
    );
    Ok(())
}

/// Name what owns an install `relswap` does not.
///
/// `relswap` refuses these correctly but can only say "managed installation is not present", which
/// tells the user what did not happen and nothing about what would. Reaching the real command is
/// the entire point of detecting the channel.
fn unmanaged_channel_clause() -> String {
    let source = crate::platform::install_source::detect_current();
    match source.upgrade_command() {
        Some(command) => format!(
            "this rozi was installed with {}, which owns its updates - run: {command}",
            source.label()
        ),
        None if source == InstallSource::SystemPackage => {
            "this rozi is owned by a system package manager, which owns its updates".to_string()
        }
        None => {
            "this rozi was not installed by its managed installer - see https://rozi.tui-lipan.dev"
                .to_string()
        }
    }
}

pub(crate) fn run_update_cli(command: UpdateCommand) -> std::result::Result<(), String> {
    let styles = OutputStyles::detect();
    let installation = crate::platform::install::from_process();
    match command {
        UpdateCommand::Check => {
            let result = installation
                .check_latest()
                .map_err(|error| describe_failure("update check failed", &error))?;
            let running = semver::Version::parse(env!("CARGO_PKG_VERSION"))
                .map_err(|error| format!("invalid running version: {error}"))?;
            let current = result.current.as_ref().unwrap_or(&running);
            // `result.managed` is the authority on whether `rozi update` can act; the detected
            // channel only names what does own this install when it cannot.
            let channel = (!result.managed).then(crate::platform::install_source::detect_current);
            println!(
                "{}  {} ({})",
                styles.paint("Current", OutputTone::Muted),
                styles.paint(&format!("v{current}"), OutputTone::Accent),
                match channel {
                    None => "managed",
                    // Detection disagreeing with the engine is not a licence to claim this install
                    // is managed: the engine already said it cannot act on it.
                    Some(InstallSource::Managed) => InstallSource::Unknown.label(),
                    Some(source) => source.label(),
                }
            );
            println!(
                "{}   {}",
                styles.paint("Latest", OutputTone::Muted),
                styles.paint(&format!("v{}", result.latest), OutputTone::Accent)
            );
            let (status, tone) = if result.latest > *current {
                ("update available", OutputTone::Warning)
            } else if result.latest == *current {
                ("up to date", OutputTone::Success)
            } else {
                ("running version is newer", OutputTone::Warning)
            };
            println!(
                "{}   {}",
                styles.paint("Status", OutputTone::Muted),
                styles.paint(status, tone)
            );
            // Only worth printing when there is something to act on: an install this engine does
            // not own, and a newer version to move to.
            if let Some(command) = channel.and_then(InstallSource::upgrade_command)
                && result.latest > *current
            {
                println!(
                    "{}   {}",
                    styles.paint("Update", OutputTone::Muted),
                    styles.paint(command, OutputTone::Accent)
                );
            }
        }
        UpdateCommand::Apply => {
            // The archive is several megabytes and used to arrive in silence. A streaming
            // downloader draws one rewritten row while it lands, then erases it so the outcome
            // below is what stays in the scrollback.
            let row = std::sync::Arc::new(crate::platform::progress::StatusRow::new("Downloading"));
            let result = crate::platform::install::from_process_with_progress(row.clone())
                .update()
                .inspect(|_| row.finish())
                .inspect_err(|_| row.finish())
                .map_err(|error| match error {
                    InstallError::Unmanaged => unmanaged_channel_clause(),
                    error => describe_failure("update failed", &error),
                })?;
            if result.changed {
                println!(
                    "{} rozi to {}",
                    styles.paint("Updated", OutputTone::Success),
                    styles.paint(&format!("v{}", result.version), OutputTone::Accent)
                );
            } else {
                println!(
                    "rozi {} is {}",
                    styles.paint(&format!("v{}", result.version), OutputTone::Accent),
                    styles.paint("up to date", OutputTone::Success)
                );
            }
            // This process still contains the old embedded skill. Ask the newly activated
            // command for its document, then reconcile only recorded, unchanged installations.
            report_skill_refresh(
                installation.command_path(),
                &result.version.to_string(),
                styles,
            );
            crate::platform::install::prune_unused_versions(&installation);

            // When the native desktop app is also installed on this host, keep it updated to the
            // same release alongside the managed CLI.
            let env = crate::platform::paths::PlatformEnv::from_process();
            if crate::platform::install::is_desktop_installed(&env) {
                let desktop_row = std::sync::Arc::new(crate::platform::progress::StatusRow::new(
                    "Downloading desktop",
                ));
                let desktop = crate::platform::install::desktop_from_platform_env_with_progress(
                    &env,
                    desktop_row.clone(),
                );
                crate::platform::install::adopt_existing_desktop(&env, &desktop);
                let desktop_result = desktop
                    .install_version(result.version.clone())
                    .inspect(|_| desktop_row.finish())
                    .inspect_err(|_| desktop_row.finish());
                match desktop_result {
                    Ok(desktop_activation) => {
                        if let Err(error) =
                            crate::platform::install::finalize_desktop_activation(&env, &desktop)
                        {
                            eprintln!(
                                "{}",
                                styles.paint(
                                    &format!("Desktop integration warning: {error}"),
                                    OutputTone::Warning,
                                )
                            );
                        }
                        if desktop_activation.changed {
                            println!(
                                "{} rozi-desktop to {}",
                                styles.paint("Updated", OutputTone::Success),
                                styles.paint(
                                    &format!("v{}", desktop_activation.version),
                                    OutputTone::Accent
                                )
                            );
                        }
                    }
                    Err(error) => {
                        let detail = crate::platform::install::describe_desktop_error(&error);
                        eprintln!(
                            "{}",
                            styles.paint(
                                &format!("Desktop update warning: {detail}"),
                                OutputTone::Warning,
                            )
                        );
                    }
                }
            }
        }
        UpdateCommand::Rollback => {
            let result = installation.rollback().map_err(|error| match error {
                InstallError::Unmanaged => format!(
                    "rollback needs a managed install; {}",
                    unmanaged_channel_clause()
                ),
                error => format!("rollback failed: {error}"),
            })?;
            println!(
                "{} rozi to {}",
                styles.paint("Rolled back", OutputTone::Success),
                styles.paint(&format!("v{}", result.version), OutputTone::Accent)
            );
            report_skill_refresh(
                installation.command_path(),
                &result.version.to_string(),
                styles,
            );
            rollback_desktop(&result.version, styles);
        }
    }
    Ok(())
}

/// Bring a managed desktop app to `target`, the release the CLI just rolled back to - never further.
fn rollback_desktop(target: &semver::Version, styles: OutputStyles) {
    use crate::platform::install::DesktopRollback;
    let env = crate::platform::paths::PlatformEnv::from_process();
    if !crate::platform::install::is_desktop_installed(&env) {
        return;
    }
    let desktop = crate::platform::install::desktop_from_platform_env(&env);
    let warn = |detail: &str| {
        eprintln!(
            "{}",
            styles.paint(
                &format!("Desktop rollback warning: {detail}"),
                OutputTone::Warning
            )
        );
    };
    let active = match desktop.current_state() {
        Ok(Some(state)) => state.active,
        Ok(None) => return,
        Err(error) => {
            return warn(&crate::platform::install::describe_desktop_error(&error));
        }
    };
    let Some(active) = active else { return };
    let retained = desktop.installed_versions().unwrap_or_default();
    let seed = crate::platform::install::desktop_seed_version(&env);
    match crate::platform::install::plan_desktop_rollback(&active, target, &retained, seed.as_ref())
    {
        DesktopRollback::AlreadyThere => {}
        DesktopRollback::Keep(reason) => warn(&reason),
        DesktopRollback::RollBackTo(version) => match desktop.rollback_to(version) {
            Ok(rolled) => {
                if let Err(error) =
                    crate::platform::install::finalize_desktop_activation(&env, &desktop)
                {
                    warn(&error);
                }
                println!(
                    "{} rozi-desktop to {}",
                    styles.paint("Rolled back", OutputTone::Success),
                    styles.paint(&format!("v{}", rolled.version), OutputTone::Accent)
                );
            }
            Err(error) => warn(&crate::platform::install::describe_desktop_error(&error)),
        },
    }
}

/// `prefix: error`, with being offline read as an instruction rather than nested library errors.
fn describe_failure(prefix: &str, error: &InstallError) -> String {
    format!(
        "{prefix}: {}",
        crate::platform::install::describe_error(error)
    )
}

fn report_skill_refresh(command_path: &std::path::Path, version: &str, styles: OutputStyles) {
    if let Err(error) = refresh_skills(command_path, version) {
        eprintln!(
            "{}",
            styles.paint(
                &format!("Skill refresh warning: {error}"),
                OutputTone::Warning
            )
        );
    }
}

fn refresh_skills(command_path: &std::path::Path, version: &str) -> Result<(), String> {
    let report = crate::skill::refresh_after_update(command_path, version)?;
    for path in report.refreshed {
        println!("Updated Rozi skill: {}", path.display());
    }
    for path in report.modified {
        eprintln!(
            "Skill refresh warning: {} was modified locally; left unchanged (use `rozi skill install --force` in that scope)",
            path.display()
        );
    }
    for path in report.untracked {
        eprintln!(
            "Skill refresh warning: {} predates skill tracking; left unchanged (use `rozi skill install --force` in that scope)",
            path.display()
        );
    }
    for (path, error) in report.failed {
        eprintln!(
            "Skill refresh warning: could not update {}: {error}",
            path.display()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use relswap::ReleaseError;

    #[test]
    fn offline_download_reads_as_connection_advice() {
        let error = InstallError::Release(ReleaseError::Download(
            "io: failed to lookup address information: Temporary failure in name resolution".into(),
        ));
        assert_eq!(
            describe_failure("update failed", &error),
            "update failed: could not reach the release server - check your internet connection and try again"
        );
    }

    #[test]
    fn other_download_failures_keep_their_detail() {
        let error = InstallError::Release(ReleaseError::Download("http status: 404".into()));
        assert_eq!(
            describe_failure("update failed", &error),
            "update failed: release verification error: release download error: http status: 404"
        );
    }
}
