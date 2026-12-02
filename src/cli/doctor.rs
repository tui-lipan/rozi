//! A report safe to paste into a public bug report. Never print raw diagnostics or environment
//! values: config warnings and session replies can contain paths, commands, and credentials.

use super::output::print_or_stop;

pub(crate) fn run() {
    report(None);
}

pub(crate) fn run_desktop() {
    report(Some("native window"));
}

fn report(desktop: Option<&str>) {
    let loaded = crate::config::load_config();
    let mut fields = vec![("rozi".to_string(), env!("CARGO_PKG_VERSION").to_string())];
    for line in super::help::version_text().lines().skip(1) {
        if let Some((key, value)) = line.split_once('=') {
            fields.push((key.to_string(), value.to_string()));
        }
    }
    fields.extend([
        ("os".into(), std::env::consts::OS.into()),
        ("arch".into(), std::env::consts::ARCH.into()),
        (
            "install_source".into(),
            crate::platform::install_source::detect_current()
                .label()
                .into(),
        ),
        (
            "terminal".into(),
            desktop
                .unwrap_or_else(|| {
                    if std::env::var_os(crate::pane::TERMINAL_MARKER_ENV)
                        .is_some_and(|value| value == "1")
                    {
                        "rozi (inside a pane)"
                    } else {
                        terminal_name(
                            std::env::var("TERM_PROGRAM").ok().as_deref(),
                            std::env::var("TERM").ok().as_deref(),
                        )
                    }
                })
                .into(),
        ),
        (
            "config".into(),
            config_status(loaded.rejected, loaded.warnings.len()),
        ),
        ("config_warnings".into(), loaded.warnings.len().to_string()),
        (
            "terminal_engine".into(),
            loaded.config.session.terminal_engine.name().into(),
        ),
        (
            "ssh_on_path".into(),
            if crate::platform::command::program_exists("ssh") {
                "yes"
            } else {
                "no"
            }
            .into(),
        ),
    ]);
    let sessions = crate::session::discovery::diagnostic_counts().ok();
    for (key, count) in [
        (
            "sessions_running",
            sessions.as_ref().map(|counts| counts.running),
        ),
        (
            "sessions_incompatible",
            sessions.as_ref().map(|counts| counts.incompatible),
        ),
        (
            "sessions_restorable",
            sessions.as_ref().map(|counts| counts.restorable),
        ),
        (
            "sessions_unknown",
            sessions.as_ref().map(|counts| counts.unknown),
        ),
    ] {
        fields.push((
            key.into(),
            count.map_or_else(|| "unavailable".into(), |count| count.to_string()),
        ));
    }
    if let Some(counts) = sessions.as_ref()
        && !counts.running_versions.is_empty()
    {
        let versions = counts
            .running_versions
            .iter()
            .map(running_server_label)
            .collect::<Vec<_>>()
            .join(", ");
        fields.push(("sessions_versions".into(), versions));
    }
    let entries = crate::config::scan_extensions_for_cli().entries();
    fields.push(("extensions_installed".into(), entries.len().to_string()));
    let width = fields.iter().map(|(key, _)| key.len()).max().unwrap_or(0);
    let report: String = fields
        .into_iter()
        .map(|(key, value)| format!("{key:width$}  {value}\n"))
        .collect();
    print_or_stop(&report);
}

/// One running server in `sessions_versions`: its release, then the protocol and terminal engine
/// it reported, such as `0.0.47 (protocol 52, ghostty)`.
fn running_server_label(server: &crate::session::discovery::RunningServer) -> String {
    let version = server.rozi_version.as_deref().unwrap_or("unknown");
    let details: Vec<String> = server
        .effective_protocol
        .map(|protocol| format!("protocol {protocol}"))
        .into_iter()
        .chain(server.terminal_engine.clone())
        .collect();
    if details.is_empty() {
        version.to_string()
    } else {
        format!("{version} ({})", details.join(", "))
    }
}

/// Recognize terminal names rather than echoing an arbitrary value supplied by the environment.
/// The `config` field: whether the file applied, and how many warnings it carried.
fn config_status(rejected: bool, warnings: usize) -> String {
    match (rejected, warnings) {
        (true, _) => "rejected".into(),
        (false, 0) => "valid".into(),
        (false, 1) => "valid, 1 warning".into(),
        (false, count) => format!("valid, {count} warnings"),
    }
}

fn terminal_name(program: Option<&str>, term: Option<&str>) -> &'static str {
    const PROGRAMS: &[(&str, &str)] = &[
        ("ghostty", "ghostty"),
        ("wezterm", "wezterm"),
        ("iterm.app", "iTerm"),
        ("apple_terminal", "Apple Terminal"),
        ("vscode", "VS Code"),
        ("kitty", "kitty"),
        ("alacritty", "alacritty"),
        ("tmux", "tmux"),
    ];
    const TERMS: &[(&str, &str)] = &[
        ("xterm-kitty", "kitty"),
        ("alacritty", "alacritty"),
        ("foot", "foot"),
        ("foot-extra", "foot"),
        ("xterm-ghostty", "ghostty"),
        ("xterm", "xterm-compatible"),
        ("xterm-256color", "xterm-compatible"),
        ("xterm-direct", "xterm-compatible"),
        ("screen", "screen-compatible"),
        ("screen-256color", "screen-compatible"),
        ("tmux", "tmux"),
        ("tmux-256color", "tmux"),
        ("linux", "linux console"),
        ("dumb", "dumb"),
    ];
    let program = program.unwrap_or_default().to_ascii_lowercase();
    PROGRAMS
        .iter()
        .find(|(key, _)| *key == program)
        .or_else(|| TERMS.iter().find(|(key, _)| Some(*key) == term))
        .map_or("unknown", |(_, name)| *name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_status_counts_warnings_in_words() {
        assert_eq!(config_status(false, 0), "valid");
        assert_eq!(config_status(false, 1), "valid, 1 warning");
        assert_eq!(config_status(false, 3), "valid, 3 warnings");
        assert_eq!(config_status(true, 2), "rejected");
    }

    #[test]
    fn terminal_environment_is_never_echoed() {
        assert_eq!(
            terminal_name(Some("WezTerm"), Some("xterm-256color")),
            "wezterm"
        );
        assert_eq!(terminal_name(None, Some("xterm-kitty")), "kitty");
        for private in [
            "/home/private/terminal",
            "user@host",
            "kitty\nsecret",
            "\x1b[31m",
        ] {
            assert_eq!(terminal_name(Some(private), Some(private)), "unknown");
        }
    }
}
