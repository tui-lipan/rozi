//! Shell-integration injection (cross-platform plan Phase 8).
//!
//! Ships `assets/shell-integration/rozi.{bash,zsh,fish,ps1}` (embedded via `include_str!`, no
//! install step required) and, when [`ShellIntegrationMode::Auto`] recognizes the resolved
//! *interactive* shell (never the one-off `command_shell` runner - see the plan's "do not inject
//! into noninteractive command-runner processes" rule), adjusts that pane's spawn argv/env so the
//! child picks up the matching script automatically:
//!
//! - bash: appends `--rcfile <generated wrapper>`, which chains the user's real `~/.bashrc` (and
//!   `/etc/bash.bashrc`) before sourcing `rozi.bash`. bash ignores `--rcfile` in a login shell, so
//!   a login launch (a lone `-l`/`--login`) drops the flag and sets `ROZI_BASH_LOGIN` instead: the
//!   wrapper then reads the login files bash would have (`/etc/profile`, then the first of
//!   `~/.bash_profile`, `~/.bash_login`, `~/.profile`) in place of `~/.bashrc`, then puts a desktop
//!   pane's `ROZI_BIN` directory first on `PATH` when requested. Login spelled any other way (`-il`)
//!   is left alone, without integration.
//! - zsh: sets `ZDOTDIR` to a generated shim directory and `ROZI_ORIG_ZDOTDIR` to the child's
//!   real one (its inherited `$ZDOTDIR`, or `$HOME` if unset) so each of the shim's startup files
//!   (`.zshenv`, `.zprofile`, `.zshrc`, `.zlogin`, `.zlogout`) chains to the user's real one, and
//!   `.zshrc` then sources `rozi.zsh`. `.zlogin` puts a desktop pane's `ROZI_BIN` directory first on
//!   `PATH` when requested, after login profiles have run. zsh reads every file from `ZDOTDIR`, so a
//!   shim file that is missing silently skips the user's own.
//! - fish: prepends the install directory to `XDG_DATA_DIRS` so fish's own `vendor_conf.d`
//!   auto-discovery picks up `rozi.fish` - no dotfile or wrapper needed.
//! - PowerShell: appends `-NoExit -Command ". ([ScriptBlock]::Create([System.IO.File]::ReadAllText(<rozi.ps1>, [System.Text.Encoding]::UTF8)))"`.
//!   PowerShell runs `$PROFILE` *before* `-Command`, so the script sees the user's finished prompt
//!   and PSReadLine configuration and wraps them, and `-NoExit` keeps the session interactive
//!   afterwards. Evaluating the script via `[ScriptBlock]::Create` rather than dot-sourcing the
//!   `.ps1` path works under every PowerShell execution policy (`Restricted`, `AllSigned`,
//!   `RemoteSigned`) without weakening the session's policy. The `$PROFILE` route still works and
//!   is still documented, for shells rozi did not launch; the script is idempotent, so having both
//!   costs nothing.
//! - cmd.exe: sets `PROMPT` to a variant carrying OSC 9;9 (cwd) and OSC 133 A/B (prompt boundaries)
//!   markers around the user's `$P$G`. Command lifecycle (`C`/`D`, and therefore exit status and
//!   foreground program) is *not* available: cmd has no preexec hook, and the plan rules out the
//!   `AutoRun` registry key. Users who want the rest should install Clink. This is the one shell
//!   where integration is partial by design.
//!
//! Every script itself no-ops in a non-interactive shell and guards against being loaded twice
//! (`ROZI_SHELL_INTEGRATION_LOADED`), so this module's job is purely "make sure the right file
//! gets sourced/discovered", not deduplication - see each script's own header comment for the
//! composition rules (never overwrites an existing hook mechanism outright).

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::config::ShellIntegrationMode;
use crate::platform::command::ShellCommand;

const BASH_SCRIPT: &str = include_str!("../../assets/shell-integration/rozi.bash");
const ZSH_SCRIPT: &str = include_str!("../../assets/shell-integration/rozi.zsh");
const FISH_SCRIPT: &str = include_str!("../../assets/shell-integration/rozi.fish");
const POWERSHELL_SCRIPT: &str = include_str!("../../assets/shell-integration/rozi.ps1");

pub(crate) const RESTORE_DESKTOP_CLI_PATH_ENV: &str = "ROZI_RESTORE_DESKTOP_CLI_PATH";

/// cmd.exe's prompt, instrumented. `$E` is ESC and `$P` the current directory (both cmd's own
/// `PROMPT` escapes, so the value re-expands on every prompt with no hook needed); `$E\` is the
/// string terminator and `$P$G` is cmd's stock `C:\dir>` prompt.
///
/// This is the whole of cmd's integration. There is no `C`/`D` here because cmd offers nothing to
/// hang them on - see the module doc comment.
const CMD_PROMPT: &str = r"$E]133;A$E\$E]9;9;$P$E\$P$G$E]133;B$E\";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShellKind {
    Bash,
    Zsh,
    Fish,
    PowerShell,
    Cmd,
    Other,
}

fn detect_shell_kind(program: &str) -> ShellKind {
    // Split on both separators rather than going through `Path::file_name`, which only recognizes
    // the *host's* separator: `%COMSPEC%` is a backslash path that a Linux-hosted test (or a
    // profile written on Windows and opened on Linux) must still recognize. Windows program names
    // are also case-insensitive, and `%COMSPEC%` is not always spelled in lowercase.
    let basename = program
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(program)
        .to_ascii_lowercase();
    match basename.as_str() {
        "bash" => ShellKind::Bash,
        "zsh" => ShellKind::Zsh,
        "fish" => ShellKind::Fish,
        "pwsh" | "pwsh.exe" | "powershell" | "powershell.exe" => ShellKind::PowerShell,
        "cmd" | "cmd.exe" => ShellKind::Cmd,
        _ => ShellKind::Other,
    }
}

/// Apply shell-integration injection to a resolved interactive [`ShellCommand`], returning the
/// (possibly unchanged) command plus any extra environment variables the child needs. `env`
/// supplies the values this needs to read from the *current* environment (real `ZDOTDIR`, etc.);
/// injectable for testability rather than reading `std::env` directly.
pub fn inject(
    shell: ShellCommand,
    mode: ShellIntegrationMode,
    env: &InjectionEnv,
) -> (ShellCommand, Vec<(String, String)>) {
    inject_with_desktop_cli_path(
        shell,
        mode,
        env,
        crate::platform::paths::desktop_companion().is_some(),
    )
}

fn inject_with_desktop_cli_path(
    shell: ShellCommand,
    mode: ShellIntegrationMode,
    env: &InjectionEnv,
    desktop_client: bool,
) -> (ShellCommand, Vec<(String, String)>) {
    if mode == ShellIntegrationMode::Off || env.already_loaded {
        return (shell, Vec::new());
    }
    let Some(install_dir) = install_dir() else {
        return (shell, Vec::new());
    };
    let kind = detect_shell_kind(&shell.program);
    let original = shell.clone();
    let (shell, mut extra_env) = match kind {
        ShellKind::Bash => inject_bash(shell, &install_dir),
        ShellKind::Zsh => inject_zsh(shell, &install_dir, env),
        ShellKind::Fish => inject_fish(shell, &install_dir, env),
        ShellKind::PowerShell => inject_powershell(shell, &install_dir),
        ShellKind::Cmd => inject_cmd(shell),
        ShellKind::Other => (shell, Vec::new()),
    };
    if desktop_client
        && crate::platform::paths::current_binary().is_some()
        && matches!(kind, ShellKind::Bash | ShellKind::Zsh)
        && (shell != original || !extra_env.is_empty())
    {
        extra_env.push((RESTORE_DESKTOP_CLI_PATH_ENV.to_string(), "1".to_string()));
    }
    (shell, extra_env)
}

pub(crate) fn suppress_path_restoration_for_override(
    shell_env: &mut Vec<(String, String)>,
    per_spawn: &[(String, String)],
) {
    if per_spawn.iter().any(|(key, _)| key == "PATH") {
        shell_env.retain(|(key, _)| key != RESTORE_DESKTOP_CLI_PATH_ENV);
    }
}

/// Inputs from the ambient environment that injection needs but must not read from `std::env`
/// directly, so decisions stay testable and so a detached server (which resolves its own launch
/// policy from its own process environment only as a resurrection fallback - see
/// `platform::command`'s module doc comment) is not surprised by a client-side env it never saw.
impl InjectionEnv {
    pub fn from_process() -> Self {
        if crate::platform::paths::user_dirs_are_isolated() {
            return Self::default();
        }
        Self {
            zdotdir: non_empty_env("ZDOTDIR"),
            orig_zdotdir: non_empty_env("ROZI_ORIG_ZDOTDIR"),
            xdg_data_dirs: non_empty_env("XDG_DATA_DIRS"),
            already_loaded: false,
        }
    }
}

fn non_empty_env(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|value| !value.is_empty())
}

/// Resolve the interactive-shell launch policy and apply shell-integration injection in one call -
/// the combinator every pane-spawn call site should use instead of calling
/// [`crate::platform::command::resolve_interactive_shell`] directly.
pub fn resolve_interactive_shell(
    configured: Option<&[String]>,
    shell_env: &crate::platform::command::ShellEnv,
    login: crate::platform::command::LoginShell,
    mode: ShellIntegrationMode,
    injection_env: &InjectionEnv,
) -> (ShellCommand, Vec<(String, String)>) {
    let shell = crate::platform::command::resolve_interactive_shell(configured, shell_env, login);
    inject(shell, mode, injection_env)
}

#[derive(Clone, Debug, Default)]
pub struct InjectionEnv {
    /// The child's inherited `ZDOTDIR`, if any (used as the zsh shim's fallback-through target).
    pub zdotdir: Option<String>,
    /// The inherited `ROZI_ORIG_ZDOTDIR`: the real `ZDOTDIR` behind an inherited shim, when rozi
    /// was started from a pane that already runs zsh integration.
    pub orig_zdotdir: Option<String>,
    /// The child's inherited `XDG_DATA_DIRS`, if any (fish vendor `conf.d` discovery searches
    /// every directory listed here plus its own compiled-in defaults).
    pub xdg_data_dirs: Option<String>,
    /// Set when the spawning client already knows integration is active for this pane (currently
    /// never set client-side; reserved so a future nested-rozi-nested-rozi nesting case, or
    /// a nested `command_shell` re-exec, has an explicit opt-out without needing to guess from
    /// argv). Scripts themselves already guard against a *sourced-twice* double-injection; this
    /// guards the rarer *wrapped-twice at the argv/env level* case (e.g. a pane whose `command`
    /// itself invokes `rozi`).
    pub already_loaded: bool,
}

/// Set for a bash pane that should start as a login shell; the generated rcfile reads the login
/// files in its place, because bash skips `--rcfile` in a real login shell.
const BASH_LOGIN_ENV: &str = "ROZI_BASH_LOGIN";

fn inject_bash(shell: ShellCommand, install_dir: &Path) -> (ShellCommand, Vec<(String, String)>) {
    let is_login_flag = |arg: &String| arg == "-l" || arg == "--login";
    let bundled_login =
        |arg: &String| crate::platform::command::is_login_arg(arg) && !is_login_flag(arg);
    if shell.args.iter().any(bundled_login) {
        // A login flag bundled with others (`-il`) cannot be taken out on its own, and bash would
        // ignore `--rcfile` beside it.
        return (shell, Vec::new());
    }
    let login = shell.args.iter().any(is_login_flag);
    if login
        && shell
            .args
            .iter()
            .any(|arg| arg == "--noprofile" || arg == "--norc")
    {
        // The rcfile stands in for the login files, so it cannot honor either flag.
        return (shell, Vec::new());
    }
    let ShellCommand { program, args } = shell;
    let args = args.into_iter().filter(|arg| !is_login_flag(arg)).collect();
    let rcfile = install_dir.join("bash-rcfile");
    let shell = ShellCommand { program, args }
        .arg("--rcfile")
        .arg(rcfile.to_string_lossy().into_owned());
    let env = if login {
        vec![(BASH_LOGIN_ENV.to_string(), "1".to_string())]
    } else {
        Vec::new()
    };
    (shell, env)
}

fn inject_zsh(
    shell: ShellCommand,
    install_dir: &Path,
    env: &InjectionEnv,
) -> (ShellCommand, Vec<(String, String)>) {
    let shim_dir = install_dir.join("zsh-zdotdir");
    let mut extra_env = vec![(
        "ZDOTDIR".to_string(),
        shim_dir.to_string_lossy().into_owned(),
    )];
    // Started from an integrated zsh pane, rozi inherits a shim as `ZDOTDIR`: its own, or an outer
    // rozi's under another cache directory. Passed on as the original, the shim's `.zshrc` would
    // source itself forever, so the real directory behind it is the one it stood in for.
    let inherited_shim = Path::new("shell-integration").join("zsh-zdotdir");
    let orig = match &env.zdotdir {
        Some(dir) if Path::new(dir).ends_with(&inherited_shim) => env.orig_zdotdir.as_ref(),
        other => other.as_ref(),
    };
    if let Some(orig) = orig {
        extra_env.push(("ROZI_ORIG_ZDOTDIR".to_string(), orig.clone()));
    }
    (shell, extra_env)
}

fn inject_fish(
    shell: ShellCommand,
    install_dir: &Path,
    env: &InjectionEnv,
) -> (ShellCommand, Vec<(String, String)>) {
    let vendor_parent = install_dir.join("fish-vendor");
    let mut dirs = vendor_parent.to_string_lossy().into_owned();
    if let Some(existing) = &env.xdg_data_dirs
        && !existing.is_empty()
    {
        dirs.push(':');
        dirs.push_str(existing);
    }
    (shell, vec![("XDG_DATA_DIRS".to_string(), dirs)])
}

/// PowerShell: evaluate `rozi.ps1` in global scope after the user's `$PROFILE` has run, and stay
/// interactive.
///
/// Uses `[ScriptBlock]::Create([System.IO.File]::ReadAllText(...))` instead of dot-sourcing the
/// `.ps1` file path directly: PowerShell's default `Restricted` and `AllSigned` policies reject
/// unsigned `.ps1` files, and `RemoteSigned` treats `\\?\` verbatim paths as remote UNC scripts.
/// Evaluating through `-Command` works under every policy while leaving the session's execution
/// policy untouched.
///
/// Skipped when the configured shell already carries a `-Command`, `-File`, or `-EncodedCommand`
/// argument: those say "run this and exit", so the pane is not the interactive session this is for,
/// and appending a second `-Command` would either be rejected or silently override the user's.
fn inject_powershell(
    shell: ShellCommand,
    install_dir: &Path,
) -> (ShellCommand, Vec<(String, String)>) {
    let already_directed = shell.args.iter().any(|arg| {
        let lowered = arg.to_ascii_lowercase();
        // PowerShell accepts any unambiguous prefix of a parameter name (`-Comm`, `-c`, …), which
        // is why this matches on a prefix rather than the full spelling.
        ["-c", "-f", "-e", "/c"]
            .iter()
            .any(|prefix| lowered.starts_with(prefix))
    });
    if already_directed {
        return (shell, Vec::new());
    }
    let script =
        crate::platform::paths::strip_windows_verbatim_prefix(install_dir.join("rozi.ps1"));
    let command = format!(
        ". ([ScriptBlock]::Create([System.IO.File]::ReadAllText({}, [System.Text.Encoding]::UTF8)))",
        powershell_quote(&script.to_string_lossy())
    );
    let shell = shell.arg("-NoExit").arg("-Command").arg(command);
    (shell, Vec::new())
}

/// cmd.exe: hand the child an instrumented `PROMPT`. Nothing else about the launch changes - no
/// `/K`, no wrapper batch file, and emphatically no `AutoRun` registry key.
fn inject_cmd(shell: ShellCommand) -> (ShellCommand, Vec<(String, String)>) {
    (shell, vec![("PROMPT".to_string(), CMD_PROMPT.to_string())])
}

/// Single-quote a path for embedding in a PowerShell command string, escaping any literal `'` by
/// doubling it (PowerShell's own escape, not a backslash).
fn powershell_quote(path: &str) -> String {
    format!("'{}'", path.replace('\'', "''"))
}

/// Idempotently (re)write every generated script/wrapper this module's injection points reference,
/// returning the shared install directory. Installed once per process (`OnceLock`) since the
/// content is static for a given binary - repeat pane spawns must not repeat this I/O.
fn install_dir() -> Option<PathBuf> {
    static INSTALLED: OnceLock<Option<PathBuf>> = OnceLock::new();
    INSTALLED
        .get_or_init(|| {
            let env = crate::platform::paths::PlatformEnv::from_process();
            let dir = crate::platform::paths::cache_dir(&env).join("shell-integration");
            install_assets(&dir).ok().map(|()| dir)
        })
        .clone()
}

fn install_assets(dir: &Path) -> std::io::Result<()> {
    crate::platform::fs_security::ensure_private_dir(dir)?;
    write_if_changed(&dir.join("rozi.bash"), BASH_SCRIPT)?;
    write_if_changed(&dir.join("rozi.zsh"), ZSH_SCRIPT)?;
    write_if_changed(&dir.join("rozi.fish"), FISH_SCRIPT)?;

    let bash_target = super::command::quote_posix_arg(&dir.join("rozi.bash").to_string_lossy());
    write_if_changed(
        &dir.join("bash-rcfile"),
        &format!(
            "# Generated by rozi; regenerated on every launch, safe to delete.\n\
             if [ -n \"${{{BASH_LOGIN_ENV}:-}}\" ]; then\n\
             \tunset {BASH_LOGIN_ENV}\n\
             \t[ -f /etc/profile ] && . /etc/profile\n\
             \tif [ -f \"$HOME/.bash_profile\" ]; then . \"$HOME/.bash_profile\"\n\
             \telif [ -f \"$HOME/.bash_login\" ]; then . \"$HOME/.bash_login\"\n\
             \telif [ -f \"$HOME/.profile\" ]; then . \"$HOME/.profile\"\n\
             \tfi\n\
             else\n\
             \t[ -f /etc/bash.bashrc ] && . /etc/bash.bashrc\n\
             \t[ -f \"$HOME/.bashrc\" ] && . \"$HOME/.bashrc\"\n\
             fi\n\
             if [ \"$ROZI_RESTORE_DESKTOP_CLI_PATH\" = 1 ]; then\n\
             \tPATH=\"${{ROZI_BIN%/*}}:$PATH\"\n\
             \texport PATH\n\
             \tunset ROZI_RESTORE_DESKTOP_CLI_PATH\n\
             fi\n\
             . {bash_target}\n"
        ),
    )?;

    let zsh_shim = dir.join("zsh-zdotdir");
    crate::platform::fs_security::ensure_private_dir(&zsh_shim)?;
    let zsh_target = super::command::quote_posix_arg(&dir.join("rozi.zsh").to_string_lossy());
    for file in [".zshenv", ".zprofile", ".zshrc", ".zlogin", ".zlogout"] {
        let integration = if file == ".zshrc" {
            format!(". {zsh_target}\n")
        } else {
            String::new()
        };
        let login_path = if file == ".zlogin" {
            "if [[ \"$ROZI_RESTORE_DESKTOP_CLI_PATH\" == 1 ]]; then\n\tpath=(\"${ROZI_BIN:h}\" \"${path[@]}\")\n\tunset ROZI_RESTORE_DESKTOP_CLI_PATH\nfi\n"
        } else {
            ""
        };
        write_if_changed(
            &zsh_shim.join(file),
            &format!(
                "# Generated by rozi; regenerated on every launch, safe to delete.\n\
                 if [ -n \"$ROZI_ORIG_ZDOTDIR\" ] && [ -f \"$ROZI_ORIG_ZDOTDIR/{file}\" ]; then\n\
                 \t. \"$ROZI_ORIG_ZDOTDIR/{file}\"\n\
                 elif [ -z \"$ROZI_ORIG_ZDOTDIR\" ] && [ -f \"$HOME/{file}\" ]; then\n\
                 \t. \"$HOME/{file}\"\n\
                 fi\n\
                 {integration}{login_path}"
            ),
        )?;
    }

    let fish_vendor_conf_d = dir.join("fish-vendor").join("fish").join("vendor_conf.d");
    crate::platform::fs_security::ensure_private_dir(&fish_vendor_conf_d)?;
    write_if_changed(&fish_vendor_conf_d.join("rozi.fish"), FISH_SCRIPT)?;

    write_if_changed(&dir.join("rozi.ps1"), POWERSHELL_SCRIPT)?;

    // cmd's integration is a single `PROMPT` value, which [`inject_cmd`] hands the child directly.
    // This file is that same value in runnable form, for a cmd session rozi did not launch (one
    // reached through a `command =` pane, say). Generated rather than shipped as an asset so the
    // string cannot drift from the one actually injected.
    write_if_changed(
        &dir.join("rozi.cmd"),
        &format!(
            "@echo off\r\n\
             REM Generated by rozi; regenerated on every launch, safe to delete.\r\n\
             REM Adds OSC 9;9 (cwd) and OSC 133 A/B (prompt boundary) markers to cmd's prompt.\r\n\
             REM Command lifecycle (exit status, foreground program) needs Clink; see docs/terminal.md.\r\n\
             set PROMPT={CMD_PROMPT}\r\n"
        ),
    )?;

    Ok(())
}

fn write_if_changed(path: &Path, contents: &str) -> std::io::Result<()> {
    if std::fs::read_to_string(path).is_ok_and(|existing| existing == contents) {
        return Ok(());
    }
    std::fs::write(path, contents)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rozi-shell-integration-test-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn executable_marker_key(script: &str) -> &str {
        script
            .lines()
            .find_map(|line| {
                let (_, marker) = line.split_once("]133;C;")?;
                let (key, _) = marker.split_once('=')?;
                (!key.is_empty()
                    && key
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_'))
                .then_some(key)
            })
            .expect("shell integration emits a named OSC 133 executable marker")
    }

    /// The executable marker is an app/framework boundary that otherwise degrades silently to
    /// process inspection. Derive each shipped key from the embedded asset so either side changing
    /// the `<vendor>_exe` contract breaks this test.
    #[test]
    fn shipped_executable_markers_reach_terminal_semantics() {
        for (shell, script) in [
            ("bash", BASH_SCRIPT),
            ("zsh", ZSH_SCRIPT),
            ("fish", FISH_SCRIPT),
            ("PowerShell", POWERSHELL_SCRIPT),
        ] {
            let key = executable_marker_key(script);
            let sequence = format!("\x1b]133;C;{key}=profile-agent\x1b\\");
            let mut screen = tui_lipan::TerminalScreen::new(5, 20, 100);
            screen.process_bytes(sequence.as_bytes());

            assert_eq!(
                screen.semantic_state().executable.as_deref(),
                Some("profile-agent"),
                "{shell} executable marker {key:?} was not recognized"
            );
        }
    }

    #[test]
    fn detects_recognized_shell_kinds_by_basename_only() {
        assert_eq!(detect_shell_kind("/usr/bin/bash"), ShellKind::Bash);
        assert_eq!(detect_shell_kind("zsh"), ShellKind::Zsh);
        assert_eq!(detect_shell_kind("/opt/homebrew/bin/fish"), ShellKind::Fish);
        assert_eq!(detect_shell_kind("/bin/sh"), ShellKind::Other);
        assert_eq!(detect_shell_kind("pwsh.exe"), ShellKind::PowerShell);
        assert_eq!(
            detect_shell_kind(r"C:\Program Files\PowerShell\7\pwsh.exe"),
            ShellKind::PowerShell
        );
        // Windows program names are case-insensitive; `%COMSPEC%` in particular is often uppercase.
        assert_eq!(
            detect_shell_kind(r"C:\Windows\system32\CMD.EXE"),
            ShellKind::Cmd
        );
    }

    #[test]
    fn powershell_gets_a_noexit_scriptblock_after_the_users_profile() {
        let shell = ShellCommand::new("pwsh.exe").arg("-NoLogo");
        let (shell, extra_env) =
            inject(shell, ShellIntegrationMode::Auto, &InjectionEnv::default());
        assert_eq!(shell.program, "pwsh.exe");
        // The user's own arguments are preserved, and ours are appended after them.
        assert_eq!(shell.args[0], "-NoLogo");
        assert_eq!(shell.args[1], "-NoExit");
        assert_eq!(shell.args[2], "-Command");
        assert!(
            shell.args[3].starts_with(". ([ScriptBlock]::Create([System.IO.File]::ReadAllText('")
        );
        assert!(shell.args[3].ends_with("rozi.ps1', [System.Text.Encoding]::UTF8)))"));
        assert!(!shell.args[3].contains(r"\\?\"));
        assert!(extra_env.is_empty());
    }

    #[test]
    fn powershell_injection_strips_verbatim_prefix_and_avoids_file_dot_sourcing() {
        let verbatim =
            Path::new(r"\\?\C:\Users\Razue\tui-lipan-lab\manual\cache\shell-integration");
        let (shell, extra_env) = inject_powershell(ShellCommand::new("powershell.exe"), verbatim);
        assert!(extra_env.is_empty());
        assert_eq!(shell.args[0], "-NoExit");
        assert_eq!(shell.args[1], "-Command");
        let command = &shell.args[2];
        assert!(
            !command.contains(r"\\?\"),
            "verbatim prefix leaked: {command}"
        );
        assert!(
            command.starts_with(
                r". ([ScriptBlock]::Create([System.IO.File]::ReadAllText('C:\Users\Razue\"
            ),
            "expected ScriptBlock loader with plain drive path, got: {command}"
        );
        assert!(command.ends_with("rozi.ps1', [System.Text.Encoding]::UTF8)))"));
    }

    #[test]
    fn verbatim_prefix_stripper_simplifies_safe_windows_paths_only() {
        use crate::platform::paths::strip_windows_verbatim_prefix;

        assert_eq!(
            strip_windows_verbatim_prefix(PathBuf::from(r"\\?\C:\Users\Razue\manual")),
            PathBuf::from(r"C:\Users\Razue\manual")
        );
        assert_eq!(
            strip_windows_verbatim_prefix(PathBuf::from(r"\\?\UNC\server\share\rozi")),
            PathBuf::from(r"\\server\share\rozi")
        );
        // Paths that rely on verbatim syntax stay untouched.
        let trailing_dot = PathBuf::from(r"\\?\C:\Users\Razue\odd.\manual");
        assert_eq!(
            strip_windows_verbatim_prefix(trailing_dot.clone()),
            trailing_dot
        );
        let long = PathBuf::from(format!(r"\\?\C:\{}", "a".repeat(250)));
        assert_eq!(strip_windows_verbatim_prefix(long.clone()), long);
    }

    #[cfg(windows)]
    #[test]
    fn powershell_injection_runs_cleanly_under_restricted_and_remotesigned_policies() {
        let dir = temp_dir("ps-policy");
        install_assets(&dir).expect("install");
        let canonical = dir.canonicalize().expect("canonicalize");
        let (shell, _) = inject_powershell(ShellCommand::new("powershell.exe"), &canonical);
        let command = &shell.args[2];

        for policy in ["Restricted", "AllSigned", "RemoteSigned"] {
            let probe = format!("{command}; Write-Output (Get-ExecutionPolicy)");
            // A parent PowerShell 7 (as on CI runners) leaves its module paths in PSModulePath, and
            // Windows PowerShell then cannot autoload its own Get-ExecutionPolicy under Restricted.
            let output = std::process::Command::new("powershell.exe")
                .env_remove("PSModulePath")
                .args(["-NoProfile", "-ExecutionPolicy", policy, "-Command", &probe])
                .output()
                .expect("run powershell.exe");
            let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            assert!(
                output.status.success(),
                "policy {policy} failed: status={} stdout={stdout:?} stderr={stderr:?}",
                output.status
            );
            assert!(
                stderr.is_empty(),
                "policy {policy} printed stderr: {stderr:?}"
            );
            assert_eq!(
                stdout, policy,
                "policy {policy} must not be weakened by shell integration"
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn powershell_already_told_to_run_something_is_left_untouched() {
        // `-Command`/`-File` mean "run this and exit" - not an interactive session, so there is no
        // prompt to instrument, and a second `-Command` would fight with the user's.
        for directed in ["-Command", "-File", "-EncodedCommand", "-c"] {
            let shell = ShellCommand::new("powershell.exe").arg(directed).arg("x");
            let (result, extra_env) = inject(
                shell.clone(),
                ShellIntegrationMode::Auto,
                &InjectionEnv::default(),
            );
            assert_eq!(result, shell, "{directed} must be left alone");
            assert!(extra_env.is_empty());
        }
    }

    #[test]
    fn cmd_gets_an_instrumented_prompt_and_no_argv_change() {
        let shell = ShellCommand::new(r"C:\Windows\system32\cmd.exe");
        let (result, extra_env) = inject(
            shell.clone(),
            ShellIntegrationMode::Auto,
            &InjectionEnv::default(),
        );
        assert_eq!(result, shell, "cmd's argv must not be touched");
        let prompt = extra_env
            .iter()
            .find(|(key, _)| key == "PROMPT")
            .map(|(_, value)| value.as_str())
            .expect("PROMPT set");
        // The cwd report, both prompt boundaries, and cmd's own stock prompt text.
        assert!(prompt.contains("]9;9;$P"));
        assert!(prompt.contains("]133;A"));
        assert!(prompt.contains("]133;B"));
        assert!(prompt.contains("$P$G"));
    }

    #[test]
    fn powershell_quoting_escapes_an_apostrophe_by_doubling_it() {
        assert_eq!(powershell_quote(r"C:\it's\here"), r"'C:\it''s\here'");
    }

    #[test]
    fn shell_integrations_recover_stale_tui_modes_before_the_next_prompt() {
        for (name, script) in [
            ("bash", BASH_SCRIPT),
            ("zsh", ZSH_SCRIPT),
            ("fish", FISH_SCRIPT),
            ("PowerShell", POWERSHELL_SCRIPT),
        ] {
            for reset in ["[?1049l", "[?1003l", "[?1006l", "[?1004l", "[?2004l"] {
                assert!(script.contains(reset), "{name} does not emit {reset}");
            }
        }
    }

    #[test]
    fn bash_appends_the_prompt_end_marker_its_guard_matches() {
        // Double quotes fold `\e\\\]` into `\e\\]`, which prints a stray `]` after every prompt
        // and leaves readline's zero-width region open.
        let marker = r"'\[\e]133;B\e\\\]'";
        assert!(BASH_SCRIPT.contains(&format!("*{marker}*)")));
        assert!(BASH_SCRIPT.contains(&format!(r#"PS1="${{PS1}}"{marker}"#)));
    }

    #[test]
    fn zsh_precmd_does_not_assign_its_read_only_status_parameter() {
        assert!(!ZSH_SCRIPT.contains("local status"));
        assert!(ZSH_SCRIPT.contains("local command_status=$?"));
        assert!(ZSH_SCRIPT.contains("\"$command_status\""));
    }

    #[test]
    fn powershell_does_not_restore_conptys_startup_cursor_after_each_command() {
        let windows_guard = "if ([Environment]::OSVersion.Platform -ne [PlatformID]::Win32NT) {";
        let guard_start = POWERSHELL_SCRIPT
            .find(windows_guard)
            .expect("PowerShell alternate-screen reset has a Windows guard");
        let reset = POWERSHELL_SCRIPT[guard_start..]
            .find("[?1049l")
            .map(|offset| guard_start + offset)
            .expect("PowerShell still recovers the alternate screen outside Windows");
        let guard_end = POWERSHELL_SCRIPT[guard_start..]
            .find("\n        }")
            .map(|offset| guard_start + offset)
            .expect("Windows guard is closed");

        assert!(
            reset < guard_end,
            "ConPTY must not receive an unconditional ?1049l cursor restore"
        );
        assert_eq!(
            POWERSHELL_SCRIPT.matches("'[?1049l'").count(),
            1,
            "another PowerShell alternate-screen reset would reintroduce the ConPTY cursor bug"
        );
    }

    #[test]
    fn off_mode_never_touches_argv_or_env() {
        let shell = ShellCommand::new("bash");
        let (shell, extra_env) = inject(
            shell.clone(),
            ShellIntegrationMode::Off,
            &InjectionEnv::default(),
        );
        assert_eq!(shell, ShellCommand::new("bash"));
        assert!(extra_env.is_empty());
    }

    #[test]
    fn bash_non_login_shell_gets_an_rcfile_flag() {
        let shell = ShellCommand::new("bash");
        let (shell, extra_env) =
            inject(shell, ShellIntegrationMode::Auto, &InjectionEnv::default());
        assert_eq!(shell.program, "bash");
        assert_eq!(shell.args.first().map(String::as_str), Some("--rcfile"));
        assert!(
            shell
                .args
                .get(1)
                .is_some_and(|arg| arg.ends_with("bash-rcfile"))
        );
        assert!(extra_env.is_empty());
    }

    #[test]
    fn zsh_gets_zdotdir_pointed_at_the_shim_and_preserves_the_original() {
        let shell = ShellCommand::new("zsh");
        let env = InjectionEnv {
            zdotdir: Some("/home/user/.config/zsh".to_string()),
            ..InjectionEnv::default()
        };
        let (shell, extra_env) = inject(shell, ShellIntegrationMode::Auto, &env);
        assert_eq!(shell, ShellCommand::new("zsh"));
        let zdotdir = extra_env
            .iter()
            .find(|(key, _)| key == "ZDOTDIR")
            .map(|(_, value)| value.clone());
        assert!(zdotdir.is_some_and(|value| value.ends_with("zsh-zdotdir")));
        assert_eq!(
            extra_env
                .iter()
                .find(|(key, _)| key == "ROZI_ORIG_ZDOTDIR")
                .map(|(_, value)| value.clone()),
            Some("/home/user/.config/zsh".to_string())
        );

        // Started from a pane that already runs integration, rozi inherits a shim, possibly an
        // outer rozi's. It must not become the original, or the shim's `.zshrc` sources itself.
        let orig = |env: &InjectionEnv| {
            inject(ShellCommand::new("zsh"), ShellIntegrationMode::Auto, env)
                .1
                .into_iter()
                .find(|(key, _)| key == "ROZI_ORIG_ZDOTDIR")
                .map(|(_, value)| value)
        };
        let nested = InjectionEnv {
            zdotdir: Some("/home/user/.cache/rozi/shell-integration/zsh-zdotdir".to_string()),
            orig_zdotdir: Some("/home/user/.config/zsh".to_string()),
            ..InjectionEnv::default()
        };
        assert_eq!(orig(&nested), Some("/home/user/.config/zsh".to_string()));
        let nested_without_one = InjectionEnv {
            orig_zdotdir: None,
            ..nested
        };
        assert_eq!(orig(&nested_without_one), None);
    }

    #[test]
    fn fish_prepends_the_vendor_dir_to_existing_xdg_data_dirs() {
        let shell = ShellCommand::new("fish");
        let env = InjectionEnv {
            xdg_data_dirs: Some("/usr/share:/usr/local/share".to_string()),
            ..InjectionEnv::default()
        };
        let (shell, extra_env) = inject(shell, ShellIntegrationMode::Auto, &env);
        assert_eq!(shell, ShellCommand::new("fish"));
        let dirs = extra_env
            .iter()
            .find(|(key, _)| key == "XDG_DATA_DIRS")
            .map(|(_, value)| value.clone())
            .expect("XDG_DATA_DIRS set");
        assert!(dirs.ends_with("fish-vendor:/usr/share:/usr/local/share"));
    }

    #[test]
    fn already_loaded_short_circuits_regardless_of_mode() {
        let shell = ShellCommand::new("zsh");
        let env = InjectionEnv {
            already_loaded: true,
            ..InjectionEnv::default()
        };
        let (shell, extra_env) = inject(shell, ShellIntegrationMode::Auto, &env);
        assert_eq!(shell, ShellCommand::new("zsh"));
        assert!(extra_env.is_empty());
    }

    #[test]
    fn install_assets_writes_every_expected_file_and_is_idempotent() {
        let dir = temp_dir("install");
        install_assets(&dir).expect("install");
        for relative in [
            "rozi.bash",
            "rozi.zsh",
            "rozi.fish",
            "rozi.ps1",
            "rozi.cmd",
            "bash-rcfile",
            "zsh-zdotdir/.zshenv",
            "zsh-zdotdir/.zshrc",
            "fish-vendor/fish/vendor_conf.d/rozi.fish",
        ] {
            assert!(dir.join(relative).is_file(), "missing {relative}");
        }
        let bash_script_before = std::fs::read_to_string(dir.join("rozi.bash")).unwrap();
        // Re-running must not error and must reproduce identical content (write-if-changed).
        install_assets(&dir).expect("reinstall");
        let bash_script_after = std::fs::read_to_string(dir.join("rozi.bash")).unwrap();
        assert_eq!(bash_script_before, bash_script_after);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Run `shell` as a pane would after injection, with `home` as `HOME`, and print `probe`.
    #[cfg(unix)]
    fn run_injected(
        shell: ShellCommand,
        extra_env: Vec<(String, String)>,
        home: &Path,
        probe: &str,
    ) -> Option<String> {
        if !crate::platform::command::program_exists(&shell.program) {
            return None;
        }
        let output = std::process::Command::new(&shell.program)
            .args(&shell.args)
            .args(["-i", "-c", probe])
            .env_clear()
            .env("HOME", home)
            .env("PATH", "/usr/bin:/bin")
            .envs(extra_env)
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .expect("shell runs");
        Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    #[test]
    fn a_per_spawn_path_override_disables_desktop_path_restoration() {
        let mut shell_env = vec![(RESTORE_DESKTOP_CLI_PATH_ENV.to_string(), "1".to_string())];

        suppress_path_restoration_for_override(
            &mut shell_env,
            &[("PATH".to_string(), "/explicit/path".to_string())],
        );

        assert!(shell_env.is_empty());
    }

    /// Login-shell startup can move an older CLI ahead of PATH; only desktop clients request the
    /// final shim to restore their advertised binary after the user's profiles have run.
    #[cfg(unix)]
    #[test]
    fn login_panes_scope_path_restoration_to_desktop_clients() {
        use std::os::unix::fs::PermissionsExt;

        let dir = temp_dir("login-files");
        install_assets(&dir).expect("install");
        let home = dir.join("home");
        let old_bin = home.join("old-bin");
        let bundled_bin = home.join("bundled-bin");
        std::fs::create_dir_all(&old_bin).unwrap();
        std::fs::create_dir_all(&bundled_bin).unwrap();
        for binary in [old_bin.join("rozi"), bundled_bin.join("rozi")] {
            std::fs::write(&binary, "#!/bin/sh\nexit 0\n").unwrap();
            let mut permissions = std::fs::metadata(&binary).unwrap().permissions();
            permissions.set_mode(0o755);
            std::fs::set_permissions(binary, permissions).unwrap();
        }
        let profile = "export FROM_LOGIN=yes\nPATH=\"$HOME/old-bin:$PATH\"\nexport PATH\n";
        std::fs::write(home.join(".bash_profile"), profile).unwrap();
        std::fs::write(home.join(".zprofile"), profile).unwrap();
        let probe = r#"printf '%s:%s:%s:%s' "$FROM_LOGIN" "${ROZI_SHELL_INTEGRATION_LOADED:-}" "${ROZI_BASH_LOGIN:-}" "$(command -v rozi)""#;
        let rozi_bin = bundled_bin.join("rozi").display().to_string();

        let (bash, mut bash_env) = inject_with_desktop_cli_path(
            ShellCommand::new("bash").arg("--login"),
            ShellIntegrationMode::Auto,
            &InjectionEnv::default(),
            true,
        );
        bash_env.push(("ROZI_BIN".to_string(), rozi_bin.clone()));
        if let Some(out) = run_injected(bash, bash_env, &home, probe) {
            assert_eq!(out, format!("yes:1::{rozi_bin}"), "desktop Bash login pane");
        }
        let (bash, mut bash_env) = inject_with_desktop_cli_path(
            ShellCommand::new("bash").arg("--login"),
            ShellIntegrationMode::Auto,
            &InjectionEnv::default(),
            false,
        );
        bash_env.push(("ROZI_BIN".to_string(), rozi_bin.clone()));
        if let Some(out) = run_injected(bash, bash_env, &home, probe) {
            assert_eq!(out, format!("yes:1::{}", old_bin.join("rozi").display()));
        }
        let (zsh, mut zsh_env) = inject_with_desktop_cli_path(
            ShellCommand::new("zsh").arg("-l"),
            ShellIntegrationMode::Auto,
            &InjectionEnv::default(),
            true,
        );
        zsh_env.push(("ROZI_BIN".to_string(), rozi_bin.clone()));
        if let Some(out) = run_injected(zsh, zsh_env, &home, probe) {
            assert_eq!(out, format!("yes:1::{rozi_bin}"), "desktop zsh login pane");
        }
        let (zsh, mut zsh_env) = inject_with_desktop_cli_path(
            ShellCommand::new("zsh").arg("-l"),
            ShellIntegrationMode::Auto,
            &InjectionEnv::default(),
            false,
        );
        zsh_env.push(("ROZI_BIN".to_string(), rozi_bin));
        if let Some(out) = run_injected(zsh, zsh_env, &home, probe) {
            assert_eq!(
                out,
                format!("yes:1::{}", old_bin.join("rozi").display()),
                "regular zsh login pane"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
