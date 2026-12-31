use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use serde::Serialize;

use super::schema::{
    NamedCommand, ServiceConfig, ServiceLaunch, ServiceRestart, UserCommandAction,
};
use tui_lipan::KeyBinding;

mod action_schema;
mod actions;
mod advice;
pub(crate) use action_schema::ActionSchema;
pub(crate) use actions::ExtensionAction;
mod authoring;
mod contributions;
mod diagnostics;
mod discover;
mod discovery;
mod keybindings;
mod manifest;
mod paths;
pub mod placement;
pub mod revision;
mod runtime;
mod settings;
mod validation;

pub(crate) use advice::authoring_hints;
pub(crate) use authoring::create_extension_scaffold;
pub use diagnostics::{
    EXTENSION_DIAGNOSTICS_SCHEMA_VERSION, ExtensionCheckDocument, ExtensionListDocument,
};
pub(crate) use diagnostics::{
    ReportKind, ReportRow, ReportSection, ReportTone, report_sections, report_text,
};
pub use discover::DiscoverReadiness;
pub(crate) use discover::discover_readiness;
pub(crate) use keybindings::resolve as resolve_suggested_keybindings;
use manifest::ExtensionManifestFile;
pub(crate) use manifest::UserExtensionConfig;
use paths::{absolute_path, normalize_path};
pub use runtime::GENERATION_ENV;
pub(crate) use runtime::{
    ExtensionRuntimeFingerprint, fingerprint, fingerprints_by_id, provenance_from_process,
    provenance_is_active, reconcile_generations,
};
pub(crate) use settings::merge as merge_extension_settings;
pub use settings::{ExtensionSettingSpecs, ExtensionSettings};
pub(crate) use validation::is_extension_scoped_id;
use validation::{
    validate_command, validate_context_menu, validate_extension_id, validate_navigation_target,
    validate_service, validate_sidebar_tab, validate_suggested_keybinding,
};

/// The generation of Rozi's complete public extension contract.
///
/// Internal Rust APIs may change independently. Manifests, injected environment, command and
/// service behavior, extension-facing control commands, and lifecycle guarantees move together.
pub const EXTENSION_API_VERSION: u32 = 1;

const RESERVED_EXTENSION_IDS: &[&str] = &["app", "command", "rozi", "user", "workspace"];
const RESERVED_EXTENSION_ENV: &[&str] = &[
    "ROZI_EXTENSION",
    "ROZI_EXTENSION_DIR",
    STATE_DIR_ENV,
    SETTINGS_ENV,
    runtime::GENERATION_ENV,
];

/// Where an extension process reads its merged settings, as a compact JSON object.
pub const SETTINGS_ENV: &str = "ROZI_EXTENSION_CONFIG";

/// The extension's own durable directory on the host running the process.
pub const STATE_DIR_ENV: &str = "ROZI_EXTENSION_STATE_DIR";

/// The name of the session an extension process runs for: the one on screen for a command or a
/// command tab, the bound one for a session-placed service. A name rather than the session's
/// instance, which changes every time its server starts, so state keyed by it lasts.
pub const SESSION_NAME_ENV: &str = "ROZI_SESSION_NAME";
/// The action an action's process was started for.
pub const ACTION_ENV: &str = "ROZI_ACTION";
/// The call an action's process is answering, as `invocation cancel` names it.
pub const INVOCATION_ENV: &str = "ROZI_INVOCATION_ID";

/// Create the state directory an extension process is about to be given, before it starts.
///
/// Takes the extension from the process's own `ROZI_EXTENSION` rather than trusting a path, so
/// a launch can only ever prepare the directory of the extension it is for. Environment without
/// an extension (a `config.toml` command) needs nothing.
pub(crate) fn prepare_state_dir<'a>(
    env: impl IntoIterator<Item = (&'a String, &'a String)>,
) -> Result<(), String> {
    let Some((_, id)) = env.into_iter().find(|(key, _)| *key == "ROZI_EXTENSION") else {
        return Ok(());
    };
    crate::platform::paths::ensure_extension_state_dir(
        &crate::platform::paths::PlatformEnv::from_process(),
        id,
    )
    .map(|_| ())
    .map_err(|error| format!("could not prepare the state directory of `{id}`: {error}"))
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum ExtensionStatus {
    Loaded,
    Disabled,
    Invalid,
    Incompatible,
    Duplicate,
}

impl ExtensionStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Loaded => "loaded",
            Self::Disabled => "disabled",
            Self::Invalid => "invalid",
            Self::Incompatible => "incompatible",
            Self::Duplicate => "duplicate",
        }
    }
}

/// Stable diagnostic representation used by both human and JSON CLI output.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ExtensionInfo {
    pub id: Option<String>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub version: Option<String>,
    pub api: Option<u32>,
    /// Oldest Rozi this extension declares support for, if it declares one.
    pub min_rozi: Option<String>,
    /// Operating systems this extension declares support for. Empty means all of them.
    pub platforms: Vec<String>,
    pub homepage: Option<String>,
    /// Repository-relative screenshot paths, as declared. Checked only by `rozi extensions check`.
    pub screenshots: Vec<String>,
    pub path: String,
    pub manifest_path: String,
    pub enabled: bool,
    pub status: ExtensionStatus,
    pub commands: Vec<String>,
    pub services: Vec<String>,
    pub link_handlers: Vec<ExtensionLinkHandlerDiagnostic>,
    /// Public ids of the right-click menus this extension contributes.
    pub context_menus: Vec<String>,
    pub workbar_segments: Vec<String>,
    /// Public ids of the agent definitions this extension contributes.
    pub agents: Vec<String>,
    /// Namespaced ids of the sidebar tabs this extension contributes.
    pub sidebar_tabs: Vec<String>,
    /// Static split-aware foreground-program declarations from the manifest.
    pub navigation_targets: Vec<ExtensionNavigationTargetDiagnostic>,
    /// Suggested core-action bindings and their result in the current keymap. A standalone
    /// `extensions check` report uses `declared`; the loaded config replaces it with the effective
    /// status while preserving extension provenance.
    pub suggested_keybindings: Vec<ExtensionSuggestedKeybindingDiagnostic>,
    /// Settings the manifest declares, at their default values. What the user's `config.toml`
    /// overrides them to is not known here: a scan reads the extension, not the user.
    pub settings: ExtensionSettings,
    /// What the manifest declares about each setting: its label, kind, choices, and bounds.
    #[serde(skip)]
    pub setting_specs: ExtensionSettingSpecs,
    pub command_details: Vec<ExtensionCommandDiagnostic>,
    pub service_details: Vec<ExtensionServiceDiagnostic>,
    pub command_paths: BTreeMap<String, String>,
    pub service_paths: BTreeMap<String, String>,
    /// Content digest of the files placed contributions run from, for an extension that has any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bundle: Option<String>,
    pub errors: Vec<String>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ExtensionLinkHandlerDiagnostic {
    pub schemes: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    pub command: String,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ExtensionNavigationTargetDiagnostic {
    pub name: String,
    pub programs: Vec<String>,
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum ExtensionSuggestedKeybindingStatus {
    Declared,
    Active,
    Suppressed,
    Conflict,
}

impl ExtensionSuggestedKeybindingStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Declared => "declared",
            Self::Active => "active",
            Self::Suppressed => "suppressed",
            Self::Conflict => "conflict",
        }
    }
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ExtensionSuggestedKeybindingDiagnostic {
    pub extension_id: String,
    pub action: String,
    pub key: String,
    pub status: ExtensionSuggestedKeybindingStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct SuggestedKeybindingContribution {
    pub(crate) extension_id: String,
    pub(crate) action: String,
    pub(crate) key: String,
    pub(crate) binding: KeyBinding,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ExtensionCommandDiagnostic {
    pub id: String,
    pub launch: ExtensionLaunchDiagnostic,
    /// Commands inherit the focused pane's live project directory when invoked.
    pub cwd: String,
    pub injected_env: BTreeMap<String, String>,
    /// Where the process runs: `client` or `active-session`.
    pub placement: String,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ExtensionServiceDiagnostic {
    pub id: String,
    pub launch: ExtensionLaunchDiagnostic,
    pub cwd: String,
    pub restart: String,
    /// Only Rozi-owned values are shown. Manifest environment values may contain secrets.
    pub injected_env: BTreeMap<String, String>,
    pub configured_env_keys: Vec<String>,
    /// Where instances run: `client`, `active-session`, `each-host`, or `each-session`.
    pub placement: String,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum ExtensionLaunchDiagnostic {
    Direct { argv: Vec<String> },
    Shell { command: String },
    Send { text: String },
}

impl ExtensionInfo {
    pub fn display_name(&self) -> &str {
        self.id
            .as_deref()
            .or(self.title.as_deref())
            .or_else(|| {
                Path::new(&self.path)
                    .file_name()
                    .and_then(|name| name.to_str())
            })
            .unwrap_or("<unknown>")
    }

    pub fn status_detail(&self) -> String {
        match (self.status, self.errors.first()) {
            (ExtensionStatus::Loaded | ExtensionStatus::Disabled, _) | (_, None) => {
                self.status.as_str().to_string()
            }
            (status, Some(error)) => format!("{}: {error}", status.as_str()),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct DiscoveredExtension {
    pub(crate) info: ExtensionInfo,
    commands: Vec<NamedCommand>,
    pub(crate) actions: Vec<ExtensionAction>,
    link_handlers: Vec<super::LinkHandler>,
    context_menus: Vec<super::MenuContribution>,
    workbar_segments: Vec<super::ExtensionWorkbarSegment>,
    services: Vec<ServiceConfig>,
    agents: Vec<crate::agent_detection::AgentDefinition>,
    sidebar_tabs: Vec<super::schema::SidebarTab>,
    sidebar_locations: BTreeMap<String, super::schema::SidebarTabLocation>,
    sidebar_presets: Vec<super::schema::SidebarLayoutPreset>,
    navigation_targets: Vec<super::schema::NavigationTargetContribution>,
    suggested_keybindings: Vec<SuggestedKeybindingContribution>,
    settings: ExtensionSettingSpecs,
    /// The settings each of this extension's sidebar tabs offers, by namespaced tab id.
    sidebar_tab_settings: BTreeMap<String, Vec<String>>,
    placements: Option<placement::ExtensionPlacements>,
}

impl DiscoveredExtension {
    pub(crate) fn session_services(&self) -> Vec<placement::PlacedService> {
        self.placements.as_ref().map_or_else(Vec::new, |placed| {
            placed
                .services
                .iter()
                .filter(|service| service.placement == placement::Placement::Session)
                .cloned()
                .collect()
        })
    }
}

#[derive(Debug, Default)]
pub(crate) struct ExtensionScan {
    pub(crate) extensions: Vec<DiscoveredExtension>,
    pub(crate) root_errors: Vec<String>,
}

impl ExtensionScan {
    pub(crate) fn entries(&self) -> Vec<ExtensionInfo> {
        self.extensions
            .iter()
            .map(|extension| extension.info.clone())
            .collect()
    }

    pub(crate) fn apply_disabled(&mut self, disabled: &[String]) {
        let disabled: HashSet<_> = disabled.iter().map(|id| id.trim()).collect();
        for extension in &mut self.extensions {
            if extension.info.status == ExtensionStatus::Loaded
                && extension
                    .info
                    .id
                    .as_deref()
                    .is_some_and(|id| disabled.contains(id))
            {
                extension.info.status = ExtensionStatus::Disabled;
                extension.info.enabled = false;
            }
        }
    }

    pub(crate) fn into_contributions(
        self,
        disabled: &[String],
        settings: &BTreeMap<String, toml::Value>,
    ) -> contributions::ExtensionContributions {
        contributions::build(self, disabled, settings)
    }
}

/// The directory extensions are installed in. Exposed so a report can name where it looked.
pub(crate) fn extensions_dir_path() -> std::path::PathBuf {
    crate::platform::paths::extensions_dir(&crate::platform::paths::PlatformEnv::from_process())
}

pub(crate) fn scan_extensions() -> ExtensionScan {
    let env = crate::platform::paths::PlatformEnv::from_process();
    scan_extensions_in(&crate::platform::paths::extensions_dir(&env))
}

pub(crate) fn validate_extension_installation_id(id: &str) -> Result<(), String> {
    let mut errors = Vec::new();
    if validate_extension_id(Some(id), &mut errors) && errors.is_empty() {
        Ok(())
    } else {
        Err(errors
            .into_iter()
            .next()
            .unwrap_or_else(|| format!("invalid extension id `{id}`")))
    }
}

pub(crate) fn scan_extensions_for_cli() -> ExtensionScan {
    let user = read_user_extension_config().unwrap_or_default();
    scan_extensions_with_user_config(&user)
}

pub(crate) fn scan_extensions_with_user_config(user: &UserExtensionConfig) -> ExtensionScan {
    let mut scan = scan_extensions();
    scan.apply_disabled(&user.disabled);
    scan
}

pub(crate) fn apply_suggested_keybinding_resolutions(
    entries: &mut [ExtensionInfo],
    resolutions: &[ExtensionSuggestedKeybindingDiagnostic],
) {
    for entry in entries {
        for binding in &mut entry.suggested_keybindings {
            if let Some(resolved) = resolutions.iter().find(|resolved| {
                resolved.extension_id == binding.extension_id
                    && resolved.action == binding.action
                    && resolved.key == binding.key
            }) {
                *binding = resolved.clone();
            } else if entry.status == ExtensionStatus::Disabled {
                binding.status = ExtensionSuggestedKeybindingStatus::Suppressed;
                binding.detail = Some("extension is disabled".to_string());
            }
        }
    }
}

pub(crate) fn parse_user_extension_config(
    text: &str,
) -> Result<UserExtensionConfig, toml::de::Error> {
    super::file::parse_extensions_config(text).map(|config| UserExtensionConfig {
        disabled: config.disabled,
        settings: config.settings,
    })
}

pub(crate) fn read_user_extension_config() -> Result<UserExtensionConfig, String> {
    let path = super::config_path();
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Default::default()),
        Err(error) => {
            return Err(format!("Could not read config {}: {error}", path.display()));
        }
    };
    parse_user_extension_config(&text)
        .map_err(|error| format!("Could not parse config {}: {error}", path.display()))
}

/// Validate one extension directory without installing it.
pub(crate) fn check_extension(path: &Path) -> DiscoveredExtension {
    let directory = if path
        .file_name()
        .is_some_and(|name| name == "extension.toml")
    {
        path.parent().unwrap_or_else(|| Path::new("."))
    } else {
        path
    };
    build_candidate(&absolute_path(directory))
}

pub(crate) fn scan_extensions_in(root: &Path) -> ExtensionScan {
    let (directories, root_errors) = discovery::directories(root);
    let mut scan = ExtensionScan {
        extensions: Vec::new(),
        root_errors,
    };
    scan.extensions = directories
        .into_iter()
        .map(|directory| build_candidate(&absolute_path(&directory)))
        .collect();
    discovery::mark_duplicate_ids(&mut scan.extensions);
    scan
}

fn build_candidate(directory: &Path) -> DiscoveredExtension {
    let directory = normalize_path(directory);
    let path = directory.to_string_lossy().to_string();
    let manifest_path_buf = directory.join("extension.toml");
    let manifest_path = manifest_path_buf.to_string_lossy().to_string();
    let mut info = ExtensionInfo {
        id: None,
        title: None,
        description: None,
        version: None,
        api: None,
        min_rozi: None,
        platforms: Vec::new(),
        homepage: None,
        screenshots: Vec::new(),
        path,
        manifest_path,
        enabled: false,
        status: ExtensionStatus::Invalid,
        commands: Vec::new(),
        link_handlers: Vec::new(),
        context_menus: Vec::new(),
        workbar_segments: Vec::new(),
        services: Vec::new(),
        agents: Vec::new(),
        sidebar_tabs: Vec::new(),
        navigation_targets: Vec::new(),
        suggested_keybindings: Vec::new(),
        settings: ExtensionSettings::new(),
        setting_specs: ExtensionSettingSpecs::new(),
        command_details: Vec::new(),
        service_details: Vec::new(),
        command_paths: BTreeMap::new(),
        service_paths: BTreeMap::new(),
        bundle: None,
        errors: Vec::new(),
    };
    if directory.to_str().is_none() {
        info.errors.push(
            "installation path is not valid UTF-8 and cannot be exported in the extension environment"
                .to_string(),
        );
    }

    let manifest_text = match std::fs::read_to_string(&manifest_path_buf) {
        Ok(text) => text,
        Err(error) => {
            info.errors
                .push(format!("could not read extension.toml: {error}"));
            return DiscoveredExtension {
                info,
                commands: Vec::new(),
                actions: Vec::new(),
                link_handlers: Vec::new(),
                context_menus: Vec::new(),
                workbar_segments: Vec::new(),
                services: Vec::new(),
                agents: Vec::new(),
                sidebar_tabs: Vec::new(),
                sidebar_locations: BTreeMap::new(),
                sidebar_presets: Vec::new(),
                navigation_targets: Vec::new(),
                suggested_keybindings: Vec::new(),
                settings: ExtensionSettingSpecs::new(),
                sidebar_tab_settings: BTreeMap::new(),
                placements: None,
            };
        }
    };
    let value: toml::Value = match toml::from_str(&manifest_text) {
        Ok(value) => value,
        Err(error) => {
            info.errors.push(format!("invalid extension.toml: {error}"));
            return DiscoveredExtension {
                info,
                commands: Vec::new(),
                actions: Vec::new(),
                link_handlers: Vec::new(),
                context_menus: Vec::new(),
                workbar_segments: Vec::new(),
                services: Vec::new(),
                agents: Vec::new(),
                sidebar_tabs: Vec::new(),
                sidebar_locations: BTreeMap::new(),
                sidebar_presets: Vec::new(),
                navigation_targets: Vec::new(),
                suggested_keybindings: Vec::new(),
                settings: ExtensionSettingSpecs::new(),
                sidebar_tab_settings: BTreeMap::new(),
                placements: None,
            };
        }
    };
    read_partial_metadata(&value, &mut info);
    let manifest: ExtensionManifestFile = match toml::from_str(&manifest_text) {
        Ok(manifest) => manifest,
        Err(error) => {
            info.errors.push(format!("invalid extension.toml: {error}"));
            return DiscoveredExtension {
                info,
                commands: Vec::new(),
                actions: Vec::new(),
                link_handlers: Vec::new(),
                context_menus: Vec::new(),
                workbar_segments: Vec::new(),
                services: Vec::new(),
                agents: Vec::new(),
                sidebar_tabs: Vec::new(),
                sidebar_locations: BTreeMap::new(),
                sidebar_presets: Vec::new(),
                navigation_targets: Vec::new(),
                suggested_keybindings: Vec::new(),
                settings: ExtensionSettingSpecs::new(),
                sidebar_tab_settings: BTreeMap::new(),
                placements: None,
            };
        }
    };

    info.id = clean_optional(manifest.extension.id);
    info.title = clean_optional(manifest.extension.title);
    info.description = clean_optional(manifest.extension.description);
    info.version = clean_optional(manifest.extension.version);
    info.api = manifest.extension.api;
    info.min_rozi = clean_optional(manifest.extension.min_rozi);
    info.homepage = clean_optional(manifest.extension.homepage);
    info.screenshots = manifest.extension.screenshots;
    info.platforms = manifest
        .extension
        .platforms
        .into_iter()
        .map(|platform| platform.trim().to_ascii_lowercase())
        .filter(|platform| !platform.is_empty())
        .collect();
    validate_homepage(info.homepage.as_deref(), &mut info.errors);
    validate_platform_names(&info.platforms, &mut info.errors);

    let id_valid = validate_extension_id(info.id.as_deref(), &mut info.errors);
    // A manifest written for another extension API is unreadable rather than merely wrong: every
    // other check below applies API 1's rules to a document that does not claim to follow them, so
    // whatever they find says nothing.
    let api_error = match info.api {
        None => {
            info.errors
                .push("missing required field `extension.api`".to_string());
            None
        }
        Some(api) if api != EXTENSION_API_VERSION => Some(format!(
            "requires extension API {api}, rozi supports API {EXTENSION_API_VERSION}"
        )),
        Some(_) => None,
    };
    // Validated unconditionally, and *before* any short-circuit: whether `min_rozi` is even a
    // version is a fact about the manifest, and a platform mismatch must not be allowed to skip
    // recording it.
    let minimum_rozi = validate_min_rozi(info.min_rozi.as_deref(), &mut info.errors);
    // Facts about *this machine*, as opposed to facts about the manifest. The platform reason wins
    // over the version one because an extension for another operating system is not also "too new",
    // and neither is worth reporting as the other.
    // Kept apart because they are not the same kind of fact: a Rozi too old for the manifest can
    // load none of it, while a platform the client is not on only rules out what runs *here* - a
    // contribution placed on a session host answers to that host's platform instead.
    let platform_error = unsupported_platform(&info.platforms);
    let version_error = rozi_too_old(minimum_rozi.as_ref());
    let mut placed = placement::PlacedContributions::default();

    let mut commands = Vec::new();
    let mut services = Vec::new();
    let validation_id = info
        .id
        .clone()
        .filter(|_| id_valid)
        .unwrap_or_else(|| "extension".to_string());
    let category = info.title.clone().unwrap_or_else(|| validation_id.clone());
    let extension_dir = directory.to_string_lossy().to_string();
    let state_dir = crate::platform::paths::extension_state_dir(
        &crate::platform::paths::PlatformEnv::from_process(),
        &validation_id,
    )
    .to_string_lossy()
    .to_string();
    let command_env = vec![
        ("ROZI_EXTENSION".to_string(), validation_id.clone()),
        ("ROZI_EXTENSION_DIR".to_string(), extension_dir.clone()),
        (STATE_DIR_ENV.to_string(), state_dir.clone()),
    ];
    let mut seen_commands = HashSet::new();
    for raw in manifest.commands {
        validate_command(
            raw,
            &validation_id,
            &category,
            &directory,
            &command_env,
            &mut seen_commands,
            &mut info,
            &mut commands,
            &mut placed,
        );
    }
    let actions = actions::validate_actions(manifest.actions, &validation_id, &mut info.errors);
    let mut link_handlers = Vec::new();
    for raw in manifest.link_handlers {
        let schemes: Vec<_> = raw
            .schemes
            .into_iter()
            .map(|scheme| scheme.trim().to_ascii_lowercase())
            .collect();
        let command_id = format!("{validation_id}.{}", raw.command);
        if schemes.is_empty()
            || schemes
                .iter()
                .any(|scheme| !super::links::valid_scheme(scheme))
        {
            info.errors
                .push("link handler needs nonempty valid URI schemes".into());
            continue;
        }
        let files = match super::links::parse_files(raw.files, &schemes) {
            Ok(files) => files,
            Err(error) => {
                info.errors.push(format!("link handler {error}"));
                continue;
            }
        };
        if !commands.iter().any(|command| {
            command.id == command_id && !matches!(command.action, UserCommandAction::Send(_))
        }) {
            info.errors.push(format!(
                "link handler command `{}` must name this extension's process command",
                raw.command
            ));
            continue;
        }
        info.link_handlers.push(ExtensionLinkHandlerDiagnostic {
            schemes: schemes.clone(),
            files: files.clone(),
            command: command_id.clone(),
        });
        link_handlers.push(super::LinkHandler {
            schemes,
            files,
            action: super::LinkAction::Command(command_id),
        });
    }
    let mut context_menus = Vec::new();
    for raw in manifest.context_menus {
        validate_context_menu(
            raw,
            &validation_id,
            &commands,
            &mut info,
            &mut context_menus,
        );
    }
    let mut workbar_segments = validation::workbar_segments(
        manifest.workbar_segments,
        &validation_id,
        &extension_dir,
        &command_env,
        &mut info,
    );
    let declared_settings = settings::declared(manifest.settings, &mut info.errors);
    let mut sidebar_tab_settings = BTreeMap::new();
    info.settings = settings::defaults(&declared_settings);
    info.setting_specs = declared_settings.clone();
    let mut sidebar_tabs = Vec::new();
    let mut sidebar_locations = BTreeMap::new();
    let mut seen_sidebar_tabs = HashSet::new();
    for raw in manifest.sidebar_tabs {
        if let Some(location) = raw.suggested_location.clone() {
            if super::schema::SidebarPosition::parse(&location.dock).is_none()
                || !(1..=3).contains(&location.panel)
            {
                info.errors.push(
                    "sidebar suggested_location requires dock left/right and panel 1–3".into(),
                );
            } else if let Some(name) = &raw.name {
                sidebar_locations.insert(format!("{validation_id}.{name}"), location);
            }
        }
        validate_sidebar_tab(
            raw,
            &validation_id,
            &extension_dir,
            &command_env,
            &mut seen_sidebar_tabs,
            &mut info,
            &mut sidebar_tabs,
            &mut placed,
            &declared_settings,
            &mut sidebar_tab_settings,
        );
    }
    let mut sidebar_presets = manifest.sidebar_presets;
    let mut preset_names = HashSet::new();
    for preset in &mut sidebar_presets {
        if !super::commands::valid_command_segment(&preset.name)
            || !preset_names.insert(preset.name.clone())
            || preset.label.trim().is_empty()
        {
            info.errors
                .push("sidebar preset needs a unique name and nonempty label".into());
        }
        preset.name = format!("{validation_id}.{}", preset.name);
        for side in [
            super::schema::SidebarPosition::Left,
            super::schema::SidebarPosition::Right,
        ] {
            for panel in &mut preset.layout.dock_mut(side).panels {
                for id in &mut panel.tabs {
                    if seen_sidebar_tabs.contains(id) {
                        *id = format!("{validation_id}.{id}");
                    }
                }
            }
        }
        for id in &mut preset.layout.hidden {
            if seen_sidebar_tabs.contains(id) {
                *id = format!("{validation_id}.{id}");
            }
        }
        preset.layout.validate(&mut info.errors);
    }
    let mut seen_services = HashSet::new();
    for raw in manifest.services {
        validate_service(
            raw,
            &validation_id,
            &directory,
            &extension_dir,
            &state_dir,
            &mut seen_services,
            &mut info,
            &mut services,
            &mut placed,
        );
    }
    let mut navigation_targets = Vec::new();
    let mut seen_navigation_targets = HashSet::new();
    for raw in manifest.navigation_targets {
        validate_navigation_target(
            raw,
            &validation_id,
            &mut seen_navigation_targets,
            &mut info,
            &mut navigation_targets,
        );
    }
    let mut suggested_keybindings = Vec::new();
    let mut seen_suggested_keybindings = HashSet::new();
    for raw in manifest.suggested_keybindings {
        validate_suggested_keybinding(
            raw,
            &validation_id,
            &mut seen_suggested_keybindings,
            &mut info,
            &mut suggested_keybindings,
        );
    }
    // Agent definitions are declarative data rather than a launchable process, so they need no
    // path resolution or environment - only the same validation `config.toml` entries get. An
    // invalid one invalidates the extension, matching how a bad command or service is treated.
    let mut agent_errors = Vec::new();
    let agents = crate::agent_detection::build_definitions(
        manifest.agents,
        crate::agent_detection::AgentOrigin::Extension(&validation_id),
        &[],
        &mut agent_errors,
    );
    info.errors.extend(agent_errors);
    info.agents = agents.iter().map(|agent| agent.id().to_string()).collect();

    info.command_details = commands
        .iter()
        .map(|command| command_diagnostic(command, placed.commands.get(&command.id)))
        .collect();
    info.service_details = services
        .iter()
        .map(|service| {
            service_diagnostic(
                service,
                placed
                    .services
                    .iter()
                    .find(|placed| placed.name == service.name),
            )
        })
        .collect();
    // A placed service is supervised per host by the placement runtime, never by the client's own
    // service loop: that one would start it here whatever its placement said.
    services.retain(|service| {
        !placed
            .services
            .iter()
            .any(|placed| placed.name == service.name)
    });
    if !id_valid {
        info.commands.clear();
        info.link_handlers.clear();
        info.context_menus.clear();
        info.workbar_segments.clear();
        info.services.clear();
        info.agents.clear();
        info.sidebar_tabs.clear();
        info.navigation_targets.clear();
        info.suggested_keybindings.clear();
        info.settings.clear();
        info.setting_specs.clear();
        info.command_details.clear();
        info.service_details.clear();
        info.command_paths.clear();
        info.service_paths.clear();
    }

    let mut agents = agents;
    // Three outcomes, in the order their reasons outrank each other.
    //
    // An unreadable API dialect comes first, because nothing checked below was checked against the
    // right rules. Then the manifest's own mistakes, because a wrong manifest is a fact about the
    // extension while being unable to run here is only a fact about this machine - and the two
    // coincide: `platforms = ["windows", "darwin"]` on Linux is both at once, and calling that an
    // incompatibility would advise running it on a platform that does not exist instead of naming
    // the typo. Only then the environment.
    // A placed contribution runs from a snapshot of exactly these files. Taking it now, with the
    // manifest, is what makes it the generation that loaded rather than whatever is on disk later.
    let mut bundle = None;
    let runs_elsewhere = !placed.is_empty() || !actions.is_empty();
    if api_error.is_none() && info.errors.is_empty() && runs_elsewhere {
        match crate::extension_runtime::bundle::snapshot(&directory) {
            Ok(snapshot) => {
                info.bundle = Some(snapshot.digest().to_string());
                bundle = Some(std::sync::Arc::new(snapshot));
            }
            Err(error) => info.errors.push(format!(
                "cannot snapshot the extension for a session host: {error}"
            )),
        }
    }
    let refusal = if let Some(error) = api_error {
        Some((ExtensionStatus::Incompatible, Some(error)))
    } else if !info.errors.is_empty() {
        Some((ExtensionStatus::Invalid, None))
    } else if let Some(error) = version_error {
        Some((ExtensionStatus::Incompatible, Some(error)))
    } else if !runs_elsewhere {
        platform_error
            .clone()
            .map(|error| (ExtensionStatus::Incompatible, Some(error)))
    } else {
        None
    };
    if let Some((status, error)) = refusal {
        info.status = status;
        if let Some(error) = error {
            info.errors.insert(0, error);
        }
        commands.clear();
        link_handlers.clear();
        context_menus.clear();
        workbar_segments.clear();
        services.clear();
        agents.clear();
        sidebar_tabs.clear();
        sidebar_locations.clear();
        sidebar_presets.clear();
        navigation_targets.clear();
        suggested_keybindings.clear();
    } else {
        info.status = ExtensionStatus::Loaded;
        info.enabled = true;
    }
    let placements = bundle
        .filter(|_| info.status == ExtensionStatus::Loaded)
        .map(|bundle| {
            // The client is not a platform this extension runs on, but a session host may be. Only
            // what runs here is withheld; the placed contributions still load and answer to the
            // platform of whichever host they execute on.
            if platform_error.is_some() {
                commands.retain(|command| {
                    matches!(command.action, UserCommandAction::Send(_))
                        || placed.commands.contains_key(&command.id)
                });
                services.clear();
                workbar_segments.clear();
                sidebar_tabs.retain(|tab| match tab {
                    super::schema::SidebarTab::Command { name, .. } => {
                        placed.tabs.contains_key(name)
                    }
                    _ => true,
                });
            }
            placement::ExtensionPlacements {
                id: info.id.clone().unwrap_or_default(),
                platforms: info.platforms.clone(),
                local_dir: info.path.clone(),
                bundle,
                commands: placed.commands,
                tabs: placed.tabs,
                services: placed.services,
                client_unsupported: platform_error,
            }
        });
    link_handlers.retain(|handler| match &handler.action {
        super::LinkAction::Command(id) => commands.iter().any(|command| &command.id == id),
        _ => false,
    });
    let context_menus = context_menus
        .into_iter()
        .filter_map(|menu: super::MenuContribution| {
            menu.retain_commands(|id| commands.iter().any(|command| command.id == id))
        })
        .collect();
    DiscoveredExtension {
        info,
        commands,
        actions,
        link_handlers,
        context_menus,
        workbar_segments,
        services,
        agents,
        sidebar_tabs,
        sidebar_locations,
        sidebar_presets,
        navigation_targets,
        suggested_keybindings,
        settings: declared_settings,
        sidebar_tab_settings,
        placements,
    }
}

fn command_diagnostic(
    command: &NamedCommand,
    placed: Option<&placement::PlacedCommand>,
) -> ExtensionCommandDiagnostic {
    let launches_process = !matches!(&command.action, UserCommandAction::Send(_));
    let launch = match &command.action {
        UserCommandAction::ExecDirect { argv } => {
            ExtensionLaunchDiagnostic::Direct { argv: argv.clone() }
        }
        UserCommandAction::Exec { command } => ExtensionLaunchDiagnostic::Shell {
            command: command.clone(),
        },
        UserCommandAction::Send(text) => ExtensionLaunchDiagnostic::Send { text: text.clone() },
        UserCommandAction::Run { command, .. } | UserCommandAction::Popup { command, .. } => {
            ExtensionLaunchDiagnostic::Shell {
                command: command.clone(),
            }
        }
    };
    ExtensionCommandDiagnostic {
        id: command.id.clone(),
        launch,
        cwd: if launches_process {
            "focused-pane"
        } else {
            "focused-pane-input"
        }
        .to_string(),
        injected_env: if launches_process {
            diagnostic_extension_env(&command.env)
        } else {
            BTreeMap::new()
        },
        placement: placed
            .map_or(placement::Placement::Client, |placed| placed.placement)
            .as_str()
            .to_string(),
    }
}

fn service_diagnostic(
    service: &ServiceConfig,
    placed: Option<&placement::PlacedService>,
) -> ExtensionServiceDiagnostic {
    let launch = match &service.launch {
        ServiceLaunch::Direct(argv) => ExtensionLaunchDiagnostic::Direct { argv: argv.clone() },
        ServiceLaunch::Shell(command) => ExtensionLaunchDiagnostic::Shell {
            command: command.clone(),
        },
    };
    ExtensionServiceDiagnostic {
        id: service.name.clone(),
        launch,
        // A placed service starts inside the extension's files on whichever host runs it, so its
        // directory is only meaningful relative to them.
        cwd: placed.map_or_else(
            || service.cwd.clone().unwrap_or_else(|| ".".to_string()),
            |placed| placed.cwd.clone(),
        ),
        restart: match service.restart {
            ServiceRestart::Always => "always",
            ServiceRestart::OnFailure => "on-failure",
            ServiceRestart::Never => "never",
        }
        .to_string(),
        injected_env: diagnostic_extension_env(
            &service
                .env
                .iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect::<Vec<_>>(),
        ),
        configured_env_keys: service
            .env
            .keys()
            .filter(|key| !RESERVED_EXTENSION_ENV.contains(&key.as_str()))
            .cloned()
            .collect(),
        placement: placed
            .map_or(placement::Placement::Client, |placed| placed.placement)
            .as_str()
            .to_string(),
    }
}

fn diagnostic_extension_env(env: &[(String, String)]) -> BTreeMap<String, String> {
    let mut values: BTreeMap<_, _> = env
        .iter()
        .filter(|(key, _)| RESERVED_EXTENSION_ENV.contains(&key.as_str()))
        .cloned()
        .collect();
    values.insert(
        runtime::GENERATION_ENV.to_string(),
        "<assigned-at-load>".to_string(),
    );
    values
}

/// Operating-system names `extension.platforms` accepts, spelled as Rust's
/// [`std::env::consts::OS`] spells them so the comparison is a plain string match and the manifest
/// and the runtime cannot disagree about what "macos" means.
const KNOWN_PLATFORMS: [&str; 5] = ["linux", "macos", "windows", "freebsd", "netbsd"];

/// Reject a platform name nothing will ever match. Getting this wrong is silent otherwise: an
/// extension declaring `darwin` or `win32` simply never loads anywhere, and says nothing about why.
fn validate_platform_names(platforms: &[String], errors: &mut Vec<String>) {
    for platform in platforms {
        if !KNOWN_PLATFORMS.contains(&platform.as_str()) {
            errors.push(format!(
                "unknown `extension.platforms` entry `{platform}` (expected one of {})",
                KNOWN_PLATFORMS.join(", ")
            ));
        }
    }
}

/// Discovery metadata, so it is checked for being a link rather than for reachability. Rozi never
/// opens it; an index and a picker show it to a person who decides.
///
/// Parsed rather than prefix-matched: `https://` passes a `starts_with` test while naming nothing,
/// and a field whose only job is to be shown to someone has to at least be a URL.
fn validate_homepage(homepage: Option<&str>, errors: &mut Vec<String>) {
    let Some(homepage) = homepage else {
        return;
    };
    let usable = url::Url::parse(homepage).is_ok_and(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.host_str().is_some_and(|host| !host.is_empty())
    });
    if !usable {
        errors.push(format!(
            "`extension.homepage` must be an http(s) URL, got `{homepage}`"
        ));
    }
}

/// `None` when this extension declared no platforms, or declared this one.
///
/// Names Rozi does not recognize are ignored here rather than counted as "somewhere else": an
/// extension that wrote `darwin` did not choose to exclude this machine, it made a typo, and
/// [`validate_platform_names`] has already said so in words that name the fix. Reporting it as an
/// incompatibility instead would advise running it on a platform that does not exist.
fn unsupported_platform(platforms: &[String]) -> Option<String> {
    let current = std::env::consts::OS;
    let declared = platforms
        .iter()
        .filter(|platform| KNOWN_PLATFORMS.contains(&platform.as_str()))
        .collect::<Vec<_>>();
    if declared.is_empty() || declared.iter().any(|platform| *platform == current) {
        return None;
    }
    let names = declared
        .iter()
        .map(|platform| platform.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    Some(format!("supports {names} but this is {current}"))
}

/// Parse `min_rozi`, recording a malformed one as a manifest mistake.
///
/// Separate from [`rozi_too_old`] so that validating the field cannot be skipped by an unrelated
/// incompatibility. Folded together, a manifest declaring both a foreign platform and a malformed
/// `min_rozi` short-circuited before this ran, and its typo went unreported.
fn validate_min_rozi(min_rozi: Option<&str>, errors: &mut Vec<String>) -> Option<semver::Version> {
    let declared = min_rozi?;
    match declared.parse::<semver::Version>() {
        Ok(minimum) => Some(minimum),
        Err(_) => {
            errors.push(format!(
                "`extension.min_rozi` must be a version like `0.0.25`, got `{declared}`"
            ));
            None
        }
    }
}

/// `None` when this rozi is new enough, or when the extension declared no usable minimum.
fn rozi_too_old(minimum: Option<&semver::Version>) -> Option<String> {
    let minimum = minimum?;
    let current = env!("CARGO_PKG_VERSION")
        .parse::<semver::Version>()
        .expect("rozi's own version is valid semver");
    (current < *minimum).then(|| format!("needs rozi {minimum} or newer, this is {current}"))
}

fn read_partial_metadata(value: &toml::Value, info: &mut ExtensionInfo) {
    let Some(extension) = value.get("extension").and_then(toml::Value::as_table) else {
        return;
    };
    info.id = extension
        .get("id")
        .and_then(toml::Value::as_str)
        .map(str::to_string);
    info.title = extension
        .get("title")
        .and_then(toml::Value::as_str)
        .map(str::to_string);
    info.description = extension
        .get("description")
        .and_then(toml::Value::as_str)
        .map(str::to_string);
    info.version = extension
        .get("version")
        .and_then(toml::Value::as_str)
        .map(str::to_string);
    info.api = extension
        .get("api")
        .and_then(toml::Value::as_integer)
        .and_then(|api| u32::try_from(api).ok());
    info.min_rozi = extension
        .get("min_rozi")
        .and_then(toml::Value::as_str)
        .map(str::to_string);
    info.homepage = extension
        .get("homepage")
        .and_then(toml::Value::as_str)
        .map(str::to_string);
    info.screenshots = extension
        .get("screenshots")
        .and_then(toml::Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(toml::Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    info.platforms = extension
        .get("platforms")
        .and_then(toml::Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(toml::Value::as_str)
                .map(|platform| platform.trim().to_ascii_lowercase())
                .collect()
        })
        .unwrap_or_default();
}

fn clean_optional(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ServiceLaunch, SettingValue};
    use std::path::PathBuf;

    fn write_manifest(root: &Path, directory: &str, text: &str) -> PathBuf {
        let dir = root.join(directory);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("extension.toml"), text).unwrap();
        dir
    }

    fn write_program(directory: &Path, relative: &str) {
        let path = directory.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "exit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut permissions = std::fs::metadata(&path).unwrap().permissions();
            permissions.set_mode(0o755);
            std::fs::set_permissions(path, permissions).unwrap();
        }
    }

    fn manifest(id: &str, api: &str) -> String {
        format!(
            "[extension]\nid = \"{id}\"\ntitle = \"Git tools\"\nversion = \"0.1.0\"\napi = {api}\n"
        )
    }

    /// Discovery metadata is carried through so an index - or the extensions picker - can show
    /// where an extension runs and where to read about it without cloning the repository first.
    #[test]
    fn discovery_metadata_is_read_from_the_manifest() {
        let temp = tempfile::tempdir().unwrap();
        write_manifest(
            temp.path(),
            "git-tools",
            &format!(
                "{}min_rozi = \"0.0.1\"\nplatforms = [\"Linux\", \"macos\", \"windows\"]\n\
                 homepage = \"https://example.invalid/git-tools\"\n",
                manifest("git-tools", "1")
            ),
        );

        let scan = scan_extensions_in(temp.path());
        let entry = &scan.entries()[0];

        assert_eq!(entry.status, ExtensionStatus::Loaded, "{:?}", entry.errors);
        assert_eq!(entry.min_rozi.as_deref(), Some("0.0.1"));
        assert_eq!(entry.platforms, ["linux", "macos", "windows"]);
        assert_eq!(
            entry.homepage.as_deref(),
            Some("https://example.invalid/git-tools")
        );
    }

    /// An extension that cannot work here says so rather than half-loading. Both reasons produce
    /// `Incompatible`, the same status a mismatched extension API already produces, so nothing
    /// downstream has to learn a new outcome.
    #[test]
    fn an_extension_that_cannot_run_here_is_incompatible() {
        let temp = tempfile::tempdir().unwrap();
        let elsewhere = if std::env::consts::OS == "linux" {
            "windows"
        } else {
            "linux"
        };
        write_manifest(
            temp.path(),
            "elsewhere",
            &format!(
                "{}platforms = [\"{elsewhere}\"]\n",
                manifest("elsewhere", "1")
            ),
        );
        write_manifest(
            temp.path(),
            "from-the-future",
            &format!(
                "{}min_rozi = \"99.0.0\"\n",
                manifest("from-the-future", "1")
            ),
        );

        let scan = scan_extensions_in(temp.path());
        let entries = scan.entries();
        let reason = |id: &str| {
            let entry = entries
                .iter()
                .find(|entry| entry.id.as_deref() == Some(id))
                .expect("extension scanned");
            assert_eq!(entry.status, ExtensionStatus::Incompatible);
            entry.errors.first().cloned().unwrap_or_default()
        };

        assert!(
            reason("elsewhere").contains(elsewhere),
            "{}",
            reason("elsewhere")
        );
        assert!(
            reason("from-the-future").contains("99.0.0"),
            "{}",
            reason("from-the-future")
        );
    }

    /// A platform name nothing matches, or a homepage that is not a link, is a mistake in the
    /// manifest rather than a reason the extension cannot run - so it is reported and the
    /// extension is not quietly excluded from every machine.
    #[test]
    fn unusable_discovery_metadata_is_reported_as_a_manifest_mistake() {
        let temp = tempfile::tempdir().unwrap();
        write_manifest(
            temp.path(),
            "typos",
            &format!(
                "{}platforms = [\"darwin\"]\nmin_rozi = \"soon\"\nhomepage = \"example.invalid\"\n",
                manifest("typos", "1")
            ),
        );

        let entries = scan_extensions_in(temp.path());
        let entry = &entries.entries()[0];

        assert_eq!(entry.status, ExtensionStatus::Invalid);
        let errors = entry.errors.join("\n");
        assert!(errors.contains("darwin"), "{errors}");
        assert!(errors.contains("min_rozi"), "{errors}");
        assert!(errors.contains("homepage"), "{errors}");
    }

    /// A manifest can be wrong *and* unable to run here at once. The wrongness is the fact about
    /// the extension, so it wins: reporting only the incompatibility would tell the author their
    /// extension runs on a platform that does not exist, which is the thing they got wrong.
    #[test]
    fn a_wrong_manifest_outranks_being_unable_to_run_here() {
        let temp = tempfile::tempdir().unwrap();
        let elsewhere = if std::env::consts::OS == "windows" {
            "linux"
        } else {
            "windows"
        };
        write_manifest(
            temp.path(),
            "both",
            &format!(
                "{}platforms = [\"{elsewhere}\", \"darwin\"]\n",
                manifest("both", "1")
            ),
        );

        let entries = scan_extensions_in(temp.path());
        let entry = &entries.entries()[0];

        assert_eq!(entry.status, ExtensionStatus::Invalid);
        assert!(
            entry.errors.iter().any(|error| error.contains("darwin")),
            "{:?}",
            entry.errors
        );
    }

    /// Whether `min_rozi` is even a version is a fact about the manifest, so it has to be checked
    /// whatever else is true. Evaluating it only as part of the environment verdict meant a
    /// recognized foreign platform short-circuited first and the typo was never reported: the
    /// extension read as merely built for another machine.
    #[test]
    fn a_malformed_min_rozi_is_reported_even_when_the_platform_already_excludes_this_machine() {
        let temp = tempfile::tempdir().unwrap();
        let elsewhere = if std::env::consts::OS == "windows" {
            "linux"
        } else {
            "windows"
        };
        write_manifest(
            temp.path(),
            "both-wrong",
            &format!(
                "{}platforms = [\"{elsewhere}\"]\nmin_rozi = \"soon\"\n",
                manifest("both-wrong", "1")
            ),
        );

        let entries = scan_extensions_in(temp.path());
        let entry = &entries.entries()[0];

        assert_eq!(
            entry.status,
            ExtensionStatus::Invalid,
            "a manifest mistake outranks being built for another machine: {:?}",
            entry.errors
        );
        assert!(
            entry.errors.iter().any(|error| error.contains("min_rozi")),
            "{:?}",
            entry.errors
        );
    }

    /// `homepage` exists to be shown to a person deciding whether to install something, so it has
    /// to name somewhere. A scheme on its own passes a `starts_with` check and names nothing.
    #[test]
    fn a_homepage_has_to_name_a_host() {
        for homepage in ["https://", "http://", "not a url", "ftp://example.invalid"] {
            let temp = tempfile::tempdir().unwrap();
            write_manifest(
                temp.path(),
                "linkless",
                &format!("{}homepage = \"{homepage}\"\n", manifest("linkless", "1")),
            );

            let entries = scan_extensions_in(temp.path());
            assert_eq!(
                entries.entries()[0].status,
                ExtensionStatus::Invalid,
                "accepted {homepage:?}"
            );
        }

        let temp = tempfile::tempdir().unwrap();
        write_manifest(
            temp.path(),
            "linked",
            &format!(
                "{}homepage = \"https://example.invalid/a\"\n",
                manifest("linked", "1")
            ),
        );
        assert_eq!(
            scan_extensions_in(temp.path()).entries()[0].status,
            ExtensionStatus::Loaded
        );
    }

    #[test]
    fn navigation_targets_are_validated_and_contributed_as_static_policy() {
        let temp = tempfile::tempdir().unwrap();
        write_manifest(
            temp.path(),
            "vim-rozi",
            &format!(
                "{}[[navigation_targets]]\nname = \"vim\"\nprograms = [\"vim\", \"nvim\", \"NVIM\"]\n",
                manifest("vim-rozi", "1")
            ),
        );

        let scan = scan_extensions_in(temp.path());
        let entries = scan.entries();
        assert_eq!(entries[0].status, ExtensionStatus::Loaded);
        assert_eq!(entries[0].navigation_targets.len(), 1);
        assert_eq!(entries[0].navigation_targets[0].name, "vim");
        assert_eq!(entries[0].navigation_targets[0].programs, ["vim", "nvim"]);

        let contributions = scan.into_contributions(&[], &Default::default());
        assert_eq!(contributions.navigation_targets.len(), 1);
        assert_eq!(contributions.navigation_targets[0].extension_id, "vim-rozi");
        assert_eq!(contributions.navigation_targets[0].name, "vim");
    }

    #[test]
    fn suggested_keybindings_are_validated_deduplicated_and_contributed() {
        let temp = tempfile::tempdir().unwrap();
        write_manifest(
            temp.path(),
            "vim-rozi",
            &format!(
                "{}[[suggested_keybindings]]\naction = \"smart-focus-left\"\nkey = \"ctrl-h\"\n\
                 [[suggested_keybindings]]\naction = \"smart-focus-left\"\nkey = \"CTRL-H\"\n\
                 [[suggested_keybindings]]\naction = \"smart-focus-down\"\nkey = \"ctrl-j\"\n",
                manifest("vim-rozi", "1")
            ),
        );

        let scan = scan_extensions_in(temp.path());
        let entries = scan.entries();
        let entry = &entries[0];
        assert_eq!(entry.status, ExtensionStatus::Loaded);
        assert_eq!(entry.suggested_keybindings.len(), 2);
        assert_eq!(entry.suggested_keybindings[0].key, "Ctrl+H");
        assert!(
            entry
                .suggested_keybindings
                .iter()
                .all(|binding| binding.status == ExtensionSuggestedKeybindingStatus::Declared)
        );

        let contributions = scan.into_contributions(&[], &Default::default());
        assert_eq!(contributions.suggested_keybindings.len(), 2);
        assert_eq!(
            contributions.suggested_keybindings[0].extension_id,
            "vim-rozi"
        );
    }

    #[test]
    fn unknown_or_non_bindable_suggested_actions_invalidate_the_manifest() {
        for action in ["spawn", "not-an-action"] {
            let temp = tempfile::tempdir().unwrap();
            write_manifest(
                temp.path(),
                "unsafe-keys",
                &format!(
                    "{}[[suggested_keybindings]]\naction = \"{action}\"\nkey = \"ctrl-h\"\n",
                    manifest("unsafe-keys", "1")
                ),
            );
            let entry = scan_extensions_in(temp.path()).entries().remove(0);
            assert_eq!(entry.status, ExtensionStatus::Invalid);
            assert!(
                entry
                    .errors
                    .iter()
                    .any(|error| error.contains("not extension-bindable")),
                "{:?}",
                entry.errors
            );
        }
    }

    #[test]
    fn unparsable_suggested_keys_invalidate_the_manifest() {
        let temp = tempfile::tempdir().unwrap();
        write_manifest(
            temp.path(),
            "bad-key",
            &format!(
                "{}[[suggested_keybindings]]\naction = \"smart-focus-left\"\nkey = \"not a key chord ???\"\n",
                manifest("bad-key", "1")
            ),
        );
        let entry = scan_extensions_in(temp.path()).entries().remove(0);
        assert_eq!(entry.status, ExtensionStatus::Invalid);
        assert!(
            entry
                .errors
                .iter()
                .any(|error| error.contains("unparsable key")),
            "{:?}",
            entry.errors
        );
    }

    #[test]
    fn a_command_can_start_out_of_the_palette() {
        let temp = tempfile::tempdir().unwrap();
        write_manifest(
            temp.path(),
            "tools",
            &format!(
                "{}[[commands]]\nid = \"install\"\nsend = \"x\"\nhidden = true\n\
                 [[commands]]\nid = \"open\"\nsend = \"y\"\n",
                manifest("tools", "1")
            ),
        );
        let scan = scan_extensions_in(temp.path());
        assert_eq!(scan.entries()[0].status, ExtensionStatus::Loaded);
        let contributions = scan.into_contributions(&[], &Default::default());
        let hidden: Vec<_> = contributions
            .commands
            .iter()
            .map(|command| (command.id.as_str(), command.hidden))
            .collect();
        assert_eq!(hidden, [("tools.install", true), ("tools.open", false)]);
    }

    #[test]
    fn an_invalid_navigation_target_invalidates_the_extension_atomically() {
        let temp = tempfile::tempdir().unwrap();
        write_manifest(
            temp.path(),
            "bad-navigation",
            &format!(
                "{}[[commands]]\nid = \"run\"\nsend = \"run\"\n\
                 [[navigation_targets]]\nname = \"vim\"\nprograms = [\"bin/vim\"]\n",
                manifest("bad-navigation", "1")
            ),
        );

        let scan = scan_extensions_in(temp.path());
        let entries = scan.entries();
        let entry = &entries[0];
        assert_eq!(entry.status, ExtensionStatus::Invalid);
        assert!(
            entry
                .errors
                .iter()
                .any(|error| error.contains("must be an executable basename"))
        );
        let contributions = scan.into_contributions(&[], &Default::default());
        assert!(contributions.commands.is_empty());
        assert!(contributions.navigation_targets.is_empty());
    }

    #[test]
    fn stable_manifest_id_is_independent_of_installation_directory() {
        let temp = tempfile::tempdir().unwrap();
        let directory = write_manifest(
            temp.path(),
            "rozi-git-tools",
            &format!(
                "{}[[commands]]\nid = \"branches\"\nexec = [\"./bin/branches\", \"--all\"]\n\
                 [[services]]\nname = \"watch\"\nexec = [\"./bin/watch\"]\n",
                manifest("git-tools", "1")
            ),
        );
        write_program(&directory, "bin/branches");
        write_program(&directory, "bin/watch");

        let scan = scan_extensions_in(temp.path());
        assert_eq!(scan.extensions.len(), 1);
        let entries = scan.entries();
        assert_eq!(entries[0].id.as_deref(), Some("git-tools"));
        assert_eq!(entries[0].status, ExtensionStatus::Loaded);
        assert_eq!(entries[0].commands, ["git-tools.branches"]);
        assert_eq!(entries[0].services, ["git-tools.watch"]);
        assert_eq!(entries[0].path, directory.display().to_string());

        let contributions = scan.into_contributions(&[], &Default::default());
        let (commands, services, active, runtime, warnings) = (
            contributions.commands,
            contributions.services,
            contributions.active_ids,
            contributions.runtime,
            contributions.warnings,
        );
        assert!(warnings.is_empty(), "{warnings:?}");
        assert!(active.contains("git-tools"));
        assert!(runtime.contains_key("git-tools"));
        assert_eq!(commands[0].id, "git-tools.branches");
        assert_eq!(commands[0].category, "Git tools");
        assert!(
            commands[0]
                .env
                .iter()
                .any(|(key, value)| key == "ROZI_EXTENSION" && value == "git-tools")
        );
        let command = match &commands[0].action {
            super::super::schema::UserCommandAction::ExecDirect { argv } => argv,
            other => panic!("unexpected action: {other:?}"),
        };
        assert!(
            Path::new(&command[0]).ends_with(Path::new("rozi-git-tools/bin/branches")),
            "{command:?}"
        );
        assert_eq!(services[0].name, "git-tools.watch");
        assert_eq!(
            services[0].cwd.as_deref(),
            Some(directory.display().to_string().as_str())
        );
        assert!(matches!(
            &services[0].launch,
            ServiceLaunch::Direct(argv)
                if Path::new(&argv[0]).ends_with(Path::new("rozi-git-tools/bin/watch"))
        ));
        assert_eq!(
            services[0].env.get("ROZI_EXTENSION").map(String::as_str),
            Some("git-tools")
        );
        assert_eq!(
            services[0]
                .env
                .get("ROZI_EXTENSION_DIR")
                .map(String::as_str),
            Some(directory.display().to_string().as_str())
        );
    }

    #[test]
    fn every_api_compatibility_case_is_diagnostic_and_non_contributing() {
        let temp = tempfile::tempdir().unwrap();
        write_manifest(temp.path(), "missing", &manifest("missing", "\"oops\""));
        write_manifest(temp.path(), "old", &manifest("old", "0"));
        write_manifest(temp.path(), "future", &manifest("future", "2"));
        write_manifest(
            temp.path(),
            "no-api",
            "[extension]\nid = \"no-api\"\nversion = \"1.0.0\"\n",
        );

        let scan = scan_extensions_in(temp.path());
        let entries = scan.entries();
        let by_id = |id: &str| {
            entries
                .iter()
                .find(|entry| entry.id.as_deref() == Some(id))
                .unwrap()
        };
        assert_eq!(by_id("old").status, ExtensionStatus::Incompatible);
        assert_eq!(by_id("future").status, ExtensionStatus::Incompatible);
        assert!(by_id("old").errors[0].contains("supports API 1"));
        assert_eq!(by_id("no-api").status, ExtensionStatus::Invalid);
        assert!(by_id("no-api").errors[0].contains("extension.api"));
        let malformed = entries
            .iter()
            .find(|entry| Path::new(&entry.path).ends_with("missing"))
            .unwrap();
        assert_eq!(malformed.status, ExtensionStatus::Invalid);
        assert!(malformed.errors[0].contains("invalid extension.toml"));
        let contributions = scan.into_contributions(&[], &Default::default());
        let (commands, services, active) = (
            contributions.commands,
            contributions.services,
            contributions.active_ids,
        );
        assert!(commands.is_empty());
        assert!(services.is_empty());
        assert!(active.is_empty());
    }

    #[test]
    fn extension_agents_are_namespaced_contributions() {
        let temp = tempfile::tempdir().unwrap();
        write_manifest(
            temp.path(),
            "rozi-mytool",
            &format!(
                "{}[[agents]]\nid = \"mytool\"\nlabel = \"My Tool\"\n\
                 match = {{ names = [\"mytool\"] }}\n\
                 [[agents.states]]\nstate = \"blocked\"\n\
                 screen = {{ any_of = [\"approve? (a/d)\"] }}\n",
                manifest("mytool", "1")
            ),
        );
        let scan = scan_extensions_in(temp.path());
        assert_eq!(scan.entries()[0].status, ExtensionStatus::Loaded);
        assert_eq!(scan.entries()[0].agents, ["mytool.mytool"]);

        let contributions = scan.into_contributions(&[], &Default::default());
        assert_eq!(contributions.agents.len(), 1);
        assert_eq!(contributions.agents[0].id(), "mytool.mytool");
        assert_eq!(contributions.agents[0].label(), "My Tool");
        let catalog = crate::agent_detection::AgentCatalog::with_definitions(contributions.agents);
        assert_eq!(
            catalog.by_name("mytool").map(|agent| agent.id()),
            Some("mytool.mytool")
        );
    }

    #[test]
    fn an_invalid_agent_definition_invalidates_the_whole_extension() {
        let temp = tempfile::tempdir().unwrap();
        write_manifest(
            temp.path(),
            "rozi-broken",
            &format!(
                "{}[[commands]]\nid = \"ok\"\nsend = \"hi\"\n\
                 [[agents]]\nid = \"Bad Id\"\nmatch = {{ names = [\"x\"] }}\n",
                manifest("broken", "1")
            ),
        );
        let scan = scan_extensions_in(temp.path());
        let entry = &scan.entries()[0];
        assert_eq!(entry.status, ExtensionStatus::Invalid);
        assert!(
            entry
                .errors
                .iter()
                .any(|error| error.contains("invalid id")),
            "{:?}",
            entry.errors
        );
        let contributions = scan.into_contributions(&[], &Default::default());
        assert!(
            contributions.commands.is_empty(),
            "one bad agent invalidates the extension atomically, commands included"
        );
        assert!(contributions.agents.is_empty());
    }

    #[test]
    fn invalid_and_reserved_ids_are_rejected() {
        for (index, id) in ["", "Bad", "has.dot", "has space", "../escape", "rozi"]
            .into_iter()
            .enumerate()
        {
            let temp = tempfile::tempdir().unwrap();
            write_manifest(
                temp.path(),
                &format!("candidate-{index}"),
                &manifest(id, "1"),
            );
            let entry = scan_extensions_in(temp.path()).entries().remove(0);
            assert_eq!(entry.status, ExtensionStatus::Invalid, "{id:?}");
            assert!(!entry.errors.is_empty(), "{id:?}");
        }
    }

    #[test]
    fn duplicate_ids_invalidate_every_ambiguous_installation() {
        let temp = tempfile::tempdir().unwrap();
        write_manifest(temp.path(), "one", &manifest("same", "1"));
        write_manifest(temp.path(), "two", &manifest("same", "1"));
        let scan = scan_extensions_in(temp.path());
        let one = temp.path().join("one").display().to_string();
        let two = temp.path().join("two").display().to_string();
        assert!(scan.entries().iter().all(|entry| {
            entry.status == ExtensionStatus::Duplicate
                && entry.errors[0].contains(&one)
                && entry.errors[0].contains(&two)
        }));
        let contributions = scan.into_contributions(&[], &Default::default());
        let (commands, services, active) = (
            contributions.commands,
            contributions.services,
            contributions.active_ids,
        );
        assert!(commands.is_empty());
        assert!(services.is_empty());
        assert!(active.is_empty());
    }

    #[test]
    fn disabled_extension_remains_visible_but_contributes_nothing() {
        let temp = tempfile::tempdir().unwrap();
        write_manifest(
            temp.path(),
            "docker-install",
            &format!(
                "{}[[sidebar_tabs]]\nname = \"agents\"\nlabel = \"Agents\"\n\
                 entries = [{{ label = \"rozi\", run = \"claude\" }}]\n",
                manifest("docker", "1")
            ),
        );
        let mut scan = scan_extensions_in(temp.path());
        scan.apply_disabled(&["docker".to_string()]);
        assert_eq!(scan.entries()[0].status, ExtensionStatus::Disabled);
        let contributions = scan.into_contributions(&["docker".to_string()], &Default::default());
        assert!(contributions.commands.is_empty());
        assert!(contributions.services.is_empty());
        assert!(contributions.agents.is_empty());
        assert!(contributions.active_ids.is_empty());
        assert!(contributions.warnings.is_empty());
        // Disabling withdraws its tab but keeps the extension in `installed_ids`, which is what
        // lets a sidebar placement naming that tab survive until the extension is really gone.
        assert!(contributions.sidebar_tabs.is_empty());
        assert!(contributions.installed_ids.contains("docker"));
    }

    #[test]
    fn one_bad_extension_does_not_hide_sorted_neighbors() {
        let temp = tempfile::tempdir().unwrap();
        write_manifest(temp.path(), "z-good", &manifest("z-good", "1"));
        write_manifest(temp.path(), "a-broken", "not toml");
        write_manifest(temp.path(), "m-good", &manifest("m-good", "1"));
        let entries = scan_extensions_in(temp.path()).entries();
        assert!(Path::new(&entries[0].path).ends_with("a-broken"));
        assert!(Path::new(&entries[1].path).ends_with("m-good"));
        assert!(Path::new(&entries[2].path).ends_with("z-good"));
        assert_eq!(entries[0].status, ExtensionStatus::Invalid);
        assert_eq!(entries[1].status, ExtensionStatus::Loaded);
        assert_eq!(entries[2].status, ExtensionStatus::Loaded);
    }

    #[test]
    fn duplicate_members_reserved_env_and_missing_paths_invalidate_atomically() {
        let temp = tempfile::tempdir().unwrap();
        write_manifest(
            temp.path(),
            "bad",
            &format!(
                "{}[[commands]]\nid = \"same\"\nexec = [\"./missing\"]\n\
                 [[commands]]\nid = \"same\"\nsend = \"x\"\n\
                 [[services]]\nname = \"watch\"\nexec = [\"./missing-service\"]\n\
                 [services.env]\nROZI_EXTENSION = \"spoof\"\nROZI_TERMINAL = \"1\"\n\
                 [[services]]\nname = \"watch\"\nshell = \"echo ok\"\n",
                manifest("bad-tools", "1")
            ),
        );
        let entry = scan_extensions_in(temp.path()).entries().remove(0);
        assert_eq!(entry.status, ExtensionStatus::Invalid);
        let errors = entry.errors.join("\n");
        assert!(errors.contains("duplicate command"));
        assert!(errors.contains("duplicate service"));
        assert!(errors.contains("reserved environment variable `ROZI_EXTENSION`"));
        assert!(errors.contains("reserved environment variable `ROZI_TERMINAL`"));
        assert!(errors.contains("unavailable"));
    }

    #[test]
    fn missing_path_program_is_reported_before_launch() {
        let temp = tempfile::tempdir().unwrap();
        write_manifest(
            temp.path(),
            "missing-program",
            &format!(
                "{}[[commands]]\nid = \"open\"\nexec = [\"rozi-program-that-does-not-exist-42\"]\n",
                manifest("missing-program", "1")
            ),
        );
        let entry = scan_extensions_in(temp.path()).entries().remove(0);
        assert_eq!(entry.status, ExtensionStatus::Invalid);
        assert!(entry.errors.iter().any(|error| {
            error.contains("executable `rozi-program-that-does-not-exist-42` was not found on PATH")
        }));
    }

    #[cfg(unix)]
    #[test]
    fn declared_exec_requires_an_executable_file() {
        let temp = tempfile::tempdir().unwrap();
        let directory = write_manifest(
            temp.path(),
            "not-executable",
            &format!(
                "{}[[commands]]\nid = \"open\"\nexec = [\"./bin/open\"]\n",
                manifest("tools", "1")
            ),
        );
        let program = directory.join("bin/open");
        std::fs::create_dir_all(program.parent().unwrap()).unwrap();
        std::fs::write(program, "exit 0\n").unwrap();

        let entry = scan_extensions_in(temp.path()).entries().remove(0);
        assert_eq!(entry.status, ExtensionStatus::Invalid);
        assert!(
            entry
                .errors
                .iter()
                .any(|error| error.contains("is not executable"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlink_installations_use_the_lexical_extension_directory() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let payload = tempfile::tempdir().unwrap();
        write_manifest(payload.path(), "payload", &manifest("linked", "1"));
        let link = temp.path().join("friendly-name");
        symlink(payload.path().join("payload"), &link).unwrap();
        let entry = scan_extensions_in(temp.path()).entries().remove(0);
        assert_eq!(entry.status, ExtensionStatus::Loaded);
        assert_eq!(entry.path, link.display().to_string());
    }

    #[cfg(unix)]
    #[test]
    fn broken_symlink_is_a_diagnostic_candidate() {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().unwrap();
        symlink(
            temp.path().join("missing-target"),
            temp.path().join("broken"),
        )
        .unwrap();

        let entries = scan_extensions_in(temp.path()).entries();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].status, ExtensionStatus::Invalid);
        assert!(
            entries[0]
                .errors
                .iter()
                .any(|error| error.contains("could not read extension.toml"))
        );
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn non_utf8_installation_is_a_diagnostic_candidate() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;

        let temp = tempfile::tempdir().unwrap();
        let non_utf8 = temp
            .path()
            .join(OsString::from_vec(b"non-utf8-\xff".to_vec()));
        std::fs::create_dir_all(&non_utf8).unwrap();
        std::fs::write(non_utf8.join("extension.toml"), manifest("non-utf8", "1")).unwrap();

        let entries = scan_extensions_in(temp.path()).entries();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].status, ExtensionStatus::Invalid);
        assert!(
            entries
                .iter()
                .flat_map(|entry| &entry.errors)
                .any(|error| error.contains("not valid UTF-8"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_manifest_is_reported_when_permissions_are_enforced() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let directory = write_manifest(temp.path(), "private", &manifest("private", "1"));
        let manifest_path = directory.join("extension.toml");
        std::fs::set_permissions(&manifest_path, std::fs::Permissions::from_mode(0o0)).unwrap();
        if std::fs::read_to_string(&manifest_path).is_err() {
            let entry = scan_extensions_in(temp.path()).entries().remove(0);
            assert_eq!(entry.status, ExtensionStatus::Invalid);
            assert!(entry.errors[0].contains("could not read extension.toml"));
        }
        std::fs::set_permissions(manifest_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn windows_relative_program_paths_resolve_against_installation_directory() {
        let temp = tempfile::tempdir().unwrap();
        let directory = write_manifest(
            temp.path(),
            "windows",
            &format!(
                "{}[[commands]]\nid = \"open\"\nexec = [\".\\\\bin\\\\open.cmd\"]\n",
                manifest("windows-tools", "1")
            ),
        );
        write_program(&directory, "bin/open.cmd");
        let info = scan_extensions_in(temp.path()).entries().remove(0);
        assert_eq!(info.status, ExtensionStatus::Loaded);
        assert!(info.command_paths["windows-tools.open"].ends_with(r"bin\open.cmd"));
    }

    #[test]
    fn missing_root_is_an_empty_success() {
        let temp = tempfile::tempdir().unwrap();
        let scan = scan_extensions_in(&temp.path().join("not-created"));
        assert!(scan.extensions.is_empty());
        assert!(scan.root_errors.is_empty());
    }

    #[test]
    fn canonical_example_extensions_validate_as_third_party_checkouts() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/extensions");
        for directory in [
            "git-tools",
            "file-tools",
            "activity-dashboard",
            "pr-dashboard",
            "docker",
            "ssh-tools",
            "agent-activity",
            "hello",
            "project-status",
            "agent-board",
            "test-loop",
        ] {
            let extension = check_extension(&root.join(directory));
            assert_eq!(
                extension.info.status,
                ExtensionStatus::Loaded,
                "{directory}: {:?}",
                extension.info.errors
            );
        }
    }

    #[test]
    fn golden_manifest_fixtures_cover_valid_invalid_and_api_compatibility_contracts() {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/extensions");
        for (bucket, expected) in [
            ("valid", ExtensionStatus::Loaded),
            ("invalid", ExtensionStatus::Invalid),
        ] {
            for entry in std::fs::read_dir(fixtures.join(bucket)).unwrap() {
                let path = entry.unwrap().path();
                let info = check_extension(&path).info;
                if path.ends_with("incompatible-api") {
                    assert_eq!(info.status, ExtensionStatus::Incompatible, "{path:?}");
                } else {
                    assert_eq!(info.status, expected, "{path:?}: {:?}", info.errors);
                }
            }
        }

        let schema: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(
                Path::new(env!("CARGO_MANIFEST_DIR")).join("schemas/extension.schema.json"),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            schema["properties"]["extension"]["properties"]["api"]["const"],
            EXTENSION_API_VERSION
        );
        assert_eq!(
            schema["properties"]["navigation_targets"]["items"]["required"],
            serde_json::json!(["name", "programs"])
        );
    }

    #[test]
    fn diagnostic_json_exposes_public_ids_and_structured_status() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/extensions");
        let info = check_extension(&root.join("git-tools")).info;
        let json = serde_json::to_value(&info).unwrap();
        assert_eq!(json["status"], "loaded");
        assert_eq!(json["enabled"], true);
        assert_eq!(json["api"], EXTENSION_API_VERSION);
        assert_eq!(json["commands"][0], "git-tools.branches");
        assert!(!json.to_string().contains("command.git-tools"));
    }

    #[test]
    fn discovery_transition_matrix_has_exact_enabled_contributions() {
        let temp = tempfile::tempdir().unwrap();
        let directory = write_manifest(
            temp.path(),
            "install-a",
            &format!(
                "{}[[commands]]\nid = \"one\"\nsend = \"one\"\n",
                manifest("matrix", "1")
            ),
        );
        let loaded = scan_extensions_in(temp.path());
        assert_eq!(loaded.entries()[0].status, ExtensionStatus::Loaded);
        assert_eq!(loaded.entries()[0].commands, ["matrix.one"]);

        std::fs::write(
            directory.join("extension.toml"),
            format!(
                "{}[[commands]]\nid = \"two\"\nsend = \"changed\"\n",
                manifest("matrix", "1")
            ),
        )
        .unwrap();
        let changed = scan_extensions_in(temp.path());
        assert_eq!(changed.entries()[0].commands, ["matrix.two"]);

        let contributions = scan_extensions_in(temp.path())
            .into_contributions(&["matrix".to_string()], &Default::default());
        assert!(contributions.commands.is_empty());
        assert!(contributions.active_ids.is_empty());

        std::fs::write(directory.join("extension.toml"), "not toml").unwrap();
        assert_eq!(
            scan_extensions_in(temp.path()).entries()[0].status,
            ExtensionStatus::Invalid
        );

        std::fs::write(directory.join("extension.toml"), manifest("matrix", "2")).unwrap();
        assert_eq!(
            scan_extensions_in(temp.path()).entries()[0].status,
            ExtensionStatus::Incompatible
        );

        std::fs::write(
            directory.join("extension.toml"),
            manifest("renamed-id", "1"),
        )
        .unwrap();
        assert_eq!(
            scan_extensions_in(temp.path()).entries()[0].id.as_deref(),
            Some("renamed-id")
        );

        let moved = temp.path().join("install-b");
        std::fs::rename(&directory, &moved).unwrap();
        let moved_entry = scan_extensions_in(temp.path()).entries().remove(0);
        assert_eq!(moved_entry.id.as_deref(), Some("renamed-id"));
        assert!(Path::new(&moved_entry.path).ends_with("install-b"));
        assert_eq!(moved_entry.status, ExtensionStatus::Loaded);

        write_manifest(temp.path(), "install-c", &manifest("renamed-id", "1"));
        assert!(
            scan_extensions_in(temp.path())
                .entries()
                .iter()
                .all(|entry| entry.status == ExtensionStatus::Duplicate)
        );
        std::fs::remove_dir_all(temp.path().join("install-c")).unwrap();
        assert_eq!(
            scan_extensions_in(temp.path()).entries()[0].status,
            ExtensionStatus::Loaded
        );

        std::fs::remove_dir_all(moved).unwrap();
        assert!(scan_extensions_in(temp.path()).extensions.is_empty());
    }

    #[test]
    fn invalid_workbar_segments_reject_the_whole_extension() {
        let temp = tempfile::tempdir().unwrap();
        let base = format!(
            "{}[[workbar_segments]]\nname='one'\ncommand='true'\n",
            manifest("tools", "1")
        );
        for invalid in [
            "name='Two'\ncommand='true'",
            "name='one'\ncommand='true'",
            "name='two'\ncommand=' '",
            "name='two'\ncommand='true'\ninterval=4",
            "name='two'\ncommand='true'\ncolor='blue'",
            "name='two'\ncommand='true'\nplacement='client'",
            "name='two'\ncommand='true'\n[[workbar_segments]]\nname='three'\ncommand='true'",
        ] {
            write_manifest(
                temp.path(),
                "tools",
                &format!("{base}[[workbar_segments]]\n{invalid}"),
            );
            let scan = scan_extensions_in(temp.path());
            assert_eq!(
                scan.entries()[0].status,
                ExtensionStatus::Invalid,
                "{invalid}"
            );
            assert!(
                scan.into_contributions(&[], &Default::default())
                    .workbar_segments
                    .is_empty()
            );
        }
    }

    #[test]
    fn sidebar_tabs_are_namespaced_and_contributed_like_commands() {
        let temp = tempfile::tempdir().unwrap();
        write_manifest(
            temp.path(),
            "git-tools",
            &format!(
                "{}[[sidebar_tabs]]\nname = \"agents\"\nlabel = \"Agents\"\nentries = [\n\
                 {{ label = \"rozi\", group = \"claude\", run = \"claude\" }},\n\
                 ]\n",
                manifest("git-tools", "1")
            ),
        );

        let scan = scan_extensions_in(temp.path());
        let entries = scan.entries();
        assert_eq!(entries[0].status, ExtensionStatus::Loaded);
        assert_eq!(entries[0].sidebar_tabs, ["git-tools.agents"]);

        let contributions = scan.into_contributions(&[], &Default::default());
        assert!(
            contributions.warnings.is_empty(),
            "{:?}",
            contributions.warnings
        );
        assert_eq!(contributions.sidebar_tabs.len(), 1);
        assert_eq!(
            contributions.sidebar_tabs[0].id(),
            super::super::schema::SidebarTabId::new("git-tools.agents")
        );
        assert!(contributions.installed_ids.contains("git-tools"));
    }

    /// A tab that cannot be built takes the extension down with it, the same as a malformed command
    /// or service — an extension is either wholly trustworthy or not loaded.
    #[test]
    fn a_malformed_sidebar_tab_invalidates_the_extension() {
        let temp = tempfile::tempdir().unwrap();
        write_manifest(
            temp.path(),
            "broken",
            &format!(
                "{}[[sidebar_tabs]]\nname = \"tasks\"\nlabel = \"Tasks\"\n",
                manifest("broken", "1")
            ),
        );
        let entry = scan_extensions_in(temp.path()).entries().remove(0);
        assert_eq!(entry.status, ExtensionStatus::Invalid);
        assert!(entry.sidebar_tabs.is_empty());
        assert!(
            entry
                .errors
                .iter()
                .any(|error| error
                    .contains("exactly one of `entries`, `command`, or `stream = true`")),
            "{:?}",
            entry.errors
        );
    }

    /// Settings travel to the process as one JSON environment variable, and because that variable is
    /// part of the command and service environment, changing a setting is a process-facing change:
    /// the fingerprint moves and the generation rotates, restarting whatever was reading the old
    /// value. A metadata edit still must not.
    #[test]
    fn settings_reach_the_process_environment_and_move_the_runtime_fingerprint() {
        let temp = tempfile::tempdir().unwrap();
        write_manifest(
            temp.path(),
            "tasks",
            &format!(
                "{}[[commands]]\nid = \"run\"\nsend = \"run\"\n\
                 [[services]]\nname = \"watch\"\nshell = \"watch\"\n\
                 [settings]\nrunner = \"auto\"\nrows = 50\n",
                manifest("tasks", "1")
            ),
        );
        let entry = scan_extensions_in(temp.path()).entries().remove(0);
        assert_eq!(entry.status, ExtensionStatus::Loaded);
        assert_eq!(
            entry.settings["runner"],
            SettingValue::String("auto".to_string())
        );

        let defaults = scan_extensions_in(temp.path()).into_contributions(&[], &Default::default());
        let value = |contributions: &contributions::ExtensionContributions| {
            contributions.commands[0]
                .env
                .iter()
                .find(|(key, _)| key == SETTINGS_ENV)
                .map(|(_, value)| value.clone())
                .expect("settings reach the command environment")
        };
        assert_eq!(value(&defaults), r#"{"rows":50,"runner":"auto"}"#);
        assert_eq!(
            defaults.services[0].env[SETTINGS_ENV],
            r#"{"rows":50,"runner":"auto"}"#
        );

        let user: BTreeMap<String, toml::Value> = [(
            "tasks".to_string(),
            toml::from_str::<toml::Value>("runner = \"just\"").unwrap(),
        )]
        .into_iter()
        .collect();
        let overridden = scan_extensions_in(temp.path()).into_contributions(&[], &user);
        assert!(overridden.warnings.is_empty(), "{:?}", overridden.warnings);
        assert_eq!(value(&overridden), r#"{"rows":50,"runner":"just"}"#);
        assert_ne!(
            defaults.runtime["tasks"], overridden.runtime["tasks"],
            "a changed setting is a process-facing change"
        );
    }

    /// A service is a long-lived process, so an update that changes only its script must restart
    /// it, while a version or interpreter-cache change must not.
    #[test]
    fn editing_a_service_script_moves_the_runtime_fingerprint() {
        let temp = tempfile::tempdir().unwrap();
        write_manifest(
            temp.path(),
            "tasks",
            &format!(
                "{}[[services]]\nname = \"watch\"\nexec = [\"./bin/watch\"]\n",
                manifest("tasks", "1")
            ),
        );
        write_program(&temp.path().join("tasks"), "bin/watch");
        let fingerprint = |temp: &tempfile::TempDir| {
            scan_extensions_in(temp.path())
                .into_contributions(&[], &Default::default())
                .runtime["tasks"]
                .clone()
        };
        let before = fingerprint(&temp);

        let cache = temp.path().join("tasks/__pycache__");
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::write(cache.join("watch.pyc"), b"cache").unwrap();
        assert_eq!(
            fingerprint(&temp),
            before,
            "an interpreter cache is not code"
        );

        write_manifest(
            temp.path(),
            "tasks",
            &format!(
                "{}[[services]]\nname = \"watch\"\nexec = [\"./bin/watch\"]\n",
                manifest("tasks", "1").replace("0.1.0", "0.2.0")
            ),
        );
        assert_eq!(fingerprint(&temp), before, "a version bump is not code");

        std::fs::write(temp.path().join("tasks/bin/watch"), "#!/bin/sh\necho new\n").unwrap();
        assert_ne!(fingerprint(&temp), before, "a changed script is");
    }

    #[test]
    fn settings_report_unknown_keys_wrong_types_and_orphan_tables() {
        let temp = tempfile::tempdir().unwrap();
        write_manifest(
            temp.path(),
            "tasks",
            &format!("{}[settings]\nrows = 50\n", manifest("tasks", "1")),
        );
        let user: BTreeMap<String, toml::Value> = [
            (
                "tasks".to_string(),
                toml::from_str::<toml::Value>("rows = \"many\"\nnope = 1").unwrap(),
            ),
            (
                "not-installed".to_string(),
                toml::from_str::<toml::Value>("anything = 1").unwrap(),
            ),
        ]
        .into_iter()
        .collect();
        let warnings = scan_extensions_in(temp.path())
            .into_contributions(&[], &user)
            .warnings;
        assert_eq!(warnings.len(), 3, "{warnings:?}");
        assert!(warnings.iter().any(|w| w.contains("no setting `nope`")));
        assert!(warnings.iter().any(|w| w.contains("is string")));
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("no installed extension"))
        );
    }

    #[test]
    fn user_extension_config_parser_keeps_disabled_ids_and_raw_setting_tables() {
        let parsed = parse_user_extension_config(
            "[extensions]\n\
             disabled = [\"git-tools\"]\n\
             [extensions.tasks]\n\
             runner = \"just\"\n\
             rows = 50\n",
        )
        .expect("extension config parses");
        assert_eq!(parsed.disabled, ["git-tools"]);
        assert_eq!(parsed.settings["tasks"]["runner"].as_str(), Some("just"));
        assert_eq!(parsed.settings["tasks"]["rows"].as_integer(), Some(50));
        let with_unknown_top_level = parse_user_extension_config(
            "unknown_top_level = true\n[extensions]\ndisabled = [\"tasks\"]\n",
        )
        .expect("unknown keys do not block reading [extensions]");
        assert_eq!(with_unknown_top_level.disabled, ["tasks"]);
    }

    /// A setting Rozi cannot carry is the extension's bug, not the user's, so it fails at load the
    /// way a malformed command does rather than disappearing quietly.
    #[test]
    fn an_uncarriable_setting_invalidates_the_extension() {
        let temp = tempfile::tempdir().unwrap();
        write_manifest(
            temp.path(),
            "tasks",
            &format!("{}[settings]\nratio = 0.5\n", manifest("tasks", "1")),
        );
        let entry = scan_extensions_in(temp.path()).entries().remove(0);
        assert_eq!(entry.status, ExtensionStatus::Invalid);
        assert!(
            entry.errors.iter().any(|error| error.contains("`ratio`")),
            "{:?}",
            entry.errors
        );
    }

    /// The frozen shape of extension API 1.
    ///
    /// Every key here is a promise (`docs/writing-extensions.md#stability`). Adding one is compatible and
    /// means adding it to this list too; removing or renaming one is not, and needs `api = 2`. The
    /// list is spelled out rather than derived so the diff, not the reader, catches a change.
    #[test]
    fn the_api_1_manifest_surface_is_frozen() {
        let schema: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(
                Path::new(env!("CARGO_MANIFEST_DIR")).join("schemas/extension.schema.json"),
            )
            .unwrap(),
        )
        .unwrap();
        let keys = |value: &serde_json::Value| {
            let mut keys: Vec<String> = value
                .as_object()
                .expect("object schema")
                .keys()
                .cloned()
                .collect();
            keys.sort();
            keys
        };
        let properties = &schema["properties"];
        assert_eq!(
            keys(properties),
            [
                "actions",
                "agents",
                "commands",
                "context_menus",
                "extension",
                "navigation_targets",
                "services",
                "settings",
                "sidebar_presets",
                "sidebar_tabs",
                "suggested_keybindings",
                "workbar_segments"
            ]
        );
        assert_eq!(
            keys(&properties["workbar_segments"]["items"]["properties"]),
            ["color", "command", "interval", "name"]
        );
        assert_eq!(
            keys(&properties["extension"]["properties"]),
            [
                "api",
                "description",
                "homepage",
                "id",
                "min_rozi",
                "platforms",
                "screenshots",
                "title",
                "version"
            ]
        );
        assert_eq!(
            keys(&properties["commands"]["items"]["properties"]),
            ["exec", "id", "key", "label", "placement", "send", "shell"]
        );
        assert_eq!(
            keys(&properties["context_menus"]["items"]["properties"]),
            ["command", "entries", "label", "name", "on", "stream"]
        );
        assert_eq!(
            keys(&properties["services"]["items"]["properties"]),
            [
                "cwd",
                "env",
                "exec",
                "name",
                "placement",
                "restart",
                "session_scope",
                "shell"
            ]
        );
        assert_eq!(
            keys(&properties["navigation_targets"]["items"]["properties"]),
            ["name", "programs"]
        );
        assert_eq!(
            keys(&properties["suggested_keybindings"]["items"]["properties"]),
            ["action", "key"]
        );
        assert_eq!(
            properties["suggested_keybindings"]["items"]["required"],
            serde_json::json!(["action", "key"])
        );
        assert_eq!(
            properties["suggested_keybindings"]["items"]["properties"]["action"]["enum"],
            serde_json::json!(crate::commands::extension_bindable_action_ids())
        );
        assert_eq!(
            keys(&properties["sidebar_tabs"]["items"]["properties"]),
            [
                "command",
                "entries",
                "group_prefix",
                "interval",
                "label",
                "name",
                "on_click",
                "placement",
                "settings",
                "suggested_location"
            ]
        );
        assert_eq!(
            keys(&properties["settings"]["additionalProperties"]["oneOf"][1]["properties"]),
            ["choices", "default", "description", "label", "max", "min"]
        );
        assert_eq!(
            keys(
                &properties["sidebar_tabs"]["items"]["properties"]["entries"]["items"]["properties"]
            ),
            ["group", "keep_open", "label", "popup", "run", "send"]
        );
        // The environment every extension process is promised, and the API and diagnostics
        // generations that describe the whole contract.
        assert_eq!(
            RESERVED_EXTENSION_ENV,
            [
                "ROZI_EXTENSION",
                "ROZI_EXTENSION_DIR",
                "ROZI_EXTENSION_STATE_DIR",
                "ROZI_EXTENSION_CONFIG",
                "ROZI_EXTENSION_GENERATION"
            ]
        );
        assert_eq!(SESSION_NAME_ENV, "ROZI_SESSION_NAME");
        assert_eq!(EXTENSION_API_VERSION, 1);
        assert_eq!(EXTENSION_DIAGNOSTICS_SCHEMA_VERSION, 1);
    }

    /// A contributed tab is neither a command nor a service, so nothing else would tell it where it
    /// lives or what the user configured. `{extension_dir}` is substituted into its command lines,
    /// and the same environment a command receives rides along for the process behind them.
    #[test]
    fn a_sidebar_tab_is_told_where_it_lives_and_what_the_user_configured() {
        let temp = tempfile::tempdir().unwrap();
        let directory = write_manifest(
            temp.path(),
            "tasks",
            &format!(
                "{}[settings]\nrunner = \"just\"\n\
                 [[sidebar_tabs]]\nname = \"list\"\nlabel = \"Tasks\"\n\
                 command = \"python {{extension_dir}}/bin/tasks.py list\"\n\
                 on_click = {{ run = \"python {{extension_dir}}/bin/tasks.py run\" }}\n",
                manifest("tasks", "1")
            ),
        );
        let contributions =
            scan_extensions_in(temp.path()).into_contributions(&[], &Default::default());
        let tab = &contributions.sidebar_tabs[0];
        let crate::config::SidebarTab::Command {
            command, on_click, ..
        } = tab
        else {
            panic!("command tab");
        };
        let expected = directory.display().to_string();
        assert_eq!(*command, format!("python {expected}/bin/tasks.py list"));
        assert!(
            on_click
                .as_ref()
                .is_some_and(|action| action.target().contains(&expected)),
            "on_click keeps its resolved path"
        );
        let env: std::collections::HashMap<_, _> = tab.env().iter().cloned().collect();
        assert_eq!(env["ROZI_EXTENSION"], "tasks");
        assert_eq!(env["ROZI_EXTENSION_DIR"], expected);
        assert_eq!(
            Path::new(&env[STATE_DIR_ENV]),
            crate::platform::paths::extension_state_dir(
                &crate::platform::paths::PlatformEnv::from_process(),
                "tasks"
            )
        );
        assert_eq!(env[SETTINGS_ENV], r#"{"runner":"just"}"#);
    }

    #[test]
    fn a_launch_makes_its_extensions_state_directory_first() {
        let env = |id: &str| {
            vec![
                ("ROZI_EXTENSION".to_string(), id.to_string()),
                ("OTHER".to_string(), "x".to_string()),
            ]
        };
        let state = crate::platform::paths::extension_state_dir(
            &crate::platform::paths::PlatformEnv::from_process(),
            "prepared-probe",
        );
        let _ = std::fs::remove_dir_all(&state);
        let launch = env("prepared-probe");
        prepare_state_dir(launch.iter().map(|(key, value)| (key, value))).unwrap();
        assert!(state.is_dir());
        let plain = [("OTHER".to_string(), "x".to_string())];
        prepare_state_dir(plain.iter().map(|(key, value)| (key, value))).unwrap();
        let escape = env("../escape");
        assert!(prepare_state_dir(escape.iter().map(|(key, value)| (key, value))).is_err());
    }

    fn placed_manifest(id: &str, body: &str) -> String {
        format!("{}{body}", manifest(id, "1"))
    }

    #[test]
    fn actions_are_validated_and_load_on_a_client_they_cannot_run_on() {
        let temp = tempfile::tempdir().unwrap();
        let action = |fields: &str| {
            format!(
                "[[actions]]\nid = \"run\"\ntitle = \"Run\"\nexec = [\"sh\"]\n\
                 args_schema = {{}}\nresult_schema = {{}}\n{fields}"
            )
        };
        let load = |id: &str, head: &str, body: String| {
            write_manifest(temp.path(), id, &format!("{head}{body}"));
            scan_extensions_in(temp.path())
                .extensions
                .into_iter()
                .find(|extension| extension.info.id.as_deref() == Some(id))
                .unwrap()
        };
        let good = load(
            "good",
            &manifest("good", "1"),
            action("concurrency = \"singleton\"\n"),
        );
        assert_eq!(good.info.errors, Vec::<String>::new());
        assert_eq!(good.actions[0].info.id, "good.run");
        assert!(good.actions[0].runs_without_arguments);

        let required = load(
            "required",
            &manifest("required", "1"),
            "[[actions]]\nid = \"run\"\ntitle = \"Run\"\nexec = [\"sh\"]\n\
             args_schema = { type = \"object\", required = [\"a\"] }\nresult_schema = {}\n"
                .to_string(),
        );
        assert!(!required.actions[0].runs_without_arguments);

        for (id, body, expected) in [
            ("client", action("placement = \"client\"\n"), "reserved"),
            ("deadline", action("deadline_ms = 600001\n"), "deadline_ms"),
            (
                "absolute",
                action("").replace("\"sh\"", "\"/bin/sh\""),
                "run",
            ),
            (
                "remote-ref",
                action("").replace(
                    "args_schema = {}",
                    "args_schema = { \"$ref\" = \"https://example.com/s.json\" }",
                ),
                "schema",
            ),
            (
                "twice",
                format!("{}{}", action(""), action("")),
                "duplicate",
            ),
        ] {
            let bad = load(id, &manifest(id, "1"), body);
            assert_eq!(bad.info.status, ExtensionStatus::Invalid, "{id}");
            assert!(
                bad.info.errors.iter().any(|error| error.contains(expected)),
                "{id}: {:?}",
                bad.info.errors
            );
        }

        let foreign_os = if cfg!(windows) { "linux" } else { "windows" };
        let elsewhere = load(
            "elsewhere",
            &format!(
                "{}platforms = [\"{foreign_os}\"]\n",
                manifest("elsewhere", "1")
            ),
            action(""),
        );
        assert_eq!(
            elsewhere.info.status,
            ExtensionStatus::Loaded,
            "{:?}",
            elsewhere.info.errors
        );
        assert!(elsewhere.info.bundle.is_some());
    }

    fn contributions_in(root: &Path) -> contributions::ExtensionContributions {
        scan_extensions_in(root).into_contributions(&[], &BTreeMap::new())
    }

    /// A placed service is the placement runtime's to start, per host. Left in the client's own
    /// service list it would also start here, whatever the manifest asked for.
    #[test]
    fn placed_contributions_are_carried_apart_from_client_ones() {
        let temp = tempfile::tempdir().unwrap();
        let dir = write_manifest(
            temp.path(),
            "sessions",
            &placed_manifest(
                "sessions",
                "[[commands]]\nid = \"here\"\nexec = [\"./bin/run\"]\n\
                 [[commands]]\nid = \"there\"\nexec = [\"./bin/run\", \"{extension_dir}/x\"]\n\
                 placement = \"active-session\"\n\
                 [[services]]\nname = \"watch\"\nexec = [\"definitely-not-on-this-path-rozi\"]\n\
                 placement = \"each-host\"\ncwd = \"bin\"\n\
                 [[sidebar_tabs]]\nname = \"rows\"\nlabel = \"Rows\"\ncommand = \"{extension_dir}/bin/run\"\n\
                 placement = \"active-session\"\n",
            ),
        );
        write_program(&dir, "bin/run");
        let contributions = contributions_in(temp.path());
        assert!(
            contributions.warnings.is_empty(),
            "{:?}",
            contributions.warnings
        );
        assert!(contributions.services.is_empty());
        let placed = &contributions.placements["sessions"];
        assert_eq!(placed.services.len(), 1);
        assert_eq!(placed.services[0].placement, placement::Placement::EachHost);
        assert_eq!(placed.services[0].cwd, "bin");
        assert!(!placed.services[0].env.contains_key("ROZI_EXTENSION_DIR"));
        assert!(!placed.services[0].env.contains_key(STATE_DIR_ENV));
        assert_eq!(placed.services[0].env["ROZI_EXTENSION"], "sessions");
        assert!(placed.commands.contains_key("sessions.there"));
        assert!(!placed.commands.contains_key("sessions.here"));
        assert_eq!(
            placed.commands["sessions.there"].launch,
            placement::LaunchTemplate::Direct(vec![
                "./bin/run".to_string(),
                "{extension_dir}/x".to_string()
            ])
        );
        assert!(
            placed
                .tabs
                .contains_key(&crate::config::SidebarTabId::new("sessions.rows"))
        );
        assert!(crate::extension_runtime::bundle::is_digest(
            placed.bundle_digest()
        ));
        assert_eq!(contributions.commands.len(), 2);
    }

    #[test]
    fn a_service_declares_its_session_scope_only_with_a_placement_that_bounds_it() {
        let scope = |placement: &str, declared: &str| {
            let temp = tempfile::tempdir().unwrap();
            let dir = write_manifest(
                temp.path(),
                "sessions",
                &placed_manifest(
                    "sessions",
                    &format!(
                        "[[services]]\nname = \"watch\"\nexec = [\"./bin/run\"]\n\
                         placement = \"{placement}\"\nsession_scope = \"{declared}\"\n"
                    ),
                ),
            );
            write_program(&dir, "bin/run");
            let contributions = contributions_in(temp.path());
            contributions
                .placements
                .get("sessions")
                .and_then(|placed| placed.services.first())
                .map(|service| service.session_scope)
        };
        use placement::SessionScope;
        assert_eq!(scope("each-host", "attached"), Some(SessionScope::Attached));
        assert_eq!(
            scope("each-session", "attached"),
            Some(SessionScope::Attached)
        );
        assert_eq!(scope("each-host", "active"), Some(SessionScope::Active));
        assert_eq!(scope("active-session", "attached"), None);
        assert_eq!(scope("each-host", "everything"), None);
    }

    #[test]
    fn placement_mistakes_invalidate_the_extension() {
        for (case, body) in [
            (
                "command-each-host",
                "[[commands]]\nid = \"c\"\nshell = \"true\"\nplacement = \"each-host\"\n",
            ),
            (
                "send-placed",
                "[[commands]]\nid = \"c\"\nsend = \"x\"\nplacement = \"active-session\"\n",
            ),
            (
                "absolute-program",
                "[[services]]\nname = \"s\"\nexec = [\"/usr/bin/env\"]\nplacement = \"each-host\"\n",
            ),
            (
                "climbing-program",
                "[[services]]\nname = \"s\"\nexec = [\"./../escape\"]\nplacement = \"each-host\"\n",
            ),
            (
                "absolute-cwd",
                "[[services]]\nname = \"s\"\nshell = \"true\"\ncwd = \"/tmp\"\nplacement = \"each-session\"\n",
            ),
            (
                "launcher-tab",
                "[[sidebar_tabs]]\nname = \"t\"\nentries = [{ label = \"x\", run = \"true\" }]\n\
                 placement = \"active-session\"\n",
            ),
            (
                "unknown",
                "[[services]]\nname = \"s\"\nshell = \"true\"\nplacement = \"everywhere\"\n",
            ),
        ] {
            let temp = tempfile::tempdir().unwrap();
            write_manifest(temp.path(), "broken", &placed_manifest("broken", body));
            let entry = scan_extensions_in(temp.path()).entries().remove(0);
            assert_eq!(entry.status, ExtensionStatus::Invalid, "{case}: {entry:?}");
        }
    }

    /// The client's platform rules out what runs on the client, not what runs on a session host.
    #[test]
    fn an_unsupported_client_still_loads_contributions_placed_on_session_hosts() {
        let other = if std::env::consts::OS == "linux" {
            "windows"
        } else {
            "linux"
        };
        let temp = tempfile::tempdir().unwrap();
        write_manifest(
            temp.path(),
            "remote-only",
            &format!(
                "[extension]\nid = \"remote-only\"\napi = 1\nplatforms = [\"{other}\"]\n\
                 [[commands]]\nid = \"local\"\nshell = \"true\"\n\
                 [[services]]\nname = \"watch\"\nshell = \"true\"\nplacement = \"each-host\"\n"
            ),
        );
        write_manifest(
            temp.path(),
            "client-only",
            &format!(
                "[extension]\nid = \"client-only\"\napi = 1\nplatforms = [\"{other}\"]\n\
                 [[commands]]\nid = \"local\"\nshell = \"true\"\n"
            ),
        );
        let scan = scan_extensions_in(temp.path());
        let entries = scan.entries();
        let status = |id: &str| {
            entries
                .iter()
                .find(|entry| entry.id.as_deref() == Some(id))
                .unwrap()
                .status
        };
        assert_eq!(status("client-only"), ExtensionStatus::Incompatible);
        assert_eq!(status("remote-only"), ExtensionStatus::Loaded);
        let contributions = scan.into_contributions(&[], &BTreeMap::new());
        assert!(contributions.commands.is_empty());
        let placed = &contributions.placements["remote-only"];
        assert!(placed.client_unsupported.is_some());
        assert!(!placed.supports(std::env::consts::OS));
        assert!(placed.supports(other));
    }

    /// A linked extension edited on disk keeps its manifest. Its placed processes still have to
    /// move to the new files, so the edit has to reach the generation.
    #[test]
    fn editing_a_placed_extensions_files_rotates_its_generation() {
        let temp = tempfile::tempdir().unwrap();
        let dir = write_manifest(
            temp.path(),
            "linked",
            &placed_manifest(
                "linked",
                "[[services]]\nname = \"watch\"\nexec = [\"./bin/run\"]\nplacement = \"each-host\"\n",
            ),
        );
        write_program(&dir, "bin/run");
        let load = || {
            let contributions = contributions_in(temp.path());
            crate::config::Config {
                extension_runtime: contributions.runtime,
                extension_placements: contributions.placements,
                ..Default::default()
            }
        };
        let mut first = load();
        let (tokens, _) =
            reconcile_generations(None, &mut first, &std::collections::HashMap::new());
        let mut unchanged = load();
        let (same, retired) = reconcile_generations(Some(&first), &mut unchanged, &tokens);
        assert!(retired.is_empty());
        assert_eq!(same["linked"], tokens["linked"]);

        std::fs::write(dir.join("bin/run"), "exit 1\n").unwrap();
        let mut edited = load();
        assert_ne!(
            edited.extension_placements["linked"].bundle_digest(),
            unchanged.extension_placements["linked"].bundle_digest()
        );
        let (rotated, retired) = reconcile_generations(Some(&unchanged), &mut edited, &same);
        assert!(retired.contains("linked"));
        assert_ne!(rotated["linked"], same["linked"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_placed_extension_with_a_link_out_of_itself_is_invalid() {
        let temp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret"), "key").unwrap();
        let dir = write_manifest(
            temp.path(),
            "leaky",
            &placed_manifest(
                "leaky",
                "[[services]]\nname = \"watch\"\nshell = \"true\"\nplacement = \"each-host\"\n",
            ),
        );
        std::os::unix::fs::symlink(outside.path().join("secret"), dir.join("secret")).unwrap();
        let entry = scan_extensions_in(temp.path()).entries().remove(0);
        assert_eq!(entry.status, ExtensionStatus::Invalid);
        assert!(
            entry
                .errors
                .iter()
                .any(|error| error.contains("points outside the extension")),
            "{:?}",
            entry.errors
        );
    }

    /// A client-run program must exist here; a placed one is looked up on the host running it.
    #[test]
    fn only_client_programs_must_be_on_this_machines_path() {
        let temp = tempfile::tempdir().unwrap();
        write_manifest(
            temp.path(),
            "client",
            &placed_manifest(
                "client",
                "[[services]]\nname = \"s\"\nexec = [\"definitely-not-on-this-path-rozi\"]\n",
            ),
        );
        write_manifest(
            temp.path(),
            "placed",
            &placed_manifest(
                "placed",
                "[[services]]\nname = \"s\"\nexec = [\"definitely-not-on-this-path-rozi\"]\n\
                 placement = \"active-session\"\n",
            ),
        );
        let entries = scan_extensions_in(temp.path()).entries();
        let status = |id: &str| {
            entries
                .iter()
                .find(|entry| entry.id.as_deref() == Some(id))
                .unwrap()
                .status
        };
        assert_eq!(status("client"), ExtensionStatus::Invalid);
        assert_eq!(status("placed"), ExtensionStatus::Loaded);
    }
    #[test]
    fn link_handlers_are_namespaced_process_commands_and_validate_atomically() {
        let temp = tempfile::tempdir().unwrap();
        let text = format!(
            r#"{}
[[commands]]
id = "open"
shell = "echo browser"
[[commands]]
id = "send"
send = "echo danger"
[[link_handlers]]
schemes = ["HTTP", "https"]
command = "open"
"#,
            manifest("browser", "1")
        );
        let directory = write_manifest(temp.path(), "browser", &text);
        let scan = scan_extensions_in(temp.path());
        let info = &scan.entries()[0];
        assert_eq!(info.status, ExtensionStatus::Loaded);
        assert_eq!(info.link_handlers[0].schemes, ["http", "https"]);
        assert_eq!(info.link_handlers[0].command, "browser.open");
        for invalid in [
            text.replace("command = \"open\"", "command = \"missing\""),
            text.replace("command = \"open\"", "command = \"send\""),
            text.replace("command = \"open\"", "command = \"other.open\""),
            text.replace("[\"HTTP\", \"https\"]", "[\"bad:\"]"),
            text.replace("[\"HTTP\", \"https\"]", "[]"),
        ] {
            std::fs::write(directory.join("extension.toml"), invalid).unwrap();
            let contributions =
                scan_extensions_in(temp.path()).into_contributions(&[], &Default::default());
            assert_eq!(contributions.problem_count, 1);
            assert!(contributions.commands.is_empty());
            assert!(contributions.link_handlers.is_empty());
        }
    }

    #[test]
    fn context_menus_run_only_their_own_commands_and_validate_atomically() {
        let temp = tempfile::tempdir().unwrap();
        let text = format!(
            r#"{}
[[commands]]
id = "open"
shell = "true"
[[commands]]
id = "type"
send = "hi"
[[context_menus]]
name = "pick"
label = "Pick"
on = ["pane", "empty-workspace"]
entries = [{{ label = "Open", command = "open" }}, {{ label = "Type", command = "type" }}]
[[context_menus]]
name = "live"
label = "Live"
stream = true
command = "open"
"#,
            manifest("tools", "1")
        );
        let directory = write_manifest(temp.path(), "tools", &text);
        let menus = scan_extensions_in(temp.path())
            .into_contributions(&[], &Default::default())
            .context_menus;
        assert_eq!(menus[0].id, "tools.pick");
        assert_eq!(
            menus[0].on,
            [
                crate::config::MenuTarget::Pane,
                crate::config::MenuTarget::EmptyWorkspace
            ]
        );
        assert_eq!(
            menus[1].content,
            crate::config::MenuContent::Stream {
                command: "tools.open".into()
            }
        );
        for invalid in [
            text.replace("command = \"type\"", "command = \"missing\""),
            text.replace("command = \"type\"", "command = \"other.open\""),
            // A published row reaches its command as environment, which `send` has none of.
            text.replace(
                "stream = true\ncommand = \"open\"",
                "stream = true\ncommand = \"type\"",
            ),
            text.replace("\"empty-workspace\"", "\"everywhere\""),
            text.replace("name = \"live\"", "name = \"pick\""),
            text.replace("stream = true", "entries = []"),
        ] {
            std::fs::write(directory.join("extension.toml"), &invalid).unwrap();
            let contributions =
                scan_extensions_in(temp.path()).into_contributions(&[], &Default::default());
            assert_eq!(contributions.problem_count, 1, "{invalid}");
            assert!(contributions.context_menus.is_empty());
        }
    }

    /// A host's published rows were admitted for the command the menu ran then, so pointing the
    /// menu at another command has to retire the generation that published them.
    #[test]
    fn retargeting_a_stream_menu_retires_the_generation_that_publishes_to_it() {
        let temp = tempfile::tempdir().unwrap();
        let text = format!(
            r#"{}
[[commands]]
id = "placed"
exec = ["python3", "{{extension_dir}}/bin/run.py"]
placement = "active-session"
[[commands]]
id = "client"
exec = ["python3", "{{extension_dir}}/bin/run.py"]
[[context_menus]]
name = "live"
label = "Live"
stream = true
command = "placed"
[[services]]
name = "watch"
exec = ["python3", "{{extension_dir}}/bin/run.py"]
placement = "each-host"
"#,
            manifest("tools", "1")
        );
        let directory = write_manifest(temp.path(), "tools", &text);
        write_program(&directory, "bin/run.py");
        let load = || {
            let contributions =
                scan_extensions_in(temp.path()).into_contributions(&[], &Default::default());
            assert_eq!(
                contributions.problem_count, 0,
                "{:?}",
                contributions.warnings
            );
            crate::config::Config {
                extension_runtime: contributions.runtime,
                ..Default::default()
            }
        };
        let mut before = load();
        let (tokens, _) = reconcile_generations(None, &mut before, &Default::default());
        let (_, retired) = reconcile_generations(Some(&before), &mut load(), &tokens);
        assert!(retired.is_empty(), "nothing changed");
        std::fs::write(
            directory.join("extension.toml"),
            text.replace("command = \"placed\"", "command = \"client\""),
        )
        .unwrap();
        let (_, retired) = reconcile_generations(Some(&before), &mut load(), &tokens);
        assert!(retired.contains("tools"));
    }

    #[test]
    fn docking_contributions_are_declarative_namespaced_and_atomic() {
        let temp = tempfile::tempdir().unwrap();
        let text = format!(
            r#"{}
[[sidebar_tabs]]
name = "jobs"
label = "Jobs"
entries = []
suggested_location = {{ dock = "right", panel = 3 }}
[[sidebar_presets]]
name = "review"
label = "Review"
layout = {{ right = {{ panels = [{{ tabs = ["jobs", "files"], weight = 1.0 }}] }}, hidden = ["jobs"] }}
"#,
            manifest("tools", "1")
        );
        let directory = write_manifest(temp.path(), "tools", &text);
        let contributions =
            scan_extensions_in(temp.path()).into_contributions(&[], &Default::default());
        assert_eq!(contributions.sidebar_locations["tools.jobs"].panel, 3);
        assert_eq!(contributions.sidebar_presets.len(), 1);
        let preset = &contributions.sidebar_presets[0];
        assert_eq!(preset.name, "tools.review");
        assert_eq!(
            preset.layout.location("tools.jobs"),
            Some((crate::config::SidebarPosition::Right, 0))
        );
        assert_eq!(
            preset.layout.location("files"),
            Some((crate::config::SidebarPosition::Right, 0))
        );
        assert_eq!(preset.layout.hidden, ["tools.jobs"]);
        let disabled = scan_extensions_in(temp.path())
            .into_contributions(&["tools".into()], &Default::default());
        assert!(disabled.sidebar_locations.is_empty());
        assert!(disabled.sidebar_presets.is_empty());
        assert!(disabled.sidebar_tabs.is_empty());
        std::fs::write(
            directory.join("extension.toml"),
            text.replace("panel = 3", "panel = 0"),
        )
        .unwrap();
        let invalid = scan_extensions_in(temp.path()).into_contributions(&[], &Default::default());
        assert!(invalid.sidebar_tabs.is_empty());
        assert!(invalid.sidebar_presets.is_empty());
        assert!(invalid.sidebar_locations.is_empty());
        assert_eq!(invalid.problem_count, 1);
    }
}
