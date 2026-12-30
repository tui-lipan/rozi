//! `rozi --help` and `rozi --version`.
//!
//! The help text is data ([`HELP_SECTIONS`]) rendered by [`help_text`], so the same rows can be
//! measured by a test, styled for a terminal, or printed plain into a pipe.

pub(in crate::cli) const AGENT_ENDPOINT_HELP: &str =
    "Waits and prompts work through a UI, --session <NAME>, or --here.";

use crate::platform::ansi::{Role, RoleColors};
use crate::platform::paths::{self, PlatformEnv};

pub(crate) fn print_help(advanced: bool) {
    println!(
        "{}",
        help_text(&HelpStyles::detect(), &endpoint_help(), advanced)
    );
}

/// Rozi-palette SGR sequences for the help screen, all empty when the stream cannot render them.
#[derive(Clone)]
pub(super) struct HelpStyles {
    pub(super) title: String,
    pub(super) heading: String,
    /// The leading command or option name, in the terminal's foreground.
    command: String,
    /// Signature syntax, descriptions, notes, and supporting text.
    muted: String,
    pub(super) reset: String,
}

impl HelpStyles {
    pub(super) fn plain() -> Self {
        Self {
            title: String::new(),
            heading: String::new(),
            command: String::new(),
            muted: String::new(),
            reset: String::new(),
        }
    }

    #[cfg(test)]
    pub(super) fn colored() -> Self {
        Self::palette(RoleColors::Brand { truecolor: true })
    }

    /// Help inside a rozi pane is theme-relative like every other report; see [`RoleColors`].
    fn palette(colors: RoleColors) -> Self {
        use crate::platform::ansi;

        Self {
            title: colors.sgr(Role::Heading),
            heading: colors.sgr(Role::Heading),
            command: ansi::BOLD.to_string(),
            muted: colors.sgr(Role::Muted),
            reset: ansi::RESET.to_string(),
        }
    }

    pub(super) fn detect() -> Self {
        if crate::platform::ansi::stdout_supports_color() {
            Self::palette(RoleColors::detect())
        } else {
            Self::plain()
        }
    }

    pub(super) fn title_line(&self, title: &str, description: &str) -> String {
        format!(
            "{}{title}{}{} - {description}{}\n",
            self.title, self.reset, self.muted, self.reset
        )
    }
}

/// One help row: the literal to type, and what it does.
///
/// An empty `name` continues the previous row's description on a new line. A `name` too wide for
/// the description column takes a line of its own, which is what keeps the long session and
/// capture signatures from pushing every description past 80 columns.
pub(super) struct HelpRow {
    name: &'static str,
    description: &'static str,
    advanced_only: bool,
}

pub(super) struct HelpSection {
    pub(super) heading: &'static str,
    /// Prose shown under the heading, before the rows. Empty for most sections.
    pub(super) note: &'static str,
    /// Shown only under `--help --advanced`, keeping plumbing out of the first help a new user
    /// reads without hiding it from someone who needs it.
    pub(super) advanced_only: bool,
    pub(super) rows: &'static [HelpRow],
}

/// Write a row's name with its command prefix bold and its remaining syntax muted.
///
/// The first `[` or `<` starts the supporting syntax. Everything before it is the command or
/// option the user is looking for, including multiword namespaces and comma-separated short/long
/// flags. Under [`HelpStyles::plain`] every sequence is empty, so this appends `name` unchanged.
pub(super) fn push_styled_name(out: &mut String, name: &str, styles: &HelpStyles) {
    let leading = name.len() - name.trim_start().len();
    out.push_str(&name[..leading]);
    let syntax_start = name[leading..]
        .find(['[', '<'])
        .map_or(name.len(), |offset| leading + offset);
    let command_end = leading + name[leading..syntax_start].trim_end().len();

    if command_end > leading {
        out.push_str(&styles.command);
        out.push_str(&name[leading..command_end]);
        out.push_str(&styles.reset);
    }
    if command_end < name.len() {
        out.push_str(&styles.muted);
        out.push_str(&name[command_end..]);
        out.push_str(&styles.reset);
    }
}

/// Width of the name column. Descriptions start at `HELP_INDENT + HELP_NAME_WIDTH`.
pub(super) const HELP_NAME_WIDTH: usize = 27;
pub(super) const HELP_INDENT: &str = "    ";

pub(super) const fn row(name: &'static str, description: &'static str) -> HelpRow {
    HelpRow {
        name,
        description,
        advanced_only: false,
    }
}

pub(super) const fn advanced_row(name: &'static str, description: &'static str) -> HelpRow {
    HelpRow {
        name,
        description,
        advanced_only: true,
    }
}

pub(super) const HELP_SECTIONS: &[HelpSection] = &[
    HelpSection {
        heading: "USAGE",
        advanced_only: false,
        note: "",
        rows: &[
            row(
                "rozi [TARGET] [OPTIONS]",
                "Attach to TARGET, or launch its profile",
            ),
            row("rozi <COMMAND> [ARGS]", ""),
            row(
                "rozi --session <NAME> <COMMAND>",
                "Run a pane command against a session with no UI",
            ),
        ],
    },
    HelpSection {
        heading: "SESSIONS",
        advanced_only: false,
        note: "",
        rows: &[
            row(
                "sessions attach <NAME> [OPTIONS]",
                "Attach to a running session, never create",
            ),
            row("", "--read-only, --follow, or --take-control"),
            row(
                "sessions new <NAME> [--profile <PROFILE>]",
                "Create a session, optionally from a profile",
            ),
            row(
                "sessions new <NAME> --cwd <DIR>",
                "Create a session whose first pane starts in DIR",
            ),
            row(
                "sessions list [--format text|json] [--remote <HOST>]",
                "List connectable sessions",
            ),
            row(
                "sessions restart <NAME> [--no-resurrect] [--remote <HOST>]",
                "Restart a running session, ending its programs",
            ),
            row(
                "sessions upgrade <NAME> [--remote <HOST>]",
                "Restart a session on this rozi from its snapshot",
            ),
            row(
                "sessions kill <NAME> [--remote <HOST>]",
                "Stop a session and all of its panes",
            ),
            row(
                "sessions share <NAME> --user <USER>",
                "Share a session with another OS user",
            ),
            row(
                "sessions unshare <NAME> (--user <U>|--all)",
                "Revoke session sharing for users",
            ),
            row(
                "sessions shares <NAME> [--format json]",
                "List who a session is shared with",
            ),
            row(
                "worktrees list|create|open|remove",
                "Manage Git checkouts and their sessions",
            ),
            row(
                "ports list | forward | close",
                "Manage client SSH port forwards",
            ),
        ],
    },
    HelpSection {
        heading: "PANES",
        advanced_only: false,
        note: "With --session <NAME> these reach that session server directly, with\n    \
               nothing attached. focus, pane reveal, and the workspace commands need\n    \
               a UI. Use --target self inside a pane to follow it across sessions.",
        rows: &[
            row(
                "list-panes [--scope current|attached] [--format text|json]",
                "List live panes; JSON when piped",
            ),
            row(
                "linked list|show|hide",
                "Read or toggle the UI's linked grid",
            ),
            row(
                "linked add (--target <ID>|--ref <JSON>)",
                "Link a pane by ID here or by exact reference",
            ),
            row(
                "linked remove --ref <JSON>",
                "Unlink a pane without stopping it",
            ),
            row(
                "linked save <NAME> [--ref <JSON>]...",
                "Share the current grid or given references",
            ),
            row(
                "linked saved|load <NAME>|delete <NAME>",
                "List, load or delete shared grids",
            ),
            row(
                "layout get [--workspace <1-9>] [--format text|json]",
                "Show workspaces and where each pane sits",
            ),
            row(
                "layout set --workspace <1-9> [<LAYOUT>]",
                "Set a workspace's layout",
            ),
            row(
                "    [--master-ratio <R> | --tidy] [--if-revision <N>]",
                "Set a master share or tidy Spatial tiles",
            ),
            row("pane set --target <ID> [--floating B] [--fullscreen B]", ""),
            row(
                "    [--minimized B] [--rect X,Y,W,H | --rect-fraction X,Y,W,H]",
                "",
            ),
            row(
                "    [--split-ratio <R> | --width-ratio <R> | --place X,Y,COLS,ROWS]",
                "",
            ),
            row(
                "    [--if-revision <N>]",
                "Place, size, minimize, or fullscreen a pane",
            ),
            row(
                "pane move --target <ID> --workspace <1-9> [--if-revision <N>]",
                "Move a pane to another workspace",
            ),
            row(
                "pane move --to-session <NAME> [--workspace <1-9>]",
                "Move a live pane between sessions on this host",
            ),
            row(
                "    --target <ID> | --ref <JSON>",
                "Use the link from list-panes for an exact match",
            ),
            row(
                "pane swap --target <ID> --with <ID> [--if-revision <N>]",
                "Exchange two tiled panes",
            ),
            row(
                "pane close --target <ID> [--if-revision <N>]",
                "Close a pane without asking",
            ),
            row(
                "pane reveal --target <ID>",
                "Scroll the strip to a pane, keeping focus",
            ),
            row("focus <PANE_ID>", "Focus a pane"),
            row(
                "send-text [--target <PANE_ID>] [WAIT] <TEXT>",
                "Send literal text to a pane",
            ),
            row(
                "send-keys [--target <ID>] [-l|--literal] [WAIT] [--] <KEY|TEXT>...",
                "Send tmux-style key names, text, or both",
            ),
            row(
                "send-mouse [--target <ID>] <click|scroll-up|scroll-down|move|drag> ...",
                "Send synthetic mouse input to a pane",
            ),
            row(
                "split [OPTIONS] [COMMAND | --argv PROGRAM [ARG...]]",
                "Split the calling pane, or the --target pane",
            ),
            row(
                "capture-pane [OPTIONS] [WAIT]",
                "Capture a pane as text, ANSI, PNG, or spans",
            ),
            row(
                "WAIT: [--wait-for <TEXT>] [--settle <DUR>] --timeout <DUR>",
                "Answer when TEXT appears, the screen stops",
            ),
            row("", "changing for DUR, or both. A send matches"),
            row("", "new output only; --capture <RENDER> adds it"),
            row("capture-ui [OPTIONS]", "Capture the whole UI as drawn"),
            row(
                "record start|pane|list|mark|stop|export|play",
                "Record a pane over time; see record --help",
            ),
            row("switch-workspace <1-9>", "Switch the active workspace"),
            row(
                "move-to-workspace <1-9>",
                "Move the focused pane to a workspace",
            ),
        ],
    },
    HelpSection {
        heading: "PHONE",
        advanced_only: false,
        note: "",
        rows: &[
            row(
                "pair [--host <ADDR>]... [--port <N>] [--link]",
                "Show a code that lets a phone sign in here",
            ),
            row(
                "--remote <HOST> pair [--link]",
                "Show the code of another machine",
            ),
            row(
                "pair list [--format json]",
                "List devices paired with this host",
            ),
            row(
                "pair revoke <ID> [--format json]",
                "Remove a paired device's SSH key",
            ),
            row(
                "pair --list [--format json]",
                "List the machines it can name",
            ),
            advanced_row("    --attended", "End when standard input closes"),
            advanced_row(
                "    --authorized-keys <FILE>",
                "Where the SSH server looks for keys",
            ),
        ],
    },
    HelpSection {
        heading: "SCRIPTING",
        advanced_only: false,
        note: "",
        rows: &[
            row(
                "context [--format text|json]",
                "Verify the calling session and pane",
            ),
            row("status [--target <ID>] <VALUE> [--reason <TEXT>]", ""),
            row(
                "status --clear [--target <ID>]",
                "Set or clear a pane's reported status",
            ),
            row(
                "run-action <ACTION_ID>",
                "Run a bindable action by its command id",
            ),
            row(
                "invoke <ACTION> [--args-json JSON] [--timeout DUR]",
                "Call a deployed action",
            ),
            row(
                "invocation list | cancel <ID>",
                "List or stop running action calls",
            ),
            row(
                "actions list [--format text|json]",
                "List a session's deployed actions",
            ),
            row(
                "notify <MESSAGE> [--title T] [--level info|error]",
                "Raise a toast from a script",
            ),
            row(
                "show-command <ID>",
                "Show an extension's command in the palette",
            ),
            row(
                "hide-command <ID>",
                "Hide an extension's command from the palette",
            ),
            row(
                "publish [--kind agent|activity] [--name N]",
                "Publish activity rows over stdio",
            ),
            row(
                "menu publish --menu M [--name N]",
                "Publish rows to an extension's stream menu",
            ),
            row(
                "sidebar publish --tab T [--name N]",
                "Publish rows to a sidebar stream tab over stdio",
            ),
            row("subscribe [EVENT...]", "Stream application events as JSON"),
            row(
                "pick [--title T] [--placeholder P] [--json]",
                "Choose a line of stdin in a modal picker",
            ),
            row(
                "prompt --title T [--placeholder P] [--value V] [--masked] [--json]",
                "Ask for a line of text in a modal prompt",
            ),
            row(
                "metrics [--format text|json]",
                "Show runtime resources; JSON when piped",
            ),
            row(
                "api describe",
                "Describe API versions and capabilities as JSON",
            ),
            row("api schema", "Print the control API's JSON Schema"),
            row("api commands", "List every control command"),
            row(
                "api command <ID>",
                "Describe a control command's request and reply",
            ),
        ],
    },
    HelpSection {
        heading: "EXTENSIONS",
        advanced_only: false,
        note: "",
        rows: &[
            row(
                "extensions list [--verbose] [--json]",
                "Show discovery status (--verbose, --json)",
            ),
            row("extensions new <ID>", "Create a valid extension scaffold"),
            row(
                "extensions check <PATH> [--json]",
                "Validate an unpacked extension (--json)",
            ),
        ],
    },
    HelpSection {
        heading: "AGENTS",
        advanced_only: false,
        note: AGENT_ENDPOINT_HELP,
        rows: &[
            row(
                "agents list [--format text|json]",
                "List agents already running in this session",
            ),
            row(
                "agents available [--format text|json]",
                "List launch IDs and commands on the session host",
            ),
            row(
                "agents launch <ID> [--cwd <DIR>] [--focus]",
                "Start a listed ID with its saved arguments",
            ),
            row(
                "agents get --target <PANE> [--format text|json]",
                "Show one agent record",
            ),
            row(
                "agents read --target <PANE> [--scrollback <N|full>]",
                "Read an agent's terminal",
            ),
            row(
                "agents wait --target <PANE> --until <STATE>",
                "Wait until an agent reaches a state",
            ),
            row(
                "agents prompt --target <PANE> [--wait <STATE> [--result]] [--] <TEXT>",
                "Safely submit a prompt",
            ),
            advanced_row(
                "agents report --agent <ID> --integration <TOKEN> --state <STATE> --seq <N>",
                "Report integration state",
            ),
            advanced_row(
                "agents release --integration <TOKEN> --seq <N>",
                "Release integration state",
            ),
            row("skill [COMMAND]", "Manage the Rozi agent skill"),
        ],
    },
    HelpSection {
        heading: "INSTALLATION",
        advanced_only: false,
        note: "",
        rows: &[
            row(
                "doctor [--config <PATH>]",
                "Print a privacy-safe diagnostic report",
            ),
            row("install", "Install this binary as a managed `rozi`"),
            row(
                "install --desktop",
                "Install the native window and matching CLI",
            ),
            row(
                "update [--check|--rollback]",
                "Update in place, check, or roll back",
            ),
        ],
    },
    HelpSection {
        heading: "OPTIONS",
        advanced_only: false,
        note: "",
        rows: &[
            row(
                "-h, --help [--advanced]",
                "Print help; --advanced adds internals",
            ),
            row(
                "-V, --version",
                "Print version, extension API, and protocol range",
            ),
            row("    --here", "Target the calling pane's verified session"),
            row(
                "    --session <NAME>",
                "Session target, same as a positional TARGET",
            ),
            row("    --read-only", "Attach as a viewer; cannot type or tile"),
            row("    --pick", "Force the startup session picker, whatever"),
            row("", "`[session] startup` selects"),
            row(
                "    --remote [HOST]",
                "Attach over SSH to a host alias or ssh://",
            ),
            row("", "URL; omit HOST for `[remote] default_host`."),
            row("", "With --session, runs a control command on"),
            row("", "that host instead"),
            row(
                "    --peer <PEER>",
                "With --session, run a control command on a",
            ),
            row("", "trusted peer via its live bridge or SSH"),
            row("    --config <PATH>", "Load an alternate config.toml"),
            row("    --runtime-dir <DIR>", "Isolate rozi before the command"),
            advanced_row(
                "    --socket <PATH>",
                "Send the control command to this endpoint",
            ),
            advanced_row("    --skill", "Print agent control instructions"),
            advanced_row(
                "    --release-notes [VERSION]",
                "Print the release notes built into rozi",
            ),
            advanced_row("", "for this release, or an earlier VERSION"),
        ],
    },
    HelpSection {
        heading: "ADVANCED",
        advanced_only: true,
        note: "Server plumbing; a normal launch needs none of it.",
        rows: &[
            row("    --server", "Run --session <NAME>'s server in this"),
            row("", "process instead of attaching a UI"),
        ],
    },
];

/// The help body, with the platform-specific endpoint paragraph passed in so a test can measure
/// the template's own width without depending on how long this machine's runtime directory is.
pub(super) fn help_text(styles: &HelpStyles, endpoint_help: &str, advanced: bool) -> String {
    let title = &styles.title;
    let heading = &styles.heading;
    let muted = &styles.muted;
    let reset = &styles.reset;
    let version = env!("CARGO_PKG_VERSION");
    let mut out = format!(
        "{title}rozi {version}{reset}{muted} - dynamic tiling terminal multiplexer{reset}\n"
    );
    append_help_sections(&mut out, HELP_SECTIONS, styles, advanced);

    if advanced {
        out.push_str(&format!(
            "\n{heading}ENDPOINTS{reset}\n{muted}{HELP_INDENT}{endpoint_help}{reset}\n"
        ));
    }
    out.push_str(&format!(
        "\n{muted}Detach with prefix d, or use a configured quit binding.{reset}"
    ));
    out
}

pub(super) fn append_help_sections(
    out: &mut String,
    sections: &[HelpSection],
    styles: &HelpStyles,
    advanced: bool,
) {
    let heading = &styles.heading;
    let muted = &styles.muted;
    let reset = &styles.reset;
    for section in sections {
        if section.advanced_only && !advanced {
            continue;
        }
        out.push_str(&format!("\n{heading}{}{reset}\n", section.heading));
        if !section.note.is_empty() {
            out.push_str(&format!("{muted}{HELP_INDENT}{}{reset}\n\n", section.note));
        }
        for HelpRow {
            name,
            description,
            advanced_only,
        } in section.rows
        {
            if *advanced_only && !advanced {
                continue;
            }
            if name.is_empty() {
                out.push_str(&format!(
                    "{HELP_INDENT}{:width$}{muted}{description}{reset}\n",
                    "",
                    width = HELP_NAME_WIDTH
                ));
                continue;
            }
            out.push_str(HELP_INDENT);
            push_styled_name(out, name, styles);
            if description.is_empty() {
                out.push('\n');
                continue;
            }
            if name.chars().count() < HELP_NAME_WIDTH {
                out.push_str(&format!(
                    "{:width$}{muted}{description}{reset}\n",
                    "",
                    width = HELP_NAME_WIDTH - name.chars().count()
                ));
            } else {
                out.push_str(&format!(
                    "\n{HELP_INDENT}{:width$}{muted}{description}{reset}\n",
                    "",
                    width = HELP_NAME_WIDTH
                ));
            }
        }
    }
}

/// The `--socket`/`ROZI_SOCKET` explanation, which differs by platform: a Unix-domain socket
/// path on Linux/macOS, a named-pipe registry entry on Windows (see `platform::ipc::windows` for
/// why the *entry*, not the pipe name, is what a user points at).
pub(super) fn endpoint_help() -> String {
    // Resolved, never created: this only names the directory in help text, and creating it here
    // would establish the managed installation root on Windows as a side effect of `--help`.
    let runtime_dir = paths::runtime_dir_path(&PlatformEnv::from_process())
        .display()
        .to_string();
    if cfg!(windows) {
        format!(
            "Control endpoints live one per running rozi, named by pid, in\n        \
             {runtime_dir}\n    \
             Each entry stands for a named pipe (\\\\.\\pipe\\rozi.<sid>.control-<pid>);\n    \
             pass the entry, not the pipe name. Unless --socket is given, rozi uses\n    \
             ROZI_SOCKET; failing that, the UI showing the calling pane's session,\n    \
             or the only live endpoint there."
        )
    } else {
        format!(
            "Control sockets live one per running rozi, named by pid, in\n        \
             {runtime_dir}\n    \
             Unless --socket is given, rozi uses ROZI_SOCKET; failing that, the\n    \
             UI showing the calling pane's session, or the only live socket there."
        )
    }
}

/// The commit a nightly archive was built from, set by `.github/workflows/nightly.yml`.
const NIGHTLY_COMMIT: Option<&str> = option_env!("ROZI_NIGHTLY_COMMIT");

/// When that nightly archive was built, in the same RFC 3339 form the nightly manifest uses.
const NIGHTLY_BUILT: Option<&str> = option_env!("ROZI_NIGHTLY_BUILT");

/// The `key=value` lines that identify a nightly build, and nothing at all for a release build.
///
/// A nightly is built from master between releases, so its `CARGO_PKG_VERSION` is whatever the
/// last release left in `Cargo.toml`: without these lines a bug report from tonight's build and
/// one from the published release read identically. Both values are optional and only the nightly
/// workflow sets them, so a release binary keeps exactly the output it had before.
///
/// They stay `key=value` because the release workflow parses every line after the first one that
/// way when it derives `rozi-compatibility.json`.
fn nightly_version_lines(commit: Option<&str>, built: Option<&str>) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(commit) = commit {
        lines.push(format!("nightly_commit={commit}"));
    }
    if let Some(built) = built {
        lines.push(format!("nightly_built={built}"));
    }
    lines
}

pub(super) fn version_text() -> String {
    use crate::config::EXTENSION_API_VERSION;
    use crate::session::protocol::{MIN_SUPPORTED_PROTOCOL, PROTOCOL_VERSION};
    let mut text = format!("rozi {}\n", env!("CARGO_PKG_VERSION"));
    for line in nightly_version_lines(NIGHTLY_COMMIT, NIGHTLY_BUILT) {
        text.push_str(&format!("{line}\n"));
    }
    text.push_str(&format!("extension_api={EXTENSION_API_VERSION}\nprotocol_min={MIN_SUPPORTED_PROTOCOL}\nprotocol_max={PROTOCOL_VERSION}\n"));
    text.push_str(&format!(
        "terminal_engines={}\n",
        crate::pane::TERMINAL_ENGINE
    ));
    text
}

pub(crate) fn print_version() {
    super::output::print_or_stop(&version_text());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::args::{
        AGENTS_HELP_SECTIONS, EXTENSIONS_HELP_SECTIONS, PORTS_HELP_SECTIONS, ParsedCli,
        RECORD_HELP_SECTIONS, SESSIONS_HELP_SECTIONS, WORKTREES_HELP_SECTIONS, parse_cli_args,
    };
    use crate::cli::skill::SKILL_HELP_SECTIONS;

    #[test]
    fn root_and_agent_help_share_endpoint_support() {
        let root = HELP_SECTIONS
            .iter()
            .find(|section| section.heading == "AGENTS")
            .unwrap();
        assert_eq!(root.note, AGENT_ENDPOINT_HELP);
        assert!(
            AGENTS_HELP_SECTIONS
                .iter()
                .any(|section| section.note == root.note)
        );
        for args in [
            vec![
                "agents",
                "wait",
                "--target",
                "3",
                "--until",
                "idle",
                "--timeout",
                "1s",
            ],
            vec![
                "agents",
                "prompt",
                "--target",
                "3",
                "--wait",
                "turn",
                "--timeout",
                "1s",
                "hello",
            ],
        ] {
            for prefix in [vec![], vec!["--session", "dev"], vec!["--here"]] {
                let parsed = parse_cli_args(
                    prefix
                        .into_iter()
                        .chain(args.clone())
                        .map(str::to_string)
                        .collect(),
                )
                .unwrap();
                let ParsedCli::Control(control) = parsed else {
                    panic!("expected control")
                };
                assert!(
                    crate::session::server::session_control_unsupported(&control.request.command)
                        .is_none()
                );
            }
        }
    }

    #[test]
    fn cli_help_fits_an_eighty_column_terminal() {
        // The help is the only UI a first run gets; wrapping it destroys the aligned columns.
        let endpoint = "Control sockets live one per running rozi, named by pid, in\n    \
                        <dir>\n    \
                        With no --socket, ROZI_SOCKET is used, then the only live socket there.";
        for advanced in [false, true] {
            let mut widest = 0;
            for line in help_text(&HelpStyles::plain(), endpoint, advanced).lines() {
                assert!(
                    !line.ends_with(' '),
                    "trailing whitespace in help line: {line:?}"
                );
                widest = widest.max(line.chars().count());
            }
            assert!(
                widest <= 80,
                "help reaches {widest} columns (advanced: {advanced})"
            );
        }
        let mut skill_help = String::from("rozi skill - install the built-in Rozi agent skill\n");
        append_help_sections(
            &mut skill_help,
            SKILL_HELP_SECTIONS,
            &HelpStyles::plain(),
            true,
        );
        for line in skill_help.lines() {
            assert!(
                !line.ends_with(' '),
                "trailing whitespace in skill help line: {line:?}"
            );
            assert!(
                line.chars().count() <= 80,
                "skill help reaches {} columns: {line}",
                line.chars().count()
            );
        }
        for (name, sections) in [
            ("agents", AGENTS_HELP_SECTIONS),
            ("record", RECORD_HELP_SECTIONS),
            ("sessions", SESSIONS_HELP_SECTIONS),
            ("worktrees", WORKTREES_HELP_SECTIONS),
            ("ports", PORTS_HELP_SECTIONS),
            ("extensions", EXTENSIONS_HELP_SECTIONS),
        ] {
            let mut namespace_help = format!("rozi {name}\n");
            append_help_sections(&mut namespace_help, sections, &HelpStyles::plain(), true);
            for line in namespace_help.lines() {
                assert!(
                    !line.ends_with(' '),
                    "trailing whitespace in {name} help line: {line:?}"
                );
                assert!(
                    line.chars().count() <= 80,
                    "{name} help reaches {} columns: {line}",
                    line.chars().count()
                );
            }
        }
    }

    #[test]
    fn cli_help_headings_are_unique() {
        // A second section under an existing heading reads as a duplicated group, and the
        // order check below cannot see it because `find` matches either copy.
        let mut seen = std::collections::HashSet::new();
        for section in HELP_SECTIONS {
            assert!(
                seen.insert(section.heading),
                "{} appears more than once in help",
                section.heading
            );
        }
    }

    fn heading_order(text: &str, headings: &[&str]) {
        let mut pos = 0;
        for heading in headings {
            let Some(found) = text[pos..].find(heading) else {
                panic!("{heading} missing or out of order in help");
            };
            pos += found + heading.len();
        }
    }

    #[test]
    fn cli_advanced_help_gates_server_plumbing_without_hiding_it() {
        let render = |advanced| help_text(&HelpStyles::plain(), "<endpoints>", advanced);
        let normal = render(false);
        let advanced = render(true);
        heading_order(
            &normal,
            &[
                "USAGE",
                "SESSIONS",
                "PANES",
                "SCRIPTING",
                "EXTENSIONS",
                "AGENTS",
                "INSTALLATION",
                "OPTIONS",
            ],
        );
        heading_order(
            &advanced,
            &[
                "USAGE",
                "SESSIONS",
                "PANES",
                "SCRIPTING",
                "EXTENSIONS",
                "AGENTS",
                "INSTALLATION",
                "OPTIONS",
                "ADVANCED",
                "ENDPOINTS",
            ],
        );

        assert!(
            !normal.contains("--server"),
            "plumbing should stay out of the first help a new user reads"
        );
        assert!(!normal.contains("ADVANCED"));
        assert!(!normal.contains("ENDPOINTS"));
        assert!(!normal.contains("--socket"));
        assert!(!normal.contains("--skill"));
        assert!(!normal.contains("CONTROL"));
        assert!(advanced.contains("--server"));
        assert!(advanced.contains("--socket"));
        assert!(advanced.contains("--skill"));
        assert!(!normal.contains("--release-notes"));
        assert!(advanced.contains("--release-notes"));
        // Normal help still has to say where the rest went.
        assert!(normal.contains("--advanced"));

        // `--advanced` reads on either side of the help flag, and means nothing without it.
        for args in [
            vec!["--help", "--advanced"],
            vec!["--advanced", "--help"],
            vec!["-h", "--advanced"],
        ] {
            assert!(matches!(
                parse_cli_args(args.iter().map(|arg| (*arg).to_string()).collect())
                    .expect("parses"),
                ParsedCli::Help { advanced: true }
            ));
        }
        assert!(matches!(
            parse_cli_args(vec!["--help".into()]).expect("parses"),
            ParsedCli::Help { advanced: false }
        ));
        assert!(parse_cli_args(vec!["--advanced".into()]).is_err());
    }

    #[test]
    fn cli_help_names_split_commands_from_muted_syntax() {
        // Marker styles rather than real SGR, so a failure reads as the classification it is.
        let styles = HelpStyles {
            title: String::new(),
            heading: String::new(),
            command: "C<".to_string(),
            muted: "M<".to_string(),
            reset: ">".to_string(),
        };
        let styled = |name: &str| {
            let mut out = String::new();
            push_styled_name(&mut out, name, &styles);
            out
        };

        assert_eq!(styled("focus <PANE_ID>"), "C<focus>M< <PANE_ID>>");
        // Multiword namespaces are one command prefix; every argument and flag after it recedes.
        assert_eq!(
            styled("sessions new <NAME> [--profile <PROFILE>]"),
            "C<sessions new>M< <NAME> [--profile <PROFILE>]>"
        );
        assert_eq!(styled("split [COMMAND]"), "C<split>M< [COMMAND]>");
        assert_eq!(
            styled("sessions list [--format text|json]"),
            "C<sessions list>M< [--format text|json]>"
        );
        assert_eq!(
            styled("send-keys [-l|--literal] [--] <KEY|TEXT>..."),
            "C<send-keys>M< [-l|--literal] [--] <KEY|TEXT>...>"
        );
        assert_eq!(styled("-h, --help"), "C<-h, --help>");
        assert_eq!(styled("    --profile <NAME>"), "    C<--profile>M< <NAME>>");

        // Plain styling has to leave every name exactly as written.
        for section in HELP_SECTIONS {
            for row in section.rows {
                let mut plain = String::new();
                push_styled_name(&mut plain, row.name, &HelpStyles::plain());
                assert_eq!(plain, row.name);
            }
        }
    }

    #[test]
    fn cli_help_styling_only_adds_escapes() {
        // Colour must not move a single glyph: the styled help has to be the plain help with SGR
        // sequences woven in, or the aligned columns drift the moment a terminal supports colour.
        let endpoint = "Control sockets live in <dir>.";
        let plain = help_text(&HelpStyles::plain(), endpoint, true);
        let colored = help_text(&HelpStyles::colored(), endpoint, true);
        assert_ne!(plain, colored, "colored help should carry escapes");

        let mut stripped = String::with_capacity(colored.len());
        let mut rest = colored.as_str();
        while let Some(start) = rest.find('\x1b') {
            stripped.push_str(&rest[..start]);
            let end = rest[start..]
                .find('m')
                .expect("every SGR sequence this help emits ends in `m`");
            rest = &rest[start + end + 1..];
        }
        stripped.push_str(rest);
        assert_eq!(stripped, plain);
    }

    #[test]
    fn a_nightly_build_reports_the_commit_it_came_from() {
        assert!(nightly_version_lines(None, None).is_empty());
        // Every added line stays `key=value`: the release workflow reads `--version` that way to
        // build rozi-compatibility.json, and a bare word there would fail the release, not this.
        let lines = nightly_version_lines(Some("a257206"), Some("2026-09-10T03:17:00Z"));
        assert_eq!(
            lines,
            vec![
                "nightly_commit=a257206".to_string(),
                "nightly_built=2026-09-10T03:17:00Z".to_string(),
            ]
        );
        for line in &lines {
            let (key, value) = line.split_once('=').expect("nightly line is key=value");
            assert!(!key.is_empty() && !value.is_empty());
        }
    }

    #[test]
    fn cli_help_uses_the_rozi_palette() {
        use crate::platform::ansi::{self, palette};

        let styles = HelpStyles::colored();
        assert_eq!(
            styles.title,
            format!("{}{}", ansi::BOLD, ansi::fg(palette::ROSE, true))
        );
        assert_eq!(
            styles.heading,
            format!("{}{}", ansi::BOLD, ansi::fg(palette::ROSE, true))
        );
        assert_eq!(styles.command, ansi::BOLD);
        assert_eq!(styles.muted, ansi::fg(palette::LAVENDER, true));
        assert_eq!(styles.reset, ansi::RESET);
    }
}
