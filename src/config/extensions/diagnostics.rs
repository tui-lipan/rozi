use serde::Serialize;

use super::{ExtensionInfo, ExtensionLaunchDiagnostic, ExtensionSettings, ExtensionStatus};

pub const EXTENSION_DIAGNOSTICS_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Serialize)]
pub struct ExtensionListDocument {
    pub schema_version: u32,
    pub extensions: Vec<ExtensionInfo>,
    /// What the running UI reports about placed processes, when one answered: where each placed
    /// contribution runs, under which generation and bundle, and why one is unavailable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime: Option<crate::control::ExtensionRuntimeReport>,
}

impl ExtensionListDocument {
    pub(crate) fn new(
        extensions: Vec<ExtensionInfo>,
        runtime: Option<crate::control::ExtensionRuntimeReport>,
    ) -> Self {
        Self {
            schema_version: EXTENSION_DIAGNOSTICS_SCHEMA_VERSION,
            extensions,
            runtime,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct ExtensionCheckDocument {
    pub schema_version: u32,
    pub extension: ExtensionInfo,
    /// Suggested fixes for likely authoring mistakes, whether or not they stop the extension
    /// loading.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hints: Vec<String>,
    /// Whether the public extension index would list this extension, and what stops it.
    pub discover: super::DiscoverReadiness,
}

impl ExtensionCheckDocument {
    pub(crate) fn new(
        extension: ExtensionInfo,
        hints: Vec<String>,
        discover: super::DiscoverReadiness,
    ) -> Self {
        Self {
            schema_version: EXTENSION_DIAGNOSTICS_SCHEMA_VERSION,
            extension,
            hints,
            discover,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReportSection {
    pub title: &'static str,
    pub rows: Vec<ReportRow>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReportRow {
    pub label: String,
    pub value: String,
    pub tone: ReportTone,
    pub kind: ReportKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReportTone {
    Plain,
    Accent,
    Success,
    Warning,
    Error,
    Muted,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ReportKind {
    Info,
    Command(String),
    Setting(String),
    Error,
}

pub(crate) fn report_sections(
    info: &ExtensionInfo,
    merged: &ExtensionSettings,
) -> Vec<ReportSection> {
    let mut sections = vec![ReportSection {
        title: "Overview",
        rows: vec![
            ReportRow {
                label: "Status".to_string(),
                value: info.status.as_str().to_string(),
                tone: status_tone(info.status),
                kind: ReportKind::Info,
            },
            optional_info_row("Version", info.version.clone()),
            optional_info_row("API", info.api.map(|api| api.to_string())),
            optional_info_row("ID", info.id.clone()),
            muted_info_row("Directory", info.path.clone()),
            muted_info_row("Manifest", info.manifest_path.clone()),
        ],
    }];
    // Optional and rarely set, so it only takes a row when the manifest declares it.
    if let Some(homepage) = info.homepage.clone() {
        sections[0].rows.insert(4, info_row("Homepage", homepage));
    }

    // Every process an extension launches gets the same injected variables, so the report says them
    // once instead of under each command and service.
    let shared_env = shared_injected_env(info);
    let env_line = |env: &std::collections::BTreeMap<String, String>| match shared_env {
        Some(_) => String::new(),
        None => format!("\nenv: {}", format_env(env)),
    };
    push_section(
        &mut sections,
        "Commands",
        info.command_details
            .iter()
            .map(|command| ReportRow {
                label: command.id.clone(),
                value: format!(
                    "launch: {}\ncwd: {}{}",
                    format_launch(&command.launch),
                    command.cwd,
                    env_line(&command.injected_env)
                ),
                tone: ReportTone::Accent,
                kind: ReportKind::Command(command.id.clone()),
            })
            .collect(),
    );
    push_section(
        &mut sections,
        "Services",
        info.service_details
            .iter()
            .map(|service| {
                let mut value = format!(
                    "launch: {}\ncwd: {}\nrestart: {}{}",
                    format_launch(&service.launch),
                    service.cwd,
                    service.restart,
                    env_line(&service.injected_env)
                );
                if !service.configured_env_keys.is_empty() {
                    value.push_str("\nmanifest env: ");
                    value.push_str(&service.configured_env_keys.join(", "));
                    value.push_str(" (values redacted)");
                }
                ReportRow {
                    label: service.id.clone(),
                    value,
                    tone: ReportTone::Accent,
                    kind: ReportKind::Info,
                }
            })
            .collect(),
    );
    push_section(
        &mut sections,
        "Agents",
        info.agents
            .iter()
            .map(|id| info_row("Agent", id.clone()))
            .collect(),
    );
    push_section(
        &mut sections,
        "Sidebar tabs",
        info.sidebar_tabs
            .iter()
            .map(|id| info_row("Tab", id.clone()))
            .collect(),
    );
    push_section(
        &mut sections,
        "Workbar segments",
        info.workbar_segments
            .iter()
            .map(|id| info_row("Segment", id.clone()))
            .collect(),
    );
    push_section(
        &mut sections,
        "Context menus",
        info.context_menus
            .iter()
            .map(|id| info_row("Menu", id.clone()))
            .collect(),
    );
    push_section(
        &mut sections,
        "Link handlers",
        info.link_handlers
            .iter()
            .map(|handler| {
                let mut links = handler.schemes.join(", ");
                if !handler.files.is_empty() {
                    links = format!("{links} ({})", handler.files.join(", "));
                }
                info_row(&links, handler.command.clone())
            })
            .collect(),
    );
    push_section(
        &mut sections,
        "Navigation targets",
        info.navigation_targets
            .iter()
            .map(|target| info_row(&target.name, target.programs.join(", ")))
            .collect(),
    );
    push_section(
        &mut sections,
        "Suggested keybindings",
        info.suggested_keybindings
            .iter()
            .map(|binding| {
                let status = match binding.detail.as_deref() {
                    Some(detail) => format!("{}: {detail}", binding.status.as_str()),
                    None => binding.status.as_str().to_string(),
                };
                ReportRow {
                    label: binding.key.clone(),
                    value: format!(
                        "action: {}\nsource: {}\nstatus: {status}",
                        binding.action, binding.extension_id
                    ),
                    tone: suggested_keybinding_tone(binding.status),
                    kind: ReportKind::Info,
                }
            })
            .collect(),
    );
    push_section(
        &mut sections,
        "Settings",
        merged
            .iter()
            .map(|(key, value)| ReportRow {
                label: key.clone(),
                value: serde_json::to_string(value).unwrap_or_else(|_| "?".to_string()),
                tone: ReportTone::Plain,
                kind: ReportKind::Setting(key.clone()),
            })
            .collect(),
    );
    if let Some(env) = shared_env {
        push_section(
            &mut sections,
            "Environment",
            env.iter()
                .map(|(key, value)| muted_info_row(key, value.clone()))
                .collect(),
        );
    }
    push_section(
        &mut sections,
        "Errors",
        info.errors
            .iter()
            .map(|error| ReportRow {
                label: if error.starts_with("Config warning:") {
                    "Warning"
                } else {
                    "Error"
                }
                .to_string(),
                value: error.clone(),
                tone: if error.starts_with("Config warning:") {
                    ReportTone::Warning
                } else {
                    ReportTone::Error
                },
                kind: ReportKind::Error,
            })
            .collect(),
    );

    sections
}

pub(crate) fn report_text(sections: &[ReportSection]) -> String {
    use std::fmt::Write as _;

    let mut output = String::new();
    for (section_index, section) in sections.iter().enumerate() {
        if section_index > 0 {
            output.push('\n');
        }
        let _ = writeln!(output, "{}", section.title);
        for row in &section.rows {
            if row.value.contains('\n') {
                let _ = writeln!(output, "  {}:", row.label);
                for line in row.value.lines() {
                    let _ = writeln!(output, "    {line}");
                }
            } else {
                let _ = writeln!(output, "  {}: {}", row.label, row.value);
            }
        }
    }
    output
}

fn push_section(sections: &mut Vec<ReportSection>, title: &'static str, rows: Vec<ReportRow>) {
    if !rows.is_empty() {
        sections.push(ReportSection { title, rows });
    }
}

fn info_row(label: &str, value: String) -> ReportRow {
    ReportRow {
        label: label.to_string(),
        value,
        tone: ReportTone::Plain,
        kind: ReportKind::Info,
    }
}

/// A row of technical detail, such as a path, that the reader seldom needs but should be able to
/// find.
fn muted_info_row(label: &str, value: String) -> ReportRow {
    ReportRow {
        tone: ReportTone::Muted,
        ..info_row(label, value)
    }
}

fn optional_info_row(label: &str, value: Option<String>) -> ReportRow {
    match value {
        Some(value) => info_row(label, value),
        None => ReportRow {
            label: label.to_string(),
            value: "—".to_string(),
            tone: ReportTone::Muted,
            kind: ReportKind::Info,
        },
    }
}

fn status_tone(status: ExtensionStatus) -> ReportTone {
    match status {
        ExtensionStatus::Loaded => ReportTone::Success,
        ExtensionStatus::Disabled => ReportTone::Muted,
        ExtensionStatus::Invalid | ExtensionStatus::Incompatible | ExtensionStatus::Duplicate => {
            ReportTone::Error
        }
    }
}

fn suggested_keybinding_tone(status: super::ExtensionSuggestedKeybindingStatus) -> ReportTone {
    match status {
        super::ExtensionSuggestedKeybindingStatus::Active => ReportTone::Success,
        super::ExtensionSuggestedKeybindingStatus::Conflict => ReportTone::Warning,
        super::ExtensionSuggestedKeybindingStatus::Declared
        | super::ExtensionSuggestedKeybindingStatus::Suppressed => ReportTone::Muted,
    }
}

fn format_launch(launch: &ExtensionLaunchDiagnostic) -> String {
    match launch {
        ExtensionLaunchDiagnostic::Direct { argv } => {
            serde_json::to_string(argv).unwrap_or_else(|_| "[]".to_string())
        }
        ExtensionLaunchDiagnostic::Shell { command } => format!("shell {command:?}"),
        ExtensionLaunchDiagnostic::Send { text } => format!("send {text:?}"),
    }
}

/// The injected variables every command and service shares, when there are any and they agree.
fn shared_injected_env(
    info: &ExtensionInfo,
) -> Option<&std::collections::BTreeMap<String, String>> {
    let mut envs = info
        .command_details
        .iter()
        .map(|command| &command.injected_env)
        .chain(
            info.service_details
                .iter()
                .map(|service| &service.injected_env),
        );
    let first = envs.next().filter(|env| !env.is_empty())?;
    envs.all(|env| env == first).then_some(first)
}

fn format_env(env: &std::collections::BTreeMap<String, String>) -> String {
    if env.is_empty() {
        return "none".to_string();
    }
    env.iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    /// The runtime report is there only when a UI answered, so a list taken without one keeps the
    /// document it always had.
    #[test]
    fn a_list_carries_the_live_runtime_report_only_when_one_was_taken() {
        let offline = serde_json::to_value(ExtensionListDocument::new(Vec::new(), None)).unwrap();
        assert!(offline.get("runtime").is_none());
        let live = serde_json::to_value(ExtensionListDocument::new(
            Vec::new(),
            Some(crate::control::ExtensionRuntimeReport::default()),
        ))
        .unwrap();
        assert_eq!(
            live["runtime"],
            serde_json::json!({"runtimes": [], "instances": [], "processes": []})
        );
    }

    use std::collections::BTreeMap;

    use super::*;
    use crate::config::{ExtensionCommandDiagnostic, ExtensionServiceDiagnostic, SettingValue};

    fn info() -> ExtensionInfo {
        ExtensionInfo {
            id: Some("tasks".to_string()),
            title: Some("Tasks".to_string()),
            description: None,
            version: Some("1.2.3".to_string()),
            api: Some(1),
            min_rozi: None,
            platforms: Vec::new(),
            homepage: None,
            screenshots: Vec::new(),
            path: "/data/extensions/tasks".to_string(),
            manifest_path: "/data/extensions/tasks/extension.toml".to_string(),
            enabled: true,
            status: ExtensionStatus::Loaded,
            commands: vec!["tasks.run".to_string()],
            link_handlers: Vec::new(),
            context_menus: Vec::new(),
            workbar_segments: Vec::new(),
            services: vec!["tasks.watch".to_string()],
            agents: vec!["tasks.worker".to_string()],
            sidebar_tabs: vec!["tasks.list".to_string()],
            navigation_targets: vec![crate::config::ExtensionNavigationTargetDiagnostic {
                name: "editor".to_string(),
                programs: vec!["example-editor".to_string()],
            }],
            suggested_keybindings: vec![crate::config::ExtensionSuggestedKeybindingDiagnostic {
                extension_id: "tasks".to_string(),
                action: "smart-focus-left".to_string(),
                key: "Ctrl+h".to_string(),
                status: crate::config::ExtensionSuggestedKeybindingStatus::Active,
                detail: None,
            }],
            settings: [(
                "runner".to_string(),
                SettingValue::String("auto".to_string()),
            )]
            .into_iter()
            .collect(),
            setting_specs: Default::default(),
            command_details: vec![ExtensionCommandDiagnostic {
                id: "tasks.run".to_string(),
                launch: ExtensionLaunchDiagnostic::Send {
                    text: "run".to_string(),
                },
                cwd: "focused-pane-input".to_string(),
                injected_env: BTreeMap::new(),
                placement: "client".to_string(),
            }],
            service_details: vec![ExtensionServiceDiagnostic {
                id: "tasks.watch".to_string(),
                launch: ExtensionLaunchDiagnostic::Shell {
                    command: "watch".to_string(),
                },
                cwd: ".".to_string(),
                restart: "on-failure".to_string(),
                injected_env: BTreeMap::new(),
                placement: "client".to_string(),
                configured_env_keys: vec!["TOKEN".to_string()],
            }],
            command_paths: BTreeMap::new(),
            service_paths: BTreeMap::new(),
            bundle: None,
            errors: vec!["one problem".to_string()],
        }
    }

    #[test]
    fn report_sections_have_the_planned_order_and_actionable_row_kinds() {
        let merged = [(
            "runner".to_string(),
            SettingValue::String("just".to_string()),
        )]
        .into_iter()
        .collect();
        let sections = report_sections(&info(), &merged);
        assert_eq!(
            sections
                .iter()
                .map(|section| section.title)
                .collect::<Vec<_>>(),
            [
                "Overview",
                "Commands",
                "Services",
                "Agents",
                "Sidebar tabs",
                "Navigation targets",
                "Suggested keybindings",
                "Settings",
                "Errors"
            ]
        );
        assert_eq!(
            sections[1].rows[0].kind,
            ReportKind::Command("tasks.run".to_string())
        );
        assert_eq!(
            sections[7].rows[0].kind,
            ReportKind::Setting("runner".to_string())
        );
        assert_eq!(sections[8].rows[0].kind, ReportKind::Error);
        assert_eq!(sections[7].rows[0].value, "\"just\"");
    }

    #[test]
    fn report_omits_empty_sections_and_plain_text_keeps_multiline_details() {
        let mut empty = info();
        empty.command_details.clear();
        empty.service_details.clear();
        empty.agents.clear();
        empty.sidebar_tabs.clear();
        empty.navigation_targets.clear();
        empty.suggested_keybindings.clear();
        empty.errors.clear();
        let sections = report_sections(&empty, &ExtensionSettings::new());
        assert_eq!(
            sections
                .iter()
                .map(|section| section.title)
                .collect::<Vec<_>>(),
            ["Overview"]
        );

        let sections = report_sections(&info(), &info().settings);
        let text = report_text(&sections);
        assert!(text.starts_with("Overview\n  Status: loaded\n"));
        assert!(text.contains(
            "Commands\n  tasks.run:\n    launch: send \"run\"\n    cwd: focused-pane-input\n"
        ));
        assert!(text.contains("manifest env: TOKEN (values redacted)"));
        assert!(text.ends_with("Errors\n  Error: one problem\n"));
    }

    #[test]
    fn homepage_takes_a_row_only_when_declared() {
        let overview = |info: &ExtensionInfo| {
            report_sections(info, &info.settings)[0]
                .rows
                .iter()
                .map(|row| (row.label.clone(), row.value.clone()))
                .collect::<Vec<_>>()
        };
        assert!(
            !overview(&info())
                .iter()
                .any(|(label, _)| label == "Homepage")
        );
        let mut with_homepage = info();
        with_homepage.homepage = Some("https://example.org/tasks".to_string());
        assert_eq!(
            overview(&with_homepage)[4],
            (
                "Homepage".to_string(),
                "https://example.org/tasks".to_string()
            ),
            "after the identifying rows, before the paths"
        );
    }
}
