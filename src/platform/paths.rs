//! Platform config/state/cache/runtime path resolution (cross-platform plan Phase 3).
//!
//! Consolidates logic that used to be duplicated (state-home resolution appeared independently in
//! `profiles::session_path`, `session::server::resurrect::default_snapshot_dir`, and
//! `session::server::panes::default_log_dir`) or missing entirely (there was no cache directory
//! concept at all). Every accessor takes an explicit [`PlatformEnv`] rather than reading process
//! environment variables itself, so tests never need to mutate real global env vars.
//!
//! | Purpose | Linux/macOS | Windows |
//! |---|---|---|
//! | Config  | `$XDG_CONFIG_HOME/rozi`, else `~/.config/rozi` | `%APPDATA%\rozi` |
//! | State   | `$XDG_STATE_HOME/rozi`, else `~/.local/state/rozi` | `%LOCALAPPDATA%\rozi\state` |
//! | Cache   | `$XDG_CACHE_HOME/rozi`, else `~/.cache/rozi` | `%LOCALAPPDATA%\rozi\cache` |
//! | Runtime | `$XDG_RUNTIME_DIR/rozi`, else `/run/user/<uid>/rozi`, else a private per-uid temp dir | `%LOCALAPPDATA%\rozi\run`, else `%TEMP%\rozi-<user-sid>` |
//!
//! The Windows column is written per the plan and believed correct against documented API
//! contracts, but is **unverified**: this environment has no Windows target to run it on. See
//! `AGENTS.md` for the cross-platform plan's verification constraints.

use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::OnceLock;

use super::fs_security;

const APP_DIR: &str = "rozi";

/// Scratch directories installed by [`crate::test_support::isolate_user_dirs`], replacing the real
/// environment for the rest of the process. Empty in production.
static PROCESS_ENV_OVERRIDE: OnceLock<PlatformEnv> = OnceLock::new();

/// Install the process-wide override consulted by [`PlatformEnv::from_process`]. First call wins.
pub(crate) fn install_process_env_override(env: PlatformEnv) {
    let _ = PROCESS_ENV_OVERRIDE.set(env);
}

/// Whether this process resolves user directories into a test scratch root instead of the real
/// environment. Callers that accept an *explicit* path override (`ROZI_CONFIG`) must ignore it
/// while this holds, so an isolated process has no way out of its scratch root.
pub(crate) fn user_dirs_are_isolated() -> bool {
    cfg!(test) || PROCESS_ENV_OVERRIDE.get().is_some()
}

/// Explicit environment snapshot every path accessor in this module resolves against.
///
/// Production code uses [`PlatformEnv::from_process`]. Tests construct this directly instead of
/// mutating `std::env` globals, so path-resolution tests can run in parallel with everything else
/// without a cross-test environment-variable lock.
#[derive(Clone, Debug, Default)]
pub struct PlatformEnv {
    /// Root selected by the `--runtime-dir` startup option and inherited by Rozi children.
    pub rozi_runtime_dir: Option<PathBuf>,
    /// `$HOME` (Unix/macOS only; ignored on Windows).
    pub home: Option<PathBuf>,
    /// `$XDG_CONFIG_HOME`, only if it was set to a non-empty absolute path.
    pub xdg_config_home: Option<PathBuf>,
    /// `$XDG_STATE_HOME`, only if it was set to a non-empty absolute path.
    pub xdg_state_home: Option<PathBuf>,
    /// `$XDG_CACHE_HOME`, only if it was set to a non-empty absolute path.
    ///
    pub xdg_cache_home: Option<PathBuf>,
    /// `$XDG_DATA_HOME`, only if it was set to a non-empty absolute path.
    pub xdg_data_home: Option<PathBuf>,
    /// `$XDG_RUNTIME_DIR`, only if it was set to a non-empty absolute path. When it is unset, the
    /// process snapshot substitutes the login manager's directory (see [`login_runtime_dir`]).
    pub xdg_runtime_dir: Option<PathBuf>,
    /// `%APPDATA%` (Windows only).
    pub appdata: Option<PathBuf>,
    /// `%LOCALAPPDATA%` (Windows only).
    pub local_appdata: Option<PathBuf>,
    /// The user's existing pictures folder, where screenshots go unless configured elsewhere.
    pub pictures_dir: Option<PathBuf>,
    /// The user's existing videos folder, where recordings go unless configured elsewhere.
    pub videos_dir: Option<PathBuf>,
}

impl PlatformEnv {
    /// Snapshot the process environment, or the test scratch root standing in for it.
    ///
    /// Unit tests are isolated unconditionally; integration tests opt in through
    /// [`crate::test_support::isolate_user_dirs`]. Either way no test can write to the directories
    /// a developer's own rozi reads.
    pub fn from_process() -> Self {
        if cfg!(test) {
            return crate::test_support::isolated_env();
        }
        if let Some(env) = PROCESS_ENV_OVERRIDE.get() {
            return env.clone();
        }
        Self::snapshot()
    }

    /// The real process environment, whatever isolation is in force.
    pub(crate) fn snapshot() -> Self {
        Self {
            rozi_runtime_dir: env_absolute_path(ROZI_RUNTIME_DIR_ENV),
            home: env_path("HOME"),
            xdg_config_home: env_absolute_path("XDG_CONFIG_HOME"),
            xdg_state_home: env_absolute_path("XDG_STATE_HOME"),
            xdg_cache_home: env_absolute_path("XDG_CACHE_HOME"),
            xdg_data_home: env_absolute_path("XDG_DATA_HOME"),
            xdg_runtime_dir: env_absolute_path("XDG_RUNTIME_DIR").or_else(login_runtime_dir),
            appdata: env_absolute_path("APPDATA"),
            local_appdata: env_absolute_path("LOCALAPPDATA"),
            pictures_dir: media_dirs().pictures.clone(),
            videos_dir: media_dirs().videos.clone(),
        }
    }
}

struct MediaDirs {
    pictures: Option<PathBuf>,
    videos: Option<PathBuf>,
}

/// The desktop's pictures and videos folders, looked up once per process and kept only when they
/// exist: a headless host without them keeps captures in the state directory.
fn media_dirs() -> &'static MediaDirs {
    static DIRS: OnceLock<MediaDirs> = OnceLock::new();
    DIRS.get_or_init(|| {
        let existing = |dir: Option<PathBuf>| dir.filter(|dir| dir.is_dir());
        MediaDirs {
            pictures: existing(media_dir(MediaKind::Pictures)),
            videos: existing(media_dir(MediaKind::Videos)),
        }
    })
}

#[derive(Clone, Copy)]
enum MediaKind {
    Pictures,
    Videos,
}

#[cfg(windows)]
fn media_dir(kind: MediaKind) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::{FOLDERID_Pictures, FOLDERID_Videos, SHGetKnownFolderPath};

    let id = match kind {
        MediaKind::Pictures => FOLDERID_Pictures,
        MediaKind::Videos => FOLDERID_Videos,
    };
    let mut raw = std::ptr::null_mut();
    // SAFETY: `raw` receives a CoTaskMemAlloc'd, NUL-terminated string, freed below whatever the
    // result; a null token asks for the current user's folder.
    let result = unsafe { SHGetKnownFolderPath(&id, 0, std::ptr::null_mut(), &mut raw) };
    let path = (result >= 0 && !raw.is_null()).then(|| {
        // SAFETY: on success `raw` points to a NUL-terminated UTF-16 string.
        let wide = unsafe {
            let len = (0..).take_while(|&i| *raw.add(i) != 0).count();
            std::slice::from_raw_parts(raw, len)
        };
        PathBuf::from(std::ffi::OsString::from_wide(wide))
    });
    // SAFETY: freeing null is allowed, and `raw` is not used again.
    unsafe { CoTaskMemFree(raw.cast()) };
    path.filter(|path| path.is_absolute())
}

#[cfg(target_os = "macos")]
fn media_dir(kind: MediaKind) -> Option<PathBuf> {
    let leaf = match kind {
        MediaKind::Pictures => "Pictures",
        MediaKind::Videos => "Movies",
    };
    Some(env_path("HOME")?.join(leaf))
}

#[cfg(not(any(windows, target_os = "macos")))]
fn media_dir(kind: MediaKind) -> Option<PathBuf> {
    let home = env_path("HOME")?;
    let config_home = env_absolute_path("XDG_CONFIG_HOME").unwrap_or_else(|| home.join(".config"));
    let file = fs::read_to_string(config_home.join("user-dirs.dirs")).ok();
    xdg_user_dir(file.as_deref(), &home, kind)
}

/// The folder `user-dirs.dirs` names for `kind`, or the English default under `home` when it names
/// none. The default is rozi's own: XDG lookup has none, but a desktop without xdg-user-dirs often
/// has the folder. An entry set to `home`, which is how XDG turns a folder off, or one that cannot
/// be read gives `None` rather than the default.
#[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
fn xdg_user_dir(file: Option<&str>, home: &std::path::Path, kind: MediaKind) -> Option<PathBuf> {
    let (key, default) = match kind {
        MediaKind::Pictures => ("XDG_PICTURES_DIR", "Pictures"),
        MediaKind::Videos => ("XDG_VIDEOS_DIR", "Videos"),
    };
    let mut entries = file
        .into_iter()
        .flat_map(str::lines)
        .filter_map(|line| {
            line.trim_start()
                .strip_prefix(key)?
                .trim_start()
                .strip_prefix('=')
        })
        .peekable();
    if entries.peek().is_none() {
        return Some(home.join(default));
    }
    // As in xdg-user-dirs, the last usable entry wins.
    entries
        .filter_map(|value| xdg_user_dir_value(value, home))
        .next_back()
        .filter(|dir| dir != home)
}

/// The path in `"$HOME/path"` or `"/path"`, up to the first unescaped quote.
#[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
fn xdg_user_dir_value(value: &str, home: &std::path::Path) -> Option<PathBuf> {
    let quoted = value.trim_start().strip_prefix('"')?;
    let (in_home, quoted) = match quoted.strip_prefix("$HOME") {
        Some(rest) => (true, rest),
        None => (false, quoted),
    };
    let mut path = String::new();
    let mut chars = quoted.chars();
    loop {
        match chars.next()? {
            '"' => break,
            '\\' => path.push(chars.next()?),
            other => path.push(other),
        }
    }
    if in_home && (path.is_empty() || path.starts_with('/')) {
        Some(home.join(path.trim_start_matches('/')))
    } else if !in_home && path.starts_with('/') {
        Some(PathBuf::from(path))
    } else {
        None
    }
}

pub(crate) const ROZI_RUNTIME_DIR_ENV: &str = "ROZI_RUNTIME_DIR";

/// Strip a Windows `\\?\` verbatim prefix from a canonicalized path when the plain spelling is
/// equivalent, so downstream tools that reject verbatim paths (such as PowerShell treating `\\?\`
/// as a remote UNC path under `RemoteSigned`) receive a normal drive or UNC path.
pub(crate) fn strip_windows_verbatim_prefix(path: PathBuf) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path;
    };
    let simplified = if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        let bytes = rest.as_bytes();
        if bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && bytes[2] == b'\\'
        {
            rest.to_owned()
        } else {
            return path;
        }
    } else {
        return path;
    };
    if simplified.len() >= 248
        || simplified
            .split('\\')
            .any(|part| part.ends_with([' ', '.']))
    {
        return path;
    }
    PathBuf::from(simplified)
}

/// Select an isolated root before starting any work or subprocesses. Children keep the root but
/// get their own routing variables when Rozi starts them.
pub(crate) fn select_runtime_dir(path: &std::path::Path) -> io::Result<()> {
    let root = std::env::current_dir()?.join(path);
    fs_security::ensure_private_dir(&root)?;
    let root = strip_windows_verbatim_prefix(root.canonicalize()?);
    // Called on startup, before any threads have read or captured the process environment.
    unsafe {
        for (key, _) in std::env::vars_os() {
            let name = key.to_string_lossy().to_ascii_uppercase();
            if name == "ROZI" || name.starts_with("ROZI_") {
                std::env::remove_var(key);
            }
        }
        std::env::set_var(ROZI_RUNTIME_DIR_ENV, root);
    }
    Ok(())
}

fn env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// The per-user runtime directory a login manager created, for a process started without
/// `XDG_RUNTIME_DIR`.
///
/// Not every way in sets the variable. Tailscale SSH, `su`, cron, and some service managers start a
/// login shell outside `pam_systemd`, and a session server started that way bound its endpoint in
/// the temp-directory fallback while every desktop client of the same user looked under
/// `/run/user/<uid>`. Neither could see the other, so a live session showed up as merely restorable
/// from its snapshot. Picking the directory a desktop login would have been given puts both on the
/// same path.
///
/// Accepted only as a real directory owned by this user and closed to everyone else, the same
/// test [`runtime_dir`] applies; anything else falls through to [`fallback_runtime_dir_path`].
#[cfg(unix)]
fn login_runtime_dir() -> Option<PathBuf> {
    login_runtime_dir_in(
        std::path::Path::new("/run/user"),
        fs_security::current_uid(),
    )
}

#[cfg(not(unix))]
fn login_runtime_dir() -> Option<PathBuf> {
    None
}

#[cfg(unix)]
fn login_runtime_dir_in(base: &std::path::Path, uid: u32) -> Option<PathBuf> {
    let dir = base.join(uid.to_string());
    let metadata = fs::symlink_metadata(&dir).ok()?;
    fs_security::validate_private_dir(&dir, &metadata).ok()?;
    Some(dir)
}

/// Like [`env_path`], but additionally rejects a relative path.
///
/// A relative `XDG_*`/AppData override is never silently resolved against the process's current
/// directory - that would make the "config directory" move every time the working directory
/// changes. Reject it outright and fall through to the next tier instead.
fn env_absolute_path(key: &str) -> Option<PathBuf> {
    env_path(key).filter(|path| path.is_absolute())
}

/// Base config directory: `$XDG_CONFIG_HOME/rozi`, else `~/.config/rozi`;
/// `%APPDATA%\rozi` on Windows.
pub fn config_dir(env: &PlatformEnv) -> PathBuf {
    if let Some(root) = &env.rozi_runtime_dir {
        return root.join("config");
    }
    if cfg!(windows)
        && let Some(appdata) = &env.appdata
    {
        return appdata.join(APP_DIR);
    }
    xdg_style_dir(env.xdg_config_home.as_ref(), &env.home, ".config")
}

/// Base state directory: `$XDG_STATE_HOME/rozi`, else `~/.local/state/rozi`;
/// `%LOCALAPPDATA%\rozi\state` on Windows.
pub fn state_dir(env: &PlatformEnv) -> PathBuf {
    if let Some(root) = &env.rozi_runtime_dir {
        return root.join("state");
    }
    if cfg!(windows)
        && let Some(local_appdata) = &env.local_appdata
    {
        // `state` rather than the bare root. On Windows [`data_dir`] is also `%LOCALAPPDATA%\rozi`,
        // and that root is the managed installation's own: it holds `versions/`, `bin/`, `active`,
        // `install.json`, and the mutation lock. Writing session autosaves and preferences directly
        // into it put ordinary user state in the same directory as the installer's authoritative
        // metadata, where a stray name could collide with a reserved one and where routine writes
        // touched a tree the installer expects to own.
        return local_appdata.join(APP_DIR).join("state");
    }
    xdg_style_dir(env.xdg_state_home.as_ref(), &env.home, ".local/state")
}

/// [`state_dir`], but only when the environment names a real base for it: `%LOCALAPPDATA%` on
/// Windows, `$XDG_STATE_HOME` or `$HOME` elsewhere. `None` means `state_dir` would have fallen back
/// to a path relative to the working directory, which no persistent file should land in.
///
/// Callers that persist state use this rather than testing environment fields themselves. Each of
/// them once asked whether `HOME` or `XDG_STATE_HOME` was set, which is the Unix question: a Windows
/// process normally has neither, only `LOCALAPPDATA`, so every new session server exited with "state
/// directory unavailable" before it was ready.
pub fn state_dir_if_available(env: &PlatformEnv) -> Option<PathBuf> {
    let available = if env.rozi_runtime_dir.is_some() {
        true
    } else if cfg!(windows) {
        env.local_appdata.is_some()
    } else {
        env.xdg_state_home.is_some() || env.home.is_some()
    };
    available.then(|| state_dir(env))
}

/// Base cache directory: `$XDG_CACHE_HOME/rozi`, else `~/.cache/rozi`;
/// `%LOCALAPPDATA%\rozi\cache` on Windows.
///
pub fn cache_dir(env: &PlatformEnv) -> PathBuf {
    if let Some(root) = &env.rozi_runtime_dir {
        return root.join("cache");
    }
    if cfg!(windows)
        && let Some(local_appdata) = &env.local_appdata
    {
        return local_appdata.join(APP_DIR).join("cache");
    }
    xdg_style_dir(env.xdg_cache_home.as_ref(), &env.home, ".cache")
}

/// Open an unnamed, automatically removed file for a terminal replay being streamed to a client.
///
/// Replay bytes can contain everything a program drew, including secrets. The containing cache
/// directory is therefore validated with the same private-directory policy as session state, and
/// the temporary file is never given a persistent name.
pub fn replay_spool_file(env: &PlatformEnv) -> io::Result<fs::File> {
    let dir = cache_dir(env).join("replay");
    fs_security::ensure_private_dir(&dir)?;
    tempfile::tempfile_in(dir)
}

/// Base data directory used by managed installations: `$XDG_DATA_HOME/rozi`, else
/// `~/.local/share/rozi`; `%LOCALAPPDATA%\rozi` on Windows.
pub fn data_dir(env: &PlatformEnv) -> PathBuf {
    if let Some(root) = &env.rozi_runtime_dir {
        return root.join("data");
    }
    if cfg!(windows)
        && let Some(local_appdata) = &env.local_appdata
    {
        return local_appdata.join(APP_DIR);
    }
    xdg_style_dir(env.xdg_data_home.as_ref(), &env.home, ".local/share")
}

/// Base data directory used by managed `rozi-desktop` installations:
/// `$XDG_DATA_HOME/rozi-desktop` (else `~/.local/share/rozi-desktop`) on Unix;
/// `%LOCALAPPDATA%\rozi-desktop` on Windows.
pub fn desktop_data_dir(env: &PlatformEnv) -> PathBuf {
    const DESKTOP_DIR: &str = "rozi-desktop";
    if let Some(root) = &env.rozi_runtime_dir {
        return root.join("desktop-data");
    }
    if cfg!(windows)
        && let Some(local_appdata) = &env.local_appdata
    {
        return local_appdata.join(DESKTOP_DIR);
    }
    let base = env
        .xdg_data_home
        .clone()
        .or_else(|| env.home.as_ref().map(|home| home.join(".local/share")))
        .unwrap_or_else(|| PathBuf::from(".local/share"));
    base.join(DESKTOP_DIR)
}

/// User-installed extension manifests and executable payloads (`data_dir/extensions`).
pub fn extensions_dir(env: &PlatformEnv) -> PathBuf {
    data_dir(env).join("extensions")
}

/// Durable state one extension keeps on this host (`data_dir/extension-state/<id>`).
///
/// Beside [`extensions_dir`] rather than inside it, so updating, reinstalling, or removing the
/// installation never touches it, and nothing in it is part of a placed contribution's snapshot.
pub fn extension_state_dir(env: &PlatformEnv, id: &str) -> PathBuf {
    data_dir(env).join("extension-state").join(id)
}

/// [`extension_state_dir`], created private to the current user if missing and validated as such.
///
/// `id` names a directory, so anything but a manifest id (`[a-z0-9_-]+`) is refused rather than
/// joined: a runtime on a session host takes it from the client that asked for a launch.
pub fn ensure_extension_state_dir(env: &PlatformEnv, id: &str) -> io::Result<PathBuf> {
    if !valid_extension_id(id) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("`{id}` is not an extension id"),
        ));
    }
    let dir = extension_state_dir(env, id);
    fs_security::ensure_private_dir(&dir)?;
    Ok(dir)
}

/// Delete one extension's state on this host. A state directory that does not exist is not an
/// error: there is nothing to purge.
pub fn remove_extension_state_dir(env: &PlatformEnv, id: &str) -> io::Result<bool> {
    if !valid_extension_id(id) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("`{id}` is not an extension id"),
        ));
    }
    let dir = extension_state_dir(env, id);
    match fs::symlink_metadata(&dir) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
        // A link is removed as a link; its target is not this extension's to delete.
        Ok(metadata) if !metadata.is_dir() => fs::remove_file(&dir).map(|()| true),
        Ok(_) => fs::remove_dir_all(&dir).map(|()| true),
    }
}

/// Where the output of one extension's processes on this host is kept
/// (`data_dir/extension-logs/<id>`). Diagnostics, not state: unlike [`extension_state_dir`] it goes
/// with the extension when it is removed.
pub fn extension_log_dir(env: &PlatformEnv, id: &str) -> PathBuf {
    data_dir(env).join("extension-logs").join(id)
}

/// [`extension_log_dir`], created private to the current user if missing and validated as such.
/// Refuses anything but a manifest id, as [`ensure_extension_state_dir`] does.
pub fn ensure_extension_log_dir(env: &PlatformEnv, id: &str) -> io::Result<PathBuf> {
    if !valid_extension_id(id) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("`{id}` is not an extension id"),
        ));
    }
    let dir = extension_log_dir(env, id);
    fs_security::ensure_private_dir(&dir)?;
    Ok(dir)
}

/// Delete one extension's logs on this host: every `*.log` and `*.log.1` file. Logs that do not
/// exist are not an error; `Ok(false)` says there were none.
///
/// The directory and the `*.lock` files in it stay. They are what every client that writes these
/// logs synchronizes on, and deleting them while one holds a lock would let it and the next client
/// each lock a different file and both believe they own the log.
pub fn remove_extension_logs(env: &PlatformEnv, id: &str) -> io::Result<bool> {
    if !valid_extension_id(id) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("`{id}` is not an extension id"),
        ));
    }
    let entries = match fs::read_dir(extension_log_dir(env, id)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    let mut removed = false;
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if (name.ends_with(".log") || name.ends_with(".log.1")) && !entry.file_type()?.is_dir() {
            match fs::remove_file(entry.path()) {
                Ok(()) => removed = true,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
    }
    Ok(removed)
}

/// Whether `id` could be a manifest id (`[a-z0-9_-]+`), and so may name a directory.
pub fn valid_extension_id(id: &str) -> bool {
    !id.is_empty()
        && id.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'-')
        })
}

/// The command path owned by a managed installation. Unix keeps the stable command as an absolute
/// symlink into [`data_dir`]; Windows keeps a stable launcher beside the active-version selector.
pub fn managed_command_path(env: &PlatformEnv) -> PathBuf {
    if cfg!(windows) {
        data_dir(env).join("bin").join("rozi.exe")
    } else {
        env.home
            .as_ref()
            .map(|home| home.join(".local/bin/rozi"))
            .unwrap_or_else(|| PathBuf::from(".local/bin/rozi"))
    }
}

/// The default entry point owned by a managed `rozi-desktop` installation:
/// - Linux/other Unix: `$HOME/.local/bin/rozi-desktop` (symlink into `desktop_data_dir/versions/<v>/`)
/// - macOS: `$HOME/Applications/rozi.app` (or the active bundle path via [`resolve_desktop_command_path`])
/// - Windows: `%LOCALAPPDATA%\rozi-desktop\bin\rozi-desktop.exe` (stable launcher beside `active`)
pub fn managed_desktop_command_path(env: &PlatformEnv) -> PathBuf {
    if cfg!(windows) {
        desktop_data_dir(env).join("bin").join("rozi-desktop.exe")
    } else if cfg!(target_os = "macos") {
        env.home
            .as_ref()
            .map(|home| home.join("Applications/rozi.app"))
            .unwrap_or_else(|| PathBuf::from("Applications/rozi.app"))
    } else {
        env.home
            .as_ref()
            .map(|home| home.join(".local/bin/rozi-desktop"))
            .unwrap_or_else(|| PathBuf::from(".local/bin/rozi-desktop"))
    }
}

const DESKTOP_BUNDLE_RECORD: &str = "bundle-path";

/// Resolve the active `rozi-desktop` command/bundle path on this host.
///
/// On macOS, a user may have dragged `rozi.app` to `/Applications`, `~/Applications`, or another
/// folder. When running inside a `.app` bundle, that bundle is authoritative; otherwise we check
/// the recorded bundle path, then `/Applications/rozi.app`, then `~/Applications/rozi.app`.
pub fn resolve_desktop_command_path(env: &PlatformEnv) -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        if let Ok(exe) = std::env::current_exe()
            && let Some(bundle) = super::desktop_identity::app_bundle_root(&exe)
        {
            return bundle;
        }
        let record = desktop_data_dir(env).join(DESKTOP_BUNDLE_RECORD);
        if let Ok(raw) = fs::read_to_string(&record) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                let recorded = PathBuf::from(trimmed);
                if recorded.is_absolute() && recorded.exists() {
                    return recorded;
                }
            }
        }
        let system_app = PathBuf::from("/Applications/rozi.app");
        if system_app.exists() {
            return system_app;
        }
    }
    managed_desktop_command_path(env)
}

/// Record the macOS `.app` bundle location so CLI commands (`rozi update`, `rozi update --rollback`)
/// can locate an app installed outside the default folder.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn record_desktop_bundle_path(env: &PlatformEnv, bundle: &std::path::Path) {
    let dir = desktop_data_dir(env);
    if fs_security::ensure_private_dir(&dir).is_ok()
        && let Some(text) = bundle.to_str()
    {
        let _ = fs::write(dir.join(DESKTOP_BUNDLE_RECORD), format!("{text}\n"));
    }
}

fn xdg_style_dir(
    xdg_override: Option<&PathBuf>,
    home: &Option<PathBuf>,
    home_suffix: &str,
) -> PathBuf {
    let base = xdg_override
        .cloned()
        .or_else(|| home.as_ref().map(|home| home.join(home_suffix)))
        .unwrap_or_else(|| PathBuf::from(home_suffix));
    base.join(APP_DIR)
}

/// Runtime endpoint directory, created (if missing) and validated private to the current user.
///
/// Unix/macOS: `$XDG_RUNTIME_DIR/rozi`, or `/run/user/<uid>/rozi` when the variable is unset but a
/// login manager made that directory, falling back to [`fallback_runtime_dir_path`] otherwise. Windows: `%LOCALAPPDATA%\rozi\run`.
pub fn runtime_dir(env: &PlatformEnv) -> io::Result<PathBuf> {
    let dir = runtime_dir_path(env);
    fs_security::ensure_private_dir(&dir)?;
    Ok(dir)
}

/// Where [`runtime_dir`] resolves to, without creating or validating anything.
///
/// For callers that only need to *name* the directory - help text, diagnostics, an error message.
/// Creating it as a side effect of printing its path is not free: on Windows the runtime directory
/// is `%LOCALAPPDATA%\rozi\run`, so making it also creates `%LOCALAPPDATA%\rozi`, which is the
/// managed installation root. `rozi --help` therefore established the install root before
/// `rozi install` ever ran, and the installer's own `--help` probe was enough to do it.
pub fn runtime_dir_path(env: &PlatformEnv) -> PathBuf {
    if let Some(root) = &env.rozi_runtime_dir {
        return root.join("run");
    }
    if cfg!(windows) {
        if let Some(local_appdata) = &env.local_appdata {
            local_appdata.join(APP_DIR).join("run")
        } else {
            fallback_runtime_dir_path()
        }
    } else {
        match &env.xdg_runtime_dir {
            Some(base) => base.join(APP_DIR),
            None => fallback_runtime_dir_path(),
        }
    }
}

/// How much room an endpoint needs after the runtime directory's own path.
///
/// The longest thing rozi puts in there is not a session endpoint but ssh's multiplexing socket:
/// `/ssh-` plus the 40-hex `%C` destination hash is 45 bytes, and OpenSSH binds it under a
/// temporary `.<16 random>` suffix first, for 62. A session endpoint is `/session-<name>.sock`,
/// which with [`crate::session::discovery::MAX_SESSION_NAME_LEN`] comes to 78. The larger wins, and
/// `runtime_dir_leaves_room_for_every_endpoint` holds this number to those two.
#[cfg(unix)]
const RUNTIME_DIR_HEADROOM: usize = 78;

/// Per-user private fallback runtime directory when neither `$XDG_RUNTIME_DIR` nor a login
/// manager's `/run/user/<uid>` is available.
///
/// Normally the temp directory. macOS is the exception that forced this to be a decision: it sets
/// no `XDG_RUNTIME_DIR` and its per-user `TMPDIR` is a 48-byte `/var/folders/<two>/<hash>/T`, so
/// the endpoints underneath ran past what a Unix socket may be bound at. Nothing said so - ssh
/// multiplexing died with the socket path in a message no user would connect to their temp
/// directory, and a session with a long name simply failed to start. So the temp directory is used
/// only while it leaves an endpoint room, and `/private/tmp` (`/tmp` elsewhere) takes over when it
/// does not - the same place tmux keeps its sockets, and for the same reason.
///
/// `/private/tmp` rather than `/tmp` on macOS: the latter is a symlink to it, and
/// [`fs_security::ensure_private_dir`] rejects symlinked components by design.
///
/// An explicitly set `XDG_RUNTIME_DIR` is never second-guessed, even if it is too long: it is a
/// deliberate choice about where this user's sockets live - the test harness makes exactly that
/// choice to keep a test's endpoints away from the developer's own - and silently relocating out of
/// one would be worse than the bind error that follows.
pub fn fallback_runtime_dir_path() -> PathBuf {
    fallback_runtime_dir_in(std::env::temp_dir(), &super::user::current_user_tag())
}

/// [`fallback_runtime_dir_path`] against an explicit temp directory, so the length rule can be
/// exercised without a machine whose `TMPDIR` is long enough to trip it.
fn fallback_runtime_dir_in(temp_dir: PathBuf, owner: &str) -> PathBuf {
    let name = format!("{APP_DIR}-{owner}");
    #[cfg(unix)]
    {
        use std::path::Path;

        let fits = |base: &Path| {
            base.join(&name).as_os_str().len() + RUNTIME_DIR_HEADROOM
                <= super::ipc::MAX_ENDPOINT_PATH_LEN
        };
        if !fits(&temp_dir) {
            let short = Path::new(if cfg!(target_vendor = "apple") {
                "/private/tmp"
            } else {
                "/tmp"
            });
            // Only when it is a real improvement: a system without it, or one where even this is
            // too long, is better served by the temp directory it actually has.
            if short.is_dir() && fits(short) {
                return short.join(name);
            }
        }
    }
    temp_dir.join(name)
}

/// The directory this account's shared session endpoints live in, created and checked.
///
/// Unlike the runtime directory, other accounts must be able to reach it, so it sits at a fixed
/// machine-wide path and admits traversal but not listing. It is refused unless this account owns
/// it and it is a real directory: nothing here repairs a path another account created.
pub fn ensure_own_shared_dir() -> io::Result<PathBuf> {
    if PlatformEnv::from_process().rozi_runtime_dir.is_some() {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "isolated sessions cannot be shared",
        ));
    }
    #[cfg(unix)]
    {
        unix_shared_dir::ensure_own_shared_dir()
    }
    #[cfg(not(unix))]
    {
        Err(super::user::sharing_unsupported())
    }
}

/// The shared directory of `owner`, verified to belong to that account.
///
/// A guest connects only to an endpoint inside a directory this accepts, which is what keeps a
/// third account from standing in for the owner's session server.
pub fn verified_shared_dir(owner: super::user::UserId) -> io::Result<PathBuf> {
    #[cfg(unix)]
    {
        unix_shared_dir::verified_shared_dir(owner)
    }
    #[cfg(not(unix))]
    {
        let _ = owner;
        Err(super::user::sharing_unsupported())
    }
}

#[cfg(unix)]
mod unix_shared_dir {
    use std::fs;
    use std::io;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    use std::path::{Path, PathBuf};

    use super::{PlatformEnv, fs_security, user_dirs_are_isolated};
    use crate::platform::user::UserId;

    const SHARED_DIR_MODE: u32 = 0o711;
    const STICKY_BIT: u32 = 0o1000;

    fn shared_dir_name(uid: u32) -> String {
        format!("rozi-shared-{uid}")
    }

    fn system_shared_base() -> &'static Path {
        // `/tmp` on macOS is a symlink to `/private/tmp`; `lstat` on the base requires a real
        // directory, and both resolve to the same directory for every user.
        if cfg!(target_vendor = "apple") {
            Path::new("/private/tmp")
        } else {
            Path::new("/tmp")
        }
    }

    fn isolated_shared_base() -> PathBuf {
        PlatformEnv::from_process()
            .xdg_runtime_dir
            .unwrap_or_else(std::env::temp_dir)
    }

    pub(super) fn ensure_own_shared_dir() -> io::Result<PathBuf> {
        if user_dirs_are_isolated() {
            let base = isolated_shared_base();
            ensure_own_shared_dir_in(&base, false)
        } else {
            ensure_own_shared_dir_in(system_shared_base(), true)
        }
    }

    pub(super) fn verified_shared_dir(owner: UserId) -> io::Result<PathBuf> {
        if user_dirs_are_isolated() {
            let base = isolated_shared_base();
            verified_shared_dir_in(&base, owner)
        } else {
            verified_shared_dir_in(system_shared_base(), owner)
        }
    }

    pub(super) fn validate_shared_tmp_base(base: &Path) -> io::Result<()> {
        let meta = fs::symlink_metadata(base)?;
        if !meta.file_type().is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{} is not a directory", base.display()),
            ));
        }
        if meta.uid() != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{} is not owned by root", base.display()),
            ));
        }
        if meta.mode() & STICKY_BIT == 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{} does not have the sticky bit set", base.display()),
            ));
        }
        Ok(())
    }

    pub(super) fn ensure_own_shared_dir_in(
        base: &Path,
        verify_system_base: bool,
    ) -> io::Result<PathBuf> {
        if verify_system_base {
            validate_shared_tmp_base(base)?;
        }
        let own_uid = fs_security::current_uid();
        let dir = base.join(shared_dir_name(own_uid));

        match fs::symlink_metadata(&dir) {
            Ok(meta) => validate_and_set_own_shared_dir(&dir, &meta, own_uid)?,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                let mut builder = fs::DirBuilder::new();
                builder.mode(SHARED_DIR_MODE);
                match builder.create(&dir) {
                    Ok(()) => {
                        let meta = fs::symlink_metadata(&dir)?;
                        validate_and_set_own_shared_dir(&dir, &meta, own_uid)?;
                    }
                    Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                        // A concurrent process won the create; `lstat` verifies ownership and
                        // type before any chmod.
                        let meta = fs::symlink_metadata(&dir)?;
                        validate_and_set_own_shared_dir(&dir, &meta, own_uid)?;
                    }
                    Err(err) => return Err(err),
                }
            }
            Err(err) => return Err(err),
        }

        Ok(dir)
    }

    fn validate_and_set_own_shared_dir(
        dir: &Path,
        meta: &fs::Metadata,
        own_uid: u32,
    ) -> io::Result<()> {
        if !meta.file_type().is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{} is not a directory", dir.display()),
            ));
        }
        if meta.uid() != own_uid {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{} is not owned by the current user", dir.display()),
            ));
        }
        if (meta.mode() & 0o777) != SHARED_DIR_MODE {
            fs::set_permissions(dir, fs::Permissions::from_mode(SHARED_DIR_MODE))?;
            let after = fs::symlink_metadata(dir)?;
            if !after.file_type().is_dir()
                || after.uid() != own_uid
                || (after.mode() & 0o777) != SHARED_DIR_MODE
            {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("{} could not be locked to mode 0711", dir.display()),
                ));
            }
        }
        Ok(())
    }

    pub(super) fn verified_shared_dir_in(base: &Path, owner: UserId) -> io::Result<PathBuf> {
        // The owner check below is the whole defense here: whoever else may write to `base`, a
        // directory they put at this path is theirs, not `owner`'s. The base itself is not
        // judged, since inside a user namespace its real owner is not visible.
        let dir = base.join(shared_dir_name(owner.as_raw()));
        let meta = fs::symlink_metadata(&dir)?;
        if !meta.file_type().is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{} is not a directory", dir.display()),
            ));
        }
        if meta.uid() != owner.as_raw() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{} is not owned by user {}", dir.display(), owner),
            ));
        }
        if meta.mode() & 0o022 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{} must not be writable by group or others", dir.display()),
            ));
        }
        Ok(dir)
    }
}

static DESKTOP_COMPANION: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

pub(crate) fn use_desktop_companion(path: PathBuf) {
    let _ = DESKTOP_COMPANION.set(path);
}

pub(crate) fn desktop_companion() -> Option<&'static std::path::Path> {
    DESKTOP_COMPANION.get().map(PathBuf::as_path)
}

pub(crate) fn prepend_path_directory(
    directory: &std::path::Path,
    current: Option<&std::ffi::OsStr>,
) -> io::Result<std::ffi::OsString> {
    let entries = std::iter::once(directory.to_path_buf()).chain(
        std::env::split_paths(current.unwrap_or_default()).filter(|entry| entry != directory),
    );
    std::env::join_paths(entries).map_err(io::Error::other)
}

/// A handoff inherits the resolved CLI directory prepended by the previous window.
/// Remove managed payloads before the login-shell probe and normal companion lookup
/// so a retained release cannot masquerade as an external CLI.
pub(crate) fn refresh_desktop_restart_path() {
    if let Some(inherited) = std::env::var_os("PATH")
        && let Some(path) = desktop_restart_path(&PlatformEnv::from_process(), &inherited)
    {
        // Desktop startup is still single-threaded, before the login environment is loaded.
        unsafe { std::env::set_var("PATH", path) };
    }
}

fn desktop_restart_path(
    env: &PlatformEnv,
    inherited: &std::ffi::OsStr,
) -> Option<std::ffi::OsString> {
    // The injected directory is canonical, but PATH can also use a symlinked home.
    let roots: Vec<_> = [data_dir(env), desktop_data_dir(env)]
        .into_iter()
        .flat_map(|root| root.canonicalize().ok().into_iter().chain([root]))
        .collect();
    let mut entries: Vec<_> = std::env::split_paths(inherited).collect();
    let original_len = entries.len();
    entries.retain(|dir| {
        !roots.iter().any(|root| {
            let Ok(relative) = dir.strip_prefix(root) else {
                return false;
            };
            relative == std::path::Path::new("seed")
                || relative.parent() == Some(std::path::Path::new("versions"))
        })
    });
    if entries.len() == original_len {
        return None;
    }
    // An empty PATH would search the current working directory on Unix.
    if entries.is_empty() {
        entries.push(managed_command_path(env).parent()?.to_owned());
    }
    std::env::join_paths(entries).ok()
}

/// Executable for terminal CLI operations and detached servers.
pub(crate) fn rozi_executable() -> io::Result<PathBuf> {
    match DESKTOP_COMPANION.get() {
        Some(path) if path.is_file() => Ok(path.clone()),
        Some(_) => find_desktop_companion(),
        None => std::env::current_exe(),
    }
}

/// Like [`rozi_executable`], but the one that came with this program, for a command that a rozi of
/// another release may not have.
pub(crate) fn rozi_of_this_release() -> io::Result<PathBuf> {
    match DESKTOP_COMPANION.get() {
        Some(_) => find_bootstrap_desktop_companion(),
        None => std::env::current_exe(),
    }
}

/// Find a protocol-compatible `rozi` binary on `PATH` or in the managed CLI location, falling back
/// to the sibling `rozi` bundled alongside `rozi-desktop`.
pub(crate) fn find_desktop_companion() -> io::Result<PathBuf> {
    let sibling = std::env::current_exe()?.with_file_name(desktop_companion_name());
    let paths = std::env::var_os("PATH").unwrap_or_default();
    let env = PlatformEnv::from_process();
    let managed = managed_command_path(&env);
    find_desktop_companion_with(sibling, Some(managed), &paths, is_compatible_rozi_cli)
}

/// The `rozi` that reads the login environment before it is loaded. The bundled sibling comes
/// first: it is the same release as this window, while whatever `rozi` the launcher's bare `PATH`
/// holds may predate the capture this step runs. [`find_desktop_companion`] picks the CLI the
/// window uses afterwards.
pub(crate) fn find_bootstrap_desktop_companion() -> io::Result<PathBuf> {
    let sibling = std::env::current_exe()?.with_file_name(desktop_companion_name());
    if let Ok(resolved) = sibling.canonicalize()
        && super::command::program_exists(&resolved.to_string_lossy())
    {
        return Ok(resolved);
    }
    let paths = std::env::var_os("PATH").unwrap_or_default();
    let env = PlatformEnv::from_process();
    let managed = managed_command_path(&env);
    find_desktop_companion_with(sibling, Some(managed), &paths, |_| true)
}

fn desktop_companion_name() -> String {
    format!("rozi{}", std::env::consts::EXE_SUFFIX)
}

fn is_compatible_rozi_cli(path: &std::path::Path) -> bool {
    let Ok(output) = super::command::run_bounded_argv_command(
        path,
        &["--version"],
        std::time::Duration::from_secs(2),
        4096,
    ) else {
        return false;
    };
    if output.status != Some(0) {
        return false;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    version_output_is_protocol_compatible(&text)
}

fn version_output_is_protocol_compatible(text: &str) -> bool {
    let mut lines = text.lines();
    let Some(first) = lines.next() else {
        return false;
    };
    if !first.starts_with("rozi ") {
        return false;
    }
    let mut protocol_max = None;
    for line in lines {
        if let Some(value) = line.strip_prefix("protocol_max=") {
            protocol_max = value.trim().parse::<u32>().ok();
        }
    }
    protocol_max.is_some_and(|generation| {
        (crate::session::protocol::MIN_SUPPORTED_PROTOCOL
            ..=crate::session::protocol::PROTOCOL_VERSION)
            .contains(&generation)
    })
}

fn find_desktop_companion_with(
    sibling: PathBuf,
    managed: Option<PathBuf>,
    paths: &std::ffi::OsStr,
    is_compatible: impl Fn(&std::path::Path) -> bool,
) -> io::Result<PathBuf> {
    let name = desktop_companion_name();
    let canonical_sibling = sibling.canonicalize().ok();
    let mut seen = Vec::new();
    let external = std::env::split_paths(paths)
        .map(|dir| dir.join(&name))
        .chain(managed);
    for candidate in external {
        let Ok(resolved) = candidate.canonicalize() else {
            continue;
        };
        if canonical_sibling.as_ref() == Some(&resolved) || seen.contains(&resolved) {
            continue;
        }
        seen.push(resolved.clone());
        if super::command::program_exists(&resolved.to_string_lossy()) && is_compatible(&resolved) {
            return Ok(resolved);
        }
    }
    if let Some(sibling_path) = canonical_sibling
        && super::command::program_exists(&sibling_path.to_string_lossy())
    {
        return Ok(sibling_path);
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "install a compatible rozi binary on PATH or alongside rozi-desktop",
    ))
}

/// This binary's own path, injected into spawned processes as `ROZI_BIN`.
///
/// Everything on the extension surface - a picker, a publisher, a hook, a service - reaches back
/// into rozi by running `rozi`, which assumes an install on `PATH`. A build started with
/// `cargo run`, a binary installed under another name, and a portable copy are all counterexamples,
/// and each one fails as a bare `command not found` deep inside a user's pipeline. Handing out the
/// path removes the assumption.
///
/// This is a path to run, not a statement of where the binary is installed. After an update it may
/// name this process rather than any install.
///
/// `None` when the platform cannot answer, which is not an error: callers fall back to `PATH`.
pub fn current_binary() -> Option<PathBuf> {
    let path = rozi_executable().ok()?;
    #[cfg(target_os = "linux")]
    if DESKTOP_COMPANION.get().is_none() {
        return Some(runnable_cli_binary(path, std::process::id()));
    }
    Some(path)
}

/// An update can unlink the CLI binary a long-lived server runs from. On Linux, executing
/// `/proc/<pid>/exe` keeps reaching the same build and protocol for as long as that process lives.
#[cfg(target_os = "linux")]
fn runnable_cli_binary(path: PathBuf, pid: u32) -> PathBuf {
    if path.exists() {
        path
    } else {
        PathBuf::from(format!("/proc/{pid}/exe"))
    }
}

/// The state directory, made private to its owner, repairing the permissions if it is not.
///
/// [`fs_security::ensure_private_dir`] creates a directory `0700` but *refuses* one it finds with
/// group or other access, and refusing is right for a path a user chose. This one rozi chose: it is
/// rozi's own tree, created by rozi, and holding only rozi's state. Historically it was also created
/// by whichever writer got there first, and a plain `create_dir_all` leaves it at the umask default
/// — after which every private write into it fails silently for the life of the installation.
/// Repairing it once is what stops a directory rozi made wrong from permanently disabling rozi's own
/// persistence.
///
/// The repair is deliberately narrow. It tightens only a real directory, not a symlink, owned by the
/// current user, and it never loosens anything. A path failing for any other reason — the wrong file
/// type, a foreign owner, a reparse point — is reported rather than adjusted, because at that point
/// the directory is not the one rozi believes it created.
pub fn private_state_dir(env: &PlatformEnv) -> io::Result<PathBuf> {
    let dir = state_dir(env);
    match fs_security::ensure_private_dir(&dir) {
        Ok(()) => Ok(dir),
        Err(error) => {
            tighten_own_directory(&dir)?;
            fs_security::ensure_private_dir(&dir)
                .map(|()| dir)
                .map_err(|_| error)
        }
    }
}

/// Re-apply `0700` to a directory this user owns. Errors leave the caller's original failure in
/// place, which is the one worth reporting.
#[cfg(unix)]
fn tighten_own_directory(dir: &std::path::Path) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::fs::PermissionsExt;

    // `symlink_metadata`, so a symlink pointing somewhere else is never the thing chmod-ed.
    let metadata = fs::symlink_metadata(dir)?;
    if !metadata.file_type().is_dir() || metadata.uid() != fs_security::current_uid() {
        return Ok(());
    }
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
}

/// No repair on Windows: privacy there is a protected DACL rather than a mode, and a directory
/// without one was not created by rozi. Rewriting a stranger's ACL is not a permissions fix.
#[cfg(not(unix))]
fn tighten_own_directory(_dir: &std::path::Path) -> io::Result<()> {
    Ok(())
}

/// Where the screenshot actions write: `configured` as the user named it, else `rozi` in the
/// pictures folder, else `captures` in the state directory.
pub fn capture_dir(env: &PlatformEnv, configured: Option<&std::path::Path>) -> io::Result<PathBuf> {
    output_dir(env, configured, env.pictures_dir.as_deref(), "captures")
}

/// Where a session server writes a recording it names itself: `configured` as the user named it,
/// else `rozi` in the videos folder, else `recordings` in the state directory.
pub fn recording_dir(
    env: &PlatformEnv,
    configured: Option<&std::path::Path>,
) -> io::Result<PathBuf> {
    output_dir(env, configured, env.videos_dir.as_deref(), "recordings")
}

/// `configured`, else `rozi` in `media`, else `leaf` in the state directory. A `--runtime-dir`
/// root keeps everything inside it, so an isolated build never writes to the user's folders.
///
/// A directory rozi has to create is created private to its owner. One the user already has, such
/// as a pictures folder, is used as it is: refusing it for being readable by others would make the
/// setting useless for exactly the folders people point it at.
fn output_dir(
    env: &PlatformEnv,
    configured: Option<&std::path::Path>,
    media: Option<&std::path::Path>,
    leaf: &str,
) -> io::Result<PathBuf> {
    let media = media
        .filter(|_| env.rozi_runtime_dir.is_none())
        .map(|media| media.join(APP_DIR));
    let Some(dir) = configured.or(media.as_deref()) else {
        let dir = private_state_dir(env)?.join(leaf);
        fs_security::ensure_private_dir(&dir)?;
        return Ok(dir);
    };
    match fs::metadata(dir) {
        Ok(metadata) if metadata.is_dir() => Ok(dir.to_path_buf()),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} is not a directory", dir.display()),
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if let Some(parent) = dir.parent().filter(|parent| !parent.as_os_str().is_empty()) {
                fs::create_dir_all(parent)?;
            }
            fs_security::ensure_private_dir(dir)?;
            Ok(dir.to_path_buf())
        }
        Err(error) => Err(error),
    }
}

/// Directory for temporary scrollback dumps opened in `$EDITOR` (`state_dir/scrollback`).
pub fn scrollback_dir(env: &PlatformEnv) -> io::Result<PathBuf> {
    let dir = state_dir(env).join("scrollback");
    fs_security::ensure_private_dir(&dir)?;
    Ok(dir)
}

const SCROLLBACK_DUMP_CAP: usize = 20;

/// Write a scrollback dump as `pane-<id>-<timestamp>.txt` (mode 0600) and prune older dumps so
/// the directory stays near [`SCROLLBACK_DUMP_CAP`] files.
pub fn write_scrollback_dump(env: &PlatformEnv, pane_id: u64, text: &str) -> io::Result<PathBuf> {
    let dir = scrollback_dir(env)?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let path = dir.join(format!("pane-{pane_id}-{stamp}.txt"));
    fs_security::write_private_file(&path, text.as_bytes())?;
    prune_oldest(&dir, SCROLLBACK_DUMP_CAP, |path| {
        path.extension().is_some_and(|ext| ext == "txt")
    })?;
    Ok(path)
}

/// Delete the oldest files `counts` accepts until at most `cap` of them are left in `dir`.
fn prune_oldest(
    dir: &std::path::Path,
    cap: usize,
    counts: impl Fn(&std::path::Path) -> bool,
) -> io::Result<()> {
    let mut entries: Vec<_> = fs::read_dir(dir)?
        .filter_map(|entry| entry.ok())
        .filter(|entry| counts(&entry.path()))
        .collect();
    if entries.len() <= cap {
        return Ok(());
    }
    entries.sort_by_key(|entry| entry.metadata().and_then(|meta| meta.modified()).ok());
    let remove_count = entries.len().saturating_sub(cap);
    for entry in entries.into_iter().take(remove_count) {
        let path = entry.path();
        // Windows refuses to delete a read-only file.
        #[cfg(windows)]
        if let Ok(metadata) = entry.metadata() {
            let mut permissions = metadata.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            permissions.set_readonly(false);
            let _ = fs::set_permissions(&path, permissions);
        }
        let _ = fs::remove_file(path);
    }
    Ok(())
}

const REMOTE_FILE_COPY_CAP: usize = 20;

/// Write a private, read-only copy of a file fetched from a remote host, to open on this machine.
///
/// The copy keeps the file's name, which is how the system picks an application for it, and is
/// read-only because saving into it would change nothing on the host. Older copies are pruned so
/// the directory stays near [`REMOTE_FILE_COPY_CAP`] files.
pub fn write_remote_file_copy(env: &PlatformEnv, name: &str, bytes: &[u8]) -> io::Result<PathBuf> {
    let dir = cache_dir(env).join("remote-files");
    fs_security::ensure_private_dir(&dir)?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    // Windows would drop trailing periods and spaces itself, and so change the name's extension.
    let name: String = name
        .trim_end_matches(['.', ' '])
        .chars()
        .rev()
        .take(120)
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '.' | '-' | '_' | ' ') {
                c
            } else {
                '_'
            }
        })
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let path = dir.join(format!("{stamp}-{name}"));
    fs_security::write_private_file(&path, bytes)?;
    let mut permissions = fs::metadata(&path)?.permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&path, permissions)?;
    prune_oldest(&dir, REMOTE_FILE_COPY_CAP, |_| true)?;
    Ok(path)
}

/// Decode a file link on the machine that owns the pane's files. Unix OSC 8 links can
/// include this machine's name, which `to_file_path` rejects. Windows uses hosts for UNC paths.
pub(crate) fn local_file_url_path(url: &url::Url) -> Option<PathBuf> {
    if url.scheme() != "file" {
        return None;
    }
    if cfg!(unix)
        && let Some(host) = url.host_str()
    {
        if !super::user::is_local_host(host) {
            return None;
        }
        let mut local = url.clone();
        // Clearing the host can leave an empty domain that `to_file_path` still rejects.
        local.set_host(Some("localhost")).ok()?;
        return local.to_file_path().ok();
    }
    url.to_file_path().ok()
}

/// `path`, as a pane shows it, as an absolute path on this machine: `~` is `home` and a relative
/// path starts at `cwd`. `None` when it is relative to something unknown.
pub fn absolute_shown_path(
    path: &str,
    cwd: Option<&std::path::Path>,
    home: Option<&std::path::Path>,
) -> Option<PathBuf> {
    let home_relative = path
        .strip_prefix('~')
        .filter(|rest| rest.is_empty() || rest.starts_with(['/', std::path::MAIN_SEPARATOR]));
    if let Some(rest) = home_relative {
        let rest = rest.trim_start_matches(['/', std::path::MAIN_SEPARATOR]);
        return Some(home?.join(rest));
    }
    let path = std::path::Path::new(path);
    if path.is_absolute() {
        return Some(path.to_path_buf());
    }
    // Drop the `.` of `./src/main.rs` so the result is the path a user would write. `..` stays:
    // removing it without asking the file system would be wrong across a symbolic link.
    Some(
        cwd?.join(path)
            .components()
            .filter(|part| *part != std::path::Component::CurDir)
            .collect(),
    )
}

/// Normalize a working directory reported by a shell (`OSC 7` / `OSC 9;9`) into the platform's
/// canonical spelling, or reject it (cross-platform plan Phase 6/10 path-encoding rules).
///
/// `None` means "not a usable absolute local path" - the caller must fall through to the next
/// precedence tier rather than repairing it. Repair is exactly the wrong instinct here: a path we
/// had to guess at is a path we should not be handing to `Command::current_dir`.
///
/// Unix: an absolute path (leading `/`) is already canonical; anything else is rejected.
///
/// Windows: accepts a drive path (`C:\…` or `C:/…`) and a UNC path (`\\server\share\…`),
/// rejects a drive-relative path (`C:foo`, which means "whatever `C:`'s current directory happens
/// to be" - a per-process notion no other process can resolve) and a rooted-but-driveless path
/// (`\foo`, which is relative to the current drive). Separators are normalized to `\` and a drive
/// letter is upper-cased, so two spellings of one directory compare equal.
pub fn normalize_reported_cwd(path: &str) -> Option<String> {
    if path.is_empty() || path.contains('\0') {
        return None;
    }
    if !cfg!(windows) {
        return path.starts_with('/').then(|| path.to_string());
    }

    let mut normalized = path.replace('/', "\\");
    // `OSC 7` carries a `file:` URI, and the URI keeps the separator ahead of the drive letter:
    // `file:///C:/Users/x` and `file://host/C:/Users/x` both yield a path of `/C:/Users/x`. That
    // single leading separator is URI syntax, not a rooted-but-driveless path, so strip it when a
    // drive letter follows. Without this every Windows shell report is rejected below.
    if let Some(rest) = normalized.strip_prefix('\\')
        && starts_with_drive_letter(rest)
    {
        normalized = rest.to_string();
    }
    if let Some(rest) = normalized.strip_prefix("\\\\") {
        // UNC: `\\server\share\…`. Requires at least a server and a share to name anything.
        let mut parts = rest.splitn(3, '\\').filter(|part| !part.is_empty());
        let (Some(_server), Some(_share)) = (parts.next(), parts.next()) else {
            return None;
        };
        return Some(normalized);
    }

    let mut chars = normalized.chars();
    let drive = chars.next()?;
    if !drive.is_ascii_alphabetic() || chars.next() != Some(':') || chars.next() != Some('\\') {
        return None;
    }
    Some(format!(
        "{}{}",
        drive.to_ascii_uppercase(),
        &normalized[1..]
    ))
}

/// Whether `value` begins with a `<letter>:` drive prefix.
///
/// Deliberately does not require a separator after the colon: `C:foo` is drive-relative and must
/// still reach the rejection below rather than being quietly stripped into something absolute.
fn starts_with_drive_letter(value: &str) -> bool {
    let mut chars = value.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic()) && chars.next() == Some(':')
}

/// Filesystem comparison rules of the machine that owns a path, independent of the client OS.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PathFamily {
    Posix,
    Windows,
}

impl PathFamily {
    /// Whether a PTY on this host notifies its shell to repaint prompt input on resize.
    pub(crate) fn prompt_redraw_on_resize(self) -> bool {
        self == Self::Posix
    }

    pub(crate) fn local() -> Self {
        Self::from_os(std::env::consts::OS)
    }

    pub(crate) fn from_os(os: &str) -> Self {
        if os == "windows" {
            Self::Windows
        } else {
            Self::Posix
        }
    }

    /// The rules that apply to an absolute `path` reported by some host, read from its shape:
    /// only a Windows path has a drive or UNC prefix. For paths a session server resolved, such as
    /// a checkout root, whose host's platform the caller may not know.
    pub(crate) fn of_path(path: &str) -> Self {
        if is_windows_path_shape(path) {
            Self::Windows
        } else {
            Self::Posix
        }
    }

    /// Paths typed for a session host may use different rules from the client OS.
    pub(crate) fn is_absolute(self, path: &str) -> bool {
        match self {
            Self::Posix => path.starts_with('/'),
            Self::Windows => {
                path.starts_with(r"\\")
                    || path.starts_with("//")
                    || (is_windows_path_shape(path)
                        && matches!(path.as_bytes().get(2), Some(b'/' | b'\\')))
            }
        }
    }

    pub(crate) fn paths_equal(self, a: &str, b: &str) -> bool {
        match self {
            Self::Windows => a.eq_ignore_ascii_case(b),
            Self::Posix => a == b,
        }
    }

    /// A key that is equal for exactly the paths [`Self::paths_equal`] treats as one, for grouping
    /// and for identities that must survive a change of spelling.
    pub(crate) fn identity(self, path: &str) -> String {
        match self {
            Self::Windows => path.to_ascii_lowercase(),
            Self::Posix => path.to_string(),
        }
    }
}

/// [`PathFamily::identity`] under the rules [`PathFamily::of_path`] reads from the path itself.
pub(crate) fn path_identity(path: &str) -> String {
    PathFamily::of_path(path).identity(path)
}

/// Whether two local paths name the same directory. Case-sensitive on Unix, case-insensitive on
/// Windows, whose shells can report a drive letter with different casing than the launch path.
pub fn paths_equal(a: &str, b: &str) -> bool {
    PathFamily::local().paths_equal(a, b)
}

/// Whether a path uses the Windows drive/UNC shape. Unix paths may legally contain `\` inside a
/// segment name, so backslash splitting must be reserved for paths that are actually Windows-like.
pub fn is_windows_path_shape(path: &str) -> bool {
    let bytes = path.as_bytes();
    path.starts_with("\\\\")
        || (bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic())
}

/// A path's non-empty components, split on whichever separators the path's own shape implies.
pub fn path_segments(path: &str) -> Vec<&str> {
    if is_windows_path_shape(path) {
        path.split(['\\', '/']).filter(|s| !s.is_empty()).collect()
    } else {
        path.split('/').filter(|s| !s.is_empty()).collect()
    }
}

/// The last component of a path — the directory or file name. `None` for a root-only path (`/`,
/// `C:\`), which has no leaf to name.
pub fn path_leaf(path: &str) -> Option<&str> {
    path_segments(path).last().copied()
}

/// The user's home directory for *display* purposes: `$HOME`, or `%USERPROFILE%` on Windows.
///
/// Deliberately separate from [`PlatformEnv::home`], which stays Unix-only because the XDG-style
/// directory tiers must not silently fall back to a Windows profile path. This one only ever feeds
/// text on screen, where a Windows user does want to see `~`.
fn display_home() -> Option<String> {
    home_directory()
}

/// The user's home directory (`$HOME`, or `%USERPROFILE%` on Windows), trimmed of a trailing
/// separator. Used as a spawn-cwd fallback for a pane the client supplied no directory for — a
/// `--remote` pane, where the local launch cwd is meaningless — so the session server starts it
/// (and reports it) in a sensible place even when `current_dir()` is unavailable (a detached
/// Windows server can land on an inaccessible working directory).
pub(crate) fn home_directory() -> Option<String> {
    let key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var(key)
        .ok()
        .map(|home| home.trim_end_matches(['/', '\\']).to_string())
        .filter(|home| !home.is_empty())
}

/// Find the nearest Git project containing `cwd`. A `.git` file counts as well as a directory so
/// worktrees and submodules are detected.
pub fn discover_project_root(cwd: &str) -> Option<String> {
    project_root_path(std::path::Path::new(cwd)).map(|dir| dir.to_string_lossy().into_owned())
}

/// Find the nearest checkout ancestor, including worktrees and submodules with a `.git` file.
/// Returns `None` outside a checkout; the caller chooses its fallback.
pub fn project_root_path(cwd: &std::path::Path) -> Option<&std::path::Path> {
    cwd.ancestors().find(|dir| dir.join(".git").exists())
}

/// The path `cwd` occupies inside its project, relative to `root` — `src/view` for a pane in
/// `~/Work/rozi/src/view`. Empty (`None`) at the project root itself.
pub fn project_relative_path(root: &str, cwd: &str) -> Option<String> {
    let relative = std::path::Path::new(cwd)
        .strip_prefix(std::path::Path::new(root))
        .ok()?;
    if relative.as_os_str().is_empty() {
        return None;
    }
    // Always the display spelling, whatever the host's separator: this is read as one label beside
    // a project name, not fed back to the filesystem.
    Some(
        relative
            .components()
            .map(|part| part.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/"),
    )
}

/// The branch `root` has checked out, or a short commit id when `HEAD` is detached. `None` when
/// `root` is not a repository, or `HEAD` is unreadable or says something neither of those.
///
/// Reads `HEAD` directly rather than running `git`: this is re-read on a timer for every pane in a
/// project (a checkout moves the branch without the working directory changing), where a process
/// spawn per pane per tick would be an absurd price for one line of text — and a repository stays
/// readable on a host with no `git` on `PATH`.
pub fn head_branch(root: &str) -> Option<String> {
    let git = std::path::Path::new(root).join(".git");
    let git_dir = if git.is_dir() {
        git
    } else {
        resolve_gitdir_file(&git)?
    };
    parse_head(&std::fs::read_to_string(git_dir.join("HEAD")).ok()?)
}

/// The primary checkout a linked worktree at `root` belongs to, or `None` when `root` is not a
/// linked worktree. That covers a primary checkout itself, a submodule, a worktree of a bare
/// repository, and anything unreadable.
///
/// A linked worktree's `.git` file points at `<repo>/.git/worktrees/<name>`, whose `commondir`
/// names the shared git directory. Only a common directory called `.git` has a checkout around it.
/// Reads files rather than running `git`, for the same reason [`head_branch`] does.
pub fn primary_checkout(root: &str) -> Option<String> {
    let git = std::path::Path::new(root).join(".git");
    if git.is_dir() {
        return None;
    }
    let git_dir = resolve_gitdir_file(&git)?;
    let common = std::fs::read_to_string(git_dir.join("commondir")).ok()?;
    let common = common.trim();
    if common.is_empty() {
        return None;
    }
    // Resolved lexically rather than canonicalized, so the result is spelled the way the primary
    // checkout's own root is (no `\\?\` prefix, no resolved `/var` symlink) and compares equal to it.
    let mut resolved = std::path::PathBuf::new();
    for part in git_dir.join(common).components() {
        match part {
            std::path::Component::ParentDir => {
                resolved.pop();
            }
            std::path::Component::CurDir => {}
            other => resolved.push(other),
        }
    }
    let common = resolved;
    if common.file_name()? != ".git" {
        return None;
    }
    Some(common.parent()?.to_string_lossy().into_owned())
}

/// A linked worktree and a submodule have a `.git` *file* holding `gitdir: <path>`, pointing at the
/// real git directory. A relative target is resolved against the directory holding the file.
fn resolve_gitdir_file(git_file: &std::path::Path) -> Option<std::path::PathBuf> {
    let contents = std::fs::read_to_string(git_file).ok()?;
    let target = contents.trim().strip_prefix("gitdir:")?.trim();
    if target.is_empty() {
        return None;
    }
    let target = std::path::Path::new(target);
    if target.is_absolute() {
        return Some(target.to_path_buf());
    }
    Some(git_file.parent()?.join(target))
}

fn parse_head(head: &str) -> Option<String> {
    let head = head.trim();
    if let Some(reference) = head.strip_prefix("ref:") {
        let reference = reference.trim();
        let name = reference.strip_prefix("refs/heads/").unwrap_or(reference);
        return (!name.is_empty()).then(|| name.to_string());
    }
    // Detached: `HEAD` holds the raw commit id, shown short the way a shell prompt shows it. The
    // hex check is what keeps a `HEAD` in some future format from being displayed as a branch.
    let detached = head.len() >= 7 && head.chars().all(|ch| ch.is_ascii_hexdigit());
    detached.then(|| head.chars().take(7).collect())
}

/// Compact cwd label for pane chrome. Inside a Git project this keeps the project name plus the
/// path relative to its root (`rozi/src/view`), which identifies both project and location. An
/// ordinary cwd falls back to its home-relative or absolute spelling.
pub fn display_cwd(cwd: &str) -> String {
    let Some(root) = discover_project_root(cwd) else {
        return compress_home(cwd);
    };
    let root = std::path::Path::new(&root);
    let cwd = std::path::Path::new(cwd);
    let Some(project) = root.file_name() else {
        return compress_home(cwd.to_string_lossy().as_ref());
    };
    let Ok(relative) = cwd.strip_prefix(root) else {
        return compress_home(cwd.to_string_lossy().as_ref());
    };
    if relative.as_os_str().is_empty() {
        project.to_string_lossy().into_owned()
    } else {
        std::path::Path::new(project)
            .join(relative)
            .to_string_lossy()
            .into_owned()
    }
}

/// Replace a leading local home-directory prefix with `~` for display. Leaves other paths alone.
/// Remote paths must not be compared against this machine's home directory.
pub fn compress_home(path: &str) -> String {
    let Some(home) = display_home() else {
        return path.to_string();
    };
    // A trailing separator is a spelling difference, not a different directory, and it must not be
    // what stops `/home/you/` from matching `/home/you`.
    let path = match path.trim_end_matches(['/', '\\']) {
        "" => path,
        trimmed => trimmed,
    };
    if paths_equal(path, &home) {
        return "~".to_string();
    }
    // The separator must be part of the match, or `/home/youssef` would compress against
    // `/home/you`.
    for separator in ['/', '\\'] {
        let prefix = format!("{home}{separator}");
        if path.len() > prefix.len() && paths_equal(&path[..prefix.len()], &prefix) {
            return format!("~{separator}{}", &path[prefix.len()..]);
        }
    }
    path.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn a_binary_an_update_unlinked_is_still_reached_through_its_process() {
        let exe = std::env::current_exe().unwrap();
        assert_eq!(runnable_cli_binary(exe.clone(), std::process::id()), exe);

        let unlinked = PathBuf::from(format!("{} (deleted)", exe.display()));
        let runnable = runnable_cli_binary(unlinked, std::process::id());
        assert_eq!(
            runnable.canonicalize().unwrap(),
            exe.canonicalize().unwrap()
        );
    }

    #[cfg(unix)]
    #[test]
    fn desktop_restart_follows_the_managed_cli_after_activation() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let root = tempfile::tempdir().unwrap();
        let env = PlatformEnv {
            home: Some(root.path().to_owned()),
            xdg_data_home: Some(root.path().join("data")),
            ..Default::default()
        };
        let versions = data_dir(&env).join("versions");
        let old = versions.join("0.5.1/rozi");
        let active = versions.join("0.5.2/rozi");
        let managed = managed_command_path(&env);
        fs::create_dir_all(managed.parent().unwrap()).unwrap();
        for cli in [&old, &active] {
            fs::create_dir_all(cli.parent().unwrap()).unwrap();
            fs::write(cli, b"cli executable fixture").unwrap();
            fs::set_permissions(cli, fs::Permissions::from_mode(0o700)).unwrap();
        }
        symlink(&active, &managed).unwrap();
        // The previous window prepended the resolved CLI directory before the link moved.
        let previous = old.canonicalize().unwrap();
        let inherited = prepend_path_directory(
            previous.parent().unwrap(),
            Some(managed.parent().unwrap().as_os_str()),
        )
        .unwrap();
        let paths = desktop_restart_path(&env, &inherited).unwrap();
        let sibling = root.path().join("rozi");
        assert_eq!(
            find_desktop_companion_with(sibling.clone(), Some(managed.clone()), &paths, |_| true)
                .unwrap(),
            active.canonicalize().unwrap()
        );

        // A third-party CLI replacing the managed command must also beat retained builds.
        fs::remove_file(&managed).unwrap();
        let other = root.path().join("other/versions/0.5.1");
        fs::create_dir_all(&other).unwrap();
        let external = other.join("rozi");
        fs::copy(&old, &external).unwrap();
        let inherited = std::env::join_paths([previous.parent().unwrap(), &other]).unwrap();
        let paths = desktop_restart_path(&env, &inherited).unwrap();
        assert_eq!(
            find_desktop_companion_with(sibling, Some(managed), &paths, |_| true).unwrap(),
            external.canonicalize().unwrap()
        );
    }

    #[test]
    fn desktop_restart_discards_bundled_cli_directories_but_keeps_user_path_order() {
        let root = tempfile::tempdir().unwrap();
        let env = PlatformEnv {
            rozi_runtime_dir: Some(root.path().to_owned()),
            ..Default::default()
        };
        let desktop = desktop_data_dir(&env);
        let first = root.path().join("cargo/bin");
        let second = root.path().join("other/versions/0.5.1");
        let inherited = std::env::join_paths([
            desktop.join("versions/0.5.1"),
            first.clone(),
            desktop.join("seed"),
            second.clone(),
        ])
        .unwrap();
        assert_eq!(
            desktop_restart_path(&env, &inherited).unwrap(),
            std::env::join_paths([first, second]).unwrap()
        );
    }

    #[test]
    fn desktop_companion_prefers_compatible_path_and_falls_back_to_sibling() {
        let root = tempfile::tempdir().unwrap();
        let install = root.path().join("install");
        fs::create_dir(&install).unwrap();
        let sibling = root.path().join(desktop_companion_name());
        let installed = install.join(desktop_companion_name());
        for path in [&sibling, &installed] {
            fs::write(path, b"cli executable fixture").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
            }
        }

        let paths = std::env::join_paths([&install]).unwrap();
        // A compatible CLI on PATH wins over the bundled sibling.
        assert_eq!(
            find_desktop_companion_with(sibling.clone(), None, &paths, |_| true).unwrap(),
            installed.canonicalize().unwrap()
        );
        // An incompatible CLI on PATH is skipped, falling back to the bundled sibling.
        assert_eq!(
            find_desktop_companion_with(sibling.clone(), None, &paths, |_| false).unwrap(),
            sibling.canonicalize().unwrap()
        );
        // Removing PATH binary falls back to sibling; removing both returns NotFound.
        fs::remove_file(&installed).unwrap();
        assert_eq!(
            find_desktop_companion_with(sibling.clone(), None, &paths, |_| true).unwrap(),
            sibling.canonicalize().unwrap()
        );
        fs::remove_file(&sibling).unwrap();
        assert_eq!(
            find_desktop_companion_with(sibling, None, &paths, |_| true)
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );
    }

    #[test]
    fn protocol_compatibility_checks_rozi_version_banner_and_window() {
        let min = crate::session::protocol::MIN_SUPPORTED_PROTOCOL;
        let max = crate::session::protocol::PROTOCOL_VERSION;
        assert!(version_output_is_protocol_compatible(&format!(
            "rozi 0.4.0\nprotocol_min={min}\nprotocol_max={max}\n"
        )));
        assert!(version_output_is_protocol_compatible(&format!(
            "rozi 0.3.0\nprotocol_min={min}\nprotocol_max={min}\n"
        )));
        assert!(!version_output_is_protocol_compatible(&format!(
            "rozi 9.9.9\nprotocol_min={}\nprotocol_max={}\n",
            max + 1,
            max + 2
        )));
        assert!(!version_output_is_protocol_compatible("not-rozi 1.0.0\n"));
    }

    #[test]
    fn project_root_paths_cover_checkouts_worktrees_and_absence() {
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path().join("checkout");
        let nested = root.join("src/deep");
        fs::create_dir_all(&nested).unwrap();
        assert_eq!(project_root_path(&nested), None);
        fs::create_dir(root.join(".git")).unwrap();
        assert_eq!(project_root_path(&root), Some(root.as_path()));
        assert_eq!(project_root_path(&nested), Some(root.as_path()));
        fs::remove_dir(root.join(".git")).unwrap();
        fs::write(root.join(".git"), "gitdir: /somewhere/else").unwrap();
        assert_eq!(project_root_path(&nested), Some(root.as_path()));
        assert_eq!(
            discover_project_root(nested.to_str().unwrap()),
            Some(root.to_string_lossy().into_owned())
        );
    }

    #[test]
    fn path_family_comparison_is_independent_of_the_client_os() {
        assert!(
            PathFamily::from_os("windows")
                .paths_equal(r"C:\Users\Adam\src\rozi", r"c:\Users\Adam\src\rozi")
        );
        for os in ["linux", "macos", "netbsd"] {
            assert!(!PathFamily::from_os(os).paths_equal("/src/Foo", "/src/foo"));
        }
    }

    #[test]
    fn project_relative_path_names_the_place_inside_the_project() {
        assert_eq!(
            project_relative_path("/home/x/rozi", "/home/x/rozi/src/view").as_deref(),
            Some("src/view")
        );
        // The root itself is not "somewhere inside" the project.
        assert_eq!(project_relative_path("/home/x/rozi", "/home/x/rozi"), None);
        // A cwd outside the claimed root is not describable relative to it.
        assert_eq!(project_relative_path("/home/x/rozi", "/home/x/other"), None);
    }

    #[test]
    fn head_is_read_as_a_branch_a_short_commit_or_nothing() {
        assert_eq!(
            parse_head("ref: refs/heads/master\n").as_deref(),
            Some("master")
        );
        assert_eq!(
            parse_head("ref: refs/heads/feat/pricing\n").as_deref(),
            Some("feat/pricing")
        );
        // Detached: the raw commit id, shown short the way a prompt shows it.
        assert_eq!(
            parse_head("9fceb02d0ae598e95dc970b74767f19372d61af8\n").as_deref(),
            Some("9fceb02")
        );
        // Neither shape: better nothing than a line of a format nobody here understands.
        assert_eq!(parse_head("something else entirely"), None);
        assert_eq!(parse_head("ref:  \n"), None);
        assert_eq!(parse_head(""), None);
    }

    /// The end-to-end read against a real repository, including the worktree form where `.git` is a
    /// file pointing elsewhere — the case a naive `<root>/.git/HEAD` join gets wrong.
    #[test]
    fn head_branch_reads_plain_repositories_and_worktree_pointers() {
        let dir = std::env::temp_dir().join(format!("rozi-head-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let repo = dir.join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(repo.join(".git").join("HEAD"), b"ref: refs/heads/master\n").unwrap();
        assert_eq!(
            head_branch(&repo.to_string_lossy()).as_deref(),
            Some("master")
        );

        // A linked worktree: `.git` is a file, and its `gitdir:` target holds the real HEAD.
        let worktree = dir.join("wt");
        let gitdir = repo.join(".git").join("worktrees").join("wt");
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::create_dir_all(&gitdir).unwrap();
        std::fs::write(gitdir.join("HEAD"), b"ref: refs/heads/feat/pricing\n").unwrap();
        std::fs::write(
            worktree.join(".git"),
            format!("gitdir: {}\n", gitdir.to_string_lossy()).as_bytes(),
        )
        .unwrap();
        assert_eq!(
            head_branch(&worktree.to_string_lossy()).as_deref(),
            Some("feat/pricing")
        );

        // A relative `gitdir:` resolves against the directory holding the file, not the process cwd.
        std::fs::write(
            worktree.join(".git"),
            b"gitdir: ../repo/.git/worktrees/wt\n",
        )
        .unwrap();
        assert_eq!(
            head_branch(&worktree.to_string_lossy()).as_deref(),
            Some("feat/pricing")
        );

        // Not a repository at all.
        assert_eq!(head_branch(&dir.to_string_lossy()), None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn primary_checkout_follows_a_linked_worktree_home() {
        let dir = std::env::temp_dir().join(format!("rozi-primary-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let repo = dir.join("repo");
        let gitdir = repo.join(".git").join("worktrees").join("wt");
        std::fs::create_dir_all(&gitdir).unwrap();
        std::fs::write(gitdir.join("commondir"), b"../..\n").unwrap();
        let worktree = repo.join(".claude").join("worktrees").join("wt");
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::write(
            worktree.join(".git"),
            format!("gitdir: {}\n", gitdir.to_string_lossy()).as_bytes(),
        )
        .unwrap();
        // Spelled exactly as the primary checkout's own project root is, so the two compare equal.
        assert_eq!(
            primary_checkout(&worktree.to_string_lossy()),
            discover_project_root(&repo.to_string_lossy())
        );
        assert_eq!(
            primary_checkout(&worktree.to_string_lossy()).as_deref(),
            Some(repo.to_string_lossy().as_ref())
        );
        // The primary checkout is not a worktree of anything.
        assert_eq!(primary_checkout(&repo.to_string_lossy()), None);

        // A submodule's `.git` file points at a git directory with no `commondir`.
        let module_dir = repo.join(".git").join("modules").join("sub");
        std::fs::create_dir_all(&module_dir).unwrap();
        let submodule = repo.join("sub");
        std::fs::create_dir_all(&submodule).unwrap();
        std::fs::write(
            submodule.join(".git"),
            format!("gitdir: {}\n", module_dir.to_string_lossy()).as_bytes(),
        )
        .unwrap();
        assert_eq!(primary_checkout(&submodule.to_string_lossy()), None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn path_leaf_and_segments_respect_the_path_shape() {
        assert_eq!(path_leaf("/home/you/repo"), Some("repo"));
        assert_eq!(path_leaf("/home/you/repo/"), Some("repo"));
        assert_eq!(path_leaf("/"), None);
        assert_eq!(path_leaf("C:\\Users\\you\\repo"), Some("repo"));
        // A Unix directory whose name contains a backslash is one segment, not two.
        assert_eq!(
            path_segments("/home/you/my\\dir"),
            vec!["home", "you", "my\\dir"]
        );
    }

    #[test]
    fn compress_home_only_matches_a_whole_leading_component() {
        let restore = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
        let key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        unsafe { std::env::set_var(key, "/home/you") };

        assert_eq!(compress_home("/home/you/Work/repo"), "~/Work/repo");
        assert_eq!(compress_home("/home/you"), "~");
        assert_eq!(compress_home("/home/you/"), "~");
        // A sibling whose name merely starts with the home path is not under it.
        assert_eq!(compress_home("/home/youssef/repo"), "/home/youssef/repo");
        assert_eq!(compress_home("/srv/build"), "/srv/build");

        match restore {
            Some(value) => unsafe { std::env::set_var(key, value) },
            None => unsafe { std::env::remove_var(key) },
        }
    }

    #[test]
    fn user_dirs_file_names_the_media_folder_or_turns_it_off() {
        let home = std::path::Path::new("/home/you");
        let read = |file: Option<&str>| xdg_user_dir(file, home, MediaKind::Pictures);
        assert_eq!(read(None), Some(PathBuf::from("/home/you/Pictures")));
        assert_eq!(
            read(Some(
                "# set by xdg-user-dirs-update\nXDG_PICTURES_DIR=\"$HOME/Obrazy\"\n"
            )),
            Some(PathBuf::from("/home/you/Obrazy"))
        );
        assert_eq!(
            read(Some("XDG_PICTURES_DIR=\"/data/pics\"")),
            Some(PathBuf::from("/data/pics"))
        );
        assert_eq!(read(Some("XDG_PICTURES_DIR=\"$HOME/\"")), None);
        assert_eq!(
            read(Some(
                r#"XDG_PICTURES_DIR="$HOME/My \"best\" pics" # not "Pictures""#
            )),
            Some(PathBuf::from("/home/you/My \"best\" pics"))
        );
        // Named but unusable is not the same as not named.
        assert_eq!(read(Some("XDG_PICTURES_DIR=\"Pictures\"")), None);
        assert_eq!(
            read(Some("XDG_VIDEOS_DIR=\"$HOME/Filmy\"")),
            Some(PathBuf::from("/home/you/Pictures"))
        );
    }

    #[test]
    fn captures_go_to_the_media_folder_unless_the_runtime_is_isolated() {
        let scratch = tempfile::tempdir().unwrap();
        let pictures = scratch.path().join("Pictures");
        fs::create_dir(&pictures).unwrap();
        let mut env = PlatformEnv {
            xdg_state_home: Some(scratch.path().join("state")),
            local_appdata: Some(scratch.path().join("state")),
            pictures_dir: Some(pictures.clone()),
            ..PlatformEnv::default()
        };
        let dir = capture_dir(&env, None).unwrap();
        assert_eq!(dir, pictures.join("rozi"));
        assert!(dir.is_dir());

        env.rozi_runtime_dir = Some(scratch.path().join("runtime"));
        assert_eq!(
            capture_dir(&env, None).unwrap(),
            scratch.path().join("runtime/state/captures")
        );
    }

    fn env_with_home(home: &str) -> PlatformEnv {
        PlatformEnv {
            home: Some(PathBuf::from(home)),
            ..PlatformEnv::default()
        }
    }

    #[test]
    fn config_dir_prefers_xdg_override() {
        let env = PlatformEnv {
            xdg_config_home: Some(PathBuf::from("/custom/config")),
            home: Some(PathBuf::from("/home/user")),
            ..PlatformEnv::default()
        };
        assert_eq!(config_dir(&env), PathBuf::from("/custom/config/rozi"));
    }

    #[test]
    fn config_dir_falls_back_to_home_dot_config() {
        let env = env_with_home("/home/user");
        assert_eq!(config_dir(&env), PathBuf::from("/home/user/.config/rozi"));
    }

    /// The bug this exists for: whichever writer created the state directory first used a plain
    /// `create_dir_all`, so it landed at the umask default — and every private write into it failed
    /// silently from then on, for the life of the installation.
    #[cfg(unix)]
    #[test]
    fn a_permissive_state_directory_rozi_owns_is_repaired_rather_than_refused() {
        use std::os::unix::fs::PermissionsExt;

        let home = crate::test_support::private_temp_dir("state-dir-repair");
        let env = env_with_home(home.to_str().expect("utf-8 scratch path"));
        let dir = state_dir(&env);
        fs::create_dir_all(&dir).expect("a state directory created the old way");
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755))
            .expect("leave it world-readable");
        assert!(
            fs_security::ensure_private_dir(&dir).is_err(),
            "the directory starts in the state that broke persistence"
        );

        assert_eq!(private_state_dir(&env).expect("repaired"), dir);
        assert_eq!(
            fs::metadata(&dir)
                .expect("state directory")
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        let _ = fs::remove_dir_all(&home);
    }

    /// The repair only ever tightens, and only a real directory. A symlink is left alone, so a link
    /// planted at the state path cannot aim a chmod at whatever it points to.
    #[cfg(unix)]
    #[test]
    fn the_repair_does_not_follow_a_symlink() {
        use std::os::unix::fs::PermissionsExt;

        let home = crate::test_support::private_temp_dir("state-dir-symlink");
        let elsewhere = home.join("elsewhere");
        fs::create_dir_all(&elsewhere).expect("target directory");
        fs::set_permissions(&elsewhere, fs::Permissions::from_mode(0o755)).expect("permissive");

        let env = env_with_home(home.to_str().expect("utf-8 scratch path"));
        let dir = state_dir(&env);
        fs::create_dir_all(dir.parent().expect("state parent")).expect("state parent");
        std::os::unix::fs::symlink(&elsewhere, &dir).expect("symlink at the state path");

        assert!(
            private_state_dir(&env).is_err(),
            "a symlink is not repaired"
        );
        assert_eq!(
            fs::metadata(&elsewhere)
                .expect("target directory")
                .permissions()
                .mode()
                & 0o777,
            0o755,
            "and what it pointed at is untouched"
        );
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn state_dir_falls_back_to_home_local_state() {
        let env = env_with_home("/home/user");
        assert_eq!(
            state_dir(&env),
            PathBuf::from("/home/user/.local/state/rozi")
        );
    }

    /// The production Windows environment: `LOCALAPPDATA`, and neither `HOME` nor any `XDG_*`.
    /// Every state writer once refused it, so a new session server could not start on Windows.
    #[cfg(windows)]
    #[test]
    fn state_is_available_on_windows_from_local_appdata_alone() {
        let env = PlatformEnv {
            local_appdata: Some(PathBuf::from(r"C:\Users\user\AppData\Local")),
            ..PlatformEnv::default()
        };
        assert_eq!(
            state_dir_if_available(&env),
            Some(PathBuf::from(r"C:\Users\user\AppData\Local\rozi\state"))
        );
        assert_eq!(
            state_dir_if_available(&env_with_home(r"C:\Users\user")),
            None,
            "a HOME without LOCALAPPDATA would put Windows state under a Unix-style path"
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn state_is_available_on_unix_from_home_or_xdg_state_home() {
        assert_eq!(
            state_dir_if_available(&env_with_home("/home/user")),
            Some(PathBuf::from("/home/user/.local/state/rozi"))
        );
        let xdg_only = PlatformEnv {
            xdg_state_home: Some(PathBuf::from("/custom/state")),
            ..PlatformEnv::default()
        };
        assert_eq!(
            state_dir_if_available(&xdg_only),
            Some(PathBuf::from("/custom/state/rozi"))
        );
        let appdata_only = PlatformEnv {
            local_appdata: Some(PathBuf::from("/somewhere")),
            ..PlatformEnv::default()
        };
        assert_eq!(state_dir_if_available(&appdata_only), None);
    }

    #[test]
    fn state_is_unavailable_rather_than_relative_to_the_working_directory() {
        assert_eq!(state_dir_if_available(&PlatformEnv::default()), None);
    }

    #[test]
    fn a_remote_file_copy_keeps_its_extension_and_cannot_be_written() {
        let home = tempfile::tempdir().unwrap();
        let env = env_with_home(&home.path().display().to_string());
        let copy = write_remote_file_copy(&env, "../build log.PNG. ", b"png").unwrap();
        let name = copy.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.ends_with("-.._build log.PNG"), "{name}");
        assert!(copy.starts_with(cache_dir(&env).join("remote-files")));
        assert_eq!(fs::read(&copy).unwrap(), b"png");
        assert!(fs::metadata(&copy).unwrap().permissions().readonly());
    }

    #[test]
    fn cache_dir_falls_back_to_home_dot_cache() {
        let env = env_with_home("/home/user");
        assert_eq!(cache_dir(&env), PathBuf::from("/home/user/.cache/rozi"));
    }

    #[cfg(not(windows))]
    #[test]
    fn data_dir_prefers_xdg_data_home_and_falls_back_to_local_share() {
        let env = PlatformEnv {
            xdg_data_home: Some(PathBuf::from("/custom/data")),
            home: Some(PathBuf::from("/home/user")),
            ..PlatformEnv::default()
        };
        assert_eq!(data_dir(&env), PathBuf::from("/custom/data/rozi"));
        assert_eq!(
            data_dir(&env_with_home("/home/user")),
            PathBuf::from("/home/user/.local/share/rozi")
        );
    }

    #[cfg(windows)]
    #[test]
    fn data_dir_uses_local_appdata_on_windows() {
        let env = PlatformEnv {
            local_appdata: Some(PathBuf::from(r"C:\Users\user\AppData\Local")),
            ..PlatformEnv::default()
        };
        assert_eq!(
            data_dir(&env),
            PathBuf::from(r"C:\Users\user\AppData\Local\rozi")
        );
    }

    #[test]
    fn extension_logs_are_private_per_extension_and_removal_leaves_the_locks() {
        let root = tempfile::tempdir().unwrap();
        let env = PlatformEnv {
            xdg_data_home: Some(root.path().to_path_buf()),
            home: Some(root.path().to_path_buf()),
            local_appdata: Some(root.path().to_path_buf()),
            ..PlatformEnv::default()
        };
        let dir = ensure_extension_log_dir(&env, "git-tools").unwrap();
        assert_eq!(dir, extension_log_dir(&env, "git-tools"));
        assert!(!dir.starts_with(extension_state_dir(&env, "git-tools")));
        assert!(!dir.starts_with(extensions_dir(&env)));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        assert!(ensure_extension_log_dir(&env, "../escape").is_err());
        assert!(remove_extension_logs(&env, "../escape").is_err());
        // Removal takes the logs and leaves what the writers synchronize on.
        for kept in ["commands.lock", "notes.txt"] {
            std::fs::write(dir.join(kept), "").unwrap();
        }
        for gone in ["commands.log", "commands.log.1", "service.watch.log"] {
            std::fs::write(dir.join(gone), "output\n").unwrap();
        }
        assert!(remove_extension_logs(&env, "git-tools").unwrap());
        assert!(dir.is_dir());
        let mut left: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left, ["commands.lock", "notes.txt"]);
        assert!(!remove_extension_logs(&env, "git-tools").unwrap());
        // An extension that never logged has nothing to remove.
        assert!(!remove_extension_logs(&env, "never-ran").unwrap());
    }

    #[test]
    fn extension_state_is_private_beside_the_installations_and_survives_nothing_but_a_purge() {
        let root = tempfile::tempdir().unwrap();
        let env = PlatformEnv {
            xdg_data_home: Some(root.path().to_path_buf()),
            home: Some(root.path().to_path_buf()),
            local_appdata: Some(root.path().to_path_buf()),
            ..PlatformEnv::default()
        };
        let dir = ensure_extension_state_dir(&env, "git-tools").unwrap();
        assert_eq!(dir, extension_state_dir(&env, "git-tools"));
        assert!(!dir.starts_with(extensions_dir(&env)));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
        fs::write(dir.join("cache.json"), b"{}").unwrap();
        assert_eq!(ensure_extension_state_dir(&env, "git-tools").unwrap(), dir);
        assert!(
            dir.join("cache.json").is_file(),
            "ensuring again keeps state"
        );

        assert!(remove_extension_state_dir(&env, "git-tools").unwrap());
        assert!(!dir.exists());
        assert!(!remove_extension_state_dir(&env, "git-tools").unwrap());
    }

    #[test]
    fn extension_state_refuses_anything_but_an_extension_id() {
        let env = env_with_home("/home/user");
        for id in ["", "..", "../x", "a/b", "A", "a\\b"] {
            assert_eq!(
                ensure_extension_state_dir(&env, id).unwrap_err().kind(),
                io::ErrorKind::InvalidInput,
                "{id:?}"
            );
            assert!(remove_extension_state_dir(&env, id).is_err(), "{id:?}");
        }
    }

    #[test]
    fn managed_command_path_uses_the_platform_stable_command_location() {
        let env = if cfg!(windows) {
            PlatformEnv {
                local_appdata: Some(PathBuf::from(r"C:\Users\user\AppData\Local")),
                ..PlatformEnv::default()
            }
        } else {
            env_with_home("/home/user")
        };
        if cfg!(windows) {
            assert_eq!(
                managed_command_path(&env),
                PathBuf::from(r"C:\Users\user\AppData\Local\rozi\bin\rozi.exe")
            );
        } else {
            assert_eq!(
                managed_command_path(&env),
                PathBuf::from("/home/user/.local/bin/rozi")
            );
        }
    }

    #[test]
    fn relative_xdg_override_is_rejected_not_silently_used() {
        // A relative XDG_CONFIG_HOME must never be interpreted relative to the process cwd;
        // PlatformEnv::from_process already filters these out via `env_absolute_path`, but the
        // resolution functions here must also behave correctly if an override slips through as
        // `None` from a relative value, falling through to the next tier.
        let env = PlatformEnv {
            xdg_config_home: None, // simulates env_absolute_path rejecting "relative/path"
            home: Some(PathBuf::from("/home/user")),
            ..PlatformEnv::default()
        };
        assert_eq!(config_dir(&env), PathBuf::from("/home/user/.config/rozi"));
    }

    #[test]
    fn env_absolute_path_rejects_relative_values() {
        // Directly exercises the filter `PlatformEnv::from_process` relies on.
        assert!(super::env_absolute_path("__ROZI_TEST_NONEXISTENT_VAR__").is_none());
    }

    #[test]
    fn no_home_and_no_xdg_falls_back_to_dotdir_relative_path() {
        let env = PlatformEnv::default();
        assert_eq!(config_dir(&env), PathBuf::from(".config/rozi"));
        assert_eq!(state_dir(&env), PathBuf::from(".local/state/rozi"));
        assert_eq!(cache_dir(&env), PathBuf::from(".cache/rozi"));
    }

    #[test]
    fn runtime_dir_resolves_from_injected_platform_env() {
        let temp = std::env::temp_dir().join(format!("rozi-paths-test-{}", std::process::id()));
        let env = PlatformEnv {
            xdg_runtime_dir: Some(temp.join("run")),
            local_appdata: Some(temp.join("local_appdata")),
            ..PlatformEnv::default()
        };
        let dir = runtime_dir(&env).expect("runtime dir created");
        if cfg!(windows) {
            assert_eq!(dir, temp.join("local_appdata").join(APP_DIR).join("run"));
        } else {
            assert_eq!(dir, temp.join("run").join(APP_DIR));
        }
        let _ = std::fs::remove_dir_all(&temp);
    }

    /// A server reached through Tailscale SSH has no `XDG_RUNTIME_DIR`; it must still land where the
    /// desktop clients of the same user look, or its session reads as restorable to them.
    #[cfg(unix)]
    #[test]
    fn login_runtime_dir_accepts_only_a_private_directory_of_this_user() {
        use std::os::unix::fs::PermissionsExt;

        let base = std::env::temp_dir().join(format!("rozi-login-run-{}", std::process::id()));
        let uid = fs_security::current_uid();
        let dir = base.join(uid.to_string());
        assert_eq!(login_runtime_dir_in(&base, uid), None, "missing directory");

        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(login_runtime_dir_in(&base, uid), None, "group/other access");

        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(login_runtime_dir_in(&base, uid), Some(dir.clone()));

        let other = uid.wrapping_add(1);
        std::os::unix::fs::symlink(&dir, base.join(other.to_string())).unwrap();
        assert_eq!(login_runtime_dir_in(&base, other), None, "symlink");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn fallback_runtime_dir_path_is_per_user_and_stable() {
        let first = fallback_runtime_dir_path();
        let second = fallback_runtime_dir_path();
        assert_eq!(first, second);
        assert!(
            first
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("rozi-")
        );
    }

    /// The temp directory is where this belongs, and it stays there whenever an endpoint fits.
    #[cfg(unix)]
    #[test]
    fn fallback_runtime_dir_stays_in_a_temp_dir_that_fits() {
        assert_eq!(
            fallback_runtime_dir_in(PathBuf::from("/tmp"), "501"),
            PathBuf::from("/tmp/rozi-501")
        );
    }

    /// macOS's per-user `TMPDIR`, which is the case this rule exists for: 48 bytes before rozi has
    /// written anything, and an ssh control socket or a long session name then has nowhere to land.
    #[cfg(unix)]
    #[test]
    fn fallback_runtime_dir_leaves_a_temp_dir_too_small_for_an_endpoint() {
        let cramped = PathBuf::from("/var/folders/df/djsxfhc17x95674wsm_g8s980000gn/T");
        let resolved = fallback_runtime_dir_in(cramped.clone(), "501");
        assert!(
            !resolved.starts_with(&cramped),
            "a temp directory with no room for an endpoint was kept: {}",
            resolved.display()
        );
        assert!(
            resolved.as_os_str().len() + RUNTIME_DIR_HEADROOM
                <= super::super::ipc::MAX_ENDPOINT_PATH_LEN,
            "the replacement has no room either: {}",
            resolved.display()
        );
    }

    /// [`RUNTIME_DIR_HEADROOM`] is a number, and a number drifts away from what it was measured
    /// from. These are the two longest things that land in the runtime directory; if either grows
    /// past the reservation, a socket stops binding somewhere far from here.
    #[cfg(unix)]
    #[test]
    fn runtime_dir_headroom_covers_every_endpoint_that_lands_in_it() {
        let longest_session = format!(
            "/session-{}.sock",
            "a".repeat(crate::session::discovery::MAX_SESSION_NAME_LEN)
        );
        assert!(
            longest_session.len() <= RUNTIME_DIR_HEADROOM,
            "a session endpoint no longer fits the reservation: {} > {RUNTIME_DIR_HEADROOM}",
            longest_session.len()
        );
        // `/ssh-` + the 40-hex `%C` expansion + OpenSSH's `.<16 random>` temporary suffix.
        let ssh_control = "/ssh-".len() + 40 + 17;
        assert!(
            ssh_control <= RUNTIME_DIR_HEADROOM,
            "an ssh control socket no longer fits the reservation: {ssh_control} > {RUNTIME_DIR_HEADROOM}"
        );
        let longest_peer_bridge = format!(
            "/peer-{}@12345678.sock",
            "a".repeat(crate::session::remote::MAX_PEER_IDENTITY_LEN)
        );
        assert!(
            longest_peer_bridge.len() <= RUNTIME_DIR_HEADROOM,
            "a peer bridge endpoint no longer fits the reservation: {} > {RUNTIME_DIR_HEADROOM}",
            longest_peer_bridge.len()
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn reported_cwd_on_unix_accepts_only_absolute_paths() {
        assert_eq!(
            normalize_reported_cwd("/home/user/src"),
            Some("/home/user/src".to_string())
        );
        assert_eq!(normalize_reported_cwd("home/user"), None);
        assert_eq!(normalize_reported_cwd(""), None);
        // A NUL is never a legitimate path byte and must never reach `Command::current_dir`.
        assert_eq!(normalize_reported_cwd("/home/\0user"), None);
    }

    #[cfg(windows)]
    #[test]
    fn reported_cwd_on_windows_normalizes_drives_and_unc_and_rejects_the_rest() {
        assert_eq!(
            normalize_reported_cwd("c:/Users/x"),
            Some(r"C:\Users\x".to_string())
        );
        assert_eq!(
            normalize_reported_cwd(r"C:\Users\x"),
            Some(r"C:\Users\x".to_string())
        );
        // The shape `OSC 7` actually delivers. `parse_file_uri` splits at the first `/` and keeps
        // it, so `file:///C:/Users/x` and `file://host/C:/Users/x` both arrive with the separator
        // still in front of the drive letter. The two spellings above never occur on the wire.
        assert_eq!(
            normalize_reported_cwd("/C:/Users/x"),
            Some(r"C:\Users\x".to_string())
        );
        assert_eq!(
            normalize_reported_cwd(r"\C:\Users\x"),
            Some(r"C:\Users\x".to_string())
        );
        // Stripping the URI separator must not turn a drive-relative path into an absolute one.
        assert_eq!(normalize_reported_cwd("/C:Users"), None);
        assert_eq!(
            normalize_reported_cwd(r"\\server\share\dir"),
            Some(r"\\server\share\dir".to_string())
        );
        // Drive-relative: means "wherever C:'s per-process current directory points", which no
        // other process can resolve.
        assert_eq!(normalize_reported_cwd(r"C:Users"), None);
        // Rooted but driveless: relative to the current drive, same problem.
        assert_eq!(normalize_reported_cwd(r"\Users"), None);
        // UNC with no share names nothing.
        assert_eq!(normalize_reported_cwd(r"\\server"), None);
        assert_eq!(normalize_reported_cwd("relative"), None);
    }

    #[test]
    fn paths_compare_case_insensitively_only_on_windows() {
        assert!(paths_equal(r"C:\Users\x", r"C:\Users\x"));
        assert_eq!(
            paths_equal("/Home/User", "/home/user"),
            cfg!(windows),
            "case-insensitive comparison must follow the platform's own filesystem semantics"
        );
    }

    #[cfg(unix)]
    #[test]
    fn runtime_dir_creates_and_reuses_private_directory() {
        let base = std::env::temp_dir().join(format!(
            "rozi-paths-test-{}-{}",
            "reuse",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let env = PlatformEnv {
            xdg_runtime_dir: Some(base.clone()),
            ..PlatformEnv::default()
        };

        let first = runtime_dir(&env).expect("create");
        assert_eq!(first, base.join("rozi"));
        let second = runtime_dir(&env).expect("reuse");
        assert_eq!(second, first);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn shared_dir_creation_verification_and_security_checks() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let scratch = tempfile::tempdir().expect("tempdir");
        let base = scratch.path();
        let own_uid = super::super::user::current_user_id();
        let expected = base.join(format!("rozi-shared-{own_uid}"));

        // Creating the shared directory sets mode to exactly 0o711.
        let created = unix_shared_dir::ensure_own_shared_dir_in(base, false).expect("create");
        assert_eq!(created, expected);
        assert_eq!(
            fs::symlink_metadata(&created)
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777,
            0o711
        );

        // Pre-existing directory owned by us with wrong permissions is reset to 0o711.
        fs::set_permissions(&created, fs::Permissions::from_mode(0o755)).expect("loosen");
        unix_shared_dir::ensure_own_shared_dir_in(base, false).expect("tighten to 0711");
        assert_eq!(
            fs::symlink_metadata(&created)
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777,
            0o711
        );

        // verified_shared_dir accepts 0o711 for the owner.
        assert_eq!(
            unix_shared_dir::verified_shared_dir_in(base, own_uid).expect("verify 0711"),
            created
        );

        // Group-writable or world-writable directory is refused by verified_shared_dir.
        for bad_mode in [0o731, 0o713, 0o777] {
            fs::set_permissions(&created, fs::Permissions::from_mode(bad_mode)).expect("set bad");
            let err = unix_shared_dir::verified_shared_dir_in(base, own_uid).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::PermissionDenied, "{bad_mode:o}");
        }
        fs::set_permissions(&created, fs::Permissions::from_mode(0o711)).expect("restore 0711");

        // Directory owned by someone else (wrong expected owner) is refused.
        let other_uid = super::super::user::UserId::from_raw(own_uid.as_raw().wrapping_add(1));
        let other_dir = base.join(format!("rozi-shared-{other_uid}"));
        fs::create_dir(&other_dir).expect("create other dir");
        fs::set_permissions(&other_dir, fs::Permissions::from_mode(0o711)).expect("0711");
        let err = unix_shared_dir::verified_shared_dir_in(base, other_uid).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);

        // Symlink in place of the shared directory is refused by both ensure and verify.
        let target = base.join("symlink-target");
        fs::create_dir(&target).expect("target");
        fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).expect("target 0755");
        fs::remove_dir(&created).expect("remove dir");
        std::os::unix::fs::symlink(&target, &created).expect("symlink");
        assert_eq!(
            unix_shared_dir::ensure_own_shared_dir_in(base, false)
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            fs::symlink_metadata(&target)
                .expect("target intact")
                .permissions()
                .mode()
                & 0o777,
            0o755,
            "ensure must not chmod a symlink target"
        );
        assert_eq!(
            unix_shared_dir::verified_shared_dir_in(base, own_uid)
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );

        // /tmp base checks: symlink or non-sticky or non-root base is refused.
        let link_base = base.join("link-base");
        std::os::unix::fs::symlink(&target, &link_base).expect("link base");
        assert_eq!(
            unix_shared_dir::validate_shared_tmp_base(&link_base)
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
        fs::set_permissions(&target, fs::Permissions::from_mode(0o777)).expect("non-sticky");
        assert_eq!(
            unix_shared_dir::validate_shared_tmp_base(&target)
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
        if fs::symlink_metadata(&target).expect("meta").uid() != 0 {
            fs::set_permissions(&target, fs::Permissions::from_mode(0o1777)).expect("sticky");
            assert_eq!(
                unix_shared_dir::validate_shared_tmp_base(&target)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::PermissionDenied
            );
        }

        // Public functions resolve inside the isolated scratch root under cfg(test), never /tmp.
        let isolated = ensure_own_shared_dir().expect("isolated ensure_own_shared_dir");
        let isolated_base = PlatformEnv::from_process()
            .xdg_runtime_dir
            .expect("isolated runtime dir");
        assert!(
            isolated.starts_with(&isolated_base),
            "{}",
            isolated.display()
        );
        assert_eq!(
            verified_shared_dir(own_uid).expect("isolated verified_shared_dir"),
            isolated
        );
    }
}
