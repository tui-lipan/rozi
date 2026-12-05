//! Per-user Linux desktop installation. The launcher selects a complete, verified release pair.

use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

use relswap::fs::executable::sync_dir;
use relswap::{FileDigest, Target, UreqDownloader, extract_archive, fetch_exact_metadata};
use semver::Version;
use url::Url;

use crate::platform::{fs_security, paths, persist};
use crate::release_app::{ROZI, ROZI_DESKTOP};

const LAUNCHER: &str = "dev.tui_lipan.rozi.desktop";
const ICON: &str = "dev.tui_lipan.rozi.svg";
const LAUNCHER_TEMPLATE: &str =
    include_str!("../../../packaging/desktop/dev.tui_lipan.rozi.desktop");
const ICON_BYTES: &[u8] = include_bytes!("../../../docs/public/logo.svg");

pub(crate) fn install() -> Result<(), String> {
    let env = paths::PlatformEnv::from_process();
    if env.rozi_runtime_dir.is_some() {
        return Err(
            "desktop installation requires the regular user data directory. Rerun without --runtime-dir or ROZI_RUNTIME_DIR"
                .into(),
        );
    }
    let target = match std::env::consts::ARCH {
        "x86_64" => Target::X86_64_UNKNOWN_LINUX_GNU,
        "aarch64" => Target::AARCH64_UNKNOWN_LINUX_GNU,
        arch => return Err(format!("no desktop release for Linux {arch}")),
    };
    let data_dir = paths::data_dir(&env);
    let data_home = data_dir
        .parent()
        .filter(|path| path.is_absolute())
        .ok_or("could not find an absolute user data directory")?;
    let version = Version::parse(ROZI.version).map_err(|error| error.to_string())?;
    install_release(data_home, &version, target).map_err(|error| error.to_string())
}

fn install_release(
    data_home: &Path,
    version: &Version,
    target: Target,
) -> Result<(), Box<dyn std::error::Error>> {
    let root = data_home.join(ROZI_DESKTOP.name);
    let destination = root.join(version.to_string());
    let entry = desktop_entry(&destination)?;
    let repository = Url::parse(ROZI.repository_url)?;
    let downloader = UreqDownloader::new();

    fs_security::ensure_private_dir(&root)?;
    let lock = persist::open_private_lock(&root.join("install.lock"))?;
    lock.lock()?;
    let existing = destination.try_exists()?;
    if existing {
        fs_security::ensure_private_dir(&destination)?;
    }
    let stage = (!existing)
        .then(|| {
            tempfile::Builder::new()
                .permissions(fs::Permissions::from_mode(0o700))
                .tempdir_in(&root)
        })
        .transpose()?;
    let directory = stage
        .as_ref()
        .map_or(destination.as_path(), tempfile::TempDir::path);
    for app in [&ROZI, &ROZI_DESKTOP] {
        let metadata = fetch_exact_metadata(app, &downloader, &repository, version)?;
        let asset = metadata.manifest.asset_for(app, target)?.asset;
        if existing {
            verify_installed_payload(&directory.join(app.name), &asset.payload)?;
        } else {
            let archive = relswap::release::download_archive(app, &downloader, &metadata, target)?;
            extract_archive(app, &archive.bytes, asset, directory)?;
        }
    }
    let executable = directory.join(ROZI_DESKTOP.name);
    let probe = crate::platform::command::run_bounded_argv_command(
        &executable,
        &["--version"],
        Duration::from_secs(30),
        4096,
    )?;
    let expected = format!("rozi {version}");
    if probe.status != Some(0)
        || String::from_utf8_lossy(&probe.stdout).lines().next() != Some(&expected)
    {
        return Err(format!(
            "could not run {expected} desktop: {}",
            String::from_utf8_lossy(&probe.stderr).trim()
        )
        .into());
    }
    write_atomic(directory, ICON, ICON_BYTES)?;
    if let Some(stage) = stage {
        fs::rename(stage.path(), &destination)?;
    }
    sync_dir(&root)?;

    // The launcher is the activation pointer. Its previous release stays available to
    // existing windows and sessions, even if registering this release fails.
    let applications = data_home.join("applications");
    fs::create_dir_all(&applications)?;
    sync_dir(data_home)?;
    write_atomic(&applications, LAUNCHER, entry.as_bytes())
}

fn write_atomic(
    directory: &Path,
    filename: &str,
    contents: &[u8],
) -> Result<(), Box<dyn std::error::Error>> {
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    temporary.write_all(contents)?;
    temporary.as_file().sync_all()?;
    temporary.persist(directory.join(filename))?;
    sync_dir(directory)?;
    Ok(())
}

fn verify_installed_payload(
    path: &Path,
    digest: &FileDigest,
) -> Result<(), Box<dyn std::error::Error>> {
    let file = fs::symlink_metadata(path)?;
    if !file.is_file()
        || file.permissions().mode() & 0o100 == 0
        || file.len() != digest.size
        || relswap::sha256_file(path)? != digest.sha256
    {
        return Err(format!("{} does not match the signed release", path.display()).into());
    }
    Ok(())
}

fn desktop_entry(directory: &Path) -> io::Result<String> {
    let executable = directory.join(ROZI_DESKTOP.name);
    let path = desktop_path(&executable)?;
    if path.contains('=') {
        return Err(io::Error::other(
            "desktop executable path cannot contain '='",
        ));
    }
    // The desktop file string escape is interpreted before Exec quoting and field expansion.
    let mut quoted = String::new();
    for character in path.chars() {
        match character {
            '\\' => quoted.push_str(r"\\\\"),
            '"' | '$' | '\x60' => {
                quoted.push_str(r"\\");
                quoted.push(character);
            }
            '%' => quoted.push_str("%%"),
            _ => quoted.push(character),
        }
    }
    let icon = directory.join(ICON);
    // GLib looks up the first word before expanding %% in the arguments.
    Ok(LAUNCHER_TEMPLATE
        .replace(
            "\nExec=rozi-desktop",
            &format!("\nExec=/usr/bin/env -- \"{quoted}\""),
        )
        .replace(
            "\nTryExec=rozi-desktop",
            &format!("\nTryExec={}", path.replace('\\', r"\\")),
        )
        .replace(
            "\nIcon=dev.tui_lipan.rozi",
            &format!("\nIcon={}", desktop_path(&icon)?.replace('\\', r"\\")),
        ))
}

fn desktop_path(path: &Path) -> io::Result<&str> {
    path.to_str()
        .filter(|path| !path.chars().any(char::is_control))
        .ok_or_else(|| {
            io::Error::other(
                "desktop installation requires a UTF-8 data path without control characters",
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launcher_keeps_the_installed_path_literal_in_both_actions() {
        let entry = desktop_entry(Path::new(r#"/tmp/rozi % "$\"#)).unwrap();
        let command = r#"Exec=/usr/bin/env -- "/tmp/rozi %% \\"\\$\\\\/rozi-desktop""#;
        assert!(entry.lines().any(|line| line == command));
        assert!(
            entry
                .lines()
                .any(|line| line == format!("{command} --new-window"))
        );
        assert!(desktop_entry(Path::new("/tmp/rozi\nExec=false")).is_err());
    }
}
