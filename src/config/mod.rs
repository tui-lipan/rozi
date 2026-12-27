mod agent_launch;
mod appearance;
mod commands;
mod cursor;
mod desktop_font;
mod extensions;
mod file;
mod input;
mod keymap;
mod links;
pub(crate) mod menus;
mod persist;
mod rules;
mod schema;
mod services;
mod setting_schema;
mod sidebar;
mod theme;
mod theme_colors;
mod unknown_keys;
mod workbar;

pub use agent_launch::{AgentLaunchConfig, CustomAgentLaunch};
pub use appearance::*;
pub use cursor::*;
pub use extensions::placement::{
    ExtensionPlacements, LaunchTemplate, PlacedCommand, PlacedService, PlacedTab, Placement,
    SessionScope, SharedPlacements,
};
pub use extensions::revision as extension_store_revision;
pub use extensions::{
    ACTION_ENV, DiscoverReadiness, EXTENSION_API_VERSION, EXTENSION_DIAGNOSTICS_SCHEMA_VERSION,
    ExtensionCheckDocument, ExtensionCommandDiagnostic, ExtensionInfo, ExtensionLaunchDiagnostic,
    ExtensionLinkHandlerDiagnostic, ExtensionListDocument, ExtensionNavigationTargetDiagnostic,
    ExtensionServiceDiagnostic, ExtensionSettings, ExtensionStatus,
    ExtensionSuggestedKeybindingDiagnostic, ExtensionSuggestedKeybindingStatus, GENERATION_ENV,
    INVOCATION_ENV, SESSION_NAME_ENV, SETTINGS_ENV, STATE_DIR_ENV,
};
pub(crate) use extensions::{
    ActionSchema, DiscoveredExtension, ExtensionAction, ReportKind, ReportRow, ReportSection,
    ReportTone, UserExtensionConfig, apply_suggested_keybinding_resolutions, authoring_hints,
    check_extension, create_extension_scaffold, discover_readiness, extensions_dir_path,
    is_extension_scoped_id, merge_extension_settings, prepare_state_dir, provenance_from_process,
    provenance_is_active, read_user_extension_config, reconcile_generations, report_sections,
    report_text, scan_extensions, scan_extensions_for_cli, scan_extensions_with_user_config,
    validate_extension_installation_id,
};
pub use file::*;
pub use keymap::*;
pub use persist::*;
pub use schema::*;
pub use setting_schema::*;
pub use theme::*;
pub(crate) use theme_colors::ThemeReport;
