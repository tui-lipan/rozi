use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::str::FromStr;

use crate::config::{
    NamedCommand, ServiceConfig, ServiceLaunch, ServiceRestart, SidebarTab, SidebarTabId,
    UserCommandAction,
};

use super::super::commands::valid_command_segment;
use super::manifest::{
    ExtensionCommandFile, ExtensionNavigationTargetFile, ExtensionServiceFile,
    ExtensionSidebarTabFile, ExtensionSuggestedKeybindingFile,
};
use super::paths::{normalize_direct_argv, resolve_declared_path};
use super::placement::{
    LaunchTemplate, PlacedCommand, PlacedContributions, PlacedService, PlacedTab, Placement,
    SessionScope, check_host_program, host_relative_cwd,
};
use super::{
    ExtensionInfo, ExtensionNavigationTargetDiagnostic, ExtensionSuggestedKeybindingDiagnostic,
    ExtensionSuggestedKeybindingStatus, RESERVED_EXTENSION_ENV, RESERVED_EXTENSION_IDS,
    SuggestedKeybindingContribution, clean_optional,
};

/// Rows or submenus one extension may add to the right-click menus.
const MAX_CONTEXT_MENUS: usize = 4;

pub(super) fn validate_requested_extension_id(id: &str) -> Result<(), String> {
    if id.trim() != id {
        return Err("extension id may not have leading or trailing whitespace".to_string());
    }
    let mut errors = Vec::new();
    validate_extension_id(Some(id), &mut errors);
    match errors.into_iter().next() {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

pub(super) fn validate_extension_id(id: Option<&str>, errors: &mut Vec<String>) -> bool {
    let Some(id) = id.filter(|id| !id.is_empty()) else {
        errors.push("missing required field `extension.id`".to_string());
        return false;
    };
    if !valid_command_segment(id) {
        errors.push("extension id must match [a-z0-9_-]+".to_string());
        return false;
    }
    if RESERVED_EXTENSION_IDS.contains(&id) {
        errors.push(format!("extension id `{id}` is reserved by rozi"));
        return false;
    }
    true
}

/// Whether an id has the `<extension>.<local>` shape every extension contribution is namespaced
/// with. Also the test for "this id belongs to some extension, loaded or not", which is what lets a
/// sidebar panel keep a placement for a tab whose extension is not here right now.
pub(crate) fn is_extension_scoped_id(id: &str) -> bool {
    let mut segments = id.split('.');
    let (Some(extension), Some(command), None) =
        (segments.next(), segments.next(), segments.next())
    else {
        return false;
    };
    valid_command_segment(extension)
        && !RESERVED_EXTENSION_IDS.contains(&extension)
        && valid_command_segment(command)
}

pub(super) fn validate_navigation_target(
    raw: ExtensionNavigationTargetFile,
    extension_id: &str,
    seen: &mut HashSet<String>,
    info: &mut ExtensionInfo,
    targets: &mut Vec<crate::config::NavigationTargetContribution>,
) {
    let Some(name) = raw
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
    else {
        info.errors
            .push("navigation target missing required field `name`".to_string());
        return;
    };
    if !valid_command_segment(&name) {
        info.errors.push(format!(
            "navigation target name `{name}` must match [a-z0-9_-]+"
        ));
        return;
    }
    if !seen.insert(name.clone()) {
        info.errors.push(format!(
            "duplicate navigation target `{extension_id}.{name}`"
        ));
        return;
    }

    let target_id = format!("{extension_id}.{name}");
    let programs = validated_navigation_programs(raw.programs, &target_id, &mut info.errors);
    if programs.is_empty() {
        info.errors.push(format!(
            "navigation target `{target_id}` requires at least one program"
        ));
        return;
    }

    info.navigation_targets
        .push(ExtensionNavigationTargetDiagnostic {
            name: name.clone(),
            programs: programs.clone(),
        });
    targets.push(crate::config::NavigationTargetContribution {
        name,
        programs,
        extension_id: extension_id.to_string(),
    });
}

fn validated_navigation_programs(
    raw: Option<Vec<String>>,
    target_id: &str,
    errors: &mut Vec<String>,
) -> Vec<String> {
    let mut programs = Vec::new();
    let mut seen = HashSet::new();
    for program in raw.unwrap_or_default() {
        if let Some(program) = validated_navigation_program(program, target_id, errors)
            && seen.insert(program.to_ascii_lowercase())
        {
            programs.push(program);
        }
    }
    programs
}

fn validated_navigation_program(
    program: String,
    target_id: &str,
    errors: &mut Vec<String>,
) -> Option<String> {
    let program = program.trim();
    if program.is_empty() {
        errors.push(format!(
            "navigation target `{target_id}` contains an empty program"
        ));
        return None;
    }
    if !is_executable_basename(program) {
        errors.push(format!(
            "navigation target `{target_id}` program `{program}` must be an executable basename"
        ));
        return None;
    }
    Some(program.to_string())
}

fn is_executable_basename(program: &str) -> bool {
    program
        .chars()
        .all(|character| !character.is_control() && !matches!(character, '/' | '\\'))
}

pub(super) fn validate_suggested_keybinding(
    raw: ExtensionSuggestedKeybindingFile,
    extension_id: &str,
    seen: &mut HashSet<(String, String)>,
    info: &mut ExtensionInfo,
    bindings: &mut Vec<SuggestedKeybindingContribution>,
) {
    let Some(action) = clean_optional(raw.action) else {
        info.errors
            .push("suggested keybinding missing required field `action`".to_string());
        return;
    };
    if !crate::commands::is_extension_bindable_action(&action) {
        info.errors.push(format!(
            "suggested keybinding action `{action}` is not extension-bindable (allowed: {})",
            crate::commands::extension_bindable_action_ids().join(", ")
        ));
        return;
    }
    let Some(key) = clean_optional(raw.key) else {
        info.errors
            .push("suggested keybinding missing required field `key`".to_string());
        return;
    };
    let binding = match tui_lipan::input::KeyBinding::from_str(&key) {
        Ok(binding) => binding,
        Err(_) => {
            info.errors.push(format!(
                "suggested keybinding `{action}` has an unparsable key `{key}`"
            ));
            return;
        }
    };
    let canonical = binding.canonical_lowercase();
    if !seen.insert((action.clone(), canonical)) {
        return;
    }
    let display_key = binding.label();
    info.suggested_keybindings
        .push(ExtensionSuggestedKeybindingDiagnostic {
            extension_id: extension_id.to_string(),
            action: action.clone(),
            key: display_key.clone(),
            status: ExtensionSuggestedKeybindingStatus::Declared,
            detail: None,
        });
    bindings.push(SuggestedKeybindingContribution {
        extension_id: extension_id.to_string(),
        action,
        key: display_key,
        binding,
    });
}

#[allow(clippy::too_many_arguments)]
pub(super) fn validate_command(
    raw: ExtensionCommandFile,
    extension_id: &str,
    category: &str,
    directory: &Path,
    env: &[(String, String)],
    seen: &mut HashSet<String>,
    info: &mut ExtensionInfo,
    commands: &mut Vec<NamedCommand>,
    placed: &mut PlacedContributions,
) {
    let Some(local_id) = raw
        .id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
    else {
        info.errors
            .push("command missing required field `id`".to_string());
        return;
    };
    if !valid_command_segment(&local_id) {
        info.errors
            .push(format!("command id `{local_id}` must match [a-z0-9_-]+"));
        return;
    }
    let id = format!("{extension_id}.{local_id}");
    if !seen.insert(local_id) {
        info.errors.push(format!("duplicate command id `{id}`"));
        return;
    }
    info.commands.push(id.clone());
    let placement = match Placement::parse(raw.placement.as_deref(), false) {
        Ok(placement) => placement,
        Err(error) => {
            info.errors
                .push(format!("extension command `{id}`: {error}"));
            Placement::Client
        }
    };
    let mut template = None;
    if !placement.is_client() {
        if raw.send.is_some() {
            info.errors.push(format!(
                "extension command `{id}` sends text to a pane and starts no process, so it has \
                 no placement"
            ));
        } else if let Some(argv) = &raw.exec {
            check_host_program(argv, &id, &mut info.errors);
            template = Some(LaunchTemplate::Direct(argv.clone()));
        } else if let Some(shell) = raw.shell.as_deref().map(str::trim) {
            template = Some(LaunchTemplate::Shell(shell.to_string()));
        }
    }
    let label = clean_optional(raw.label);
    let action_count = usize::from(raw.exec.is_some())
        + usize::from(raw.shell.is_some())
        + usize::from(raw.send.is_some());
    let action = match action_count {
        0 => {
            info.errors.push(format!(
                "extension command `{id}` requires exactly one of `exec`, `shell`, or `send`"
            ));
            None
        }
        1 => {
            if let Some(argv) = raw.exec {
                normalize_direct_argv(
                    argv,
                    directory,
                    &id,
                    &mut info.command_paths,
                    &mut info.errors,
                    placement.is_client(),
                )
                .map(|argv| UserCommandAction::ExecDirect { argv })
            } else if raw.shell.is_some() {
                match clean_optional(raw.shell) {
                    Some(shell) => Some(UserCommandAction::Exec { command: shell }),
                    None => {
                        info.errors
                            .push(format!("extension command `{id}` has an empty `shell`"));
                        None
                    }
                }
            } else {
                match clean_optional(raw.send) {
                    Some(send) => Some(UserCommandAction::Send(send)),
                    None => {
                        info.errors
                            .push(format!("extension command `{id}` has an empty `send`"));
                        None
                    }
                }
            }
        }
        _ => {
            info.errors.push(format!(
                "extension command `{id}` declares conflicting actions; use exactly one of `exec`, `shell`, or `send`"
            ));
            None
        }
    };
    // A chord that cannot be parsed is a manifest error and participates in the extension's
    // atomic validity check below, like a malformed command action or navigation target.
    let default_key = clean_optional(raw.key).and_then(|key| {
        if key.split_whitespace().all(|step| {
            tui_lipan::input::KeyBinding::from_str(step).is_ok_and(|step| step.step_count() == 1)
        }) && !key.split_whitespace().collect::<Vec<_>>().is_empty()
        {
            Some(key)
        } else {
            info.errors.push(format!(
                "extension command `{id}` has an unparsable `key` (write the steps after the leader prefix, such as \"g b\")"
            ));
            None
        }
    });
    if let Some(launch) = template {
        placed
            .commands
            .insert(id.clone(), PlacedCommand { placement, launch });
    }
    if let Some(action) = action {
        commands.push(NamedCommand {
            id,
            label,
            action,
            category: category.to_string(),
            env: env.to_vec(),
            default_key,
            hidden: raw.hidden.unwrap_or(false),
        });
    }
}

/// Build one `[[context_menus]]` entry, whose rows may run only this extension's own commands.
pub(super) fn validate_context_menu(
    raw: super::manifest::ExtensionContextMenuFile,
    extension_id: &str,
    commands: &[NamedCommand],
    info: &mut ExtensionInfo,
    menus: &mut Vec<crate::config::MenuContribution>,
) {
    use crate::config::{LinkAction, MenuContent, MenuContribution, MenuEntry, menus as rules};
    let name = raw.name.trim().to_string();
    let id = format!("{extension_id}.{name}");
    let result = (|| {
        if !valid_command_segment(&name) {
            return Err("has a name that does not match [a-z0-9_-]+".to_string());
        }
        if menus.iter().any(|menu| menu.id == id) {
            return Err("is declared twice".to_string());
        }
        if menus.len() >= MAX_CONTEXT_MENUS {
            return Err(format!(
                "is one too many; an extension adds at most {MAX_CONTEXT_MENUS}"
            ));
        }
        let label = rules::clean_label(&raw.label).ok_or("needs a nonempty `label`")?;
        let on = rules::parse_targets(raw.on)?;
        let resolve = |command: &str, process: bool| {
            let public = format!("{extension_id}.{command}");
            commands
                .iter()
                .find(|candidate| candidate.id == public)
                .filter(|candidate| {
                    !process || !matches!(candidate.action, UserCommandAction::Send(_))
                })
                .map(|_| public)
                .ok_or_else(|| {
                    let kind = if process {
                        "process command"
                    } else {
                        "command"
                    };
                    format!("command `{command}` must name this extension's {kind}")
                })
        };
        let content = match (raw.stream, raw.command, raw.entries) {
            (true, Some(command), None) => MenuContent::Stream {
                command: resolve(&command, true)?,
            },
            (true, _, _) => {
                return Err("is a stream menu, which takes `command` and no `entries`".to_string());
            }
            (false, Some(command), None) => {
                MenuContent::Action(LinkAction::Command(resolve(&command, false)?))
            }
            (false, None, Some(entries)) => {
                if entries.is_empty() || entries.len() > rules::MAX_ENTRIES {
                    return Err(format!("needs 1 to {} entries", rules::MAX_ENTRIES));
                }
                let mut built = Vec::new();
                for entry in entries {
                    built.push(MenuEntry {
                        label: rules::clean_label(&entry.label)
                            .ok_or("has an entry without a `label`")?,
                        action: LinkAction::Command(resolve(&entry.command, false)?),
                    });
                }
                MenuContent::Entries(built)
            }
            (false, _, _) => {
                return Err("needs exactly one of `command` or `entries`".to_string());
            }
        };
        Ok(MenuContribution {
            id: id.clone(),
            label,
            on,
            content,
            hidden: false,
        })
    })();
    match result {
        Ok(menu) => {
            info.context_menus.push(id);
            menus.push(menu);
        }
        Err(error) => info.errors.push(format!("context menu `{id}` {error}")),
    }
}

pub(super) fn workbar_segments(
    entries: Vec<super::manifest::ExtensionWorkbarSegmentFile>,
    extension: &str,
    directory: &str,
    env: &[(String, String)],
    info: &mut ExtensionInfo,
) -> Vec<crate::config::ExtensionWorkbarSegment> {
    use crate::config::{
        BadgeColor, DEFAULT_WORKBAR_COMMAND_INTERVAL_SECS, ExtensionWorkbarSegment,
    };

    if entries.len() > 2 {
        info.errors
            .push("an extension may contribute at most two workbar segments".into());
        return Vec::new();
    }
    let mut segments = Vec::new();
    for entry in entries {
        let id = format!("{extension}.{}", entry.name);
        let interval_secs = entry
            .interval
            .unwrap_or(DEFAULT_WORKBAR_COMMAND_INTERVAL_SECS);
        let color = entry.color.as_deref().and_then(BadgeColor::parse);
        let problem = if !valid_command_segment(&entry.name) {
            "name must match [a-z0-9_-]+"
        } else if info.workbar_segments.contains(&id) {
            "duplicate name"
        } else if entry.command.trim().is_empty() {
            "command must not be empty"
        } else if interval_secs < 5 {
            "interval must be at least 5 seconds"
        } else if entry.color.is_some() && color.is_none() {
            "unknown color role"
        } else {
            info.workbar_segments.push(id.clone());
            segments.push(ExtensionWorkbarSegment {
                id,
                command: entry.command.replace("{extension_dir}", directory),
                interval_secs,
                color,
                env: env.to_vec(),
            });
            continue;
        };
        info.errors
            .push(format!("workbar segment `{id}`: {problem}"));
    }
    segments
}

/// Build one `[[sidebar_tabs]]` entry into a namespaced tab.
///
/// Recoverable problems inside the declaration (a clamped interval, one unusable entry) are dropped
/// rather than reported: `ExtensionInfo` carries errors, and an error here would take the whole
/// extension down over a detail the author can read in the docs. Anything that stops the tab
/// existing is an error, matching how a malformed command or service is treated.
#[allow(clippy::too_many_arguments)]
pub(super) fn validate_sidebar_tab(
    mut raw: ExtensionSidebarTabFile,
    extension_id: &str,
    directory: &str,
    env: &[(String, String)],
    seen: &mut HashSet<String>,
    info: &mut ExtensionInfo,
    tabs: &mut Vec<SidebarTab>,
    placed: &mut PlacedContributions,
    declared: &super::settings::ExtensionSettingSpecs,
    tab_settings: &mut BTreeMap<String, Vec<String>>,
) {
    let Some(local_name) = raw
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
    else {
        info.errors
            .push("sidebar tab missing required field `name`".to_string());
        return;
    };
    if !valid_command_segment(&local_name) {
        info.errors.push(format!(
            "sidebar tab name `{local_name}` must match [a-z0-9_-]+"
        ));
        return;
    }
    let id = format!("{extension_id}.{local_name}");
    if !seen.insert(local_name) {
        info.errors.push(format!("duplicate sidebar tab `{id}`"));
        return;
    }
    // A tab's strings are shell command lines and pane input, not argv, so `{extension_dir}` is
    // substituted here rather than resolved as a path. Without it a contributed tab has no way to
    // name its own program: the tab is not a command or a service, so it never had one.
    let placement = match Placement::parse(raw.placement.as_deref(), false) {
        Ok(placement) => placement,
        Err(error) => {
            info.errors.push(format!("sidebar tab `{id}`: {error}"));
            Placement::Client
        }
    };
    let placed_tab = if placement.is_client() {
        None
    } else if let Some(command) = raw.command.clone() {
        Some(PlacedTab {
            placement,
            command,
            on_click_exec: raw.on_click.as_ref().and_then(|action| action.exec.clone()),
        })
    } else if raw.stream == Some(true) {
        info.errors.push(format!(
            "sidebar tab `{id}` has a placement but is a stream tab; place the services that \
             publish to it instead"
        ));
        None
    } else {
        info.errors.push(format!(
            "sidebar tab `{id}` has a placement but no `command`; a launcher tab's entries \
             already run in panes, on the session's host"
        ));
        None
    };
    let settings = raw
        .settings
        .take()
        .map(|keys| tab_setting_keys(&id, keys, declared, info))
        .unwrap_or_default();
    let expand = |value: String| value.replace("{extension_dir}", directory);
    let parts = super::super::sidebar::CustomTabParts {
        label: raw.label.unwrap_or_default(),
        entries: raw.entries.map(|entries| {
            entries
                .into_iter()
                .map(|mut entry| {
                    entry.run = entry.run.map(expand);
                    entry.send = entry.send.map(expand);
                    entry.popup = entry.popup.map(expand);
                    entry
                })
                .collect()
        }),
        command: raw.command.map(expand),
        interval: raw.interval,
        on_click: raw.on_click.map(|mut action| {
            action.run = action.run.map(expand);
            action.send = action.send.map(expand);
            action.popup = action.popup.map(expand);
            action.exec = action.exec.map(expand);
            action
        }),
        group_prefix: raw.group_prefix,
        format: raw.format,
        stream: raw.stream.unwrap_or(false),
        env: env.to_vec(),
    };
    let mut advisories = Vec::new();
    match super::super::sidebar::build_custom_tab(SidebarTabId::new(&id), parts, &mut advisories) {
        Ok(tab) => {
            if let Some(placed_tab) = placed_tab {
                placed.tabs.insert(SidebarTabId::new(&id), placed_tab);
            }
            if !settings.is_empty() {
                tab_settings.insert(id.clone(), settings);
            }
            info.sidebar_tabs.push(id);
            tabs.push(tab);
        }
        Err(error) => info.errors.push(error),
    }
}

/// Check a tab's `settings` list: each key names a declared setting once, and a picker can edit it.
fn tab_setting_keys(
    id: &str,
    keys: Vec<String>,
    declared: &super::settings::ExtensionSettingSpecs,
    info: &mut ExtensionInfo,
) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut accepted = Vec::new();
    for key in keys {
        match declared.get(&key) {
            None => info.errors.push(format!(
                "sidebar tab `{id}` lists setting `{key}`, which `[settings]` does not declare"
            )),
            Some(spec) if !spec.editable() => info.errors.push(format!(
                "sidebar tab `{id}` lists setting `{key}`, a string list, which a tab cannot offer"
            )),
            Some(_) if !seen.insert(key.clone()) => info
                .errors
                .push(format!("sidebar tab `{id}` lists setting `{key}` twice")),
            Some(_) => accepted.push(key),
        }
    }
    accepted
}

#[allow(clippy::too_many_arguments)]
pub(super) fn validate_service(
    mut raw: ExtensionServiceFile,
    extension_id: &str,
    directory: &Path,
    extension_dir: &str,
    state_dir: &str,
    seen: &mut HashSet<String>,
    info: &mut ExtensionInfo,
    services: &mut Vec<ServiceConfig>,
    placed: &mut PlacedContributions,
) {
    let Some(local_name) = raw
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
    else {
        info.errors
            .push("service missing required field `name`".to_string());
        return;
    };
    if !valid_command_segment(&local_name) {
        info.errors.push(format!(
            "service name `{local_name}` must match [a-z0-9_-]+"
        ));
        return;
    }
    let name = format!("{extension_id}.{local_name}");
    if !seen.insert(local_name) {
        info.errors.push(format!("duplicate service name `{name}`"));
        return;
    }
    info.services.push(name.clone());
    // `ROZI_TERMINAL` is not promised to an extension, but no extension process runs in a pane.
    for reserved in RESERVED_EXTENSION_ENV.iter().chain([
        &crate::pane::TERMINAL_MARKER_ENV,
        &crate::pane::LAUNCH_ID_ENV,
        &crate::pane::NATIVE_PANE_ENV,
    ]) {
        if raw.env.contains_key(*reserved) {
            info.errors.push(format!(
                "service `{name}` may not override reserved environment variable `{reserved}`"
            ));
        }
    }
    let placement = match Placement::parse(raw.placement.as_deref(), true) {
        Ok(placement) => placement,
        Err(error) => {
            info.errors
                .push(format!("extension service `{name}`: {error}"));
            Placement::Client
        }
    };
    let template = if placement.is_client() {
        None
    } else if let Some(argv) = &raw.exec {
        check_host_program(argv, &name, &mut info.errors);
        Some(LaunchTemplate::Direct(argv.clone()))
    } else {
        raw.shell
            .as_deref()
            .map(|shell| LaunchTemplate::Shell(shell.trim().to_string()))
    };
    let host_cwd = (!placement.is_client())
        .then(|| host_relative_cwd(raw.cwd.as_deref(), &name, &mut info.errors));
    let launch_count = usize::from(raw.exec.is_some()) + usize::from(raw.shell.is_some());
    let launch = match launch_count {
        0 => {
            info.errors.push(format!(
                "extension service `{name}` requires exactly one of `exec` or `shell`"
            ));
            None
        }
        1 => {
            if let Some(argv) = raw.exec {
                normalize_direct_argv(
                    argv,
                    directory,
                    &name,
                    &mut info.service_paths,
                    &mut info.errors,
                    placement.is_client(),
                )
                .map(ServiceLaunch::Direct)
            } else {
                match clean_optional(raw.shell) {
                    Some(shell) => Some(ServiceLaunch::Shell(shell)),
                    None => {
                        info.errors
                            .push(format!("extension service `{name}` has an empty `shell`"));
                        None
                    }
                }
            }
        }
        _ => {
            info.errors.push(format!(
                "extension service `{name}` declares both `exec` and `shell`"
            ));
            None
        }
    };
    let cwd = match clean_optional(raw.cwd) {
        Some(cwd) => {
            let path = resolve_declared_path(directory, &cwd);
            match std::fs::metadata(&path) {
                Ok(metadata) if metadata.is_dir() => {}
                Ok(_) => info.errors.push(format!(
                    "service `{name}` cwd is not a directory: {}",
                    path.display()
                )),
                Err(error) => info.errors.push(format!(
                    "service `{name}` cwd is unavailable at {}: {error}",
                    path.display()
                )),
            }
            Some(path.to_string_lossy().to_string())
        }
        None => Some(extension_dir.to_string()),
    };
    raw.env
        .insert("ROZI_EXTENSION".to_string(), extension_id.to_string());
    raw.env
        .insert("ROZI_EXTENSION_DIR".to_string(), extension_dir.to_string());
    raw.env
        .insert(super::STATE_DIR_ENV.to_string(), state_dir.to_string());
    let restart = match raw.restart.as_deref().map(str::trim) {
        None | Some("") | Some("on-failure") => Some(ServiceRestart::OnFailure),
        Some("always") => Some(ServiceRestart::Always),
        Some("never") => Some(ServiceRestart::Never),
        Some(other) => {
            info.errors.push(format!(
                "extension service `{name}` has unknown restart policy `{other}`"
            ));
            None
        }
    };
    let session_scope = match SessionScope::parse(raw.session_scope.as_deref(), placement) {
        Ok(scope) => scope,
        Err(error) => {
            info.errors
                .push(format!("extension service `{name}`: {error}"));
            SessionScope::Active
        }
    };
    if launch.is_some()
        && let (Some(restart), Some(template), Some(cwd)) = (restart, template, host_cwd)
    {
        let mut env = raw.env.clone();
        env.remove("ROZI_EXTENSION_DIR");
        env.remove(super::STATE_DIR_ENV);
        placed.services.push(PlacedService {
            name: name.clone(),
            placement,
            session_scope,
            launch: template,
            cwd,
            restart,
            env,
        });
    }
    if let (Some(launch), Some(restart)) = (launch, restart) {
        services.push(ServiceConfig {
            name,
            launch,
            cwd,
            restart,
            env: raw.env,
        });
    }
}
