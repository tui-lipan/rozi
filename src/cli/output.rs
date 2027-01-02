//! Human-facing report formatting, shared by every subcommand that prints a table.
//!
//! JSON forms, publish/subscribe streams, and the version preamble deliberately bypass this
//! module: those are protocols even when a person sometimes reads them.

use crate::control;
use crate::platform::ansi::{Role, RoleColors};

/// Write a finished report to stdout, treating a closed reader as a normal end.
///
/// Rust ignores `SIGPIPE`, so `println!` *panics* once the other side of a pipe is gone — piping any
/// of these reports into `head` would print a backtrace instead of the first lines. Unix convention
/// is to stop quietly, which is what exiting here does. Callers therefore build a whole report and
/// hand it over in one piece rather than printing line by line.
pub(super) fn print_or_stop(text: &str) {
    use std::io::Write as _;
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    if out.write_all(text.as_bytes()).is_err() || out.flush().is_err() {
        std::process::exit(0);
    }
}

/// ANSI palette for human-facing command output.
///
/// JSON forms, publish/subscribe streams, and the version/protocol preamble deliberately bypass
/// this type: those streams are protocols even when a person sometimes reads them. Reports meant
/// for a terminal share this palette and fall back to plain text when colour was disabled through
/// the standard environment variables. Inside a rozi pane the colours are theme-relative; see
/// [`RoleColors`].
#[derive(Clone, Copy)]
pub(super) struct OutputStyles {
    /// Whether to emit any styling at all.
    color: bool,
    colors: RoleColors,
}

impl OutputStyles {
    pub(super) const fn plain() -> Self {
        Self {
            color: false,
            colors: RoleColors::Brand { truecolor: false },
        }
    }

    /// A fully styled instance, for tests that assert the coloured form directly rather than
    /// depending on the ambient terminal.
    #[cfg(test)]
    pub(super) const fn colored() -> Self {
        Self {
            color: true,
            colors: RoleColors::Brand { truecolor: true },
        }
    }

    /// The styling a command run inside a rozi pane gets, for tests.
    #[cfg(test)]
    pub(super) const fn in_pane() -> Self {
        Self {
            color: true,
            colors: RoleColors::PaneTheme,
        }
    }

    pub(super) fn detect() -> Self {
        if crate::platform::ansi::stdout_supports_color() {
            Self {
                color: true,
                colors: RoleColors::detect(),
            }
        } else {
            Self::plain()
        }
    }

    pub(super) fn paint(self, text: &str, tone: OutputTone) -> String {
        let role = match tone {
            OutputTone::Plain => None,
            OutputTone::Accent => Some(Role::Accent),
            OutputTone::Heading => Some(Role::Heading),
            OutputTone::Key => Some(Role::Key),
            OutputTone::Success => Some(Role::Success),
            OutputTone::Warning => Some(Role::Warning),
            OutputTone::Error => Some(Role::Error),
            OutputTone::Muted => Some(Role::Muted),
        };
        match role.filter(|_| self.color) {
            Some(role) => format!(
                "{}{text}{}",
                self.colors.sgr(role),
                crate::platform::ansi::RESET
            ),
            None => text.to_string(),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum OutputTone {
    Plain,
    Accent,
    /// A section title or table column header, styled like the headings in `--help`.
    Heading,
    /// The first column of a table row, which names the row.
    Key,
    Success,
    Warning,
    Error,
    Muted,
}

pub(super) struct TableCell {
    text: String,
    tone: OutputTone,
}

impl TableCell {
    pub(super) fn new(text: impl Into<String>, tone: OutputTone) -> Self {
        Self {
            text: text.into(),
            tone,
        }
    }

    pub(super) fn plain(text: impl Into<String>) -> Self {
        Self::new(text, OutputTone::Plain)
    }
}

/// Format a compact table without tabs, whose terminal tab stops make short rows look ragged.
///
/// Widths are measured before SGR is added and with Unicode display width rather than byte length,
/// so coloured and non-ASCII values align identically. The final column has no trailing padding.
pub(super) fn format_table(
    headers: &[&str],
    rows: &[Vec<TableCell>],
    styles: OutputStyles,
) -> String {
    use unicode_width::UnicodeWidthStr;

    let mut widths: Vec<usize> = headers.iter().map(|header| header.width()).collect();
    for row in rows {
        debug_assert_eq!(row.len(), headers.len());
        for (index, cell) in row.iter().enumerate() {
            widths[index] = widths[index].max(cell.text.width());
        }
    }

    let mut out = String::new();
    let append_row = |out: &mut String, cells: Vec<TableCell>| {
        for (index, cell) in cells.into_iter().enumerate() {
            let width = cell.text.width();
            out.push_str(&styles.paint(&cell.text, cell.tone));
            if index + 1 < headers.len() {
                out.push_str(&" ".repeat(widths[index] - width + 2));
            }
        }
        out.push('\n');
    };
    append_row(
        &mut out,
        headers
            .iter()
            .map(|header| TableCell::new(*header, OutputTone::Heading))
            .collect(),
    );
    for row in rows {
        append_row(
            &mut out,
            row.iter()
                .map(|cell| TableCell::new(cell.text.clone(), cell.tone))
                .collect(),
        );
    }
    out
}

pub(super) fn value_string<'a>(value: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(serde_json::Value::as_str)
}

pub(super) fn value_u64(value: &serde_json::Value, key: &str) -> Option<u64> {
    value.get(key).and_then(serde_json::Value::as_u64)
}

pub(super) fn pane_status_tone(status: &str) -> OutputTone {
    match status {
        "running" | "ready" | "idle" | "done" => OutputTone::Success,
        "working" | "starting" | "busy" => OutputTone::Warning,
        "blocked" | "failed" | "exited" | "error" => OutputTone::Error,
        _ => OutputTone::Plain,
    }
}

pub(super) fn format_panes_text(data: Option<&serde_json::Value>, styles: OutputStyles) -> String {
    let panes = data
        .and_then(serde_json::Value::as_array)
        .map(|panes| panes.as_slice())
        .unwrap_or_default();
    if panes.is_empty() {
        return format!("{}\n", styles.paint("No panes found.", OutputTone::Muted));
    }

    let session = panes.first().and_then(|pane| value_string(pane, "session"));
    let rows = panes.iter().map(pane_cells).collect::<Vec<_>>();
    let table = format_table(&PANE_COLUMNS, &rows, styles);
    match session {
        Some(session) => format!(
            "{}  {}\n\n{table}",
            styles.paint("Session", OutputTone::Muted),
            styles.paint(session, OutputTone::Accent)
        ),
        None => table,
    }
}

const PANE_COLUMNS: [&str; 7] = [
    "ID",
    "WORKSPACE",
    "TITLE",
    "STATE",
    "AGENT",
    "SIZE",
    "COMMAND",
];

/// Panes of several sessions, whose ids repeat, so every row says which session it is in.
pub(super) fn format_attached_panes_text(
    data: Option<&serde_json::Value>,
    styles: OutputStyles,
) -> String {
    let panes = data
        .and_then(serde_json::Value::as_array)
        .map(|panes| panes.as_slice())
        .unwrap_or_default();
    if panes.is_empty() {
        return format!("{}\n", styles.paint("No panes found.", OutputTone::Muted));
    }
    let rows = panes
        .iter()
        .map(|pane| {
            let on_screen = pane
                .get("on_screen")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            let mut cells = vec![
                TableCell::new(
                    value_string(pane, "session").unwrap_or("—"),
                    OutputTone::Accent,
                ),
                TableCell::plain(if on_screen { "yes" } else { "no" }),
            ];
            cells.extend(pane_cells(pane));
            cells
        })
        .collect::<Vec<_>>();
    let mut columns = vec!["SESSION", "ON SCREEN"];
    columns.extend(PANE_COLUMNS);
    format_table(&columns, &rows, styles)
}

fn pane_cells(pane: &serde_json::Value) -> Vec<TableCell> {
    let reported = value_string(pane, "reported_status");
    let agent_state = value_string(pane, "agent_state");
    let state = reported.or(agent_state).unwrap_or("—");
    let size = value_string(pane, "status").unwrap_or("—");
    let command = value_string(pane, "foreground_program")
        .map(str::to_string)
        .or_else(|| value_string(pane, "command").map(str::to_string))
        .or_else(|| {
            pane.get("argv")
                .and_then(serde_json::Value::as_array)
                .map(|argv| {
                    argv.iter()
                        .filter_map(serde_json::Value::as_str)
                        .collect::<Vec<_>>()
                        .join(" ")
                })
        })
        .filter(|command| !command.is_empty())
        .unwrap_or_else(|| "—".to_string());
    vec![
        TableCell::new(
            value_u64(pane, "id")
                .map(|id| id.to_string())
                .unwrap_or_else(|| "—".to_string()),
            OutputTone::Key,
        ),
        TableCell::plain(match value_u64(pane, "workspace") {
            // Workspace 0 is a scratchpad pane, which belongs to no session, or a session pane
            // with no place in the layout. Only the first is a scratch pane.
            Some(0) if pane.get("reference").is_none_or(serde_json::Value::is_null) => {
                "scratch".to_string()
            }
            Some(0) | None => "—".to_string(),
            Some(workspace) => workspace.to_string(),
        }),
        TableCell::plain(value_string(pane, "title").unwrap_or("—")),
        TableCell::new(state, pane_status_tone(state)),
        TableCell::plain(value_string(pane, "agent").unwrap_or("—")),
        TableCell::plain(size),
        TableCell::plain(command),
    ]
}

fn format_cell_rect(rect: Option<&serde_json::Value>) -> String {
    let Some(rect) = rect.filter(|rect| rect.is_object()) else {
        return "—".to_string();
    };
    let field = |key: &str| {
        rect.get(key)
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0)
    };
    format!(
        "{},{} {}×{}",
        field("x"),
        field("y"),
        field("width"),
        field("height")
    )
}

/// `layout get` as a header naming the session and canvas, then one row per placed pane.
///
/// Empty workspaces are left out of the table; the JSON keeps all of them, with their layouts,
/// for a script that wants to know what a workspace would tile as.
pub(super) fn format_layout_text(data: Option<&serde_json::Value>, styles: OutputStyles) -> String {
    let Some(report) = data else {
        return format!("{}\n", styles.paint("No layout.", OutputTone::Muted));
    };
    let mut out = String::new();
    let mut header = vec![
        styles.paint("Session", OutputTone::Muted),
        styles.paint(
            value_string(report, "session").unwrap_or("—"),
            OutputTone::Accent,
        ),
    ];
    match value_u64(report, "revision") {
        Some(revision) => {
            header.push(styles.paint("revision", OutputTone::Muted));
            header.push(revision.to_string());
        }
        None => header.push(styles.paint("no layout yet", OutputTone::Warning)),
    }
    if let Some(canvas) = report.get("canvas").filter(|canvas| canvas.is_object()) {
        header.push(styles.paint("canvas", OutputTone::Muted));
        header.push(format!(
            "{}×{}",
            value_u64(canvas, "cols").unwrap_or(0),
            value_u64(canvas, "rows").unwrap_or(0)
        ));
    }
    out.push_str(&header.join("  "));
    out.push('\n');

    let client = report.get("client").filter(|client| client.is_object());
    if let Some(client) = client {
        let mut line = vec![
            styles.paint("Client", OutputTone::Muted),
            format!(
                "workspace {}",
                value_u64(client, "active_workspace").unwrap_or(0)
            ),
        ];
        if let Some(focused) = value_u64(client, "focused_pane") {
            line.push(format!("focus {focused}"));
        }
        let flag = |key: &str| client.get(key).and_then(serde_json::Value::as_bool);
        line.push(if flag("controller") == Some(true) {
            "controller".to_string()
        } else {
            "follower".to_string()
        });
        if flag("committed") == Some(false) {
            line.push(styles.paint("uncommitted changes", OutputTone::Warning));
        }
        out.push_str(&line.join("  "));
        out.push('\n');
    }

    let unplaced: Vec<String> = report
        .get("unplaced_panes")
        .and_then(serde_json::Value::as_array)
        .map(|ids| {
            ids.iter()
                .filter_map(serde_json::Value::as_u64)
                .map(|id| id.to_string())
                .collect()
        })
        .unwrap_or_default();
    if !unplaced.is_empty() {
        out.push_str(&format!(
            "{}  {}\n",
            styles.paint("Unplaced", OutputTone::Muted),
            styles.paint(&unplaced.join(", "), OutputTone::Warning)
        ));
    }

    let workspaces = report
        .get("workspaces")
        .and_then(serde_json::Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    out.push('\n');
    out.push_str(&format_layout_table(workspaces, client.is_some(), styles));
    out
}

/// One row per pane across `workspaces`, with a `VIEW` column when a UI answered. Empty
/// workspaces are left out; the JSON keeps them.
fn format_layout_table(
    workspaces: &[serde_json::Value],
    with_view: bool,
    styles: OutputStyles,
) -> String {
    let mut rows = Vec::new();
    for workspace in workspaces {
        let index = value_u64(workspace, "index")
            .map(|index| index.to_string())
            .unwrap_or_else(|| "—".to_string());
        let layout = value_string(workspace, "layout").unwrap_or("—");
        for pane in workspace
            .get("panes")
            .and_then(serde_json::Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default()
        {
            let flag = |key: &str| pane.get(key).and_then(serde_json::Value::as_bool) == Some(true);
            let mut mode = if flag("floating") {
                "floating"
            } else {
                "tiled"
            }
            .to_string();
            if flag("fullscreen") {
                mode.push_str(", fullscreen");
            }
            let mut row = vec![
                TableCell::plain(index.clone()),
                TableCell::plain(layout),
                TableCell::new(
                    value_u64(pane, "id")
                        .map(|id| id.to_string())
                        .unwrap_or_else(|| "—".to_string()),
                    OutputTone::Key,
                ),
                TableCell::plain(
                    value_u64(pane, "order")
                        .map(|order| order.to_string())
                        .unwrap_or_else(|| "—".to_string()),
                ),
                TableCell::plain(mode),
                TableCell::plain(format_cell_rect(pane.get("rect"))),
            ];
            if with_view {
                row.push(TableCell::plain(format_cell_rect(pane.get("view_rect"))));
            }
            rows.push(row);
        }
    }
    if rows.is_empty() {
        return format!("{}\n", styles.paint("No panes placed.", OutputTone::Muted));
    }
    let mut headers = vec!["WS", "LAYOUT", "PANE", "ORDER", "MODE", "RECT"];
    if with_view {
        headers.push("VIEW");
    }
    format_table(&headers, &rows, styles)
}

/// `pane close`: which pane went, then the workspace it left, when a layout placed it.
fn format_pane_closed_text(data: Option<&serde_json::Value>, styles: OutputStyles) -> String {
    let Some(closed) = data else {
        return format!("{}\n", styles.paint("OK", OutputTone::Success));
    };
    let mut line = vec![styles.paint(
        &format!(
            "Closed pane {}",
            value_u64(closed, "id").map_or_else(|| "—".to_string(), |id| id.to_string())
        ),
        OutputTone::Success,
    )];
    if let Some(revision) = value_u64(closed, "revision") {
        line.push(styles.paint("revision", OutputTone::Muted));
        line.push(revision.to_string());
    }
    if closed.get("committed").and_then(serde_json::Value::as_bool) == Some(false) {
        line.push(styles.paint("not yet confirmed by the server", OutputTone::Warning));
    }
    let mut out = format!("{}\n", line.join("  "));
    if let Some(workspace) = closed
        .get("workspace")
        .filter(|workspace| workspace.is_object())
    {
        let with_view = workspace
            .get("panes")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|panes| panes.iter().any(|pane| pane.get("view_rect").is_some()));
        out.push('\n');
        out.push_str(&format_layout_table(
            std::slice::from_ref(workspace),
            with_view,
            styles,
        ));
    }
    out
}

/// `layout set` and the `pane` writes: what happened, then the workspace as it now stands.
pub(super) fn format_layout_change_text(
    data: Option<&serde_json::Value>,
    styles: OutputStyles,
) -> String {
    let Some(change) = data else {
        return format!("{}\n", styles.paint("OK", OutputTone::Success));
    };
    let flag = |key: &str| change.get(key).and_then(serde_json::Value::as_bool);
    let mut line = vec![if flag("changed") == Some(true) {
        styles.paint("Changed", OutputTone::Success)
    } else {
        styles.paint("No change", OutputTone::Muted)
    }];
    if let Some(revision) = value_u64(change, "revision") {
        line.push(styles.paint("revision", OutputTone::Muted));
        line.push(revision.to_string());
    }
    if flag("committed") == Some(false) {
        line.push(styles.paint("not yet confirmed by the server", OutputTone::Warning));
    }
    let workspace = change.get("workspace").cloned().unwrap_or_default();
    let with_view = workspace
        .get("panes")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|panes| panes.iter().any(|pane| pane.get("view_rect").is_some()));
    format!(
        "{}\n\n{}",
        line.join("  "),
        format_layout_table(std::slice::from_ref(&workspace), with_view, styles)
    )
}

pub(super) fn format_bytes(bytes: u64) -> String {
    const UNITS: &[&str] = &["B", "KiB", "MiB", "GiB", "TiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if value >= 10.0 {
        format!("{value:.0} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

pub(super) fn format_micros(micros: u64) -> String {
    if micros < 1_000 {
        format!("{micros} µs")
    } else if micros < 1_000_000 {
        format!("{:.1} ms", micros as f64 / 1_000.0)
    } else {
        format!("{:.1} s", micros as f64 / 1_000_000.0)
    }
}

pub(super) fn metric_row(
    label: &str,
    metric: Option<&serde_json::Value>,
    detail: String,
) -> Vec<TableCell> {
    let bytes = |key| {
        metric
            .and_then(|value| value_u64(value, key))
            .map(format_bytes)
            .unwrap_or_else(|| "—".to_string())
    };
    vec![
        TableCell::new(label, OutputTone::Key),
        TableCell::plain(bytes("current_bytes")),
        TableCell::plain(bytes("high_water_bytes")),
        TableCell::plain(bytes("capacity_bytes")),
        TableCell::plain(detail),
    ]
}

pub(super) fn count_detail(
    metric: Option<&serde_json::Value>,
    key: &str,
    singular: &str,
    plural: &str,
) -> String {
    let Some(count) = metric.and_then(|value| value_u64(value, key)) else {
        return "—".to_string();
    };
    format!("{count} {}", if count == 1 { singular } else { plural })
}

/// `extensions status`: one line per runtime, service instance, and other placed process.
pub(super) fn format_extension_runtime_text(
    data: Option<&serde_json::Value>,
    styles: OutputStyles,
) -> String {
    let report: control::ExtensionRuntimeReport = data
        .cloned()
        .and_then(|data| serde_json::from_value(data).ok())
        .unwrap_or_default();
    if report.runtimes.is_empty() && report.instances.is_empty() && report.processes.is_empty() {
        return format!(
            "{}\n",
            styles.paint("No placed extension processes.", OutputTone::Muted)
        );
    }
    let short = |digest: &str| digest.chars().take(12).collect::<String>();
    let reason = |reason: &Option<control::UnavailableInfo>| {
        reason
            .as_ref()
            .map(|reason| format!(" · {}: {}", reason.code, reason.message))
            .unwrap_or_default()
    };
    let mut out = String::new();
    out.push_str(&format!(
        "{}\n",
        styles.paint("Runtimes", OutputTone::Heading)
    ));
    for runtime in &report.runtimes {
        let tone = match runtime.status.as_str() {
            "ready" => OutputTone::Success,
            "unavailable" => OutputTone::Error,
            _ => OutputTone::Warning,
        };
        let platform = match (&runtime.os, &runtime.version) {
            (Some(os), Some(version)) => format!(" · {os} · rozi {version}"),
            (Some(os), None) => format!(" · {os}"),
            _ => String::new(),
        };
        out.push_str(&format!(
            "  {} {}{platform} · epoch {}{}\n",
            styles.paint(&runtime.host, OutputTone::Key),
            styles.paint(&runtime.status, tone),
            runtime.epoch,
            reason(&runtime.reason)
        ));
    }
    if !report.instances.is_empty() {
        out.push_str(&format!(
            "{}\n",
            styles.paint("Services", OutputTone::Heading)
        ));
    }
    for instance in &report.instances {
        let tone = match instance.status.as_str() {
            "running" => OutputTone::Success,
            "unavailable" => OutputTone::Error,
            _ => OutputTone::Warning,
        };
        let pid = instance
            .pid
            .map(|pid| format!(" · pid {pid}"))
            .unwrap_or_default();
        let detail = instance
            .detail
            .as_ref()
            .map(|detail| format!(" · {detail}"))
            .unwrap_or_default();
        out.push_str(&format!(
            "  {} {} on {} · {}{pid}{detail}{} · generation {} · bundle {}\n",
            styles.paint(&instance.service, OutputTone::Key),
            instance.placement,
            instance.host,
            styles.paint(&instance.status, tone),
            reason(&instance.reason),
            short(&instance.generation),
            short(&instance.bundle),
        ));
    }
    let others: Vec<_> = report
        .processes
        .iter()
        .filter(|process| process.kind != "service")
        .collect();
    if !others.is_empty() {
        out.push_str(&format!(
            "{}\n",
            styles.paint("Processes", OutputTone::Heading)
        ));
    }
    for process in others {
        let pid = process
            .pid
            .map(|pid| format!(" · pid {pid}"))
            .unwrap_or_default();
        out.push_str(&format!(
            "  {} {} on {} · {}{pid} · bundle {}\n",
            styles.paint(&process.id, OutputTone::Key),
            process.kind,
            process.host,
            process.state,
            short(&process.bundle),
        ));
    }
    out
}

/// `extensions status --session`: what a session server keeps for itself.
pub(super) fn format_extension_deployments_text(
    data: Option<&serde_json::Value>,
    styles: OutputStyles,
) -> String {
    let report: control::ExtensionDeploymentReport = data
        .cloned()
        .and_then(|data| serde_json::from_value(data).ok())
        .unwrap_or(control::ExtensionDeploymentReport {
            session: String::new(),
            deployments: Vec::new(),
        });
    if report.deployments.is_empty() {
        return format!(
            "{}\n",
            styles.paint(
                &format!("No extension deployments in session `{}`.", report.session),
                OutputTone::Muted
            )
        );
    }
    let mut out = format!(
        "{}  {}\n\n",
        styles.paint("Session", OutputTone::Muted),
        styles.paint(&report.session, OutputTone::Accent)
    );
    for deployment in &report.deployments {
        let (tone, status) = match deployment.status {
            control::ExtensionDeploymentStatus::Deployed => {
                (OutputTone::Success, "deployed".to_string())
            }
            control::ExtensionDeploymentStatus::Unavailable => (
                OutputTone::Error,
                deployment
                    .reason
                    .clone()
                    .map(|reason| format!("unavailable: {reason}"))
                    .unwrap_or_else(|| "unavailable".to_string()),
            ),
        };
        let title = deployment
            .title
            .as_deref()
            .filter(|title| *title != deployment.extension)
            .map(|title| format!(" · {title}"))
            .unwrap_or_default();
        let version = deployment
            .version
            .as_deref()
            .map(|version| format!(" · {version}"))
            .unwrap_or_default();
        out.push_str(&format!(
            "  {} {}{title}{version} · generation {} · bundle {} · {} files · {} bytes\n",
            styles.paint(&deployment.extension, OutputTone::Key),
            styles.paint(&status, tone),
            deployment.generation,
            deployment.digest.chars().take(12).collect::<String>(),
            deployment.files,
            deployment.size,
        ));
        if let Some(local) = deployment.local_copy {
            out.push_str(&format!("    local copy: {}\n", local.id()));
        }
        for service in &deployment.services {
            let pid = service
                .pid
                .map(|pid| format!(" · pid {pid}"))
                .unwrap_or_default();
            let reason = service
                .reason
                .as_ref()
                .map(|reason| format!(" · {reason}"))
                .unwrap_or_default();
            out.push_str(&format!(
                "    {}: {}{pid}{reason}\n",
                service.name,
                service.state.id()
            ));
        }
    }
    out
}

pub(super) fn format_extension_deploy_text(
    data: Option<&serde_json::Value>,
    styles: OutputStyles,
) -> String {
    let upload: Option<control::ExtensionDeploymentUpload> = data
        .cloned()
        .and_then(|data| serde_json::from_value(data).ok());
    let Some(upload) = upload else {
        return format!("{}\n", styles.paint("OK", OutputTone::Success));
    };
    if upload.complete {
        let generation = upload
            .generation
            .map(|generation| format!(" · generation {generation}"))
            .unwrap_or_default();
        format!(
            "{} {} · bundle {} · {} bytes{generation}\n",
            styles.paint(
                if upload.unchanged {
                    "Unchanged"
                } else {
                    "Deployed"
                },
                OutputTone::Success,
            ),
            styles.paint(&upload.extension, OutputTone::Accent),
            upload.digest.chars().take(12).collect::<String>(),
            upload.size,
        )
    } else {
        format!(
            "{} {} · {} of {} bytes\n",
            styles.paint("Uploading", OutputTone::Muted),
            styles.paint(&upload.extension, OutputTone::Accent),
            upload.received,
            upload.size,
        )
    }
}

/// A call's result is what the caller asked for, so it is all this prints.
fn format_invocation_result_text(data: Option<&serde_json::Value>) -> String {
    let result = data
        .and_then(|data| data.get("result"))
        .unwrap_or(&serde_json::Value::Null);
    format!(
        "{}\n",
        serde_json::to_string_pretty(result).expect("a JSON value serializes")
    )
}

fn format_invocations_text(data: Option<&serde_json::Value>, styles: OutputStyles) -> String {
    let calls: Vec<control::InvocationInfo> = data
        .cloned()
        .and_then(|data| serde_json::from_value(data).ok())
        .unwrap_or_default();
    if calls.is_empty() {
        return format!(
            "{}\n",
            styles.paint("No action calls running", OutputTone::Plain)
        );
    }
    calls
        .iter()
        .map(|call| {
            format!(
                "{}  {}  depth {}\n",
                styles.paint(&call.invocation_id, OutputTone::Key),
                styles.paint(&call.action, OutputTone::Accent),
                call.depth,
            )
        })
        .collect()
}

fn format_invocation_cancelled_text(
    data: Option<&serde_json::Value>,
    styles: OutputStyles,
) -> String {
    let action = data
        .and_then(|data| data.get("action"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("the call");
    format!(
        "{} {}\n",
        styles.paint("Cancelling", OutputTone::Success),
        styles.paint(action, OutputTone::Accent),
    )
}

fn format_actions_text(data: Option<&serde_json::Value>, styles: OutputStyles) -> String {
    let actions: Vec<control::ActionInfo> = data
        .cloned()
        .and_then(|data| serde_json::from_value(data).ok())
        .unwrap_or_default();
    if actions.is_empty() {
        return format!(
            "{}\n",
            styles.paint("No actions deployed", OutputTone::Plain)
        );
    }
    actions
        .iter()
        .map(|action| {
            format!(
                "{}  {}\n",
                styles.paint(&action.id, OutputTone::Key),
                action.title,
            )
        })
        .collect()
}

pub(super) fn format_extension_undeploy_text(
    data: Option<&serde_json::Value>,
    styles: OutputStyles,
) -> String {
    let report: Option<control::ExtensionUndeployReport> = data
        .cloned()
        .and_then(|data| serde_json::from_value(data).ok());
    match report {
        Some(report) if report.removed => format!(
            "{} {} from the session\n",
            styles.paint("Undeployed", OutputTone::Success),
            styles.paint(&report.extension, OutputTone::Accent),
        ),
        Some(report) => format!(
            "{} {} was not deployed\n",
            styles.paint("Nothing to remove:", OutputTone::Muted),
            styles.paint(&report.extension, OutputTone::Accent),
        ),
        None => format!("{}\n", styles.paint("OK", OutputTone::Success)),
    }
}

fn port_status_label(status: control::PortForwardStatus) -> (&'static str, OutputTone) {
    match status {
        control::PortForwardStatus::Ready => ("ready", OutputTone::Success),
        control::PortForwardStatus::Starting => ("starting", OutputTone::Warning),
        control::PortForwardStatus::Reconnecting => ("reconnecting", OutputTone::Warning),
        control::PortForwardStatus::AuthRequired => ("auth-required", OutputTone::Warning),
        control::PortForwardStatus::Failed => ("failed", OutputTone::Error),
    }
}

pub(super) fn format_ports_list_text(
    data: Option<&serde_json::Value>,
    styles: OutputStyles,
) -> String {
    let forwards: Vec<control::PortForwardInfo> = data
        .cloned()
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_default();
    if forwards.is_empty() {
        return format!(
            "{}\n",
            styles.paint("No active port forwards.", OutputTone::Muted)
        );
    }

    let columns = ["TARGET", "REMOTE", "LOCAL", "STATE", "ERROR"];
    let rows = forwards
        .iter()
        .map(|entry| {
            let remote = format!("{}:{}", entry.remote_host, entry.remote_port);
            let local = entry
                .local_port
                .map_or_else(|| "—".to_string(), |port| format!("127.0.0.1:{port}"));
            let (state_text, tone) = port_status_label(entry.state);
            let error = entry.error.as_deref().unwrap_or("—");
            vec![
                TableCell::new(&entry.target_label, OutputTone::Accent),
                TableCell::plain(remote),
                TableCell::plain(local),
                TableCell::new(state_text, tone),
                TableCell::plain(error),
            ]
        })
        .collect::<Vec<_>>();
    format_table(&columns, &rows, styles)
}

pub(super) fn format_port_forward_text(
    data: Option<&serde_json::Value>,
    styles: OutputStyles,
) -> String {
    let forward: Option<control::PortForwardInfo> = data
        .cloned()
        .and_then(|value| serde_json::from_value(value).ok());
    let Some(forward) = forward else {
        return format!("{}\n", styles.paint("OK", OutputTone::Success));
    };
    let (state_text, tone) = port_status_label(forward.state);
    let local = forward
        .local_port
        .map_or_else(|| "—".to_string(), |port| format!("127.0.0.1:{port}"));
    format!(
        "{}  {} · {}:{} -> {local} · {}\n",
        styles.paint("Forward", OutputTone::Muted),
        styles.paint(&forward.target_label, OutputTone::Accent),
        forward.remote_host,
        forward.remote_port,
        styles.paint(state_text, tone),
    )
}

pub(super) fn format_port_close_text(
    data: Option<&serde_json::Value>,
    styles: OutputStyles,
) -> String {
    let report: Option<control::PortForwardClosed> = data
        .cloned()
        .and_then(|value| serde_json::from_value(value).ok());
    match report {
        Some(control::PortForwardClosed {
            removed: true,
            forward: Some(forward),
        }) => format!(
            "{} {} · {}:{}\n",
            styles.paint("Closed forward", OutputTone::Success),
            styles.paint(&forward.target_label, OutputTone::Accent),
            forward.remote_host,
            forward.remote_port,
        ),
        Some(control::PortForwardClosed { removed: false, .. }) => format!(
            "{}\n",
            styles.paint("No matching port forward.", OutputTone::Muted)
        ),
        _ => format!("{}\n", styles.paint("OK", OutputTone::Success)),
    }
}

pub(super) fn format_metrics_text(
    data: Option<&serde_json::Value>,
    styles: OutputStyles,
) -> String {
    let Some(metrics) = data else {
        return format!(
            "{}\n",
            styles.paint("Metrics unavailable.", OutputTone::Warning)
        );
    };
    let inbound = metrics
        .get("client_inbound")
        .filter(|value| !value.is_null());
    let outbound = metrics
        .get("client_outbound")
        .filter(|value| !value.is_null());
    let pipe = metrics.get("piped_remote").filter(|value| !value.is_null());
    let orphan = metrics.get("orphan_output");
    let server = metrics.get("server").filter(|value| !value.is_null());
    let pty = server.and_then(|value| value.get("pty_ingress"));
    let server_out = server.and_then(|value| value.get("client_outboxes"));
    let attach_seed = server.and_then(|value| value.get("attach_seed"));
    let resurrection = server.and_then(|value| value.get("resurrection"));
    let server_age = server
        .and_then(|value| value_u64(value, "age_ms"))
        .map(|age| {
            let stale = server
                .and_then(|value| value.get("stale"))
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            format!("{age} ms · {}", if stale { "stale" } else { "fresh" })
        })
        .unwrap_or_else(|| "—".to_string());

    let mut rows = vec![
        metric_row(
            "Client in",
            inbound,
            count_detail(inbound, "queued_items", "item", "items"),
        ),
        metric_row(
            "Client out",
            outbound,
            count_detail(outbound, "queued_items", "item", "items"),
        ),
        metric_row("Remote pipe", pipe, "—".to_string()),
        metric_row(
            "Orphan output",
            orphan,
            count_detail(orphan, "keys", "key", "keys"),
        ),
        metric_row(
            "PTY ingress",
            pty,
            if server.is_some() {
                server_age
            } else {
                "—".to_string()
            },
        ),
        metric_row(
            "Server out",
            server_out,
            count_detail(server_out, "clients", "client", "clients"),
        ),
    ];
    if let Some(seed) = attach_seed {
        rows.push(vec![
            TableCell::new("Attach seed", OutputTone::Key),
            TableCell::plain(format_bytes(value_u64(seed, "queued_bytes").unwrap_or(0))),
            TableCell::plain(format_bytes(
                value_u64(seed, "peak_queued_bytes").unwrap_or(0),
            )),
            TableCell::plain(format_bytes(
                value_u64(seed, "send_window_bytes").unwrap_or(0),
            )),
            TableCell::plain(format!(
                "{} active · {} panes",
                value_u64(seed, "active_clients").unwrap_or(0),
                value_u64(seed, "panes_remaining").unwrap_or(0),
            )),
        ]);
        rows.push(vec![
            TableCell::new("Attach catch-up", OutputTone::Key),
            TableCell::plain(format_bytes(
                value_u64(seed, "live_catch_up_bytes").unwrap_or(0),
            )),
            TableCell::plain(format_bytes(
                value_u64(seed, "peak_live_catch_up_bytes").unwrap_or(0),
            )),
            TableCell::plain(format_bytes(
                value_u64(seed, "live_catch_up_limit_bytes").unwrap_or(0),
            )),
            TableCell::plain(format!(
                "{} complete · {} disconnected",
                value_u64(seed, "completed").unwrap_or(0),
                value_u64(seed, "disconnected").unwrap_or(0),
            )),
        ]);
        rows.push(vec![
            TableCell::new("Attach duration", OutputTone::Key),
            TableCell::plain(format_micros(
                value_u64(seed, "last_duration_us").unwrap_or(0),
            )),
            TableCell::plain(format_micros(
                value_u64(seed, "max_duration_us").unwrap_or(0),
            )),
            TableCell::plain("—"),
            TableCell::plain(format!(
                "{} replayed · {}",
                format_bytes(value_u64(seed, "replay_bytes_total").unwrap_or(0)),
                value_string(seed, "last_disconnect_reason").unwrap_or("no disconnects"),
            )),
        ]);
    }
    if let Some(snapshot) = resurrection {
        let attempts = value_u64(snapshot, "attempts").unwrap_or(0);
        let successes = value_u64(snapshot, "successes").unwrap_or(0);
        let failures = value_u64(snapshot, "failures").unwrap_or(0);
        rows.push(vec![
            TableCell::new("Snapshot total", OutputTone::Key),
            TableCell::plain(format_micros(
                value_u64(snapshot, "last_duration_us").unwrap_or(0),
            )),
            TableCell::plain(format_micros(
                value_u64(snapshot, "max_duration_us").unwrap_or(0),
            )),
            TableCell::plain("—"),
            TableCell::new(
                format!("{attempts} runs · {successes} ok · {failures} failed"),
                if failures == 0 {
                    OutputTone::Success
                } else {
                    OutputTone::Error
                },
            ),
        ]);
        rows.push(vec![
            TableCell::new("Snapshot block", OutputTone::Key),
            TableCell::plain(format_micros(
                value_u64(snapshot, "last_blocking_us").unwrap_or(0),
            )),
            TableCell::plain(format_micros(
                value_u64(snapshot, "max_blocking_us").unwrap_or(0),
            )),
            TableCell::plain("—"),
            TableCell::plain(format!(
                "{} exported · {} reused",
                value_u64(snapshot, "last_exported_panes").unwrap_or(0),
                value_u64(snapshot, "last_reused_panes").unwrap_or(0)
            )),
        ]);
    }
    format_table(
        &["RESOURCE", "CURRENT", "PEAK", "CAPACITY", "DETAIL"],
        &rows,
        styles,
    )
}

/// A `spans` capture's frame as one line of JSON, copied as it arrived so that fields this binary
/// does not know survive; `None` for any other render.
pub(super) fn span_frame(data: &serde_json::Value) -> Option<String> {
    if data.get("render").and_then(serde_json::Value::as_str) != Some("spans") {
        return None;
    }
    let frame = data.get("frame")?;
    Some(format!(
        "{}\n",
        serde_json::to_string(frame).unwrap_or_default()
    ))
}

pub(super) fn format_capture_text(data: Option<&serde_json::Value>) -> String {
    if let Some(frame) = data.and_then(span_frame) {
        return frame;
    }
    let text = data
        .and_then(|value| value_string(value, "text"))
        .unwrap_or("");
    if text.ends_with('\n') {
        text.to_string()
    } else {
        format!("{text}\n")
    }
}

pub(super) fn format_control_text(
    command: &control::ControlCommand,
    response: &serde_json::Value,
    styles: OutputStyles,
) -> String {
    let data = response.get("data");
    match command {
        control::ControlCommand::ListPanes => format_panes_text(data, styles),
        control::ControlCommand::ListAttachedPanes => format_attached_panes_text(data, styles),
        control::ControlCommand::Linked { .. } => {
            let Some(data) = data else {
                return String::new();
            };
            if let Some(names) = data.get("names").and_then(serde_json::Value::as_array) {
                return names
                    .iter()
                    .filter_map(serde_json::Value::as_str)
                    .map(|name| format!("{}\n", name.escape_default()))
                    .collect();
            }
            data.get("links")
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
                .map(|link| format!("{link}\n"))
                .collect()
        }
        control::ControlCommand::LayoutGet { .. } => format_layout_text(data, styles),
        control::ControlCommand::LayoutSet { .. }
        | control::ControlCommand::PaneSet { .. }
        | control::ControlCommand::PaneMove { .. }
        | control::ControlCommand::PaneSwap { .. } => format_layout_change_text(data, styles),
        control::ControlCommand::AdoptPane { .. }
        | control::ControlCommand::TransferPane { .. } => data
            .and_then(|data| {
                <control::TransferResult as serde::Deserialize>::deserialize(data).ok()
            })
            .map(|result| {
                format!(
                    "Pane {} in workspace {}\n",
                    result.pane.pane_id, result.workspace
                )
            })
            .unwrap_or_default(),
        control::ControlCommand::PaneClose { .. } => format_pane_closed_text(data, styles),
        control::ControlCommand::PaneReveal { target } => {
            let changed = data
                .and_then(|data| data.get("changed"))
                .and_then(serde_json::Value::as_bool)
                == Some(true);
            if changed {
                format!(
                    "{}\n",
                    styles.paint(&format!("Revealed pane {target}"), OutputTone::Success)
                )
            } else {
                format!(
                    "{}\n",
                    styles.paint(&format!("Pane {target} already in view"), OutputTone::Muted)
                )
            }
        }
        control::ControlCommand::AgentsList | control::ControlCommand::AgentGet { .. } => {
            format_agents_text(data, styles)
        }
        control::ControlCommand::Context => format_caller_context_text(data),
        control::ControlCommand::AgentsOverview => format_global_agents_text(data, styles),
        control::ControlCommand::AgentGo { .. } => String::new(),
        control::ControlCommand::AgentRead { .. } => format_capture_text(data),
        control::ControlCommand::AgentResponse { .. } => format_agent_response_text(data),
        control::ControlCommand::AgentResponses { .. } => format_agent_responses_text(data, styles),
        control::ControlCommand::AgentsAvailable => format_agents_available_text(data, styles),
        control::ControlCommand::AgentQuestion { .. } => format_agent_question_text(data, styles),
        control::ControlCommand::AgentAnswer { .. } => format_agent_answered_text(data, styles),
        control::ControlCommand::AgentSeen { .. } => format_agent_seen_text(data, styles),
        control::ControlCommand::AgentWait { .. } => format_agent_wait_text(data, styles),
        control::ControlCommand::AgentAsk { .. }
        | control::ControlCommand::AgentReply { .. }
        | control::ControlCommand::AgentReplyLater { .. }
        | control::ControlCommand::AgentCancel { .. } => format_agent_request_line(data, styles),
        control::ControlCommand::AgentRequest { .. } => {
            format_agent_request_with_prompt(data, styles)
        }
        control::ControlCommand::AgentAwait { .. } => format_agent_request_text(data, styles),
        control::ControlCommand::AgentRequests { .. } => data
            .and_then(serde_json::Value::as_array)
            .map(|requests| {
                requests
                    .iter()
                    .map(|request| format_agent_request_line(Some(request), styles))
                    .collect()
            })
            .unwrap_or_default(),
        control::ControlCommand::AgentPrompt { result, .. } => {
            if data.is_some_and(|data| data.get("condition").is_some()) {
                let mut text = if *result {
                    format_agent_response_text(data.and_then(|data| data.get("response")))
                } else {
                    format_agent_wait_text(data, styles)
                };
                if let Some(capture) = data
                    .and_then(|data| data.get("result"))
                    .and_then(|result| result.get("capture"))
                {
                    text.push_str(&format_capture_text(Some(capture)));
                }
                text
            } else {
                format!(
                    "{}\n",
                    styles.paint("Prompt submitted", OutputTone::Success)
                )
            }
        }
        control::ControlCommand::Metrics => format_metrics_text(data, styles),
        control::ControlCommand::ExtensionRuntimeStatus => {
            format_extension_runtime_text(data, styles)
        }
        control::ControlCommand::PortsList => format_ports_list_text(data, styles),
        control::ControlCommand::PortsForward { .. } => format_port_forward_text(data, styles),
        control::ControlCommand::PortsClose { .. } => format_port_close_text(data, styles),
        control::ControlCommand::ExtensionsStatus => {
            format_extension_deployments_text(data, styles)
        }
        control::ControlCommand::ExtensionsDeploy { .. } => {
            format_extension_deploy_text(data, styles)
        }
        control::ControlCommand::ExtensionsUndeploy { .. } => {
            format_extension_undeploy_text(data, styles)
        }
        control::ControlCommand::Invoke { .. } => format_invocation_result_text(data),
        control::ControlCommand::InvocationList => format_invocations_text(data, styles),
        control::ControlCommand::InvocationCancel { .. } => {
            format_invocation_cancelled_text(data, styles)
        }
        control::ControlCommand::ActionsList => format_actions_text(data, styles),
        control::ControlCommand::CapturePane { .. }
        | control::ControlCommand::CaptureUi { .. }
        | control::ControlCommand::SendText {
            capture: Some(_), ..
        }
        | control::ControlCommand::SendKeys {
            capture: Some(_), ..
        }
        | control::ControlCommand::SendMouse {
            capture: Some(_), ..
        } => format_capture_text(data),
        control::ControlCommand::NewPane { .. } => {
            let id = data.and_then(|value| value_u64(value, "id"));
            let ready = data
                .and_then(|value| value.get("pty_ready"))
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            match id {
                Some(id) => format!(
                    "{}  {}\n",
                    styles.paint(&format!("Pane {id}"), OutputTone::Accent),
                    styles.paint(
                        if ready { "ready" } else { "starting" },
                        if ready {
                            OutputTone::Success
                        } else {
                            OutputTone::Warning
                        }
                    )
                ),
                None => format!("{}\n", styles.paint("OK", OutputTone::Success)),
            }
        }
        control::ControlCommand::RecordStart { follow: false, .. } => {
            format_recording_started_text(data, styles)
        }
        control::ControlCommand::RecordStart { follow: true, .. } => {
            format_recording_stopped_text(data, styles)
        }
        control::ControlCommand::RecordStop { .. } => data
            .and_then(|data| data.get("stopped"))
            .and_then(serde_json::Value::as_array)
            .map(|stopped| {
                stopped
                    .iter()
                    .map(|one| format_recording_stopped_text(Some(one), styles))
                    .collect()
            })
            .unwrap_or_else(|| format_recording_stopped_text(None, styles)),
        control::ControlCommand::RecordList => format_recordings_text(data, styles),
        control::ControlCommand::RecordUiStart { .. } => format!(
            "{}  {}\n",
            styles.paint("Recording the UI", OutputTone::Accent),
            data.and_then(|data| value_string(data, "path"))
                .unwrap_or_default(),
        ),
        control::ControlCommand::RecordUiStop => format_recording_stopped_text(data, styles),
        control::ControlCommand::RecordUiMark { .. } => format!(
            "{}\n",
            styles.paint("Marked the UI recording", OutputTone::Success)
        ),
        control::ControlCommand::RecordMark { .. } => {
            let ids = data
                .and_then(|data| data.get("ids"))
                .and_then(serde_json::Value::as_array)
                .map(|ids| {
                    ids.iter()
                        .filter_map(serde_json::Value::as_u64)
                        .map(|id| id.to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            format!(
                "{} {ids}\n",
                styles.paint("Marked recording", OutputTone::Success)
            )
        }
        control::ControlCommand::ShareGrant { .. }
        | control::ControlCommand::ShareRevoke { .. }
        | control::ControlCommand::ShareList => {
            format_share_control_text(command, None, response, styles)
                .unwrap_or_else(|| format!("{}\n", styles.paint("OK", OutputTone::Success)))
        }
        _ => format!("{}\n", styles.paint("OK", OutputTone::Success)),
    }
}

pub(super) fn format_share_control_text(
    command: &control::ControlCommand,
    endpoint: Option<&crate::cli::args::ControlEndpoint>,
    response: &serde_json::Value,
    styles: OutputStyles,
) -> Option<String> {
    let (session, remote) = match endpoint {
        Some(crate::cli::args::ControlEndpoint::Session(session)) => (Some(session.as_str()), None),
        Some(crate::cli::args::ControlEndpoint::Remote { target, session }) => {
            (Some(session.as_str()), Some(target.as_str()))
        }
        _ => (None, None),
    };
    let state = response
        .get("data")
        .and_then(|value| serde_json::from_value::<control::ShareState>(value.clone()).ok());
    match command {
        control::ControlCommand::ShareGrant { user, role } => {
            let grant = state.as_ref().and_then(|state| {
                state
                    .grants
                    .iter()
                    .find(|grant| grant.user == *user || grant.uid.to_string() == *user)
            });
            let granted_user = grant.map(|g| g.user.as_str()).unwrap_or(user.as_str());
            let granted_role = grant.map(|g| g.role).unwrap_or(*role);
            let mut out = format!(
                "{}  {} ({})\n",
                styles.paint("Shared", OutputTone::Success),
                granted_user,
                granted_role.as_str(),
            );
            if let Some(session) = session {
                let attach_target = match remote {
                    Some(_) => format!("<owner>/{session}"),
                    None => format!("{}/{session}", crate::platform::user::current_user_label()),
                };
                out.push_str(&format!(
                    "{}  rozi sessions attach {attach_target}\n",
                    styles.paint("Attach:", OutputTone::Accent),
                ));
                if let Some(host) = remote {
                    out.push_str(&format!(
                        "{}  rozi --remote {host} sessions attach {attach_target}\n",
                        styles.paint("Remote:", OutputTone::Muted),
                    ));
                }
            }
            Some(out)
        }
        control::ControlCommand::ShareRevoke { user } => {
            let message = match (user, session) {
                (Some(user), Some(session)) => format!("Revoked share for {user} on {session}"),
                (Some(user), None) => format!("Revoked share for {user}"),
                (None, Some(session)) => format!("Revoked all shares on {session}"),
                (None, None) => "Revoked all shares".to_string(),
            };
            Some(format!("{}\n", styles.paint(&message, OutputTone::Success)))
        }
        control::ControlCommand::ShareList => {
            let grants = state.map(|state| state.grants).unwrap_or_default();
            if grants.is_empty() {
                let message = match session {
                    Some(session) => format!("No shares for {session}"),
                    None => "No shares".to_string(),
                };
                return Some(format!("{}\n", styles.paint(&message, OutputTone::Muted)));
            }
            let rows: Vec<Vec<TableCell>> = grants
                .into_iter()
                .map(|grant| {
                    let connected_tone = if grant.connected > 0 {
                        OutputTone::Success
                    } else {
                        OutputTone::Muted
                    };
                    vec![
                        TableCell::plain(grant.user),
                        TableCell::plain(grant.uid.to_string()),
                        TableCell::new(grant.role.as_str(), OutputTone::Accent),
                        TableCell::new(grant.connected.to_string(), connected_tone),
                    ]
                })
                .collect();
            Some(format_table(
                &["USER", "UID", "ROLE", "CONNECTED"],
                &rows,
                styles,
            ))
        }
        _ => None,
    }
}

fn format_recording_started_text(data: Option<&serde_json::Value>, styles: OutputStyles) -> String {
    let Some(data) = data else {
        return format!("{}\n", styles.paint("OK", OutputTone::Success));
    };
    format!(
        "{}  pane {}  {}\n",
        styles.paint(
            &format!("Recording {}", value_u64(data, "id").unwrap_or_default()),
            OutputTone::Accent
        ),
        value_u64(data, "pane").unwrap_or_default(),
        value_string(data, "path").unwrap_or_default(),
    )
}

fn format_recording_stopped_text(data: Option<&serde_json::Value>, styles: OutputStyles) -> String {
    let Some(data) = data else {
        return format!("{}\n", styles.paint("OK", OutputTone::Success));
    };
    let reason = value_string(data, "reason").unwrap_or("stopped");
    let dropped = value_u64(data, "dropped").unwrap_or_default();
    let mut out = format!(
        "{}  {}  {} frames  {}  {}{}\n",
        styles.paint(
            &match value_u64(data, "id") {
                Some(id) => format!("Recording {id}"),
                None => "UI recording".to_string(),
            },
            OutputTone::Accent
        ),
        styles.paint(
            reason,
            if reason == "write-failed" {
                OutputTone::Error
            } else {
                OutputTone::Success
            }
        ),
        value_u64(data, "frames").unwrap_or_default(),
        format_bytes(value_u64(data, "bytes").unwrap_or_default()),
        value_string(data, "path").unwrap_or_default(),
        if dropped > 0 {
            styles.paint(&format!("  {dropped} dropped"), OutputTone::Warning)
        } else {
            String::new()
        },
    );
    if let Some(error) = value_string(data, "error") {
        out.push_str(&format!("{}\n", styles.paint(error, OutputTone::Error)));
    }
    out
}

fn format_recordings_text(data: Option<&serde_json::Value>, styles: OutputStyles) -> String {
    let rows = data
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();
    if rows.is_empty() {
        return "No recordings found.\n".to_string();
    }
    let mut out = String::new();
    for row in rows {
        let seconds = value_u64(&row, "elapsed_ms").unwrap_or_default() / 1000;
        out.push_str(&format!(
            "{}  pane {}  {}  {} frames  {}  {}\n",
            styles.paint(
                &value_u64(&row, "id").unwrap_or_default().to_string(),
                OutputTone::Key
            ),
            value_u64(&row, "pane").unwrap_or_default(),
            styles.paint(
                &format!(
                    "{}:{:02}:{:02}",
                    seconds / 3600,
                    seconds / 60 % 60,
                    seconds % 60
                ),
                OutputTone::Muted
            ),
            value_u64(&row, "frames").unwrap_or_default(),
            format_bytes(value_u64(&row, "bytes").unwrap_or_default()),
            value_string(&row, "path").unwrap_or_default(),
        ));
    }
    out
}

fn agent_slot_text(slot: Option<&serde_json::Value>) -> String {
    slot.and_then(|slot| {
        let publisher = slot.get("publisher")?.as_str()?;
        let id = slot.get("id")?.as_str()?;
        Some(format!("{publisher}/{id}"))
    })
    .unwrap_or_else(|| "—".into())
}

fn format_agents_text(data: Option<&serde_json::Value>, styles: OutputStyles) -> String {
    let agents: Vec<&serde_json::Value> = match data {
        Some(serde_json::Value::Array(agents)) => agents.iter().collect(),
        Some(agent @ serde_json::Value::Object(_)) => vec![agent],
        _ => Vec::new(),
    };
    if agents.is_empty() {
        return "No agents found.\n".to_string();
    }
    let rows = agents
        .into_iter()
        .map(|agent| {
            let text = |field: &str| {
                agent
                    .get(field)
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("—")
                    .to_string()
            };
            vec![
                TableCell::plain(text("handle")),
                TableCell::plain(text("label")),
                TableCell::plain(agent_slot_text(
                    agent.get("ref").and_then(|reference| reference.get("slot")),
                )),
                TableCell::plain(text("task")),
                TableCell::plain(text("state")),
                TableCell::plain(text("reason")),
                TableCell::plain(
                    agent
                        .get("pane")
                        .and_then(serde_json::Value::as_u64)
                        .map_or_else(|| "—".to_string(), |value| value.to_string()),
                ),
                TableCell::plain(
                    agent
                        .get("workspace")
                        .and_then(serde_json::Value::as_u64)
                        .map_or_else(|| "—".to_string(), |value| value.to_string()),
                ),
                TableCell::plain(text("cwd")),
            ]
        })
        .collect::<Vec<_>>();
    format_table(
        &[
            "HANDLE",
            "AGENT",
            "ACTIVITY",
            "TASK",
            "STATE",
            "REASON",
            "PANE",
            "WORKSPACE",
            "CWD",
        ],
        &rows,
        styles,
    )
}

fn format_global_agents_text(data: Option<&serde_json::Value>, styles: OutputStyles) -> String {
    let agents: Vec<&serde_json::Value> = match data {
        Some(serde_json::Value::Array(agents)) => agents.iter().collect(),
        _ => Vec::new(),
    };
    if agents.is_empty() {
        return "No agents found.\n".to_string();
    }
    let rows = agents
        .into_iter()
        .map(|agent| {
            let text = |value: Option<&serde_json::Value>| {
                value
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("—")
                    .to_string()
            };
            let location = agent.get("location");
            let session = text(location.and_then(|location| location.get("session")));
            let place = match location
                .and_then(|location| location.get("host"))
                .and_then(serde_json::Value::as_str)
            {
                Some(host) => format!("{host}/{session}"),
                None => session,
            };
            // The table reads like the Agents view. A UI that sends no `unseen` already did this.
            let state = text(agent.get("state"));
            let state = match agent.get("unseen").and_then(serde_json::Value::as_bool) {
                Some(unseen) => {
                    crate::view::sidebar::agents::agent_display_status(&state, unseen).to_string()
                }
                None => state,
            };
            vec![
                TableCell::plain(text(agent.get("label"))),
                TableCell::plain(text(agent.get("task"))),
                TableCell::plain(state),
                TableCell::plain(text(agent.get("reason"))),
                TableCell::plain(agent_slot_text(location.and_then(|place| place.get("row")))),
                TableCell::plain(place),
                TableCell::plain(
                    location
                        .and_then(|location| location.get("pane"))
                        .and_then(serde_json::Value::as_u64)
                        .map_or_else(|| "—".to_string(), |value| value.to_string()),
                ),
            ]
        })
        .collect::<Vec<_>>();
    format_table(
        &[
            "AGENT", "TASK", "STATE", "REASON", "ACTIVITY", "SESSION", "PANE",
        ],
        &rows,
        styles,
    )
}

fn format_caller_context_text(data: Option<&serde_json::Value>) -> String {
    let Some(context) =
        data.and_then(|data| serde_json::from_value::<control::CallerContext>(data.clone()).ok())
    else {
        return String::new();
    };
    let mut text = format!("{}\n", context.status);
    if let Some(session) = &context.session {
        text.push_str(&format!(
            "Session: {} ({})\n",
            session.name,
            session.instance.as_str()
        ));
    }
    if let Some(pane) = context.pane {
        text.push_str(&format!(
            "Pane: {} (generation {})\n",
            pane.pane_id, pane.generation
        ));
    }
    if let Some(agent) = context.agent {
        text.push_str(&format!(
            "Agent: {} ({})\n",
            agent.identity.id,
            agent.state.as_str()
        ));
    }
    text.push_str(if context.ui.available {
        "UI: available\n"
    } else {
        "UI: unavailable\n"
    });
    let engines: Vec<String> = [
        (
            "session",
            context
                .session
                .as_ref()
                .and_then(|s| s.terminal_engine.as_deref()),
        ),
        ("UI", context.ui.terminal_engine.as_deref()),
    ]
    .into_iter()
    .filter_map(|(holder, engine)| Some(format!("{} ({holder})", engine?)))
    .collect();
    if !engines.is_empty() {
        text.push_str(&format!("Terminal engine: {}\n", engines.join(", ")));
    }
    text
}

fn format_agent_wait_text(data: Option<&serde_json::Value>, styles: OutputStyles) -> String {
    let state = data
        .and_then(|data| data.get("agent"))
        .and_then(|agent| agent.get("state"))
        .and_then(serde_json::Value::as_str)
        .or_else(|| {
            data.and_then(|data| data.get("condition"))
                .and_then(serde_json::Value::as_str)
        })
        .unwrap_or("ready");
    let mut text = format!("{}\n", styles.paint(state, OutputTone::Success));
    if let Some(reason) = data
        .and_then(|data| data.get("agent"))
        .and_then(|agent| agent.get("reason"))
        .and_then(serde_json::Value::as_str)
    {
        text.push_str(reason);
        text.push('\n');
    }
    text
}

/// One request on one line: its id, state, the panes it goes between, and why it is where it is.
fn format_agent_request_line(data: Option<&serde_json::Value>, styles: OutputStyles) -> String {
    let Some(data) = data else {
        return String::new();
    };
    let pane = |key: &str| {
        data.get(key)
            .and_then(|agent| agent.get("pane"))
            .and_then(|pane| value_u64(pane, "pane_id"))
            .map(|id| format!("pane {id}"))
    };
    // An asker outside the session has no pane here; it may have said who it is, and where it
    // can be reached from this machine.
    let asker = pane("from").unwrap_or_else(|| {
        let label = value_string(data, "from_label")
            .map_or_else(|| "-".to_string(), |label| format!("{label}, outside"));
        let reachable = data.get("from_address").and_then(|address| {
            let handle = value_string(address, "handle")?;
            let session = value_string(address, "session")?;
            match value_string(address, "peer") {
                Some(peer) => Some(format!(
                    ", reachable as {handle} in session {session} on peer {peer}"
                )),
                None => Some(format!(", reachable as {handle} in session {session}")),
            }
        });
        label + reachable.as_deref().unwrap_or_default()
    });
    let state = value_string(data, "state").unwrap_or("unknown");
    let tone = match state {
        "answered" => OutputTone::Success,
        "failed" => OutputTone::Error,
        "queued" | "active" => OutputTone::Warning,
        _ => OutputTone::Muted,
    };
    let mut line = format!(
        "{}  {}  {} -> {}",
        styles.paint(
            value_string(data, "id").unwrap_or_default(),
            OutputTone::Accent
        ),
        styles.paint(state, tone),
        asker,
        pane("to").unwrap_or_else(|| "-".to_string()),
    );
    if let Some(reason) = value_string(data, "reason") {
        line.push_str("  ");
        line.push_str(&styles.paint(reason, OutputTone::Muted));
    }
    if answered_without_reply(Some(data)) {
        let word = not_a_reply_word(answer_source(data).unwrap_or_default());
        line.push_str("  ");
        line.push_str(&styles.paint(word, OutputTone::Warning));
    }
    line.push('\n');
    line
}

/// A request's answer when it has one, and its summary line otherwise.
fn format_agent_request_text(data: Option<&serde_json::Value>, styles: OutputStyles) -> String {
    match data
        .and_then(|data| data.get("response"))
        .and_then(|response| value_string(response, "text"))
    {
        Some(text) => format!("{text}\n"),
        None => format_agent_request_line(data, styles),
    }
}

/// One request: its answer when it has one, or else its state and the text it asks.
fn format_agent_request_with_prompt(
    data: Option<&serde_json::Value>,
    styles: OutputStyles,
) -> String {
    let mut text = format_agent_request_text(data, styles);
    let has_answer = data
        .and_then(|data| data.get("response"))
        .is_some_and(|response| value_string(response, "text").is_some());
    if let Some(prompt) = data
        .and_then(|data| value_string(data, "prompt"))
        .filter(|_| !has_answer)
    {
        text.push('\n');
        text.push_str(prompt);
        text.push('\n');
    }
    text
}

pub(super) fn style_first_line(text: String, tone: OutputTone, styles: OutputStyles) -> String {
    let Some((first, rest)) = text.split_once('\n') else {
        return styles.paint(&text, tone);
    };
    format!("{}\n{rest}", styles.paint(first, tone))
}

/// Only an explicit reply satisfies `--require-reply`, even when the await itself succeeded.
pub(crate) fn has_agent_reply(request: Option<&serde_json::Value>) -> bool {
    request.and_then(answer_source) == Some("agent-cli")
}

/// Only fallback answers get a warning. A failed or cancelled request has no answer.
fn answered_without_reply(request: Option<&serde_json::Value>) -> bool {
    request
        .and_then(answer_source)
        .is_some_and(|source| source != "agent-cli")
}

/// Where an answered request's text came from: `response.source` in a full request, or the
/// `response_source` a listed one carries.
fn answer_source(request: &serde_json::Value) -> Option<&str> {
    if value_string(request, "state") != Some("answered") {
        return None;
    }
    request
        .get("response")
        .and_then(|response| value_string(response, "source"))
        .or_else(|| value_string(request, "response_source"))
}

/// What an answer that is not a reply is, in a word: the agent's last message, or its screen.
fn not_a_reply_word(source: &str) -> &'static str {
    match source {
        "terminal" | "alternate-screen-history" => "from terminal",
        _ => "last message",
    }
}

/// What a text-mode reader of an answered request cannot see in its text: that it is not the
/// agent's reply, or not all of it. Printed on stderr, so the answer on stdout stays the answer.
pub(crate) fn answer_provenance_note(request: Option<&serde_json::Value>) -> Option<String> {
    let request = request?;
    let response = request.get("response")?;
    let mut notes = Vec::new();
    if answered_without_reply(Some(request)) {
        let pane = request
            .get("to")
            .and_then(|agent| agent.get("pane"))
            .and_then(|pane| value_u64(pane, "pane_id"))
            .map_or_else(|| "the agent".to_string(), |id| format!("pane {id}"));
        let source = value_string(response, "source").unwrap_or("unknown");
        let what = match not_a_reply_word(source) {
            "from terminal" => format!("this was read from {pane}'s terminal"),
            _ => format!("this is {pane}'s last message, which may not be addressed to you"),
        };
        notes.push(format!(
            "not a reply: the agent's turn ended without `agents reply`, so {what} (source: {source})"
        ));
    }
    if response
        .get("truncated")
        .and_then(serde_json::Value::as_bool)
        == Some(true)
    {
        notes.push("the answer was cut to its size limit".into());
    } else if response
        .get("complete")
        .and_then(serde_json::Value::as_bool)
        == Some(false)
    {
        notes.push("the answer may be incomplete".into());
    }
    (!notes.is_empty()).then(|| format!("note: {}", notes.join("; ")))
}

fn format_agent_response_text(data: Option<&serde_json::Value>) -> String {
    match data
        .and_then(|data| data.get("text"))
        .and_then(serde_json::Value::as_str)
    {
        Some(text) => format!("{text}\n"),
        None => "agent response unavailable; use --capture text to read the terminal\n".into(),
    }
}

fn format_agent_responses_text(data: Option<&serde_json::Value>, styles: OutputStyles) -> String {
    let responses = data
        .and_then(|data| <control::AgentResponseList as serde::Deserialize>::deserialize(data).ok())
        .map_or_else(Vec::new, |list| list.responses);
    if responses.is_empty() {
        return format_agent_response_text(None);
    }
    let rule = format!("\n{}\n\n", styles.paint("---", OutputTone::Muted));
    let texts: Vec<String> = responses
        .iter()
        .map(|response| format!("{}\n", response.content.text))
        .collect();
    texts.join(&rule)
}

fn format_agents_available_text(data: Option<&serde_json::Value>, styles: OutputStyles) -> String {
    let agents = data
        .and_then(|data| {
            <control::LaunchableAgentList as serde::Deserialize>::deserialize(data).ok()
        })
        .unwrap_or_default()
        .agents;
    if agents.is_empty() {
        return "no agents are installed on this host\n".into();
    }
    let width = agents
        .iter()
        .map(|agent| unicode_width::UnicodeWidthStr::width(agent.id.as_str()))
        .max()
        .unwrap_or_default();
    agents
        .iter()
        .map(|agent| {
            let runs = agent
                .command
                .clone()
                .or_else(|| {
                    let argv = agent.argv.clone()?;
                    let launch = crate::pane::launch::PaneLaunch::direct(argv).ok()?;
                    Some(launch.display())
                })
                .unwrap_or_default();
            let pad = width - unicode_width::UnicodeWidthStr::width(agent.id.as_str());
            format!(
                "{}{:pad$}  {}  {}\n",
                agent.id,
                "",
                agent.label,
                styles.paint(&runs, OutputTone::Muted)
            )
        })
        .collect()
}

fn format_agent_question_text(data: Option<&serde_json::Value>, styles: OutputStyles) -> String {
    let question = data.and_then(|data| {
        <Option<control::AgentQuestion> as serde::Deserialize>::deserialize(data).ok()?
    });
    let Some(question) = question else {
        return "no question to read on the agent's screen; use `agents read` to see it\n".into();
    };
    let mut text = String::new();
    if !question.complete {
        let note =
            "The start of this question may be missing; use `agents read` to see the screen.";
        text.push_str(&format!("{}\n", styles.paint(note, OutputTone::Warning)));
    }
    text.push_str(&format!("{}\n\n", question.text));
    for option in &question.options {
        text.push_str(&format!("{}. {}\n", option.number, option.label));
        if let Some(detail) = &option.detail {
            text.push_str(&format!("   {}\n", styles.paint(detail, OutputTone::Muted)));
        }
    }
    text.push_str(&format!(
        "\n{}\n",
        styles.paint(&format!("question {}", question.id), OutputTone::Muted)
    ));
    text
}

fn format_agent_answered_text(data: Option<&serde_json::Value>, styles: OutputStyles) -> String {
    let answered = data
        .and_then(|data| <control::AgentAnswered as serde::Deserialize>::deserialize(data).ok());
    match answered {
        Some(answered) if answered.closed => format!(
            "{}\n",
            styles.paint(
                &format!("Answered: {}", answered.label),
                OutputTone::Success
            )
        ),
        _ => format!(
            "{}\n",
            styles.paint(
                "Sent, but the agent still shows the question",
                OutputTone::Warning
            )
        ),
    }
}

fn format_agent_seen_text(data: Option<&serde_json::Value>, styles: OutputStyles) -> String {
    let seen = data
        .and_then(|data| <control::AgentSeenResult as serde::Deserialize>::deserialize(data).ok());
    match seen {
        Some(seen) => format!(
            "{}\n",
            styles.paint(
                &format!("Marked seen ({}/{})", seen.seen, seen.noticed),
                OutputTone::Success
            )
        ),
        None => format!("{}\n", styles.paint("Marked seen", OutputTone::Success)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_explicit_answer_satisfies_require_reply() {
        for state in ["cancelled", "failed", "delivered"] {
            let request = serde_json::json!({"state": state});
            assert!(!has_agent_reply(Some(&request)));
            assert!(!answered_without_reply(Some(&request)));
        }
        for source in ["agent-cli", "terminal", "native-hook"] {
            let request = serde_json::json!({"state": "answered", "response": {"source": source}});
            assert_eq!(has_agent_reply(Some(&request)), source == "agent-cli");
        }
    }

    #[test]
    fn only_an_answer_that_is_not_the_agents_whole_reply_gets_a_note() {
        let request = |source: &str, complete: bool, truncated: bool| {
            serde_json::json!({
                "state": "answered",
                "to": {"pane": {"pane_id": 34}},
                "response": {"text": "hi", "source": source, "complete": complete, "truncated": truncated},
            })
        };
        assert_eq!(
            answer_provenance_note(Some(&request("agent-cli", true, false))),
            None
        );
        assert_eq!(
            answer_provenance_note(Some(&request("terminal", false, false))).as_deref(),
            Some(
                "note: not a reply: the agent's turn ended without `agents reply`, so this was read from pane 34's terminal (source: terminal); the answer may be incomplete"
            )
        );
        assert_eq!(
            answer_provenance_note(Some(&request("native-hook", true, false))).as_deref(),
            Some(
                "note: not a reply: the agent's turn ended without `agents reply`, so this is pane 34's last message, which may not be addressed to you (source: native-hook)"
            )
        );
        assert_eq!(
            answer_provenance_note(Some(&request("agent-cli", true, true))).as_deref(),
            Some("note: the answer was cut to its size limit")
        );
        assert_eq!(answer_provenance_note(Some(&serde_json::json!({}))), None);
    }

    #[test]
    fn a_deploy_that_changed_nothing_says_so() {
        let upload = |unchanged: bool| {
            serde_json::to_value(control::ExtensionDeploymentUpload {
                extension: "demo".into(),
                digest: "abcdef".into(),
                received: 1,
                size: 1,
                complete: true,
                generation: Some(1),
                unchanged,
            })
            .unwrap()
        };
        let text = |unchanged| {
            format_extension_deploy_text(Some(&upload(unchanged)), OutputStyles::plain())
        };
        assert!(text(false).starts_with("Deployed demo"), "{}", text(false));
        assert!(text(true).starts_with("Unchanged demo"), "{}", text(true));
    }

    #[test]
    fn layout_change_text_says_what_happened_and_shows_the_workspace() {
        let change = serde_json::json!({"ok": true, "data": {
            "changed": true, "revision": 8, "committed": false,
            "workspace": {"index": 2, "name": null, "layout": "grid", "synchronized": false,
                "panes": [{"id": 4, "order": 0, "floating": false, "fullscreen": false,
                           "rect": {"x": 0, "y": 0, "width": 80, "height": 24}}]}
        }});
        let text = format_control_text(
            &control::ControlCommand::LayoutSet {
                workspace: 2,
                layout: Some(control::ControlLayoutKind::Grid),
                master_ratio: None,
                tidy: false,
                if_revision: None,
            },
            &change,
            OutputStyles::plain(),
        );
        assert!(text.starts_with("Changed  revision  8  not yet confirmed by the server\n"));
        assert!(text.contains("2   grid    4     0      tiled  0,0 80×24"));
        assert!(!text.contains("VIEW"), "no view column without view rects");

        let unchanged = serde_json::json!({"ok": true, "data": {
            "changed": false, "revision": 8, "committed": true,
            "workspace": {"index": 2, "name": null, "layout": "grid", "synchronized": false,
                "panes": []}
        }});
        let text = format_control_text(
            &control::ControlCommand::LayoutSet {
                workspace: 2,
                layout: Some(control::ControlLayoutKind::Grid),
                master_ratio: None,
                tidy: false,
                if_revision: None,
            },
            &unchanged,
            OutputStyles::plain(),
        );
        assert!(text.starts_with("No change  revision  8\n"));
    }

    #[test]
    fn layout_text_lists_placed_panes_and_the_client_view_only_when_a_ui_answered() {
        let rect = |x: i32, y: i32, width: u32, height: u32| serde_json::json!({"x": x, "y": y, "width": width, "height": height});
        let workspaces = serde_json::json!([
            {"index": 1, "name": null, "layout": "dwindle", "synchronized": false, "panes": [
                {"id": 7, "order": 0, "floating": false, "fullscreen": false,
                 "rect": rect(0, 0, 48, 24), "view_rect": rect(0, 1, 47, 23)},
                {"id": 9, "order": null, "floating": true, "fullscreen": true,
                 "rect": rect(20, 6, 40, 12), "view_rect": rect(0, 0, 80, 25)}
            ]},
            {"index": 2, "name": null, "layout": "grid", "synchronized": false, "panes": []}
        ]);
        let ui = serde_json::json!({"ok": true, "data": {
            "session": "dev", "revision": 12, "canvas": {"cols": 80, "rows": 24},
            "workspaces": workspaces,
            "client": {"active_workspace": 1, "focused_pane": 7, "controller": true,
                       "committed": false, "viewport": {"cols": 80, "rows": 25}}
        }});
        let text = format_control_text(
            &control::ControlCommand::LayoutGet { workspace: None },
            &ui,
            OutputStyles::plain(),
        );
        assert!(text.starts_with("Session  dev  revision  12  canvas  80×24\n"));
        assert!(text.contains("workspace 1  focus 7  controller  uncommitted changes"));
        assert!(text.contains("VIEW"));
        assert!(text.contains("7     0      tiled                 0,0 48×24   0,1 47×23"));
        assert!(text.contains("floating, fullscreen"));
        assert!(
            !text.contains("grid"),
            "empty workspaces stay out of the table"
        );

        let session = serde_json::json!({"ok": true, "data": {
            "session": "dev", "revision": null, "canvas": null,
            "workspaces": [], "unplaced_panes": [2, 5]
        }});
        let text = format_control_text(
            &control::ControlCommand::LayoutGet { workspace: None },
            &session,
            OutputStyles::plain(),
        );
        assert!(text.contains("no layout yet"));
        assert!(text.contains("Unplaced  2, 5"));
        assert!(text.contains("No panes placed."));
        assert!(!text.contains("Client"));
    }

    #[test]
    fn control_reports_have_human_tables_text_and_acknowledgements() {
        let panes = serde_json::json!({
            "ok": true,
            "data": [
                {
                    "session": "dev",
                    "id": 3,
                    "title": "tests",
                    "workspace": 2,
                    "command": "cargo test",
                    "argv": null,
                    "foreground_program": "cargo",
                    "foreground_arguments": ["test"],
                    "cwd": "/repo",
                    "status": "80×24",
                    "reported_status": "working",
                    "status_reason": "suite",
                    "agent": "cursor",
                    "agent_state": "idle"
                },
                // A session pane the layout does not place, and a client's own scratchpad pane.
                {"session": "dev", "id": 4, "title": "done", "workspace": 0, "status": "exited (1)",
                 "reference": {"pane_id": 4, "generation": 1, "session_instance": "abc"}},
                {"session": "dev", "id": 1, "title": "scratch", "workspace": 0,
                 "status": "80×24", "reference": null}
            ]
        });
        assert_eq!(
            format_control_text(
                &control::ControlCommand::ListPanes,
                &panes,
                OutputStyles::plain()
            ),
            "Session  dev\n\n\
             ID  WORKSPACE  TITLE    STATE    AGENT   SIZE        COMMAND\n\
             3   2          tests    working  cursor  80×24       cargo\n\
             4   —          done     —        —       exited (1)  —\n\
             1   scratch    scratch  —        —       80×24       —\n"
        );

        let attached = serde_json::json!({
            "ok": true,
            "data": [
                {"session": "lab", "id": 1, "on_screen": false, "workspace": 1, "title": "one",
                 "status": "80×24", "agent": "claude", "agent_state": "idle",
                 "foreground_program": "claude"},
                {"session": "lab2", "id": 1, "on_screen": true, "workspace": 1, "title": "two",
                 "status": "80×24"}
            ]
        });
        assert_eq!(
            format_control_text(
                &control::ControlCommand::ListAttachedPanes,
                &attached,
                OutputStyles::plain()
            ),
            "SESSION  ON SCREEN  ID  WORKSPACE  TITLE  STATE  AGENT   SIZE   COMMAND\n\
             lab      no         1   1          one    idle   claude  80×24  claude\n\
             lab2     yes        1   1          two    —      —       80×24  —\n"
        );

        let capture = serde_json::json!({
            "ok": true,
            "data": {"id": 3, "text": "one\ntwo", "title": "tests"}
        });
        assert_eq!(
            format_control_text(
                &control::ControlCommand::CapturePane {
                    target: Some(3),
                    scrollback: None,
                    render: control::CaptureRender::Text,
                    scale: None,
                    wait: None,
                    image_pixels: false,
                },
                &capture,
                OutputStyles::plain()
            ),
            "one\ntwo\n"
        );

        let ack = serde_json::json!({"ok": true});
        assert_eq!(
            format_control_text(
                &control::ControlCommand::Focus { target: 3 },
                &ack,
                OutputStyles::plain()
            ),
            "OK\n"
        );
    }

    #[test]
    fn runtime_metrics_report_summarizes_resources_without_dumping_json() {
        let response = serde_json::json!({
            "ok": true,
            "data": {
                "sampled_at_unix_ms": 1000,
                "client_inbound": {
                    "current_bytes": 0,
                    "high_water_bytes": 4096,
                    "capacity_bytes": 8388608,
                    "queued_items": 0
                },
                "client_outbound": null,
                "piped_remote": null,
                "orphan_output": {
                    "current_bytes": 12,
                    "high_water_bytes": 2048,
                    "capacity_bytes": 4194304,
                    "keys": 1,
                    "capacity_keys": 4096
                },
                "server": null
            }
        });
        let rendered = format_control_text(
            &control::ControlCommand::Metrics,
            &response,
            OutputStyles::plain(),
        );
        assert!(rendered.starts_with("RESOURCE"));
        assert!(rendered.contains("Client in"));
        assert!(rendered.contains("4.0 KiB"));
        assert!(rendered.contains("Orphan output"));
        assert!(rendered.contains("1 key"));
        assert!(!rendered.contains("sampled_at_unix_ms"));
        assert!(rendered.lines().all(|line| !line.ends_with(' ')));
    }

    #[test]
    fn metrics_text_reports_attach_windows_and_disconnect_reason() {
        let metrics = serde_json::json!({
            "orphan_output": null,
            "server": {
                "age_ms": 2,
                "stale": false,
                "attach_seed": {
                    "active_clients": 1,
                    "queued_bytes": 1048576,
                    "peak_queued_bytes": 4194304,
                    "send_window_bytes": 4194304,
                    "live_catch_up_bytes": 2048,
                    "peak_live_catch_up_bytes": 4096,
                    "live_catch_up_limit_bytes": 8388608,
                    "panes_remaining": 3,
                    "replay_bytes_total": 10485760,
                    "completed": 4,
                    "disconnected": 1,
                    "last_duration_us": 1250,
                    "max_duration_us": 2500,
                    "last_disconnect_reason": "attach-catch-up-overflow"
                }
            }
        });

        let rendered = format_metrics_text(Some(&metrics), OutputStyles::plain());

        assert!(rendered.contains("Attach seed"));
        assert!(rendered.contains("1 active · 3 panes"));
        assert!(rendered.contains("Attach catch-up"));
        assert!(rendered.contains("8.0 MiB"));
        assert!(rendered.contains("Attach duration"));
        assert!(rendered.contains("attach-catch-up-overflow"));
    }

    /// Theme is client-local, but a pane's output is stored once and shared by every client that
    /// shows it. A report printed inside a pane must therefore resolve through whichever theme
    /// renders it: the bytes below are fed once, then drawn under two themes with nothing
    /// rewritten in between.
    #[test]
    fn pane_output_resolves_through_each_clients_theme_without_being_rewritten() {
        use crate::state::ThemePreset;
        use tui_lipan::{Style, TerminalColorPalette, TerminalScreen, Theme};

        let report = format_table(
            &["NAME", "STATUS"],
            &[vec![
                TableCell::new("dev", OutputTone::Key),
                TableCell::new("running", OutputTone::Success),
            ]],
            OutputStyles::in_pane(),
        );
        assert!(
            !report.contains("38;2;") && !report.contains("38;5;"),
            "pane output must not carry a resolved colour: {report:?}"
        );

        let mut screen = tui_lipan::TerminalScreen::new(4, 40, 0);
        screen.process_bytes(report.replace('\n', "\r\n").as_bytes());

        let render = |screen: &mut TerminalScreen, theme: &Theme| {
            screen.set_palette(TerminalColorPalette::from_theme(
                theme,
                theme.surface.backdrop,
            ));
            let snapshot = screen.render_snapshot();
            let style = |text: &str| -> Style {
                snapshot
                    .color_lines
                    .iter()
                    .flatten()
                    .find(|span| span.content.contains(text))
                    .map(|span| span.style)
                    .unwrap_or_else(|| panic!("`{text}` was not rendered"))
            };
            let (header, key, status) = (style("NAME"), style("dev"), style("running"));
            assert_eq!(header.bold, Some(true), "headings stay bold");
            assert_eq!(key.dim, Some(true), "the key column stays faint");
            (
                header.resolved_fg(),
                key.resolved_fg(),
                status.resolved_fg(),
            )
        };

        let dark = ThemePreset::parse("tokyo-night").unwrap().theme();
        let light = ThemePreset::parse("solarized-light").unwrap().theme();
        let (dark_header, dark_key, dark_status) = render(&mut screen, &dark);
        let (light_header, light_key, light_status) = render(&mut screen, &light);

        assert_ne!(dark_header, light_header);
        assert_ne!(dark_key, light_key);
        assert_eq!(dark_status, Some(dark.status.success));
        assert_eq!(light_status, Some(light.status.success));
    }

    #[test]
    fn port_control_commands_render_human_tables_and_acknowledgements() {
        let listed = serde_json::json!({
            "ok": true,
            "data": [{
                "target": "workbox",
                "target_label": "workbox",
                "remote_host": "localhost",
                "remote_port": 5173,
                "local_port": 5173,
                "state": "ready",
            }]
        });
        let table = format_control_text(
            &control::ControlCommand::PortsList,
            &listed,
            OutputStyles::plain(),
        );
        assert!(table.contains("TARGET"));
        assert!(table.contains("workbox"));
        assert!(table.contains("127.0.0.1:5173"));
        assert!(table.contains("ready"));

        let closed = serde_json::json!({
            "ok": true,
            "data": {"removed": false}
        });
        let closed_text = format_control_text(
            &control::ControlCommand::PortsClose {
                remote: None,
                host: None,
                port: 5173,
            },
            &closed,
            OutputStyles::plain(),
        );
        assert!(closed_text.contains("No matching port forward"));
    }

    #[test]
    fn share_control_commands_render_attach_hint_revocations_and_table() {
        let granted = serde_json::json!({
            "ok": true,
            "data": {
                "endpoint": "/tmp/shared.sock",
                "grants": [{
                    "user": "bob",
                    "uid": 1001,
                    "role": "editor",
                    "connected": 1
                }]
            }
        });
        let endpoint = crate::cli::args::ControlEndpoint::Session("dev".into());
        let share_text = format_share_control_text(
            &control::ControlCommand::ShareGrant {
                user: "1001".into(),
                role: crate::session::protocol::SessionRole::Editor,
            },
            Some(&endpoint),
            &granted,
            OutputStyles::plain(),
        )
        .expect("share grant formats");
        assert!(share_text.contains("bob (editor)"), "{share_text}");
        assert!(
            share_text.contains("rozi sessions attach") && share_text.contains("/dev"),
            "{share_text}"
        );

        let revoked_text = format_share_control_text(
            &control::ControlCommand::ShareRevoke {
                user: Some("bob".into()),
            },
            Some(&endpoint),
            &serde_json::json!({"ok": true, "data": {"grants": []}}),
            OutputStyles::plain(),
        )
        .expect("share revoke formats");
        assert!(
            revoked_text.contains("Revoked share for bob on dev"),
            "{revoked_text}"
        );

        let table = format_share_control_text(
            &control::ControlCommand::ShareList,
            Some(&endpoint),
            &granted,
            OutputStyles::plain(),
        )
        .expect("share list formats");
        assert!(table.contains("USER") && table.contains("UID") && table.contains("ROLE"));
        assert!(table.contains("bob") && table.contains("1001") && table.contains("editor"));

        let empty = format_share_control_text(
            &control::ControlCommand::ShareList,
            Some(&endpoint),
            &serde_json::json!({"ok": true, "data": {"grants": []}}),
            OutputStyles::plain(),
        )
        .expect("empty share list formats");
        assert!(empty.contains("No shares for dev"), "{empty}");
    }

    #[test]
    fn global_agents_text_shows_reason_and_published_slot() {
        let payload = serde_json::json!({
            "ok": true,
            "data": [{
                "location": {
                    "host": "workbox",
                    "session": "backend",
                    "pane": 4,
                    "row": {"publisher": "0/publish:default", "id": "current"}
                },
                "label": "Claude Code",
                "task": "Fix tests",
                "state": "blocked",
                "reason": "Usage limit reached · resets 2pm",
                "blocker": {
                    "kind": "usage-limit",
                    "reset": "2pm"
                },
                "here": false
            }]
        });
        let table = format_control_text(
            &control::ControlCommand::AgentsOverview,
            &payload,
            OutputStyles::plain(),
        );
        assert!(table.contains("REASON"), "{table}");
        assert!(table.contains("0/publish:default/current"), "{table}");
        assert!(
            table.contains("Usage limit reached · resets 2pm"),
            "{table}"
        );
    }

    /// The JSON state is what the agent reported; the table reads like the Agents view, and prints
    /// the state of a UI too old to send `unseen` as it came.
    #[test]
    fn global_agents_text_reads_done_until_the_finish_was_looked_at() {
        for (state, unseen, shown) in [
            ("done", Some(false), "idle"),
            ("idle", Some(true), "done"),
            ("working", Some(false), "working"),
            ("done", None, "done"),
        ] {
            let mut agent = serde_json::json!({
                "location": {"session": "dev", "pane": 1},
                "label": "Codex",
                "state": state,
                "here": true
            });
            if let Some(unseen) = unseen {
                agent["unseen"] = unseen.into();
            }
            let table = format_control_text(
                &control::ControlCommand::AgentsOverview,
                &serde_json::json!({"ok": true, "data": [agent]}),
                OutputStyles::plain(),
            );
            let row = table.lines().last().unwrap();
            assert!(row.contains(shown), "{state} {unseen:?}: {table}");
        }
    }

    #[test]
    fn agent_request_text_shows_remote_peer_reachability() {
        let payload = serde_json::json!({
            "ok": true,
            "data": {
                "id": "rq_123456",
                "from_label": "Codex (7 · dev@laptop)",
                "from_address": {
                    "peer": "laptop",
                    "session": "dev",
                    "handle": "codex-1",
                    "agent": {
                        "pane": {
                            "session_instance": "a2b9c4d5e6f708192a3b4c5d6e7f8091",
                            "pane_id": 7,
                            "generation": 1
                        },
                        "incarnation": 1
                    }
                },
                "to": {
                    "pane": {
                        "session_instance": "11111111111111111111111111111111",
                        "pane_id": 3,
                        "generation": 1
                    },
                    "incarnation": 1
                },
                "prompt": "Check this",
                "state": "delivered",
                "created_at_unix_ms": 0
            }
        });
        let text = format_control_text(
            &control::ControlCommand::AgentRequest {
                id: "rq_123456".into(),
            },
            &payload,
            OutputStyles::plain(),
        );
        assert!(
            text.contains("reachable as codex-1 in session dev on peer laptop"),
            "{text}"
        );
    }
}
