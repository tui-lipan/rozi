//! Managed desktop installation and platform shell integration across Linux, macOS, and Windows.

use std::path::Path;

use relswap::{Installation, Target, UreqDownloader};
use semver::Version;

use crate::platform::paths::{self, PlatformEnv};
use crate::release_app::ROZI;

#[cfg(target_os = "linux")]
const LAUNCHER: &str = "dev.tui_lipan.rozi.desktop";
#[cfg(target_os = "linux")]
const ICON: &str = "dev.tui_lipan.rozi.svg";
#[cfg(target_os = "linux")]
const LAUNCHER_TEMPLATE: &str =
    include_str!("../../../packaging/desktop/dev.tui_lipan.rozi.desktop");
#[cfg(target_os = "linux")]
const ICON_BYTES: &[u8] = include_bytes!("../../../docs/public/logo.svg");

/// Install `rozi-desktop` (and ensure the managed `rozi` CLI is present when not obstructed by an
/// unmanaged binary) at the running CLI's release version.
pub(crate) fn install() -> Result<(), String> {
    let env = PlatformEnv::from_process();
    if env.rozi_runtime_dir.is_some() {
        return Err(
            "desktop installation requires the regular user data directory. Rerun without --runtime-dir or ROZI_RUNTIME_DIR"
                .into(),
        );
    }
    if Target::current().is_none() {
        return Err(
            "desktop installation through this command is not supported on this platform. See https://github.com/tui-lipan/rozi/releases/latest"
                .into(),
        );
    }
    let version = Version::parse(ROZI.version).map_err(|error| error.to_string())?;

    // Install or update the managed desktop app first via relswap.
    let desktop = super::desktop_from_platform_env(&env);
    adopt_existing(&env, &desktop);
    desktop
        .install_version(version.clone())
        .map_err(|error| super::describe_desktop_error(&error))?;
    finalize_activation(&env, &desktop)?;

    // Also install the matching managed `rozi` CLI when no unmanaged command occupies its path
    // and no newer managed CLI is already active. Leaving an existing cargo/Homebrew/unmanaged
    // install untouched lets desktop users keep their chosen CLI channel.
    let cli = super::from_platform_env(&env);
    let cli_current = cli
        .current_state()
        .ok()
        .flatten()
        .and_then(|state| state.active);
    let should_install_cli = match cli_current {
        Some(active) => active < version,
        None => !cli.command_path().exists(),
    };
    if should_install_cli {
        match cli.install_version(version) {
            Ok(result) => {
                let _ = crate::skill::refresh_after_update(
                    cli.command_path(),
                    &result.version.to_string(),
                );
                super::prune_unused_versions(&cli);
            }
            // The app works without it, using its bundled copy, so this is not a failed install.
            Err(error) => eprintln!(
                "rozi: the desktop app is installed, but the `rozi` command was not: {}",
                super::describe_error(&error)
            ),
        }
    }

    Ok(())
}

/// Before the first managed install over a DMG app, an MSI install, or a pre-relswap Linux folder,
/// install that same release through relswap so it is retained as the previous version: taking
/// over an install otherwise leaves nothing to roll back to. Best effort - a release too old to
/// carry a signed archive for this platform simply has no rollback.
pub(crate) fn adopt_existing(env: &PlatformEnv, desktop: &Installation<UreqDownloader>) {
    if !matches!(desktop.current_state(), Ok(None)) {
        return;
    }
    if let Some(version) = external_version(env) {
        let _ = desktop.install_version(version);
    }
}

/// The release of a desktop install relswap does not manage yet.
fn external_version(env: &PlatformEnv) -> Option<Version> {
    #[cfg(target_os = "macos")]
    {
        let plist = paths::resolve_desktop_command_path(env).join("Contents/Info.plist");
        plist_short_version(&std::fs::read_to_string(plist).ok()?)
    }
    #[cfg(target_os = "windows")]
    {
        seed_version(env)
    }
    #[cfg(target_os = "linux")]
    {
        let root = paths::desktop_data_dir(env);
        let launcher = root.parent()?.join("applications").join(LAUNCHER);
        legacy_launcher_version(&std::fs::read_to_string(launcher).ok()?, &root)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        let _ = env;
        None
    }
}

/// The release the MSI installed into `seed/`, which the Windows launcher starts whenever it is
/// newer than the managed `active` version. `None` everywhere else.
pub(crate) fn seed_version(env: &PlatformEnv) -> Option<Version> {
    let raw =
        std::fs::read_to_string(paths::desktop_data_dir(env).join("seed").join("version")).ok()?;
    Version::parse(raw.trim()).ok()
}

/// `CFBundleShortVersionString` from an `Info.plist` in XML form, as the release packaging writes it.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn plist_short_version(plist: &str) -> Option<Version> {
    let after_key = plist
        .split("<key>CFBundleShortVersionString</key>")
        .nth(1)?;
    let value = after_key.trim_start().strip_prefix("<string>")?;
    Version::parse(value.split("</string>").next()?.trim()).ok()
}

/// The release a pre-relswap launcher entry starts: its command sits in `<root>/<version>/`.
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
fn legacy_launcher_version(launcher: &str, root: &Path) -> Option<Version> {
    let prefix = format!("{}/", root.to_str()?);
    let rest = launcher.split(prefix.as_str()).nth(1)?;
    let name = rest.split('/').next()?;
    Version::parse(name)
        .ok()
        .filter(|version| version.to_string() == name)
}

/// What `rozi update --rollback` does to the desktop app once the CLI went back to a release.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DesktopRollback {
    /// The app already runs that release; nothing to do.
    AlreadyThere,
    RollBackTo(Version),
    /// The app stays where it is, for this reason.
    Keep(String),
}

/// Never go further back than the CLI did, and never claim a rollback the Windows launcher would
/// ignore because the MSI's own copy is newer.
pub(crate) fn plan_rollback(
    active: &Version,
    target: &Version,
    retained: &[Version],
    seed: Option<&Version>,
) -> DesktopRollback {
    if active == target {
        return DesktopRollback::AlreadyThere;
    }
    if active < target {
        return DesktopRollback::Keep(format!(
            "rozi-desktop is on v{active}, older than v{target}; run `rozi update` to bring it forward"
        ));
    }
    if let Some(seed) = seed.filter(|seed| target < *seed) {
        return DesktopRollback::Keep(format!(
            "the installer's rozi-desktop v{seed} is newer than v{target}, so it would keep starting; install an older MSI to go back"
        ));
    }
    if !retained.contains(target) {
        return DesktopRollback::Keep(format!(
            "rozi-desktop v{target} is not kept on this machine; it stays on v{active}"
        ));
    }
    DesktopRollback::RollBackTo(target.clone())
}

/// Whether a `rozi-desktop` installation managed or adoptable by relswap is present on this host.
pub(crate) fn is_installed(env: &PlatformEnv) -> bool {
    let desktop = super::desktop_from_platform_env(env);
    if desktop.current_state().ok().flatten().is_some() {
        return true;
    }
    #[cfg(target_os = "macos")]
    {
        let bundle = paths::resolve_desktop_command_path(env);
        if bundle.join("Contents/MacOS/rozi-desktop").is_file() {
            return true;
        }
    }
    #[cfg(target_os = "windows")]
    {
        let root = paths::desktop_data_dir(env);
        if root.join("bin").join("rozi-desktop.exe").is_file()
            || root.join("seed").join("rozi-desktop.exe").is_file()
        {
            return true;
        }
    }
    #[cfg(target_os = "linux")]
    {
        if desktop.command_path().is_symlink() {
            return true;
        }
        if let Some(data_home) = paths::desktop_data_dir(env).parent() {
            let launcher = data_home.join("applications").join(LAUNCHER);
            if let Ok(contents) = std::fs::read_to_string(&launcher)
                && contents.contains(paths::desktop_data_dir(env).to_string_lossy().as_ref())
            {
                return true;
            }
        }
    }
    false
}

/// Complete platform shell integration after `desktop` activated a version, and prune unused old
/// versions (including pre-relswap Linux `<version>/` folders).
pub(crate) fn finalize_activation(
    env: &PlatformEnv,
    desktop: &Installation<UreqDownloader>,
) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        register_linux_launcher(env, desktop.command_path()).map_err(|error| error.to_string())?;
        cleanup_legacy_linux_versions(&paths::desktop_data_dir(env));
    }
    #[cfg(target_os = "macos")]
    {
        paths::record_desktop_bundle_path(env, desktop.command_path());
    }
    #[cfg(target_os = "windows")]
    {
        ensure_windows_start_shortcut(desktop.command_path());
    }
    let _ = env;
    super::prune_unused_versions(desktop);
    Ok(())
}

#[cfg(target_os = "linux")]
fn register_linux_launcher(
    env: &PlatformEnv,
    command_path: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    use relswap::fs::executable::sync_dir;
    use std::fs;
    use std::io::Write;

    let desktop_root = paths::desktop_data_dir(env);
    let data_home = desktop_root
        .parent()
        .filter(|path| path.is_absolute())
        .ok_or("could not find an absolute user data directory")?;

    let icon_dir = data_home.join("icons/hicolor/scalable/apps");
    fs::create_dir_all(&icon_dir)?;
    write_atomic(&icon_dir, ICON, ICON_BYTES)?;
    let icon_path = icon_dir.join(ICON);

    let entry = desktop_entry(command_path, &icon_path)?;
    let applications = data_home.join("applications");
    fs::create_dir_all(&applications)?;
    sync_dir(data_home)?;
    write_atomic(&applications, LAUNCHER, entry.as_bytes())?;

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

    Ok(())
}

/// Remove pre-relswap `~/.local/share/rozi-desktop/<version>/` directories that are no longer
/// needed by any running session server.
#[cfg(target_os = "linux")]
fn cleanup_legacy_linux_versions(desktop_root: &Path) {
    let Some(keep) = super::in_use_versions() else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(desktop_root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(metadata) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if let Ok(version) = Version::parse(name)
            && version.to_string() == name
            && !keep.contains(&version)
        {
            let _ = std::fs::remove_dir_all(&path);
        }
    }
}

#[cfg(target_os = "windows")]
fn ensure_windows_start_shortcut(command_path: &Path) {
    let Some(appdata) = std::env::var_os("APPDATA") else {
        return;
    };
    let programs = std::path::PathBuf::from(appdata)
        .join("Microsoft")
        .join("Windows")
        .join("Start Menu")
        .join("Programs");
    let shortcut = programs.join("rozi.lnk");
    if shortcut.exists() {
        return;
    }
    let Some(target) = command_path.to_str() else {
        return;
    };
    let Some(workdir) = command_path.parent().and_then(Path::to_str) else {
        return;
    };
    let Some(shortcut_str) = shortcut.to_str() else {
        return;
    };
    let escape = |value: &str| value.replace('\'', "''");
    let script = format!(
        "$s = (New-Object -ComObject WScript.Shell).CreateShortcut('{}'); \
         $s.TargetPath = '{}'; \
         $s.WorkingDirectory = '{}'; \
         $s.IconLocation = '{},0'; \
         $s.Save()",
        escape(shortcut_str),
        escape(target),
        escape(workdir),
        escape(target),
    );
    let _ = crate::platform::command::run_bounded_argv_command(
        Path::new("powershell.exe"),
        &["-NoProfile", "-NonInteractive", "-Command", &script],
        std::time::Duration::from_secs(15),
        4096,
    );
}

#[cfg(target_os = "linux")]
fn desktop_entry(executable: &Path, icon: &Path) -> std::io::Result<String> {
    let path = desktop_path(executable)?;
    if path.contains('=') {
        return Err(std::io::Error::other(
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
            &format!("\nIcon={}", desktop_path(icon)?.replace('\\', r"\\")),
        ))
}

#[cfg(target_os = "linux")]
fn desktop_path(path: &Path) -> std::io::Result<&str> {
    path.to_str()
        .filter(|path| !path.chars().any(char::is_control))
        .ok_or_else(|| {
            std::io::Error::other(
                "desktop installation requires a UTF-8 data path without control characters",
            )
        })
}

#[cfg(test)]
mod adoption_tests {
    use super::*;

    fn v(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    #[test]
    fn a_dmg_bundle_names_its_release_in_info_plist() {
        let plist = "<dict>\n\t<key>CFBundleIdentifier</key>\n\t<string>dev.tui_lipan.rozi</string>\n\t<key>CFBundleShortVersionString</key>\n\t<string>0.4.1</string>\n</dict>";
        assert_eq!(plist_short_version(plist), Some(v("0.4.1")));
        assert_eq!(plist_short_version("<dict></dict>"), None);
    }

    #[test]
    fn a_pre_relswap_launcher_names_its_release_folder() {
        let root = Path::new("/home/dev/.local/share/rozi-desktop");
        let entry = "[Desktop Entry]\nExec=/usr/bin/env -- \"/home/dev/.local/share/rozi-desktop/0.4.0/rozi-desktop\"\n";
        assert_eq!(legacy_launcher_version(entry, root), Some(v("0.4.0")));
        let managed = "Exec=/usr/bin/env -- \"/home/dev/.local/bin/rozi-desktop\"\n";
        assert_eq!(legacy_launcher_version(managed, root), None);
        let versions = "Exec=\"/home/dev/.local/share/rozi-desktop/versions/0.5.0/rozi-desktop\"";
        assert_eq!(legacy_launcher_version(versions, root), None);
    }

    #[test]
    fn rollback_never_goes_further_back_than_the_cli() {
        let kept = [v("0.4.0"), v("0.5.0"), v("0.6.0")];
        // The desktop update had failed, so the app is already on the CLI's release.
        assert_eq!(
            plan_rollback(&v("0.5.0"), &v("0.5.0"), &kept, None),
            DesktopRollback::AlreadyThere
        );
        assert_eq!(
            plan_rollback(&v("0.6.0"), &v("0.5.0"), &kept, None),
            DesktopRollback::RollBackTo(v("0.5.0"))
        );
        assert!(matches!(
            plan_rollback(&v("0.4.0"), &v("0.5.0"), &kept, None),
            DesktopRollback::Keep(_)
        ));
        assert!(matches!(
            plan_rollback(&v("0.7.0"), &v("0.5.0"), &[v("0.6.0"), v("0.7.0")], None),
            DesktopRollback::Keep(_)
        ));
    }

    #[test]
    fn rollback_below_the_msi_copy_is_refused_because_the_launcher_would_ignore_it() {
        let kept = [v("0.4.0"), v("0.5.0"), v("0.6.0")];
        assert!(matches!(
            plan_rollback(&v("0.6.0"), &v("0.4.0"), &kept, Some(&v("0.5.0"))),
            DesktopRollback::Keep(_)
        ));
        assert_eq!(
            plan_rollback(&v("0.6.0"), &v("0.5.0"), &kept, Some(&v("0.5.0"))),
            DesktopRollback::RollBackTo(v("0.5.0"))
        );
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn launcher_keeps_the_installed_path_literal_in_both_actions() {
        let entry = desktop_entry(
            Path::new(r#"/tmp/rozi % "$\/rozi-desktop"#),
            Path::new("/tmp/icons/dev.tui_lipan.rozi.svg"),
        )
        .unwrap();
        let command = r#"Exec=/usr/bin/env -- "/tmp/rozi %% \\"\\$\\\\/rozi-desktop""#;
        assert!(entry.lines().any(|line| line == command));
        assert!(
            entry
                .lines()
                .any(|line| line == format!("{command} --new-window"))
        );
        assert!(
            desktop_entry(
                Path::new("/tmp/rozi\nExec=false"),
                Path::new("/tmp/icons/dev.tui_lipan.rozi.svg"),
            )
            .is_err()
        );
    }
}
