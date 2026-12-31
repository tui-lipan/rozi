use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Mutex;

use serde::Deserialize;
use tui_lipan::input::KeyBinding;

use crate::pane::chrome::{PaneBorderMode, PaneTitlebarMode};
use crate::state::{AlertMode, PaneBorderStyle, parse_cap_style};

use super::appearance::{apply_animations, resolve_pane_padding};
use super::commands::build_named_commands;
use super::desktop_font::DesktopFontFileConfig;
use super::input::{apply_input_config, build_key_sources};
use super::keymap::{KeymapOwner, hard_claims, resolve_key_overrides};
use super::rules::{build_hints, build_rules};
use super::schema::*;
use super::sidebar::apply_sidebar_config;
use super::workbar::{
    apply_pane_alert_colors, apply_picker_style_config, apply_workbar_config,
    apply_workbar_style_config,
};

#[derive(Debug)]
pub struct LoadedConfig {
    pub config: Config,
    pub warnings: Vec<String>,
    /// Document-level failure: an unreadable file or invalid TOML. `config` is then the defaults-plus-extensions fallback used at startup; a reload
    /// must keep the last good runtime config instead.
    pub rejected: bool,
}

impl LoadedConfig {
    fn applied(config: Config, warnings: Vec<String>) -> Self {
        Self {
            config,
            warnings,
            rejected: false,
        }
    }

    fn rejected(config: Config, warnings: Vec<String>) -> Self {
        Self {
            config,
            warnings,
            rejected: true,
        }
    }
}

/// Report config warnings on stderr, for processes with no UI of their own (the session server,
/// CLI subcommands). Never call this from the TUI client: its stderr is the terminal it is drawing
/// on, so the text would land inside whichever pane holds the cursor. Use a toast there instead.
pub(crate) fn log_config_warnings(warnings: &[String]) {
    for warning in warnings {
        eprintln!("rozi: {warning}");
    }
}

pub(crate) fn config_warnings_toast(warnings: &[String]) -> Option<(String, String)> {
    match warnings {
        [] => None,
        [one] => Some(("Config warning".to_string(), one.clone())),
        many => Some((
            format!("Config loaded with {} warnings", many.len()),
            many.join("\n"),
        )),
    }
}

/// `shell`/`command_shell` config value: the historical bare string (a program name with no
/// arguments) or an argument-preserving array, e.g. `shell = ["pwsh.exe", "-NoLogo"]`.
#[derive(Debug, Deserialize, Clone)]
#[serde(untagged)]
enum ShellFileValue {
    One(String),
    Many(Vec<String>),
}

impl ShellFileValue {
    fn into_argv(self) -> Vec<String> {
        match self {
            ShellFileValue::One(program) => vec![program],
            ShellFileValue::Many(argv) => argv,
        }
    }
}

/// User `config.toml` schema. Unknown keys and values of the wrong type are reported as warnings
/// rather than rejecting the document; only invalid TOML fails the parse.
#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct FileConfig {
    shell: Option<ShellFileValue>,
    command_shell: Option<ShellFileValue>,
    login_shell: Option<String>,
    shell_integration: ShellIntegrationFileConfig,
    environment: EnvironmentFileConfig,
    cwd: Option<String>,
    scrollback: Option<usize>,
    frame_rate: Option<u16>,
    nerd_icons: Option<bool>,
    window_title: Option<String>,
    desktop: DesktopFileConfig,
    cursor: CursorFileConfig,
    input: InputFileConfig,
    animations: AnimationFileConfig,
    theme: ThemeFileConfig,
    profile: ProfileFileConfig,
    worktrees: WorktreesFileConfig,
    session: SessionFileConfig,
    remote: RemoteFileConfig,
    layout: LayoutFileConfig,
    pane: PaneFileConfig,
    clipboard: ClipboardFileConfig,
    mouse: MouseFileConfig,
    updates: UpdatesFileConfig,
    notifications: NotificationsFileConfig,
    sounds: SoundsFileConfig,
    navigation: NavigationFileConfig,
    confirm: ConfirmFileConfig,
    scratchpad: ScratchpadFileConfig,
    sidebar: SidebarFileConfig,
    workbar: WorkbarFileConfig,
    agents: Vec<crate::agent_detection::AgentSpec>,
    agent_launch: super::agent_launch::AgentLaunchFileConfig,
    rules: Vec<RuleFileConfig>,
    hints: Vec<HintFileConfig>,
    links: super::links::LinksFileConfig,
    context_menus: Vec<super::menus::ContextMenuFileConfig>,
    hooks: Vec<HookFileConfig>,
    commands: Vec<NamedCommandFileConfig>,
    services: Vec<ServiceFileConfig>,
    extensions: ExtensionsFileConfig,
    logging: LoggingFileConfig,
    capture: CaptureFileConfig,
    recording: RecordingFileConfig,
    keys: HashMap<String, KeyBindingSpec>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct DesktopFileConfig {
    second_instance: Option<String>,
    effects: Option<String>,
    pane_effects: Option<String>,
    rounded_tiles: Option<bool>,
    rounded_workbar: Option<bool>,
    floating_active_opacity: Option<f32>,
    floating_inactive_opacity: Option<f32>,
    macos_option_as_alt: Option<String>,
    macos_titlebar: Option<String>,
    icon: Option<String>,
    background_opacity: Option<f32>,
    translucent_cells: Option<String>,
    window_padding: Option<Vec<u16>>,
    bold_is_bright: Option<bool>,
    native_pane_accessibility: bool,
    native_pane_drag_and_drop: bool,
    window_size: Option<Vec<u16>>,
    font: DesktopFontFileConfig,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct CursorFileConfig {
    blink: Option<String>,
    pointer: Option<String>,
}

/// The `[extensions]` part of a config file, read as the main loader reads the file: a value that
/// does not fit its key elsewhere in the file does not keep the extensions settings from applying.
/// The loader reports those values; this only needs what is left.
pub(crate) fn parse_extensions_config(text: &str) -> Result<ExtensionsFileConfig, toml::de::Error> {
    let value: toml::Value = toml::from_str(text)?;
    deserialize_dropping_unreadable(value, &mut Vec::new()).map(|config| config.extensions)
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub(crate) struct ServiceFileConfig {
    pub(crate) name: Option<String>,
    pub(crate) run: Option<String>,
    pub(crate) cwd: Option<String>,
    pub(crate) restart: Option<String>,
    #[serde(default)]
    pub(crate) env: std::collections::BTreeMap<String, String>,
}

#[derive(Clone, Debug, Deserialize, Default, PartialEq, Eq)]
#[serde(default)]
pub(crate) struct NamedCommandFileConfig {
    pub(crate) id: Option<String>,
    pub(crate) label: Option<String>,
    pub(crate) run: Option<String>,
    pub(crate) send: Option<String>,
    pub(crate) popup: Option<String>,
    pub(crate) exec: Option<String>,
    pub(crate) keep_open: Option<bool>,
}

impl NamedCommandFileConfig {
    pub(super) fn action(self) -> UserCommandTableSpec {
        UserCommandTableSpec {
            label: None,
            run: self.run,
            send: self.send,
            popup: self.popup,
            exec: self.exec,
            keep_open: self.keep_open,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Default)]
#[serde(default)]
pub(crate) struct ExtensionsFileConfig {
    pub(crate) disabled: Vec<String>,
    /// `[extensions.<id>]` settings tables, kept raw until the extension that declares them is
    /// known. `deny_unknown_fields` is absent here because these keys are open by design; a table
    /// naming no installed extension is reported when the two are matched up.
    #[serde(flatten)]
    pub(crate) settings: std::collections::BTreeMap<String, toml::Value>,
}

#[derive(Debug, Deserialize)]
struct HookFileConfig {
    event: String,
    run: String,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct LoggingFileConfig {
    dir: Option<String>,
    max_bytes: Option<u64>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct CaptureFileConfig {
    dir: Option<String>,
    /// Wide enough that an out-of-range number warns instead of rejecting the whole file.
    scale: Option<i64>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct RecordingFileConfig {
    dir: Option<String>,
    /// Wide enough that an out-of-range number warns instead of rejecting the whole file.
    max_fps: Option<i64>,
    duration: Option<String>,
    max_bytes: Option<String>,
    ui_indicator: Option<bool>,
}

/// A `[keys]` value: replacement bindings, an additive binding table, or a user command table.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub(super) enum KeyBindingSpec {
    One(String),
    Many(Vec<String>),
    Add(AddKeyBindingSpec),
    UserCommand(UserCommandTableSpec),
}

#[derive(Debug, Deserialize)]
pub(super) struct AddKeyBindingSpec {
    pub(super) add: KeyBindingCandidates,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub(super) enum KeyBindingCandidates {
    One(String),
    Many(Vec<String>),
}

impl KeyBindingCandidates {
    pub(super) fn into_vec(self) -> Vec<String> {
        match self {
            Self::One(value) => vec![value],
            Self::Many(values) => values,
        }
    }
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
pub(super) struct UserCommandTableSpec {
    /// Name shown in the command palette and help overlay instead of the generated
    /// `Run: <command>`, which truncates a pipeline into something unreadable.
    pub(super) label: Option<String>,
    pub(super) run: Option<String>,
    pub(super) send: Option<String>,
    pub(super) popup: Option<String>,
    pub(super) exec: Option<String>,
    pub(super) keep_open: Option<bool>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
pub(super) struct SidebarFileConfig {
    pub(super) layout: Option<super::schema::SidebarDockLayout>,
    pub(super) startup: Option<bool>,
    pub(super) tabs: Option<Vec<SidebarTabSpec>>,
    pub(super) background_follows_canvas: Option<bool>,
    pub(super) gap: Option<bool>,
    pub(super) background: Option<bool>,
    pub(super) tab_style: Option<String>,
    /// `[sidebar.settings.<tab>]`: each built-in tab's settings, checked against the settings the
    /// tab declares.
    pub(super) settings: Option<std::collections::BTreeMap<String, toml::Value>>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub(super) enum SidebarTabSpec {
    Name(String),
    // Boxed: a custom tab's table carries every launcher and command field, so inlining it would
    // make each bare tab name in the list as large as the fullest table.
    Table(Box<SidebarTabTableSpec>),
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
pub(super) struct SidebarTabTableSpec {
    pub(super) name: String,
    pub(super) label: String,
    pub(super) entries: Option<Vec<SidebarLauncherEntrySpec>>,
    pub(super) command: Option<String>,
    pub(super) interval: Option<u64>,
    pub(super) on_click: Option<UserCommandTableSpec>,
    /// Command tabs only: the marker that turns an output line into a section header.
    pub(super) group_prefix: Option<String>,
    /// Command tabs only: `lines` or `json`.
    pub(super) format: Option<String>,
    /// A tab fed by `rozi sidebar publish` streams.
    pub(super) stream: Option<bool>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
pub(super) struct SidebarLauncherEntrySpec {
    pub(super) label: String,
    pub(super) group: Option<String>,
    pub(super) run: Option<String>,
    pub(super) send: Option<String>,
    pub(super) popup: Option<String>,
    pub(super) keep_open: Option<bool>,
}

impl SidebarLauncherEntrySpec {
    pub(super) fn action(self) -> UserCommandTableSpec {
        UserCommandTableSpec {
            // A launcher entry carries its own label in the sidebar row, so it never needs the
            // palette-facing one.
            label: None,
            run: self.run,
            send: self.send,
            popup: self.popup,
            // A launcher row is a visible affordance; running its command invisibly would leave
            // the click with no feedback at all.
            exec: None,
            keep_open: self.keep_open,
        }
    }
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct ConfirmFileConfig {
    close_pane: Option<bool>,
    kill_workspace: Option<bool>,
    kill_session: Option<bool>,
    quit_ephemeral: Option<bool>,
    new_temporary_session: Option<bool>,
    load_profile: Option<bool>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct ScratchpadFileConfig {
    command: Option<String>,
    cwd: Option<String>,
    height: Option<f32>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
pub(super) struct WorkbarFileConfig {
    pub(super) left: Option<Vec<WorkbarSegmentSpec>>,
    pub(super) center: Option<Vec<WorkbarSegmentSpec>>,
    pub(super) right: Option<Vec<WorkbarSegmentSpec>>,
    pub(super) hidden_segments: Vec<String>,
    pub(super) clock_format: Option<String>,
    pub(super) alert: WorkbarAlertFileConfig,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
pub(super) struct WorkbarAlertFileConfig {
    pub(super) bell: Option<bool>,
    pub(super) blocked: Option<bool>,
    pub(super) error: Option<bool>,
    pub(super) finished: Option<bool>,
    pub(super) working: Option<bool>,
    pub(super) idle: Option<bool>,
    pub(super) mode: Option<String>,
    pub(super) paint: Option<String>,
}

/// A `[workbar]` list entry: either a bare segment name (`"clock"`, `"text:.."`, `"command:.."`)
/// or a table with optional `color` and `priority` overrides.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub(super) enum WorkbarSegmentSpec {
    Name(String),
    Table {
        segment: String,
        #[serde(default)]
        color: Option<String>,
        #[serde(default)]
        priority: Option<u8>,
    },
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct ProfileFileConfig {
    default: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct WorktreesFileConfig {
    profile: Option<String>,
    directory: Option<String>,
    delete_branch: Option<Vec<String>>,
    skip_ignored_confirmation: Option<bool>,
    sidebar_open: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct ShellIntegrationFileConfig {
    mode: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct EnvironmentFileConfig {
    forward: Vec<String>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct SessionFileConfig {
    autosave: Option<bool>,
    keep_awake_while_agents_work: Option<bool>,
    path: Option<String>,
    startup: Option<String>,
    picker_open_on: Option<String>,
    resurrect: Option<bool>,
    resurrect_foreground: Option<String>,
    resurrect_agents: Option<String>,
    resurrect_programs: Option<String>,
    allow_takeover: Option<bool>,
    on_attach: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct RemoteFileConfig {
    reconnect_on_launch: Option<bool>,
    default_host: Option<String>,
    identity: Option<String>,
    connection_timeout_secs: Option<u64>,
    server_alive_interval_secs: Option<u64>,
    server_alive_count_max: Option<u64>,
    install: Option<String>,
    batch_mode: Option<bool>,
    predictive_echo: Option<String>,
    #[serde(default)]
    hosts: HashMap<String, RemoteHostFileConfig>,
    #[serde(default)]
    peers: HashMap<String, RemotePeerFileConfig>,
    #[serde(default)]
    ports: RemotePortsFileConfig,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct RemotePeerFileConfig {
    remote: Option<String>,
    bridge: Option<bool>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct RemotePortsFileConfig {
    auto_forward_links: Option<bool>,
    prefer_same_port: Option<bool>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct RemoteHostFileConfig {
    host: Option<String>,
    user: Option<String>,
    port: Option<u16>,
    identity_file: Option<String>,
    #[serde(default)]
    ssh_args: Vec<String>,
    binary_path: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct LayoutFileConfig {
    split_width_multiplier: Option<f32>,
    default: Option<String>,
}

/// `[pane] padding` value: a single number applies to all four sides, or a CSS-style array of
/// `[vertical, horizontal]` (2 values) or `[top, right, bottom, left]` (4 values).
#[derive(Debug, Deserialize, Clone, PartialEq, Eq)]
#[serde(untagged)]
pub(super) enum PaddingSpec {
    All(u16),
    Sides(Vec<u16>),
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
pub(super) struct PaneFileConfig {
    resize_debounce_ms: Option<u64>,
    hold_on_exit: Option<bool>,
    highlight_focused_background: Option<bool>,
    highlight_focused_border: Option<bool>,
    highlight_focused_titlebar: Option<bool>,
    show_agent_names: Option<bool>,
    focus_on_hover: Option<bool>,
    focus_on_hover_pause_modifier: Option<String>,
    show_workbar: Option<bool>,
    workbar_gap: Option<bool>,
    workbar_background: Option<bool>,
    workbar_at_bottom: Option<bool>,
    show_titles: Option<bool>,
    border_mode: Option<String>,
    alert_border: Option<String>,
    alert_paint: Option<String>,
    pub(super) alert: PaneAlertFileConfig,
    keep_special_borders: Option<bool>,
    drop_preview: Option<bool>,
    background_follows_terminal: Option<bool>,
    border_style: Option<String>,
    float_border_style: Option<String>,
    scratch_border_style: Option<String>,
    fullscreen_border_style: Option<String>,
    picker_border_style: Option<String>,
    pub(super) picker_tab_background: Option<bool>,
    pub(super) picker_tab_style: Option<String>,
    pub(super) picker_selection_style: Option<String>,
    padding: Option<PaddingSpec>,
    titlebar: Option<String>,
    detached_titlebar: Option<bool>,
    title_style: Option<String>,
    pub(super) workbar_badge_style: Option<String>,
    pub(super) workbar_powerline: Option<bool>,
    pub(super) workbar_tab_style: Option<String>,
    pub(super) workbar_style: Option<String>,
    pub(super) toast_opacity: Option<f32>,
    pub(super) unfocused_dim: Option<f32>,
}

#[derive(Clone, Debug, Deserialize, Default)]
#[serde(default)]
pub(super) struct PaneAlertFileConfig {
    pub(super) blocked: Option<String>,
    pub(super) error: Option<String>,
    pub(super) finished: Option<String>,
    pub(super) working: Option<String>,
    pub(super) idle: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(default)]
pub(super) struct RuleFileConfig {
    #[serde(rename = "match", default)]
    pub(super) matches: String,
    #[serde(default)]
    pub(super) match_regex: Option<String>,
    pub(super) float: bool,
    pub(super) width: Option<f32>,
    pub(super) height: Option<f32>,
    pub(super) position: Option<String>,
    pub(super) workspace: Option<usize>,
    pub(super) focus: bool,
    pub(super) fullscreen: bool,
}

impl Default for RuleFileConfig {
    fn default() -> Self {
        Self {
            matches: String::new(),
            match_regex: None,
            float: false,
            width: None,
            height: None,
            position: None,
            workspace: None,
            focus: true,
            fullscreen: false,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct HintFileConfig {
    pub(super) pattern: String,
    pub(super) open: bool,
    pub(super) on_open: Option<super::links::OpenActionFileConfig>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct InputFileConfig {
    modifier: Option<String>,
    prefix: Option<String>,
    modifier_shortcuts: Option<bool>,
    which_key: Option<String>,
    scroll_multiplier: Option<u16>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct ThemeFileConfig {
    name: Option<String>,
    dark: Option<String>,
    light: Option<String>,
}

impl From<ThemeFileConfig> for super::schema::ThemeConfig {
    fn from(file: ThemeFileConfig) -> Self {
        let default = Self::default();
        Self {
            name: non_empty(file.name).unwrap_or(default.name),
            dark: non_empty(file.dark).unwrap_or(default.dark),
            light: non_empty(file.light).unwrap_or(default.light),
        }
    }
}

/// Reads only `[theme]`, for a process that needs nothing else of the config. `None` when the file
/// cannot be read or parsed.
pub(super) fn read_theme_config() -> Option<super::schema::ThemeConfig> {
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct ThemeOnly {
        theme: ThemeFileConfig,
    }
    let text = match std::fs::read_to_string(config_path()) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(_) => return None,
    };
    let parsed = toml::from_str::<ThemeOnly>(&text).ok()?;
    Some(parsed.theme.into())
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct ClipboardFileConfig {
    copy_on_select: Option<String>,
    copy_toast: Option<bool>,
    middle_click_paste: Option<String>,
    right_click: Option<String>,
    enable_osc52: Option<bool>,
    drag_and_drop: Option<bool>,
    copy_feedback: Option<String>,
    copy_feedback_on_select: Option<bool>,
    clear_selection_after_copy: Option<bool>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct MouseFileConfig {
    context_menus: Option<bool>,
    context_menu_modifier: Option<String>,
    hidden_menus: Vec<String>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct UpdatesFileConfig {
    check: Option<bool>,
    interval_hours: Option<u32>,
    count_usage: Option<bool>,
    release_notes: Option<bool>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct NotificationsFileConfig {
    enabled: Option<bool>,
    pane_exit: Option<bool>,
    pane_exit_error: Option<bool>,
    bell: Option<bool>,
    pane_blocked: Option<bool>,
    pane_done: Option<bool>,
    pane_error: Option<bool>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct SoundsFileConfig {
    enabled: Option<bool>,
    bell: Option<bool>,
    blocked: Option<bool>,
    done: Option<bool>,
    error: Option<bool>,
    throttle_ms: Option<u64>,
    bell_file: Option<String>,
    blocked_file: Option<String>,
    done_file: Option<String>,
    error_file: Option<String>,
    player: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct NavigationFileConfig {
    editors: Option<Vec<String>>,
}

/// `[animations] session`: a style name, or a bool for the plain on/off every sibling key takes.
/// `true` is the default fade.
#[derive(Debug, Deserialize, Clone, PartialEq, Eq)]
#[serde(untagged)]
pub(super) enum SessionSpec {
    Enabled(bool),
    Style(String),
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
pub(super) struct AnimationFileConfig {
    pub(super) enabled: Option<bool>,
    pub(super) spawn: Option<bool>,
    pub(super) close: Option<bool>,
    pub(super) fullscreen: Option<bool>,
    pub(super) tile_float: Option<bool>,
    pub(super) axis_change: Option<bool>,
    pub(super) sidebar: Option<bool>,
    pub(super) workspace: Option<bool>,
    pub(super) workspace_ms: Option<u64>,
    pub(super) session: Option<SessionSpec>,
    pub(super) picker: Option<String>,
    pub(super) toast: Option<String>,
    pub(super) cursor_trail: Option<CursorTrailFileConfig>,
    pub(super) focus_chrome: Option<bool>,
    pub(super) agent_handoff: Option<bool>,
    pub(super) minimize: Option<bool>,
    pub(super) pane_style: Option<String>,
    pub(super) pane_open_style: Option<String>,
    pub(super) pane_close_style: Option<String>,
    pub(super) geometry_ms: Option<u64>,
    pub(super) close_ms: Option<u64>,
    pub(super) focus_chrome_ms: Option<u64>,
    pub(super) alert_pulse_ms: Option<u64>,
    pub(super) open_delay_ms: Option<u64>,
    pub(super) curve: Option<CurveSpec>,
    pub(super) close_curve: Option<CurveSpec>,
    pub(super) fade: Option<bool>,
    /// One geometry knob per style: where Scale grows from, where Portal opens, which corner Scan
    /// sweeps from. Slide has none - its edge comes from the split that placed the pane. They are
    /// named for their style so a config can set all three and `pane_open_style` decides which is live.
    pub(super) scale_from: Option<f32>,
    pub(super) portal_origin: Option<[f32; 2]>,
    pub(super) scan_direction: Option<String>,
}

/// `[animations.cursor_trail]`.
#[derive(Debug, Deserialize, Default)]
#[serde(default)]
pub(super) struct CursorTrailFileConfig {
    pub(super) mode: Option<String>,
    pub(super) motion: Option<String>,
    pub(super) style: Option<String>,
    pub(super) color: Option<String>,
    pub(super) stiffness: Option<f32>,
    pub(super) trailing_stiffness: Option<f32>,
    pub(super) trailing_exponent: Option<f32>,
    pub(super) damping: Option<f32>,
    pub(super) glide_ms: Option<u64>,
    pub(super) settle_ms: Option<u64>,
    pub(super) settle_max_ms: Option<u64>,
    pub(super) max_length: Option<f32>,
    pub(super) opacity: Option<f32>,
    pub(super) taper: Option<f32>,
    pub(super) glyphs: Option<String>,
    pub(super) particles: Option<CursorTrailParticlesFileConfig>,
}

/// `[animations.cursor_trail.particles]`.
#[derive(Debug, Deserialize, Default)]
#[serde(default)]
pub(super) struct CursorTrailParticlesFileConfig {
    pub(super) per_cell: Option<f32>,
    pub(super) max: Option<u16>,
    pub(super) lifetime_ms: Option<u64>,
    pub(super) spread: Option<f32>,
    pub(super) inherit: Option<f32>,
    pub(super) gravity: Option<f32>,
    pub(super) drag: Option<f32>,
}

/// A motion curve: either the name of a builtin easing, or CSS cubic-Bézier control points.
#[derive(Debug, Deserialize, Clone)]
#[serde(untagged)]
pub(super) enum CurveSpec {
    Named(String),
    Bezier([f32; 4]),
}

/// The config text most recently read or written by this process. Lets the live-reload
/// watcher distinguish external edits from rozi's own persistence writes (theme selection,
/// appearance toggles, default profile) and skip event bursts that left the content unchanged.
static LAST_SEEN_CONFIG: Mutex<Option<String>> = Mutex::new(None);

pub(super) fn note_config_text(text: Option<String>) {
    *LAST_SEEN_CONFIG.lock().unwrap() = text;
}

/// True when the on-disk config no longer matches the text rozi last read or wrote.
pub fn config_text_changed_on_disk() -> bool {
    let current = std::fs::read_to_string(config_path()).ok();
    *LAST_SEEN_CONFIG.lock().unwrap() != current
}

pub fn load_config() -> LoadedConfig {
    load_client_config(InputFrontend::Terminal)
}

pub(crate) fn load_client_config(frontend: InputFrontend) -> LoadedConfig {
    let path = config_path();
    // Before the scan, so an installation that lands during it still reads as unseen.
    super::extensions::revision::note(super::extensions::revision::read());
    let extension_scan = super::extensions::scan_extensions();

    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            note_config_text(None);
            return load_config_for_client("", &path, extension_scan, Vec::new(), frontend);
        }
        Err(err) => {
            note_config_text(None);
            let mut loaded =
                load_config_for_client("", &path, extension_scan, Vec::new(), frontend);
            loaded.warnings.insert(
                0,
                format!("Config read failed for {}: {err}", path.display()),
            );
            loaded.rejected = true;
            return loaded;
        }
    };
    note_config_text(Some(text.clone()));

    load_config_for_client(&text, &path, extension_scan, Vec::new(), frontend)
}

/// Load a config document that has not been written yet, through the full pipeline including
/// installed extensions, so an editor can validate exactly what a reload would produce.
pub(crate) fn load_config_candidate(text: &str, frontend: InputFrontend) -> LoadedConfig {
    load_config_for_client(
        text,
        &config_path(),
        super::extensions::scan_extensions(),
        Vec::new(),
        frontend,
    )
}

/// Sets a `desktop.<key>` opacity, clamped to `0.0..=1.0` with a warning when it was outside.
fn apply_opacity(key: &str, opacity: f32, slot: &mut f32, warnings: &mut Vec<String>) {
    if !opacity.is_finite() {
        warnings.push(format!(
            "Ignored desktop.{key} (expected a number between 0.0 and 1.0)"
        ));
        return;
    }
    let clamped = opacity.clamp(0.0, 1.0);
    if clamped.to_bits() != opacity.to_bits() {
        warnings.push(format!(
            "Clamped desktop.{key} {opacity} to {clamped} (expected 0.0..=1.0)"
        ));
    }
    *slot = clamped;
}

/// Applies one config document over the defaults. `path` only names the source in warnings, so
/// this is the whole load pipeline minus the filesystem.
#[cfg(test)]
fn load_config_from_text(text: &str, path: &Path) -> LoadedConfig {
    load_config_from_text_with_extensions(
        text,
        path,
        super::extensions::ExtensionScan::default(),
        Vec::new(),
    )
}

/// Out-of-range values warn and keep the built-in default, like `capture.scale`: one bad key must
/// not take the rest of the file with it.
fn apply_recording_config(
    parsed: RecordingFileConfig,
    config: &mut RecordingConfig,
    warnings: &mut Vec<String>,
) {
    use crate::control::{MAX_RECORDING_DURATION_MS, MAX_RECORDING_MAX_FPS};
    use crate::recording::units::{parse_duration_ms, parse_size};
    use crate::recording::writer::MIN_MAX_BYTES;

    if let Some(dir) = non_empty(parsed.dir) {
        config.dir = Some(expand_path(dir));
    }
    if let Some(max_fps) = parsed.max_fps {
        match u32::try_from(max_fps) {
            Ok(fps @ 1..=MAX_RECORDING_MAX_FPS) => config.max_fps = fps,
            _ => warnings.push(format!(
                "Ignored recording.max_fps {max_fps} (expected 1 to {MAX_RECORDING_MAX_FPS})"
            )),
        }
    }
    if let Some(duration) = parsed.duration {
        match parse_duration_ms(duration.trim()) {
            Ok(ms @ 1..=MAX_RECORDING_DURATION_MS) => config.duration_ms = ms,
            Ok(_) => warnings.push(format!(
                "Ignored recording.duration {duration:?} (expected at most 7d)"
            )),
            Err(error) => warnings.push(format!("Ignored recording.duration: {error}")),
        }
    }
    if let Some(max_bytes) = parsed.max_bytes {
        match parse_size(max_bytes.trim()) {
            Ok(bytes) if bytes >= MIN_MAX_BYTES => config.max_bytes = bytes,
            Ok(_) => warnings.push(format!(
                "Ignored recording.max_bytes {max_bytes:?} (expected at least {}KiB)",
                MIN_MAX_BYTES / 1024
            )),
            Err(error) => warnings.push(format!("Ignored recording.max_bytes: {error}")),
        }
    }
    if let Some(ui_indicator) = parsed.ui_indicator {
        config.ui_indicator = ui_indicator;
    }
}

#[cfg(test)]
fn load_config_from_text_with_extensions(
    text: &str,
    path: &Path,
    extensions: super::extensions::ExtensionScan,
    warnings: Vec<String>,
) -> LoadedConfig {
    load_config_for_client(text, path, extensions, warnings, InputFrontend::Terminal)
}

fn load_config_for_client(
    text: &str,
    path: &Path,
    extensions: super::extensions::ExtensionScan,
    mut warnings: Vec<String>,
    frontend: InputFrontend,
) -> LoadedConfig {
    let mut config = Config::default();
    config.input.frontend = frontend;

    let Some(parsed) = parse_file_config(text, path, &mut warnings) else {
        let contributions = extensions.into_contributions(&[], &Default::default());
        let suggested_keybindings = contributions.suggested_keybindings;
        warnings.extend(contributions.warnings);
        config.commands = contributions.commands;
        config.link_handlers = contributions.link_handlers;
        config.context_menus = contributions.context_menus;
        apply_workbar_config(
            &mut config.workbar,
            WorkbarFileConfig::default(),
            contributions.workbar_segments,
            &mut warnings,
        );
        config.active_extensions = contributions.active_ids;
        config.installed_extensions = contributions.installed_ids;
        config.extension_problems = contributions.problem_count;
        config.extension_runtime = contributions.runtime;
        config.extension_placements = contributions.placements;
        config.services = contributions.services;
        config.agents = contributions.agents;
        config
            .navigation
            .add_extension_targets(&contributions.navigation_targets);
        // An unreadable config.toml is not a reason to lose an extension's tab: the defaults still
        // apply, and this takes the same merge the normal path does.
        apply_sidebar_config(
            &mut config.sidebar,
            SidebarFileConfig::default(),
            super::sidebar::SidebarContributions {
                tabs: contributions.sidebar_tabs,
                suggestions: contributions.sidebar_locations,
                presets: contributions.sidebar_presets,
                tab_settings: contributions.sidebar_tab_settings,
            },
            &mut warnings,
        );
        let resolved = super::extensions::resolve_suggested_keybindings(
            &config,
            suggested_keybindings,
            &HashSet::new(),
            &mut warnings,
        );
        config.extension_action_key_defaults = resolved.active;
        config.suggested_keybinding_resolutions = resolved.diagnostics;
        return LoadedConfig::rejected(config, warnings);
    };

    if let Some(second_instance) = parsed.desktop.second_instance.as_deref() {
        match second_instance {
            "focus" => config.desktop_second_instance = DesktopSecondInstance::Focus,
            "new-window" => config.desktop_second_instance = DesktopSecondInstance::NewWindow,
            _ => warnings.push(format!(
                "Ignored desktop.second_instance {second_instance:?} (expected focus or new-window)"
            )),
        }
    }
    if let Some(effects) = parsed.desktop.effects.as_deref() {
        match effects {
            "full" => config.desktop_effects = DesktopEffects::Full,
            "plain" => config.desktop_effects = DesktopEffects::Plain,
            _ => warnings.push(format!(
                "Ignored desktop.effects {effects:?} (expected full or plain)"
            )),
        }
    }
    if let Some(mode) = parsed.desktop.pane_effects.as_deref() {
        match mode {
            "off" => config.desktop_pane_effects = DesktopPaneEffects::Off,
            "floating" => config.desktop_pane_effects = DesktopPaneEffects::Floating,
            "all" => config.desktop_pane_effects = DesktopPaneEffects::All,
            _ => warnings.push(format!(
                "Ignored desktop.pane_effects {mode:?} (expected off, floating or all)"
            )),
        }
    } else if parsed.desktop.rounded_tiles == Some(false) {
        // The old switch applied only to tiles. A saved pane_effects choice takes priority.
        config.desktop_pane_effects = DesktopPaneEffects::Floating;
    }
    if let Some(rounded) = parsed.desktop.rounded_workbar {
        config.desktop_rounded_workbar = rounded;
    }
    if let Some(option_as_alt) = parsed.desktop.macos_option_as_alt.as_deref() {
        match option_as_alt {
            "none" => config.desktop_macos_option_as_alt = DesktopMacosOptionAsAlt::None,
            "left" => config.desktop_macos_option_as_alt = DesktopMacosOptionAsAlt::Left,
            "right" => config.desktop_macos_option_as_alt = DesktopMacosOptionAsAlt::Right,
            "both" => config.desktop_macos_option_as_alt = DesktopMacosOptionAsAlt::Both,
            _ => warnings.push(format!(
                "Ignored desktop.macos_option_as_alt {option_as_alt:?} (expected none, left, right or both)"
            )),
        }
    }
    if let Some(style) = parsed.desktop.macos_titlebar.as_deref() {
        match style {
            "themed" => config.desktop_macos_titlebar = DesktopMacosTitlebar::Themed,
            "native" => config.desktop_macos_titlebar = DesktopMacosTitlebar::Native,
            _ => warnings.push(format!(
                "Ignored desktop.macos_titlebar {style:?} (expected themed or native)"
            )),
        }
    }
    config.desktop_icon = non_empty(parsed.desktop.icon).map(|icon| {
        let icon = expand_path(icon);
        path.parent().unwrap_or_else(|| Path::new("")).join(icon)
    });
    for (key, value, slot) in [
        (
            "background_opacity",
            parsed.desktop.background_opacity,
            &mut config.desktop_background_opacity,
        ),
        (
            "floating_active_opacity",
            parsed.desktop.floating_active_opacity,
            &mut config.desktop_floating_active_opacity,
        ),
        (
            "floating_inactive_opacity",
            parsed.desktop.floating_inactive_opacity,
            &mut config.desktop_floating_inactive_opacity,
        ),
    ] {
        if let Some(opacity) = value {
            apply_opacity(key, opacity, slot, &mut warnings);
        }
    }
    if let Some(cells) = parsed.desktop.translucent_cells.as_deref() {
        match cells {
            "window-background" => {
                config.desktop_translucent_cells = DesktopTranslucentCells::WindowBackground;
            }
            "surfaces" => config.desktop_translucent_cells = DesktopTranslucentCells::Surfaces,
            "all" => config.desktop_translucent_cells = DesktopTranslucentCells::All,
            _ => warnings.push(format!(
                "Ignored desktop.translucent_cells {cells:?} (expected window-background, surfaces or all)"
            )),
        }
    }
    if let Some(padding) = parsed.desktop.window_padding {
        if let [horizontal, vertical] = padding.as_slice() {
            config.desktop_window_padding = [*horizontal, *vertical];
        } else {
            warnings.push(
                "Ignored desktop.window_padding (expected [horizontal, vertical])".to_string(),
            );
        }
    }
    if let Some(bold_is_bright) = parsed.desktop.bold_is_bright {
        config.desktop_bold_is_bright = bold_is_bright;
    }
    config.desktop_native_pane_accessibility = parsed.desktop.native_pane_accessibility;
    config.desktop_native_pane_drag_and_drop = parsed.desktop.native_pane_drag_and_drop;
    if let Some(size) = parsed.desktop.window_size {
        if let [columns, rows] = size.as_slice()
            && *columns > 0
            && *rows > 0
        {
            config.desktop_window_size = Some((*columns, *rows));
        } else {
            warnings.push(
                "Ignored desktop.window_size (expected [columns, rows] with positive values)"
                    .to_string(),
            );
        }
    }
    config.desktop_font = parsed.desktop.font.resolve(&mut warnings);
    if let Some(shell) = non_empty_argv(parsed.shell) {
        config.shell = Some(shell);
    }
    if let Some(command_shell) = non_empty_argv(parsed.command_shell) {
        config.command_shell = Some(command_shell);
    }
    if let Some(login) = non_empty(parsed.login_shell) {
        match crate::platform::command::LoginShell::parse(&login) {
            Some(value) => config.login_shell = value,
            None => warnings.push(format!(
                "Ignored unknown login_shell \"{login}\" (expected `auto`, `always`, or `never`)"
            )),
        }
    }
    if let Some(mode) = non_empty(parsed.shell_integration.mode) {
        match ShellIntegrationMode::parse(&mode) {
            Some(value) => config.shell_integration.mode = value,
            None => warnings.push(format!(
                "Ignored unknown shell_integration.mode \"{mode}\" (expected `auto` or `off`)"
            )),
        }
    }
    let mut forwarded = std::collections::HashSet::new();
    config.environment.forward = parsed
        .environment
        .forward
        .into_iter()
        .filter_map(|name| non_empty(Some(name)))
        .filter(|name| forwarded.insert(name.clone()))
        .collect();
    if let Some(cwd) = non_empty(parsed.cwd) {
        config.cwd = Some(expand_path(cwd).to_string_lossy().to_string());
    }
    if let Some(scrollback) = parsed.scrollback {
        config.scrollback = scrollback.max(1);
    }
    if let Some(frame_rate) = parsed.frame_rate {
        config.frame_rate = clamp_frame_rate(frame_rate, &mut warnings);
    }
    if let Some(nerd_icons) = parsed.nerd_icons {
        config.nerd_icons = nerd_icons;
    }
    if let Some(window_title) = parsed.window_title {
        config.window_title = window_title.trim().to_string();
    }
    if let Some(dir) = non_empty(parsed.logging.dir) {
        config.logging.dir = Some(expand_path(dir));
    }
    if let Some(max_bytes) = parsed.logging.max_bytes {
        config.logging.max_bytes = max_bytes;
    }
    if let Some(dir) = non_empty(parsed.capture.dir) {
        config.capture.dir = Some(expand_path(dir));
    }
    if let Some(scale) = parsed.capture.scale {
        let max = crate::control::MAX_CAPTURE_SCALE;
        match u8::try_from(scale) {
            Ok(scale @ 1..=crate::control::MAX_CAPTURE_SCALE) => config.capture.scale = scale,
            _ => warnings.push(format!(
                "Ignored capture.scale {scale} (expected 1 to {max})"
            )),
        }
    }
    apply_recording_config(parsed.recording, &mut config.recording, &mut warnings);

    let mut input = config.input.clone();
    apply_input_config(
        &mut input,
        parsed.input.modifier,
        parsed.input.prefix,
        parsed.input.modifier_shortcuts,
        parsed.input.which_key,
        parsed.input.scroll_multiplier,
        &mut warnings,
    );
    config.input = input;
    apply_animations(&mut config.animations, parsed.animations, &mut warnings);

    if let Some(pointer) = parsed.cursor.pointer {
        match pointer.parse() {
            Ok(pointer) => config.cursor.pointer = pointer,
            Err(warning) => warnings.push(warning),
        }
    }
    if let Some(blink) = parsed.cursor.blink {
        match blink.parse() {
            Ok(blink) => config.cursor.blink = blink,
            Err(warning) => warnings.push(warning),
        }
    }

    config.theme = parsed.theme.into();
    if let Some(name) = non_empty(parsed.profile.default) {
        config.profile.default = Some(name);
    }
    if let Some(name) = non_empty(parsed.worktrees.profile) {
        config.worktrees.profile = Some(name);
    }
    if let Some(open) = non_empty(parsed.worktrees.sidebar_open) {
        match WorktreeOpen::parse(&open) {
            Some(value) => config.worktrees.sidebar_open = value,
            None => warnings.push(format!(
                "Ignored unknown worktrees.sidebar_open \"{open}\" (expected `session` or `pane`)"
            )),
        }
    }
    let skip_ignored_confirmation = parsed.worktrees.skip_ignored_confirmation;
    config.worktrees.skip_ignored_confirmation = skip_ignored_confirmation.unwrap_or_default();
    let delete_branch_set = parsed.worktrees.delete_branch.is_some();
    if let Some(delete_branch) = parsed.worktrees.delete_branch {
        // An empty list is the default, spelled out.
        let parsed = if delete_branch.is_empty() {
            Ok(crate::git::worktrees::BranchDeletion::NONE)
        } else {
            crate::git::worktrees::BranchDeletion::parse(&delete_branch.join(","))
        };
        match parsed {
            Ok(selection) => config.worktrees.delete_branch = selection,
            Err(message) => warnings.push(format!("Ignored [worktrees] delete_branch: {message}")),
        }
    }
    if let Some(directory) = non_empty(parsed.worktrees.directory) {
        let expanded = expand_path(&directory);
        match crate::git::worktrees::checkout_root(Some(&expanded)) {
            Ok(_) => config.worktrees.directory = Some(directory),
            Err(message) => warnings.push(format!("Ignored {message}")),
        }
    }
    if let Some(enabled) = parsed.session.keep_awake_while_agents_work {
        config.session.keep_awake_while_agents_work = enabled;
    }
    if let Some(autosave) = parsed.session.autosave {
        config.session.autosave = autosave;
    }
    if let Some(resurrect) = parsed.session.resurrect {
        config.session.resurrect = resurrect;
    }
    if let Some(allow_takeover) = parsed.session.allow_takeover {
        config.session.allow_takeover = allow_takeover;
    }
    if let Some(value) = non_empty(parsed.session.on_attach) {
        match crate::config::SessionOnAttach::parse(&value) {
            Some(mode) => config.session.on_attach = mode,
            None => warnings.push(format!(
                "Ignored unknown session.on_attach \"{value}\" (expected `ask`, `follow`, or `take`)"
            )),
        }
    }
    for (key, value, field) in [
        (
            "resurrect_foreground",
            parsed.session.resurrect_foreground,
            &mut config.session.resurrect_foreground,
        ),
        (
            "resurrect_agents",
            parsed.session.resurrect_agents,
            &mut config.session.resurrect_agents,
        ),
        (
            "resurrect_programs",
            parsed.session.resurrect_programs,
            &mut config.session.resurrect_programs,
        ),
    ] {
        let Some(value) = non_empty(value) else {
            continue;
        };
        match crate::config::RestoreMode::parse(&value) {
            Some(mode) => *field = mode,
            None => warnings.push(format!(
                "Ignored unknown session.{key} \"{value}\" (expected `auto`, `hold`, or `never`)"
            )),
        }
    }
    if let Some(path) = non_empty(parsed.session.path) {
        config.session.path = Some(expand_path(path));
    }
    if let Some(startup) = non_empty(parsed.session.startup) {
        match SessionStartup::parse(&startup) {
            Some(value) => config.session.startup = value,
            None => warnings.push(format!(
                "Ignored unknown session.startup \"{startup}\" (expected `picker`, `ephemeral`, `last`, or `profile`)"
            )),
        }
    }
    if let Some(value) = non_empty(parsed.session.picker_open_on) {
        match SessionPickerOpenOn::parse(&value) {
            Some(value) => config.session.picker_open_on = value,
            None => warnings.push(format!(
                "Ignored unknown session.picker_open_on \"{value}\" (expected `current-host` or `all`)"
            )),
        }
    }
    if let Some(default_host) = non_empty(parsed.remote.default_host) {
        config.remote.default_host = Some(default_host);
    }
    if let Some(identity) = non_empty(parsed.remote.identity) {
        if crate::session::remote::valid_peer_identity(&identity) {
            config.remote.identity = Some(identity);
        } else {
            warnings.push(format!(
                "Ignored invalid remote.identity \"{identity}\" (expected letters, digits, `_`, `-`, or `.`, not starting with `.` or `-`)"
            ));
        }
    }
    if let Some(enabled) = parsed.remote.reconnect_on_launch {
        config.remote.reconnect_on_launch = enabled;
    }
    if let Some(secs) = parsed.remote.connection_timeout_secs {
        config.remote.connection_timeout_secs = secs;
    }
    if let Some(secs) = parsed.remote.server_alive_interval_secs {
        config.remote.server_alive_interval_secs = secs.max(1);
    }
    if let Some(count) = parsed.remote.server_alive_count_max {
        config.remote.server_alive_count_max = count.max(1);
    }
    if let Some(batch_mode) = parsed.remote.batch_mode {
        config.remote.batch_mode = batch_mode;
    }
    if let Some(install) = non_empty(parsed.remote.install) {
        match RemoteInstallPolicy::parse(&install) {
            Some(value) => config.remote.install = value,
            None => warnings.push(format!(
                "Ignored unknown remote.install \"{install}\" (expected `prompt`, `never`, or `always`)"
            )),
        }
    }
    if let Some(predictive_echo) = non_empty(parsed.remote.predictive_echo) {
        match PredictiveEcho::parse(&predictive_echo) {
            Some(value) => config.remote.predictive_echo = value,
            None => warnings.push(format!(
                "Ignored unknown remote.predictive_echo \"{predictive_echo}\" (expected `never`, `auto`, or `always`)"
            )),
        }
    }
    for (alias, host) in parsed.remote.hosts {
        config.remote.hosts.insert(
            alias,
            RemoteHostConfig {
                host: non_empty(host.host),
                user: non_empty(host.user),
                port: host.port.filter(|port| *port != 0),
                identity_file: non_empty(host.identity_file),
                ssh_args: host.ssh_args,
                binary_path: non_empty(host.binary_path),
            },
        );
    }
    let mut parsed_peers: Vec<_> = parsed.remote.peers.into_iter().collect();
    parsed_peers.sort_by(|left, right| left.0.cmp(&right.0));
    for (peer_id, peer) in parsed_peers {
        if !crate::session::remote::valid_peer_identity(&peer_id) {
            warnings.push(format!(
                "Ignored invalid remote.peers.{peer_id} (peer id must use letters, digits, `_`, `-`, or `.`, not starting with `.` or `-`)"
            ));
            continue;
        }
        let Some(remote) = non_empty(peer.remote) else {
            warnings.push(format!(
                "Ignored remote.peers.{peer_id} (missing required `remote` target)"
            ));
            continue;
        };
        if !crate::session::remote::valid_peer_remote(&remote) {
            warnings.push(format!(
                "Ignored invalid remote.peers.{peer_id}.remote \"{remote}\""
            ));
            continue;
        }
        config.remote.peers.insert(
            peer_id,
            RemotePeerConfig {
                remote,
                bridge: peer.bridge.unwrap_or(true),
            },
        );
    }
    if let Some(enabled) = parsed.remote.ports.auto_forward_links {
        config.remote.ports.auto_forward_links = enabled;
    }
    if let Some(enabled) = parsed.remote.ports.prefer_same_port {
        config.remote.ports.prefer_same_port = enabled;
    }
    if let Some(multiplier) = parsed.layout.split_width_multiplier {
        if multiplier.is_finite() && multiplier > 0.0 {
            config.layout.split_width_multiplier = multiplier;
        } else {
            warnings.push(format!(
                "Ignored layout.split_width_multiplier {multiplier} (expected a positive finite number)"
            ));
        }
    }
    if let Some(name) = parsed.layout.default.as_deref() {
        match crate::layout::model::LayoutKind::from_label(name) {
            Some(kind) => config.layout.default = kind,
            None => {
                let expected = crate::layout::model::LayoutKind::all()
                    .iter()
                    .map(|kind| kind.label())
                    .collect::<Vec<_>>()
                    .join(", ");
                warnings.push(format!(
                    "Ignored layout.default `{name}` (expected one of {expected})"
                ))
            }
        }
    }
    if let Some(highlight_focused_background) = parsed.pane.highlight_focused_background {
        config.pane.highlight_focused_background = highlight_focused_background;
    }
    if let Some(resize_debounce_ms) = parsed.pane.resize_debounce_ms {
        config.pane.resize_debounce_ms = resize_debounce_ms;
    }
    if let Some(hold_on_exit) = parsed.pane.hold_on_exit {
        config.pane.hold_on_exit = hold_on_exit;
    }
    if let Some(highlight_focused_border) = parsed.pane.highlight_focused_border {
        config.pane.highlight_focused_border = highlight_focused_border;
    }
    if let Some(highlight_focused_titlebar) = parsed.pane.highlight_focused_titlebar {
        config.pane.highlight_focused_titlebar = highlight_focused_titlebar;
    }
    if let Some(show_agent_names) = parsed.pane.show_agent_names {
        config.pane.show_agent_names = show_agent_names;
    }
    if let Some(focus_on_hover) = parsed.pane.focus_on_hover {
        config.pane.focus_on_hover = focus_on_hover;
    }
    if let Some(modifier) = &parsed.pane.focus_on_hover_pause_modifier {
        match HoverFocusPauseModifier::parse(modifier) {
            Some(modifier) => config.pane.focus_on_hover_pause_modifier = modifier,
            None => warnings.push(format!(
                "Ignored unknown pane.focus_on_hover_pause_modifier `{modifier}` (expected `none`, `shift`, `ctrl`, or `alt`)"
            )),
        }
    }
    if let Some(show_workbar) = parsed.pane.show_workbar {
        config.pane.show_workbar = show_workbar;
    }
    if let Some(workbar_gap) = parsed.pane.workbar_gap {
        config.pane.workbar_gap = workbar_gap;
    }
    if let Some(workbar_background) = parsed.pane.workbar_background {
        config.pane.workbar_background = workbar_background;
    }
    if let Some(workbar_at_bottom) = parsed.pane.workbar_at_bottom {
        config.pane.workbar_at_bottom = workbar_at_bottom;
    }
    if let Some(show_titles) = parsed.pane.show_titles {
        config.pane.show_titles = show_titles;
    }
    if let Some(keep_special_borders) = parsed.pane.keep_special_borders {
        config.pane.keep_special_borders = keep_special_borders;
    }
    if let Some(drop_preview) = parsed.pane.drop_preview {
        config.pane.drop_preview = drop_preview;
    }
    if let Some(border_mode) = parsed.pane.border_mode.as_deref() {
        match PaneBorderMode::parse(border_mode) {
            Some(mode) => config.pane.border_mode = mode,
            None => warnings.push(format!(
                "Ignored unknown pane.border_mode \"{border_mode}\" (expected one of: separate, merged, none, dividers)"
            )),
        }
    }
    if let Some(alert_border) = parsed.pane.alert_border.as_deref() {
        match AlertMode::parse(alert_border) {
            Some(mode) => config.pane.alert_border = mode,
            None => warnings.push(format!(
                "Ignored unknown pane.alert_border \"{alert_border}\" (expected one of: off, static, pulse)"
            )),
        }
    }
    if let Some(alert_paint) = parsed.pane.alert_paint.as_deref() {
        match crate::state::PaneAlertPaint::parse(alert_paint) {
            Some(paint) => config.pane.alert_paint = paint,
            None => warnings.push(format!(
                "Ignored unknown pane.alert_paint \"{alert_paint}\" (expected one of: border, content, both)"
            )),
        }
    }
    apply_pane_alert_colors(
        &mut config.pane.alert_colors,
        parsed.pane.alert.clone(),
        &mut warnings,
    );
    if let Some(background_follows_terminal) = parsed.pane.background_follows_terminal {
        config.pane.background_follows_terminal = background_follows_terminal;
    }
    apply_pane_border_style(
        &mut config.pane.border_style,
        parsed.pane.border_style.as_deref(),
        "border_style",
        &mut warnings,
    );
    apply_pane_border_style(
        &mut config.pane.float_border_style,
        parsed.pane.float_border_style.as_deref(),
        "float_border_style",
        &mut warnings,
    );
    if parsed.pane.scratch_border_style.is_none() {
        config.pane.scratch_border_style = config.pane.float_border_style;
    } else {
        apply_pane_border_style(
            &mut config.pane.scratch_border_style,
            parsed.pane.scratch_border_style.as_deref(),
            "scratch_border_style",
            &mut warnings,
        );
    }
    if parsed.pane.fullscreen_border_style.is_none() {
        config.pane.fullscreen_border_style = config.pane.border_style;
    } else {
        apply_pane_border_style(
            &mut config.pane.fullscreen_border_style,
            parsed.pane.fullscreen_border_style.as_deref(),
            "fullscreen_border_style",
            &mut warnings,
        );
    }
    apply_pane_border_style(
        &mut config.pane.picker_border_style,
        parsed.pane.picker_border_style.as_deref(),
        "picker_border_style",
        &mut warnings,
    );
    if let Some(padding) = parsed.pane.padding.clone()
        && let Some(resolved) = resolve_pane_padding(padding, &mut warnings)
    {
        config.pane.padding = resolved;
    }
    if let Some(titlebar) = parsed.pane.titlebar.as_deref() {
        match PaneTitlebarMode::parse(titlebar) {
            Some(mode) => config.pane.titlebar = mode,
            None => warnings.push(format!(
                "Ignored unknown pane.titlebar \"{titlebar}\" (expected one of: bar, border, integrated, inset)"
            )),
        }
    }
    if let Some(detached) = parsed.pane.detached_titlebar {
        config.pane.detached_titlebar = detached;
    }
    if let Some(title_style) = parsed.pane.title_style.as_deref() {
        match parse_cap_style(title_style) {
            Some(style) => config.pane.title_style = style,
            None => warnings.push(format!(
                "Ignored unknown pane.title_style \"{title_style}\" (expected one of: padded, half, round, arrow, slant, trapezoid, or two single-width characters)"
            )),
        }
    }
    apply_workbar_style_config(&mut config.pane, &parsed.pane, &mut warnings);
    apply_picker_style_config(&mut config.pane, &parsed.pane, &mut warnings);
    if let Some(enabled) = parsed.clipboard.copy_toast {
        config.clipboard.copy_toast = enabled;
    }
    if let Some(value) = parsed.clipboard.copy_on_select.as_deref() {
        match CopyOnSelect::parse(value) {
            Some(policy) => config.clipboard.copy_on_select = policy,
            None => warnings.push(format!(
                "Ignored unknown clipboard.copy_on_select \"{value}\" (expected one of: off, primary, clipboard, both)"
            )),
        }
    }
    if let Some(value) = parsed.clipboard.middle_click_paste.as_deref() {
        match MiddleClickPaste::parse(value) {
            Some(source) => config.clipboard.middle_click_paste = source,
            None => warnings.push(format!(
                "Ignored unknown clipboard.middle_click_paste \"{value}\" (expected one of: off, primary, clipboard)"
            )),
        }
    }
    if let Some(value) = parsed.clipboard.right_click.as_deref() {
        match RightClickClipboardAction::parse(value) {
            Some(action) => config.clipboard.right_click = action,
            None => warnings.push(format!(
                "Ignored unknown clipboard.right_click \"{value}\" (expected one of: context-menu, off, paste, copy-or-paste)"
            )),
        }
    }
    if let Some(context_menus) = parsed.mouse.context_menus {
        config.mouse.context_menus = context_menus;
    }
    if let Some(value) = parsed.mouse.context_menu_modifier.as_deref() {
        match crate::config::parse_context_menu_modifier(value) {
            Some(mods) => config.mouse.context_menu_modifier = mods,
            None => warnings.push(format!(
                "Ignored unknown mouse.context_menu_modifier \"{value}\" (expected off, or ctrl, alt, shift, or super joined by -)"
            )),
        }
    }
    if let Some(enable_osc52) = parsed.clipboard.enable_osc52 {
        config.clipboard.enable_osc52 = enable_osc52;
    }
    if let Some(drag_and_drop) = parsed.clipboard.drag_and_drop {
        config.clipboard.drag_and_drop = drag_and_drop;
    }
    if let Some(value) = parsed.clipboard.copy_feedback.as_deref() {
        match CopyFeedback::parse(value) {
            Some(feedback) => config.clipboard.copy_feedback = feedback,
            None => warnings.push(format!(
                "Ignored unknown clipboard.copy_feedback \"{value}\" (expected one of: off, flash, fade, scan, pulse)"
            )),
        }
    }
    if let Some(on_select) = parsed.clipboard.copy_feedback_on_select {
        config.clipboard.copy_feedback_on_select = on_select;
    }
    if let Some(clear) = parsed.clipboard.clear_selection_after_copy {
        config.clipboard.clear_selection_after_copy = clear;
    }
    if let Some(check) = parsed.updates.check {
        config.updates.check = check;
    }
    if let Some(interval_hours) = parsed.updates.interval_hours {
        config.updates.interval_hours = clamp_update_interval(interval_hours, &mut warnings);
    }
    if let Some(count_usage) = parsed.updates.count_usage {
        config.updates.count_usage = count_usage;
    }
    if let Some(release_notes) = parsed.updates.release_notes {
        config.updates.release_notes = release_notes;
    }
    if let Some(enabled) = parsed.notifications.enabled {
        config.notifications.enabled = enabled;
    }
    if let Some(pane_exit) = parsed.notifications.pane_exit {
        config.notifications.pane_exit = pane_exit;
    }
    if let Some(pane_exit_error) = parsed.notifications.pane_exit_error {
        config.notifications.pane_exit_error = pane_exit_error;
    }
    if let Some(bell) = parsed.notifications.bell {
        config.notifications.bell = bell;
    }
    if let Some(pane_blocked) = parsed.notifications.pane_blocked {
        config.notifications.pane_blocked = pane_blocked;
    }
    if let Some(pane_done) = parsed.notifications.pane_done {
        config.notifications.pane_done = pane_done;
    }
    if let Some(pane_error) = parsed.notifications.pane_error {
        config.notifications.pane_error = pane_error;
    }
    if let Some(enabled) = parsed.sounds.enabled {
        config.sounds.enabled = enabled;
    }
    if let Some(bell) = parsed.sounds.bell {
        config.sounds.bell = bell;
    }
    if let Some(blocked) = parsed.sounds.blocked {
        config.sounds.blocked = blocked;
    }
    if let Some(done) = parsed.sounds.done {
        config.sounds.done = done;
    }
    if let Some(error) = parsed.sounds.error {
        config.sounds.error = error;
    }
    if let Some(throttle_ms) = parsed.sounds.throttle_ms {
        let clamped = throttle_ms.clamp(100, 60_000);
        if clamped != throttle_ms {
            warnings.push(format!(
                "Sound throttle {throttle_ms}ms out of range; clamped to {clamped}ms"
            ));
        }
        config.sounds.throttle_ms = clamped;
    }
    config.sounds.bell_file = non_empty(parsed.sounds.bell_file).map(expand_path);
    config.sounds.blocked_file = non_empty(parsed.sounds.blocked_file).map(expand_path);
    config.sounds.done_file = non_empty(parsed.sounds.done_file).map(expand_path);
    config.sounds.error_file = non_empty(parsed.sounds.error_file).map(expand_path);
    config.sounds.player = non_empty(parsed.sounds.player);
    let has_explicit_navigation_editors = parsed.navigation.editors.is_some();
    if let Some(editors) = parsed.navigation.editors {
        config.navigation.replace_with_user_editors(
            editors
                .into_iter()
                .map(|name| name.trim().to_string())
                .filter(|name| !name.is_empty())
                .collect(),
        );
    }
    if let Some(close_pane) = parsed.confirm.close_pane {
        config.confirm.close_pane = close_pane;
    }
    if let Some(kill_workspace) = parsed.confirm.kill_workspace {
        config.confirm.kill_workspace = kill_workspace;
    }
    if let Some(kill_session) = parsed.confirm.kill_session {
        config.confirm.kill_session = kill_session;
    }
    if let Some(quit_ephemeral) = parsed.confirm.quit_ephemeral {
        config.confirm.quit_ephemeral = quit_ephemeral;
    }
    if let Some(new_temporary_session) = parsed.confirm.new_temporary_session {
        config.confirm.new_temporary_session = new_temporary_session;
    }
    if let Some(load_profile) = parsed.confirm.load_profile {
        config.confirm.load_profile = load_profile;
    }

    config.scratchpad.command = non_empty(parsed.scratchpad.command);
    config.scratchpad.cwd =
        non_empty(parsed.scratchpad.cwd).map(|cwd| expand_path(cwd).to_string_lossy().to_string());
    if let Some(height) = parsed.scratchpad.height {
        let clamped = height.clamp(SCRATCHPAD_MIN_HEIGHT, SCRATCHPAD_MAX_HEIGHT);
        if (clamped - height).abs() > f32::EPSILON {
            warnings.push(format!(
                "Scratchpad height {height} out of range; clamped to {clamped}"
            ));
        }
        config.scratchpad.height = clamped;
    }

    let contributions =
        extensions.into_contributions(&parsed.extensions.disabled, &parsed.extensions.settings);
    let suggested_keybindings = contributions.suggested_keybindings;
    apply_workbar_config(
        &mut config.workbar,
        parsed.workbar,
        contributions.workbar_segments,
        &mut warnings,
    );
    if !has_explicit_navigation_editors {
        config
            .navigation
            .add_extension_targets(&contributions.navigation_targets);
    }
    config.extension_problems = contributions.problem_count;
    warnings.extend(contributions.warnings);
    // Sidebar tabs are merged inside the sidebar pass rather than appended after it: placement is
    // resolved there, and a tab that arrived too late to be placed would be unreachable.
    apply_sidebar_config(
        &mut config.sidebar,
        parsed.sidebar,
        super::sidebar::SidebarContributions {
            tabs: contributions.sidebar_tabs,
            suggestions: contributions.sidebar_locations,
            presets: contributions.sidebar_presets,
            tab_settings: contributions.sidebar_tab_settings,
        },
        &mut warnings,
    );
    config.sidebar.tab_settings.insert(
        "worktrees".to_string(),
        super::sidebar::worktrees_group(
            config.worktrees.delete_branch,
            delete_branch_set,
            skip_ignored_confirmation,
        ),
    );
    config.rules = build_rules(parsed.rules, &mut warnings);
    config.hints = build_hints(parsed.hints, &mut warnings);
    config.link_handlers = super::links::build_handlers(parsed.links, &mut warnings);
    config.link_handlers.extend(contributions.link_handlers);
    config.context_menus = super::menus::build(parsed.context_menus, &mut warnings);
    config.context_menus.extend(contributions.context_menus);
    super::menus::apply_hidden(&mut config.context_menus, &parsed.mouse.hidden_menus);
    config.hooks = build_hooks(parsed.hooks, &mut warnings);
    config.commands = build_named_commands(parsed.commands, &mut warnings);
    config.active_extensions = contributions.active_ids;
    config.installed_extensions = contributions.installed_ids;
    config.extension_runtime = contributions.runtime;
    config.extension_placements = contributions.placements;
    config.commands.extend(contributions.commands);
    // Config entries first: an id shared with a built-in replaces it, and an extension's ids are
    // namespaced so they can only ever add.
    config.agents = crate::agent_detection::build_definitions(
        parsed.agents,
        crate::agent_detection::AgentOrigin::Config,
        &crate::agent_detection::AgentCatalog::builtin_definitions(),
        &mut warnings,
    );
    config.agents.extend(contributions.agents);
    let known: HashSet<_> = crate::agent_detection::AgentCatalog::shared_builtin()
        .definitions()
        .chain(&config.agents)
        .map(|agent| agent.id().to_string())
        .collect();
    config.agent_launch =
        super::agent_launch::build(parsed.agent_launch, |id| known.contains(id), &mut warnings);
    let named_ids: HashSet<_> = config
        .commands
        .iter()
        .map(|command| command.id.clone())
        .collect();
    config.services = crate::config::services::build_services(parsed.services, &mut warnings);
    config.services.extend(contributions.services);
    let explicitly_configured_actions = parsed
        .keys
        .iter()
        .filter(|(id, spec)| {
            crate::commands::is_extension_bindable_action(id)
                && !matches!(spec, KeyBindingSpec::UserCommand(_))
        })
        .map(|(id, _)| id.clone())
        .collect::<HashSet<_>>();
    let mut user_commands = Vec::new();
    config.key_sources = build_key_sources(
        parsed.keys,
        &config.input,
        &named_ids,
        &mut user_commands,
        &mut warnings,
    );
    config.key_overrides = resolve_key_overrides(&config.key_sources, &config.input);
    config.user_commands = user_commands;
    config.extension_key_defaults = resolve_extension_key_defaults(&config, &mut warnings);
    let resolved = super::extensions::resolve_suggested_keybindings(
        &config,
        suggested_keybindings,
        &explicitly_configured_actions,
        &mut warnings,
    );
    config.extension_action_key_defaults = resolved.active;
    config.suggested_keybinding_resolutions = resolved.diagnostics;

    LoadedConfig::applied(config, warnings)
}

/// Turn each extension's suggested chord into a real binding, unless something already answers to
/// it.
///
/// A suggestion is the weakest claim in the system. It loses to a built-in default, to anything the
/// user wrote in `[keys]`, and to an extension that asked first — and it loses to a chord that
/// merely *starts* with an existing one, because typing that prefix would fire the other command
/// before the second step arrived. Losing is reported and costs nothing else: the command is still
/// in the palette and the user can bind it by hand.
fn resolve_extension_key_defaults(
    config: &Config,
    warnings: &mut Vec<String>,
) -> HashMap<String, Vec<KeyBinding>> {
    let mut claimed: Vec<(KeyBinding, String)> = hard_claims(config)
        .into_iter()
        .map(|claim| {
            let owner = match claim.owner {
                KeymapOwner::Core(id) | KeymapOwner::Override(id) => format!("`{id}`"),
                KeymapOwner::UserCommand(_) => "a `[keys]` command".to_string(),
            };
            (claim.binding, owner)
        })
        .collect();

    let prefix = format!(
        "{} {}",
        config.input.prefix.canonical_lowercase(),
        crate::commands::EXTENSION_KEY_LEADER
    );
    let mut defaults: HashMap<String, Vec<KeyBinding>> = HashMap::new();
    for command in &config.commands {
        let Some(steps) = command.default_key.as_deref() else {
            continue;
        };
        // An explicit `[keys]` entry for this very command already decided the question.
        if config.key_overrides.contains_key(&command.id) {
            continue;
        }
        let Ok(binding) = KeyBinding::from_str(&format!("{prefix} {steps}")) else {
            continue;
        };
        let conflict = claimed
            .iter()
            .find(|(existing, _)| binding.conflicts_with(existing));
        match conflict {
            Some((_, owner)) => warnings.push(format!(
                "Extension command `{}` suggests `{}`, which {owner} already uses; bind it in `[keys]` to use it anyway",
                command.id,
                binding.to_source()
            )),
            None => {
                claimed.push((binding.clone(), format!("`{}`", command.id)));
                defaults.insert(command.id.clone(), vec![binding]);
            }
        }
    }
    defaults
}

fn parse_file_config(text: &str, path: &Path, warnings: &mut Vec<String>) -> Option<FileConfig> {
    let value: toml::Value = match toml::from_str(text) {
        Ok(value) => value,
        Err(err) => {
            warnings.push(parse_failure(path, &err));
            return None;
        }
    };
    let unknown = value
        .as_table()
        .map(super::unknown_keys::collect_unknown_keys)
        .unwrap_or_default();
    let mut dropped = Vec::new();
    match deserialize_dropping_unreadable(value, &mut dropped) {
        Ok(parsed) => {
            for key in unknown {
                if key == "session.terminal_engine" {
                    warnings.push("Remove `terminal_engine` from [session]. rozi always uses the native terminal engine.".into());
                } else {
                    warnings.push(format!("Unknown config key `{key}`; ignored"));
                }
            }
            warnings.extend(dropped);
            Some(parsed)
        }
        Err(err) => {
            warnings.push(parse_failure(path, &err));
            None
        }
    }
}

/// Deserialize `value`, dropping each value that does not fit its key, with a warning naming the
/// key, so one wrong value costs that setting alone rather than the whole file.
///
/// The failing key comes from the error's path, and the value there is removed before trying
/// again. Inside an entry of an array of tables the whole entry goes, since an entry with a field
/// missing is not the entry the file describes; the other entries stay. An error with no path into
/// the document still fails the load. Every retry removes a value, so the loop ends.
fn deserialize_dropping_unreadable(
    mut value: toml::Value,
    warnings: &mut Vec<String>,
) -> Result<FileConfig, toml::de::Error> {
    let mut removed = RemovedEntries::default();
    loop {
        let err = match serde_path_to_error::deserialize::<_, FileConfig>(value.clone()) {
            Ok(parsed) => return Ok(parsed),
            Err(err) => err,
        };
        let Some(dropped) = remove_value_at(&mut value, err.path(), &mut removed) else {
            return Err(err.into_inner());
        };
        let reason = describe_value_error(&err.inner().to_string());
        warnings.push(match dropped.entry {
            Some(entry) => format!(
                "Invalid config value `{}` ({reason}); `{entry}` ignored",
                dropped.key
            ),
            None => format!("Invalid config value `{}` ({reason}); ignored", dropped.key),
        });
    }
}

/// Array entries already removed, by the key of their array, as indices in the file. Keys in
/// warnings use the file's indices, not the shifted ones of what is left.
#[derive(Default)]
struct RemovedEntries(HashMap<String, Vec<usize>>);

impl RemovedEntries {
    /// The file index of what is now entry `index` of the array at `key`.
    fn file_index(&self, key: &str, index: usize) -> usize {
        let mut removed = self.0.get(key).cloned().unwrap_or_default();
        removed.sort_unstable();
        removed.into_iter().fold(
            index,
            |index, gone| if gone <= index { index + 1 } else { index },
        )
    }
}

/// What [`remove_value_at`] removed.
struct DroppedValue {
    /// The key whose value could not be read, as the file spells it.
    key: String,
    /// The array-of-tables entry removed with it, when it sat inside one.
    entry: Option<String>,
}

/// Remove the value `path` reaches in `root`, or the array-of-tables entry holding it; `None`
/// when the path reaches nothing below the root.
fn remove_value_at(
    root: &mut toml::Value,
    path: &serde_path_to_error::Path,
    removed: &mut RemovedEntries,
) -> Option<DroppedValue> {
    // Each step into the value as it is now, with the key of the value it steps from.
    let mut steps: Vec<(Step, String)> = Vec::new();
    // How many steps reach the outermost array-of-tables entry on the path, with its key.
    let mut entry: Option<(usize, String)> = None;
    let mut node = &*root;
    let mut key = String::new();
    for segment in path {
        let (step, next, next_key) = match segment {
            serde_path_to_error::Segment::Map { key: name } => {
                let next = node.as_table().and_then(|table| table.get(name));
                let next_key = if key.is_empty() {
                    name.clone()
                } else {
                    format!("{key}.{name}")
                };
                (Step::Key(name.clone()), next, next_key)
            }
            serde_path_to_error::Segment::Seq { index } => {
                let next = node.as_array().and_then(|array| array.get(*index));
                let next_key = format!("{key}[{}]", removed.file_index(&key, *index));
                (Step::Index(*index), next, next_key)
            }
            serde_path_to_error::Segment::Enum { .. } | serde_path_to_error::Segment::Unknown => {
                break;
            }
        };
        let Some(next) = next else { break };
        steps.push((step, key));
        if entry.is_none() && matches!(steps.last(), Some((Step::Index(_), _))) && next.is_table() {
            entry = Some((steps.len(), next_key.clone()));
        }
        node = next;
        key = next_key;
    }
    let cut = entry.as_ref().map_or(steps.len(), |(depth, _)| *depth);
    let ((last, parent_key), parents) = steps[..cut].split_last()?;
    let mut parent = &mut *root;
    for (step, _) in parents {
        parent = match step {
            Step::Key(name) => parent.as_table_mut()?.get_mut(name)?,
            Step::Index(index) => parent.as_array_mut()?.get_mut(*index)?,
        };
    }
    match last {
        Step::Key(name) => {
            parent.as_table_mut()?.remove(name)?;
        }
        Step::Index(index) => {
            parent.as_array_mut()?.remove(*index);
            let file_index = removed.file_index(parent_key, *index);
            removed
                .0
                .entry(parent_key.clone())
                .or_default()
                .push(file_index);
        }
    }
    let entry = entry.map(|(_, entry)| entry).filter(|entry| *entry != key);
    Some(DroppedValue { key, entry })
}

/// One step into a TOML document.
enum Step {
    Key(String),
    Index(usize),
}

/// A deserialize error in the words of the config file: what the key expects, then what it got,
/// with TOML's names for shapes rather than the schema's type names.
fn describe_value_error(message: &str) -> String {
    // toml ends its message with the key, without array indices; the warning names it already.
    let message = message.lines().next().unwrap_or_default().trim_end();
    if let Some((found, expected)) = message
        .strip_prefix("invalid type: ")
        .and_then(|rest| rest.split_once(", expected "))
    {
        let found = match found {
            "map" => "a table",
            "sequence" => "an array",
            other => other,
        };
        return format!("expected {}, found {found}", toml_shape(expected));
    }
    if let Some((value, expected)) = message
        .strip_prefix("invalid value: ")
        .and_then(|rest| rest.split_once(", expected "))
    {
        let shape = toml_shape(expected);
        return match value.split_once(' ') {
            Some(("integer" | "floating", number))
                if shape == "an integer" || shape == "a number" =>
            {
                format!("{} is out of range", number.trim_start_matches("point "))
            }
            _ => format!("expected {shape}, found {value}"),
        };
    }
    if message.starts_with("data did not match any variant of untagged enum") {
        return "not a form this setting accepts".to_string();
    }
    message.to_string()
}

/// A serde expectation as the TOML shape a user writes.
fn toml_shape(expected: &str) -> &str {
    match expected {
        "u8" | "u16" | "u32" | "u64" | "usize" | "i8" | "i16" | "i32" | "i64" | "isize" => {
            "an integer"
        }
        "f32" | "f64" => "a number",
        "a sequence" => "an array",
        _ if expected.starts_with("struct ") || expected.ends_with("map") => "a table",
        other => other,
    }
}

/// toml ends its error text with a newline; a warning is one message, so it ends with its text.
fn parse_failure(path: &Path, err: &impl std::fmt::Display) -> String {
    format!(
        "Config parse failed for {}: {}",
        path.display(),
        err.to_string().trim_end()
    )
}

fn build_hooks(hooks: Vec<HookFileConfig>, warnings: &mut Vec<String>) -> Vec<HookConfig> {
    hooks
        .into_iter()
        .filter_map(|hook| {
            let Some(event) = crate::events::EventKind::parse(&hook.event) else {
                warnings.push(format!("Ignored unknown hook event `{}`", hook.event));
                return None;
            };
            if hook.run.trim().is_empty() {
                warnings.push(format!("Ignored empty hook for `{}`", hook.event));
                return None;
            }
            Some(HookConfig {
                event,
                run: hook.run,
            })
        })
        .collect()
}

pub fn config_path() -> PathBuf {
    // An isolated test process ignores the explicit override: it exists to keep every write inside
    // a scratch root, and a `ROZI_CONFIG` inherited from the developer's shell points out of it.
    if !crate::platform::paths::user_dirs_are_isolated()
        && let Ok(path) = std::env::var("ROZI_CONFIG")
    {
        return expand_path(path);
    }
    config_home().join("config.toml")
}

/// The `rozi` config directory (already includes the `rozi` segment - callers should join
/// filenames directly, e.g. `config_home().join("config.toml")`).
///
/// Delegates to [`crate::platform::paths::config_dir`]; kept as a thin wrapper here (rather than
/// switching every call site to the platform module directly) so `config_path()`/`profiles_dir()`/
/// `themes_dir()` in this module family don't need to change beyond the path they join onto it.
pub(super) fn config_home() -> PathBuf {
    crate::platform::paths::config_dir(&crate::platform::paths::PlatformEnv::from_process())
}

fn home_dir() -> Option<PathBuf> {
    crate::platform::paths::PlatformEnv::from_process().home
}

pub(crate) fn expand_path(path: impl AsRef<Path>) -> PathBuf {
    let path = path.as_ref();
    let text = path.to_string_lossy();
    if text == "~" {
        return home_dir().unwrap_or_else(|| PathBuf::from("~"));
    }
    if let Some(rest) = text.strip_prefix("~/") {
        return home_dir()
            .map(|home| home.join(rest))
            .unwrap_or_else(|| PathBuf::from(text.as_ref()));
    }
    PathBuf::from(text.as_ref())
}

/// Bounds `tui-lipan`'s `App::frame_rate` accepts. Rozi clamps against them itself rather than
/// letting the framework do it silently, so a typo (`frame_rate = 6`) warns instead of leaving the
/// user at an unexplained 15.
pub const MIN_FRAME_RATE: u16 = 15;
/// Upper bound of the range described by [`MIN_FRAME_RATE`].
pub const MAX_FRAME_RATE: u16 = 480;

fn clamp_frame_rate(value: u16, warnings: &mut Vec<String>) -> u16 {
    let clamped = value.clamp(MIN_FRAME_RATE, MAX_FRAME_RATE);
    if clamped != value {
        warnings.push(format!(
            "Clamped frame_rate {value} to {clamped} (supported range {MIN_FRAME_RATE}-{MAX_FRAME_RATE})"
        ));
    }
    clamped
}

fn clamp_update_interval(value: u32, warnings: &mut Vec<String>) -> u32 {
    let clamped = value.max(UpdatesConfig::MIN_INTERVAL_HOURS);
    if clamped != value {
        warnings.push(format!(
            "Clamped updates.interval_hours {value} to {clamped} (minimum {})",
            UpdatesConfig::MIN_INTERVAL_HOURS
        ));
    }
    clamped
}

fn apply_pane_border_style(
    field: &mut PaneBorderStyle,
    value: Option<&str>,
    key: &str,
    warnings: &mut Vec<String>,
) {
    let Some(value) = value else {
        return;
    };
    match PaneBorderStyle::parse(value) {
        Some(style) => *field = style,
        None => warnings.push(format!(
            "Ignored unknown pane.{key} \"{value}\" (expected one of: {})",
            PaneBorderStyle::expected_ids()
        )),
    }
}

pub(super) fn non_empty(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// Like [`non_empty`], but for the argument-preserving `shell`/`command_shell` form: trims the
/// program (first element) and rejects an empty program, an empty array, or a bare empty string.
fn non_empty_argv(value: Option<ShellFileValue>) -> Option<Vec<String>> {
    let mut argv = value?.into_argv();
    let program = argv.first_mut()?;
    *program = program.trim().to_string();
    if program.is_empty() {
        return None;
    }
    Some(argv)
}

#[cfg(test)]
mod file_tests {
    use super::*;

    #[test]
    fn desktop_font_keeps_family_order_and_reports_invalid_keys() {
        let loaded = load_config_from_text(
            r#"
                [desktop.font]
                family = [" JetBrains Mono ", "Monospace"]
                size = 14
                ligatures = true
                features = { zero = true, ss01 = 2, bad = false }
                variations = { wght = 510 }
                hinting = "none"
                icons = "own-cells"
                adjust_cell_height = -2
                typo = true
            "#,
            Path::new("config.toml"),
        );
        assert!(!loaded.rejected, "{:?}", loaded.warnings);
        let font = loaded.config.desktop_font;
        assert_eq!(font.families, ["JetBrains Mono", "Monospace"]);
        assert_eq!(font.points.to_bits(), 14.0_f32.to_bits());
        assert!(font.ligatures);
        assert_eq!(font.features, [(*b"ss01", 2), (*b"zero", 1)]);
        assert_eq!(font.variations, [(*b"wght", 510.0)]);
        assert!(!font.hinting);
        assert!(!font.wide_icons);
        assert_eq!(font.adjust_cell_height.to_bits(), (-2.0_f32).to_bits());
        assert_eq!(loaded.warnings.len(), 2, "{:?}", loaded.warnings);
        for key in ["desktop.font.typo", "desktop.font.features.bad"] {
            assert!(loaded.warnings.iter().any(|warning| warning.contains(key)));
        }

        let loaded = load_config_from_text(
            "[desktop.font]\nfamily = \"Menlo\"\nsize = 200",
            Path::new("config.toml"),
        );
        assert_eq!(loaded.config.desktop_font.families, ["Menlo"]);
        assert_eq!(
            loaded.config.desktop_font.points.to_bits(),
            tui_lipan::host::WindowFont::default().points.to_bits()
        );
        assert!(
            loaded
                .warnings
                .iter()
                .any(|warning| warning.contains("desktop.font.size"))
        );
    }

    #[test]
    fn desktop_pane_effects_override_the_legacy_tile_switch() {
        use DesktopPaneEffects::*;
        for (settings, expected) in [
            ("", All),
            ("rounded_tiles = true", All),
            ("rounded_tiles = false", Floating),
            ("pane_effects = \"floating\"", Floating),
            ("rounded_tiles = false\npane_effects = \"all\"", All),
            ("rounded_tiles = true\npane_effects = \"off\"", Off),
        ] {
            let text = format!("[desktop]\n{settings}");
            let loaded = load_config_from_text(&text, Path::new("config.toml"));
            assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
            assert_eq!(loaded.config.desktop_pane_effects, expected, "{settings}");
            assert!(loaded.config.desktop_rounded_workbar, "{settings}");
        }
    }

    #[test]
    fn desktop_native_pane_permissions_are_separate_opt_ins() {
        for (settings, accessibility, drops) in [
            ("", false, false),
            ("native_pane_accessibility = true", true, false),
            ("native_pane_drag_and_drop = true", false, true),
        ] {
            let text = format!("[desktop]\n{settings}");
            let loaded = load_config_from_text(&text, Path::new("config.toml"));
            assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
            assert_eq!(
                loaded.config.desktop_native_pane_accessibility,
                accessibility
            );
            assert_eq!(loaded.config.desktop_native_pane_drag_and_drop, drops);
        }
    }

    #[test]
    fn desktop_window_options_parse_clamp_and_validate() {
        let loaded = load_config_from_text(
            "[desktop]\nrounded_workbar = false\nbackground_opacity = 0.85\ntranslucent_cells = \"all\"\nwindow_padding = [12, 8]\nbold_is_bright = true\nwindow_size = [120, 36]",
            Path::new("config.toml"),
        );
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert_eq!(
            loaded.config.desktop_background_opacity.to_bits(),
            0.85_f32.to_bits()
        );
        assert_eq!(
            loaded.config.desktop_translucent_cells,
            DesktopTranslucentCells::All
        );
        assert!(!loaded.config.desktop_rounded_workbar);
        assert_eq!(loaded.config.desktop_window_padding, [12, 8]);
        assert!(loaded.config.desktop_bold_is_bright);
        assert_eq!(loaded.config.desktop_window_size, Some((120, 36)));

        let clamped = load_config_from_text(
            "[desktop]\nbackground_opacity = 1.5\nwindow_padding = [8]\nwindow_size = [0, 36]",
            Path::new("config.toml"),
        );
        assert_eq!(
            clamped.config.desktop_background_opacity.to_bits(),
            1.0_f32.to_bits()
        );
        assert_eq!(
            clamped.config.desktop_translucent_cells,
            DesktopTranslucentCells::Surfaces
        );
        assert_eq!(clamped.config.desktop_window_padding, [0, 0]);
        assert_eq!(clamped.config.desktop_window_size, None);
        assert!(
            clamped
                .warnings
                .iter()
                .any(|warning| warning.contains("desktop.background_opacity"))
        );
        assert!(
            clamped
                .warnings
                .iter()
                .any(|warning| warning.contains("desktop.window_padding"))
        );
        assert!(
            clamped
                .warnings
                .iter()
                .any(|warning| warning.contains("desktop.window_size"))
        );

        let nan = load_config_from_text(
            "[desktop]\nbackground_opacity = nan\nwindow_size = [120]",
            Path::new("config.toml"),
        );
        assert_eq!(
            nan.config.desktop_background_opacity.to_bits(),
            1.0_f32.to_bits()
        );
        assert_eq!(nan.config.desktop_window_size, None);
        assert_eq!(nan.warnings.len(), 2, "{:?}", nan.warnings);
    }

    #[test]
    fn macos_option_as_alt_defaults_to_the_left_key() {
        for (value, expected) in [
            ("none", DesktopMacosOptionAsAlt::None),
            ("left", DesktopMacosOptionAsAlt::Left),
            ("right", DesktopMacosOptionAsAlt::Right),
            ("both", DesktopMacosOptionAsAlt::Both),
        ] {
            let text = format!("[desktop]\nmacos_option_as_alt = \"{value}\"");
            let loaded = load_config_from_text(&text, Path::new("config.toml"));
            assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
            assert_eq!(loaded.config.desktop_macos_option_as_alt, expected);
        }

        for text in ["", "[desktop]\nmacos_option_as_alt = \"invalid\""] {
            let loaded = load_config_from_text(text, Path::new("config.toml"));
            assert_eq!(
                loaded.config.desktop_macos_option_as_alt,
                DesktopMacosOptionAsAlt::Left
            );
            assert_eq!(loaded.warnings.len(), usize::from(!text.is_empty()));
        }
    }

    #[test]
    fn structured_hooks_parse_and_keep_multiple_entries() {
        let parsed: FileConfig = toml::from_str(
            r#"
            [[hooks]]
            event = "pane-exited"
            run = "first"

            [[hooks]]
            event = "pane-exited"
            run = "second"
            "#,
        )
        .expect("config parses");
        let hooks = build_hooks(parsed.hooks, &mut Vec::new());
        assert_eq!(hooks.len(), 2);
        assert!(
            hooks
                .iter()
                .all(|hook| hook.event == crate::events::EventKind::PaneExited)
        );
        assert_eq!(hooks[0].run, "first");
        assert_eq!(hooks[1].run, "second");
    }

    #[test]
    fn unknown_and_empty_hooks_are_dropped_with_warnings() {
        let parsed: FileConfig = toml::from_str(
            r#"
            [[hooks]]
            event = "future-event"
            run = "ignored"

            [[hooks]]
            event = "pane-exited"
            run = "  "

            [[hooks]]
            event = "pane-spawned"
            run = "kept"
            "#,
        )
        .expect("config parses");
        let mut warnings = Vec::new();
        let hooks = build_hooks(parsed.hooks, &mut warnings);
        assert_eq!(
            hooks,
            vec![HookConfig {
                event: crate::events::EventKind::PaneSpawned,
                run: "kept".into(),
            }]
        );
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(
            warnings
                .iter()
                .any(|warning| warning.contains("future-event"))
        );
        assert!(
            warnings
                .iter()
                .any(|warning| warning.contains("empty hook"))
        );
    }

    #[test]
    fn shell_integration_section_parses_its_mode() {
        let parsed: FileConfig =
            toml::from_str("[shell_integration]\nmode = \"off\"").expect("config parses");
        assert_eq!(parsed.shell_integration.mode.as_deref(), Some("off"));
        assert_eq!(
            ShellIntegrationMode::parse("off"),
            Some(ShellIntegrationMode::Off)
        );
        assert_eq!(ShellIntegrationMode::parse("sometimes"), None);
    }

    #[test]
    fn clipboard_mouse_policies_parse() {
        let loaded = load_config_from_text(
            "[clipboard]\ncopy_on_select = \"primary\"\nmiddle_click_paste = \"clipboard\"\nright_click = \"copy-or-paste\"\ncopy_feedback = \"scan\"\ncopy_feedback_on_select = true\ncopy_toast = false\nclear_selection_after_copy = true\n[mouse]\ncontext_menu_modifier = \"ctrl+shift\"",
            Path::new("config.toml"),
        );

        assert_eq!(
            loaded.config.clipboard.copy_on_select,
            CopyOnSelect::PrimarySelection
        );
        assert_eq!(loaded.config.clipboard.copy_feedback, CopyFeedback::Scan);
        assert!(loaded.config.clipboard.copy_feedback_on_select);
        assert!(!loaded.config.clipboard.copy_toast);
        assert!(loaded.config.clipboard.clear_selection_after_copy);
        assert_eq!(
            loaded.config.clipboard.middle_click_paste,
            MiddleClickPaste::Clipboard
        );
        assert_eq!(
            loaded.config.clipboard.right_click,
            RightClickClipboardAction::CopyOrPaste
        );
        assert_eq!(
            loaded.config.mouse.context_menu_modifier,
            Some(tui_lipan::KeyMods {
                ctrl: true,
                shift: true,
                ..tui_lipan::KeyMods::NONE
            })
        );
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
    }

    #[test]
    fn unknown_clipboard_mouse_policies_warn_and_keep_defaults() {
        let loaded = load_config_from_text(
            "[clipboard]\ncopy_on_select = \"magic\"\nmiddle_click_paste = \"magic\"\nright_click = \"magic\"\ncopy_feedback = \"magic\"",
            Path::new("config.toml"),
        );

        assert_eq!(loaded.config.clipboard, ClipboardConfig::default());
        assert_eq!(loaded.warnings.len(), 4, "{:?}", loaded.warnings);
        assert!(
            loaded
                .warnings
                .iter()
                .any(|warning| warning.contains("copy_feedback"))
        );
        assert!(
            loaded
                .warnings
                .iter()
                .any(|warning| warning.contains("copy_on_select"))
        );
        assert!(
            loaded
                .warnings
                .iter()
                .any(|warning| warning.contains("middle_click_paste"))
        );
        assert!(
            loaded
                .warnings
                .iter()
                .any(|warning| warning.contains("right_click"))
        );
    }

    #[test]
    fn confirm_section_overrides_defaults() {
        let defaults = ConfirmConfig::default();
        assert!(!defaults.close_pane);
        assert!(defaults.kill_workspace);
        assert!(defaults.kill_session);
        assert!(defaults.quit_ephemeral);
        assert!(defaults.new_temporary_session);

        let parsed: FileConfig = toml::from_str(
            "[confirm]\nclose_pane = true\nkill_workspace = false\nquit_ephemeral = false\nnew_temporary_session = false",
        )
        .expect("config parses");
        assert_eq!(parsed.confirm.close_pane, Some(true));
        assert_eq!(parsed.confirm.kill_workspace, Some(false));
        assert_eq!(parsed.confirm.kill_session, None);
        assert_eq!(parsed.confirm.quit_ephemeral, Some(false));
        assert_eq!(parsed.confirm.new_temporary_session, Some(false));
    }

    #[test]
    fn session_picker_open_on_loads_and_rejects_unknown_modes() {
        for (value, expected) in [
            ("current-host", SessionPickerOpenOn::CurrentHost),
            ("all", SessionPickerOpenOn::All),
            ("last-tab", SessionPickerOpenOn::CurrentHost),
        ] {
            let loaded = load_config_from_text(
                &format!("[session]\npicker_open_on = \"{value}\""),
                Path::new("config.toml"),
            );
            assert_eq!(loaded.config.session.picker_open_on, expected);
            assert_eq!(
                loaded.warnings.is_empty(),
                value != "last-tab",
                "{:?}",
                loaded.warnings
            );
        }
        assert_eq!(
            Config::default().session.picker_open_on,
            SessionPickerOpenOn::CurrentHost
        );
    }

    #[test]
    fn session_on_attach_parses_modes_and_warns_on_unknown_values() {
        use crate::config::SessionOnAttach;
        for mode in SessionOnAttach::all() {
            let loaded = load_config_from_text(
                &format!("[session]\non_attach = \"{}\"", mode.as_str()),
                Path::new("config.toml"),
            );
            assert_eq!(loaded.config.session.on_attach, *mode);
            assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        }
        assert_eq!(Config::default().session.on_attach, SessionOnAttach::Ask);
        let loaded = load_config_from_text(
            "[session]\non_attach = \"invalid\"",
            Path::new("config.toml"),
        );
        assert_eq!(loaded.config.session.on_attach, SessionOnAttach::Ask);
        assert!(
            loaded
                .warnings
                .iter()
                .any(|warning| warning.contains("session.on_attach"))
        );
    }

    /// Each key sets its own field: a restore that read one for the other would run commands
    /// under the agents' `auto`.
    #[test]
    fn session_section_parses_every_resurrect_mode_into_its_own_key() {
        use crate::config::RestoreMode::{Auto, Hold, Never};
        for (foreground, agents, programs) in [
            (Auto, Never, Hold),
            (Hold, Auto, Never),
            (Never, Hold, Auto),
        ] {
            let loaded = load_config_from_text(
                &format!(
                    "[session]\nresurrect_foreground = \"{}\"\nresurrect_agents = \"{}\"\nresurrect_programs = \"{}\"",
                    foreground.as_str(),
                    agents.as_str(),
                    programs.as_str()
                ),
                Path::new("config.toml"),
            );
            assert_eq!(loaded.config.session.resurrect_foreground, foreground);
            assert_eq!(loaded.config.session.resurrect_agents, agents);
            assert_eq!(loaded.config.session.resurrect_programs, programs);
            assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        }

        // An unreadable value must leave the default standing rather than resolve to something
        // that re-runs commands the user did not ask for, so it warns and changes nothing.
        let loaded = load_config_from_text(
            "[session]\nresurrect_foreground = \"maybe\"",
            Path::new("config.toml"),
        );
        assert_eq!(loaded.config.session.resurrect_foreground, Hold);
        assert!(
            loaded
                .warnings
                .iter()
                .any(|warning| warning.contains("resurrect_foreground")),
            "{:?}",
            loaded.warnings
        );
    }

    /// The server reads these at both ends of a resurrection, so its own defaults must agree with
    /// the config's. A server started without a config must not restore differently.
    #[test]
    fn resurrect_defaults_agree_on_both_sides() {
        let config = crate::config::Config::default().session;
        let server = crate::session::server::ServerSettings::default();
        assert_eq!(config.resurrect_foreground, server.resurrect_foreground);
        assert_eq!(config.resurrect_agents, server.resurrect_agents);
        assert_eq!(config.resurrect_programs, server.resurrect_programs);

        // Takeover is on unless a config turns it off, and the server's own settings default
        // agrees - a server started without a config must not behave differently from one
        // started with the default config.
        assert!(config.allow_takeover);
        assert!(server.allow_takeover);
        let loaded = load_config_from_text(
            "[session]\nallow_takeover = false",
            Path::new("config.toml"),
        );
        assert!(!loaded.config.session.allow_takeover);
    }

    #[test]
    fn sleep_policy_defaults_off_and_parses_both_values() {
        assert!(!Config::default().session.keep_awake_while_agents_work);
        assert!(!crate::session::server::ServerSettings::default().keep_awake_while_agents_work);
        for enabled in [false, true] {
            let loaded = load_config_from_text(
                &format!("[session]\nkeep_awake_while_agents_work = {enabled}"),
                Path::new("config.toml"),
            );
            assert_eq!(loaded.config.session.keep_awake_while_agents_work, enabled);
            assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        }
    }

    #[test]
    fn top_level_input_aliases_are_ignored_with_a_warning() {
        let loaded = load_config_from_text(
            "prefix = \"ctrl-a\"\nmodifier = \"super\"",
            Path::new("config.toml"),
        );
        assert!(!loaded.rejected);
        assert_eq!(
            loaded.config.input.prefix,
            crate::config::InputConfig::default().prefix
        );
        assert!(
            loaded
                .warnings
                .iter()
                .any(|warning| warning.contains("`prefix`")),
            "{:?}",
            loaded.warnings
        );
        assert!(
            loaded
                .warnings
                .iter()
                .any(|warning| warning.contains("`modifier`")),
            "{:?}",
            loaded.warnings
        );
    }

    #[test]
    fn unknown_key_does_not_drop_the_rest_of_the_file() {
        let loaded = load_config_from_text(
            "[theme]\nname = \"catppuccin\"\n[sidebar]\ngap = false\nwidht = 7\n",
            Path::new("config.toml"),
        );
        assert!(!loaded.rejected);
        assert_eq!(loaded.config.theme.name, "catppuccin");
        assert!(!loaded.config.sidebar.gap);
        assert!(
            loaded
                .warnings
                .iter()
                .any(|warning| warning.contains("`sidebar.widht`")),
            "{:?}",
            loaded.warnings
        );
    }

    #[test]
    fn invalid_toml_rejects_the_document() {
        let loaded = load_config_from_text("frame_rate =\n", Path::new("config.toml"));
        assert!(loaded.rejected);
        assert_eq!(loaded.config.frame_rate, Config::default().frame_rate);
        assert!(
            loaded
                .warnings
                .iter()
                .any(|warning| warning.contains("Config parse failed")
                    && warning == warning.trim_end()),
            "{:?}",
            loaded.warnings
        );

        // TOML's top level is always a table, so the only way to fail there is a value no key
        // owns; an array at the root is not valid TOML at all.
        let loaded = load_config_from_text("[1, 2]\n", Path::new("config.toml"));
        assert!(loaded.rejected);
    }

    fn assert_warns(loaded: &LoadedConfig, expected: &[&str]) {
        assert!(!loaded.rejected, "{:?}", loaded.warnings);
        assert_eq!(
            loaded.warnings,
            expected
                .iter()
                .map(|warning| warning.to_string())
                .collect::<Vec<_>>()
        );
    }

    /// A value of the wrong type costs that setting alone: the rest of the file applies.
    #[test]
    fn a_wrong_type_at_the_top_level_drops_only_that_value() {
        let loaded = load_config_from_text(
            "scrollback = \"lots\"\nframe_rate = 30\n",
            Path::new("config.toml"),
        );
        assert_warns(
            &loaded,
            &[
                "Invalid config value `scrollback` (expected an integer, found string \"lots\"); ignored",
            ],
        );
        assert_eq!(loaded.config.scrollback, Config::default().scrollback);
        assert_eq!(loaded.config.frame_rate, 30);
    }

    #[test]
    fn a_wrong_type_in_a_nested_table_drops_only_that_value() {
        let loaded = load_config_from_text(
            r#"
            frame_rate = 30

            [animations]
            cursor_trail = "jump"

            [theme]
            name = "nord"
            "#,
            Path::new("config.toml"),
        );
        assert_warns(
            &loaded,
            &[
                "Invalid config value `animations.cursor_trail` (expected a table, found string \"jump\"); ignored",
            ],
        );
        assert_eq!(loaded.config.theme.name, "nord");
        assert_eq!(loaded.config.frame_rate, 30);

        let loaded = load_config_from_text(
            "[animations.cursor_trail]\nopacity = \"half\"\nmax_length = 3.0\n",
            Path::new("config.toml"),
        );
        assert_warns(
            &loaded,
            &[
                "Invalid config value `animations.cursor_trail.opacity` (expected a number, found string \"half\"); ignored",
            ],
        );
    }

    /// In an array of tables a bad value drops its entry and leaves the others, and each is named by
    /// its place in the file.
    #[test]
    fn a_wrong_type_in_an_array_of_tables_drops_only_that_entry() {
        let loaded = load_config_from_text(
            r#"
            [[rules]]
            match = "btop"
            float = true

            [[rules]]
            match = "htop"
            width = "wide"

            [[hints]]
            pattern = 5

            [[hints]]
            pattern = 7

            [[hints]]
            pattern = "JIRA-[0-9]+"
            "#,
            Path::new("config.toml"),
        );
        assert_warns(
            &loaded,
            &[
                "Invalid config value `hints[0].pattern` (expected a string, found integer `5`); `hints[0]` ignored",
                "Invalid config value `hints[1].pattern` (expected a string, found integer `7`); `hints[1]` ignored",
                "Invalid config value `rules[1].width` (expected a number, found string \"wide\"); `rules[1]` ignored",
            ],
        );
        assert_eq!(loaded.config.rules.len(), 1);
        assert!(loaded.config.rules[0].float);
        assert_eq!(loaded.config.hints.len(), 1);
        assert_eq!(loaded.config.hints[0].pattern.as_str(), "JIRA-[0-9]+");
    }

    #[test]
    fn several_wrong_values_are_each_dropped_and_named() {
        let loaded = load_config_from_text(
            r#"
            scrollback = "lots"
            frame_rate = 30
            typo = 1

            [animations]
            cursor_trail = "jump"

            [theme]
            name = 7
            "#,
            Path::new("config.toml"),
        );
        assert!(!loaded.rejected);
        assert_eq!(loaded.config.frame_rate, 30);
        for key in [
            "Unknown config key `typo`",
            "`scrollback`",
            "`animations.cursor_trail`",
            "`theme.name`",
        ] {
            assert!(
                loaded.warnings.iter().any(|warning| warning.contains(key)),
                "{key} in {:?}",
                loaded.warnings
            );
        }
        assert_eq!(loaded.warnings.len(), 4, "{:?}", loaded.warnings);
    }

    /// Values the schema reads through alternatives, flattened tables, or plain arrays are dropped
    /// by the closest key the file names.
    #[test]
    fn values_read_through_alternatives_and_arrays_are_dropped_by_their_key() {
        let loaded = load_config_from_text(
            r#"
            shell = 5
            frame_rate = 30

            [extensions]
            disabled = ["acme.tools", 5]

            [[links.handlers]]
            schemes = ["jira"]
            run = 5
            "#,
            Path::new("config.toml"),
        );
        assert_warns(
            &loaded,
            &[
                "Invalid config value `extensions.disabled[1]` (expected a string, found integer `5`); ignored",
                "Invalid config value `links.handlers[0]` (expected a string, found integer `5`); ignored",
                "Invalid config value `shell` (not a form this setting accepts); ignored",
            ],
        );
        assert_eq!(loaded.config.shell, None);
        assert_eq!(loaded.config.frame_rate, 30);
    }

    /// A dock's layout is read key by key, so a bad value in one dock leaves the other dock and the
    /// rest of the first one as written.
    #[test]
    fn a_wrong_value_in_one_sidebar_dock_keeps_the_other() {
        let loaded = load_config_from_text(
            r#"
            [sidebar.layout.left]
            width = "wide"
            panels = [{ weight = 0.25, tabs = ["panes"] }]

            [sidebar.layout.right]
            width = 50
            panels = "two"
            "#,
            Path::new("config.toml"),
        );
        assert_warns(
            &loaded,
            &[
                "Invalid config value `sidebar.layout.left.width` (expected an integer, found string \"wide\"); ignored",
                "Invalid config value `sidebar.layout.right.panels` (expected an array, found string \"two\"); ignored",
            ],
        );
        let layout = &loaded.config.sidebar.layout;
        assert_eq!(layout.right.width, 50);
        assert_eq!(layout.left.panels[0].weight, 0.25);
        assert_eq!(layout.left.panels[0].tabs[0], "panes");
        assert_eq!(
            layout.left.width,
            crate::config::SidebarDockLayout::default().left.width
        );
    }

    /// However many values are wrong, each is dropped and the rest of the file still applies.
    #[test]
    fn many_wrong_values_never_reject_the_file() {
        let disabled = (0..200)
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        let loaded = load_config_from_text(
            &format!("frame_rate = 30\n\n[extensions]\ndisabled = [{disabled}]\n"),
            Path::new("config.toml"),
        );
        assert!(!loaded.rejected);
        assert_eq!(loaded.warnings.len(), 200);
        assert!(loaded.warnings[199].contains("`extensions.disabled[199]`"));
        assert_eq!(loaded.config.frame_rate, 30);
    }

    /// The extension manager, installs, and session deployments read `[extensions]` on their own;
    /// a bad value elsewhere must not hide it from them.
    #[test]
    fn extension_settings_survive_a_wrong_value_elsewhere() {
        let parsed = crate::config::extensions::parse_user_extension_config(
            "scrollback = \"lots\"\n\n[extensions]\ndisabled = [\"acme.tools\"]\n\n[extensions.\"acme.notes\"]\nwidth = 3\n",
        )
        .expect("the extensions settings are read");
        assert_eq!(parsed.disabled, ["acme.tools"]);
        assert!(parsed.settings.contains_key("acme.notes"));
        assert!(
            crate::config::extensions::parse_user_extension_config("[extensions\n").is_err(),
            "a file that is not TOML still fails"
        );
    }

    #[test]
    fn an_out_of_range_number_is_dropped_with_its_value() {
        let loaded = load_config_from_text("scrollback = -1\n", Path::new("config.toml"));
        assert_warns(
            &loaded,
            &["Invalid config value `scrollback` (`-1` is out of range); ignored"],
        );
    }

    #[test]
    fn config_warnings_toast_aggregates_multiple_entries() {
        assert_eq!(config_warnings_toast(&[]), None);
        assert_eq!(
            config_warnings_toast(&["one".into()]),
            Some(("Config warning".into(), "one".into()))
        );
        assert_eq!(
            config_warnings_toast(&["a".into(), "b".into()]),
            Some(("Config loaded with 2 warnings".into(), "a\nb".into()))
        );
    }

    #[test]
    fn worktrees_keys_load_without_warnings() {
        let loaded = load_config_from_text(
            "[worktrees]\nprofile = \"dev\"\ndirectory = \"~/worktrees\"",
            Path::new("config.toml"),
        );
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert_eq!(loaded.config.worktrees.profile.as_deref(), Some("dev"));
        assert_eq!(
            loaded.config.worktrees.directory.as_deref(),
            Some("~/worktrees")
        );
    }

    #[test]
    fn worktrees_sidebar_open_defaults_to_the_session() {
        let loaded = load_config_from_text("", Path::new("c.toml"));
        assert_eq!(loaded.config.worktrees.sidebar_open, WorktreeOpen::Session);
        let loaded =
            load_config_from_text("[worktrees]\nsidebar_open = \"pane\"", Path::new("c.toml"));
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert_eq!(loaded.config.worktrees.sidebar_open, WorktreeOpen::Pane);
        let loaded =
            load_config_from_text("[worktrees]\nsidebar_open = \"tab\"", Path::new("c.toml"));
        assert_eq!(loaded.warnings.len(), 1, "{:?}", loaded.warnings);
        assert_eq!(loaded.config.worktrees.sidebar_open, WorktreeOpen::Session);
    }

    #[test]
    fn worktrees_delete_branch_is_off_unless_set() {
        use crate::git::worktrees::BranchDeletion;
        for (text, expected) in [
            ("", BranchDeletion::NONE),
            ("delete_branch = []", BranchDeletion::NONE),
            (
                "delete_branch = [\"local\"]",
                BranchDeletion {
                    local: true,
                    remote: false,
                },
            ),
            (
                "delete_branch = [\"remote\", \"local\"]",
                BranchDeletion {
                    local: true,
                    remote: true,
                },
            ),
        ] {
            let loaded =
                load_config_from_text(&format!("[worktrees]\n{text}"), Path::new("c.toml"));
            assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
            assert_eq!(loaded.config.worktrees.delete_branch, expected, "{text}");
        }
        let loaded = load_config_from_text(
            "[worktrees]\ndelete_branch = [\"local\", \"all\"]",
            Path::new("c.toml"),
        );
        assert_eq!(loaded.warnings.len(), 1, "{:?}", loaded.warnings);
        assert_eq!(
            loaded.config.worktrees.delete_branch,
            BranchDeletion::NONE,
            "a bad entry ignores the whole setting"
        );
    }

    #[test]
    fn a_nested_or_escaping_relative_worktrees_directory_is_ignored_with_a_warning() {
        for directory in ["../worktrees", "tools/.worktrees"] {
            let loaded = load_config_from_text(
                &format!("[worktrees]\ndirectory = \"{directory}\""),
                Path::new("config.toml"),
            );
            assert_eq!(loaded.config.worktrees.directory, None, "{directory}");
            assert!(
                loaded
                    .warnings
                    .iter()
                    .any(|warning| warning.contains("one folder name")),
                "{:?}",
                loaded.warnings
            );
        }
        let loaded = load_config_from_text(
            "[worktrees]\ndirectory = \".worktrees\"",
            Path::new("config.toml"),
        );
        assert_eq!(
            loaded.config.worktrees.directory.as_deref(),
            Some(".worktrees")
        );
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
    }

    #[test]
    fn modifier_settings_accept_the_names_macos_labels_show() {
        for (option, cmd) in [("option", "cmd"), ("alt", "super")] {
            let loaded = load_config_from_text(
                &format!(
                    "[input]\nmodifier = \"{cmd}\"\n\
                     [pane]\nfocus_on_hover_pause_modifier = \"{option}\"\n\
                     [mouse]\ncontext_menu_modifier = \"{option}-{cmd}\""
                ),
                Path::new("config.toml"),
            );
            assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
            assert_eq!(loaded.config.input.modifier, WmModifier::Super);
            assert_eq!(
                loaded.config.pane.focus_on_hover_pause_modifier,
                HoverFocusPauseModifier::Alt
            );
            assert_eq!(
                loaded.config.mouse.context_menu_modifier,
                Some(tui_lipan::KeyMods {
                    super_key: true,
                    ..tui_lipan::KeyMods::ALT
                })
            );
        }
        let option =
            load_config_from_text("[input]\nmodifier = \"option\"", Path::new("config.toml"));
        assert!(option.warnings.is_empty(), "{:?}", option.warnings);
        assert_eq!(option.config.input.modifier, WmModifier::Alt);
    }

    #[test]
    fn hover_focus_pause_modifier_loads_and_rejects_unknown_values() {
        for (name, expected) in [
            ("none", HoverFocusPauseModifier::None),
            ("shift", HoverFocusPauseModifier::Shift),
            ("ctrl", HoverFocusPauseModifier::Ctrl),
            ("alt", HoverFocusPauseModifier::Alt),
        ] {
            let loaded = load_config_from_text(
                &format!("[pane]\nfocus_on_hover_pause_modifier = \"{name}\""),
                Path::new("config.toml"),
            );
            assert_eq!(loaded.config.pane.focus_on_hover_pause_modifier, expected);
            assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        }

        let loaded = load_config_from_text(
            "[pane]\nfocus_on_hover_pause_modifier = \"super\"",
            Path::new("config.toml"),
        );
        assert_eq!(
            loaded.config.pane.focus_on_hover_pause_modifier,
            HoverFocusPauseModifier::Shift
        );
        assert!(
            loaded
                .warnings
                .iter()
                .any(|warning| warning.contains("super"))
        );
    }

    #[test]
    fn input_scroll_multiplier_defaults_to_three_and_clamps_out_of_range_values() {
        assert_eq!(Config::default().input.scroll_multiplier, 3);

        let loaded =
            load_config_from_text("[input]\nscroll_multiplier = 7", Path::new("config.toml"));
        assert_eq!(loaded.config.input.scroll_multiplier, 7);
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);

        for (multiplier, expected) in [
            (0, INPUT_MIN_SCROLL_MULTIPLIER),
            (500, INPUT_MAX_SCROLL_MULTIPLIER),
        ] {
            let loaded = load_config_from_text(
                &format!("[input]\nscroll_multiplier = {multiplier}"),
                Path::new("config.toml"),
            );
            assert_eq!(loaded.config.input.scroll_multiplier, expected);
            assert!(
                loaded
                    .warnings
                    .iter()
                    .any(|warning| warning.contains("input.scroll_multiplier")),
                "{:?}",
                loaded.warnings
            );
        }
    }

    #[test]
    fn pane_border_styles_load_and_fullscreen_inherits_tiling_when_omitted() {
        let loaded = load_config_from_text(
            r#"
            [pane]
            border_style = "thick"
            float_border_style = "plain"
            picker_border_style = "light-double-dashed"
            "#,
            Path::new("config.toml"),
        );
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert_eq!(loaded.config.pane.border_style, PaneBorderStyle::Thick);
        assert_eq!(
            loaded.config.pane.float_border_style,
            PaneBorderStyle::Plain
        );
        assert_eq!(
            loaded.config.pane.scratch_border_style,
            PaneBorderStyle::Plain
        );
        assert_eq!(
            loaded.config.pane.fullscreen_border_style,
            PaneBorderStyle::Thick
        );
        assert_eq!(
            loaded.config.pane.picker_border_style,
            PaneBorderStyle::LightDoubleDashed
        );

        let loaded = load_config_from_text(
            r#"
            [pane]
            border_style = "thick"
            fullscreen_border_style = "rounded"
            "#,
            Path::new("config.toml"),
        );
        assert_eq!(
            loaded.config.pane.fullscreen_border_style,
            PaneBorderStyle::Rounded
        );

        let loaded = load_config_from_text(
            r#"
            [pane]
            float_border_style = "thick"
            scratch_border_style = "rounded"
            "#,
            Path::new("config.toml"),
        );
        assert_eq!(
            loaded.config.pane.float_border_style,
            PaneBorderStyle::Thick
        );
        assert_eq!(
            loaded.config.pane.scratch_border_style,
            PaneBorderStyle::Rounded
        );

        let loaded = load_config_from_text(
            "[pane]\nborder_style = \"zigzag\"\n",
            Path::new("config.toml"),
        );
        assert_eq!(loaded.warnings.len(), 1);
        assert!(
            loaded.warnings[0].contains("pane.border_style"),
            "{:?}",
            loaded.warnings
        );
        assert!(
            loaded.warnings[0].contains("light-quadruple-dashed"),
            "{:?}",
            loaded.warnings
        );
    }

    #[test]
    fn updates_section_applies_and_clamps_a_too_eager_interval() {
        let loaded = load_config_from_text(
            "[updates]\ncheck = false\ninterval_hours = 24\n",
            Path::new("config.toml"),
        );
        assert!(!loaded.config.updates.check);
        assert_eq!(loaded.config.updates.interval_hours, 24);
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);

        let loaded =
            load_config_from_text("[updates]\ninterval_hours = 0\n", Path::new("config.toml"));
        assert_eq!(
            loaded.config.updates.interval_hours,
            UpdatesConfig::MIN_INTERVAL_HOURS
        );
        assert_eq!(loaded.warnings.len(), 1);
        assert!(loaded.warnings[0].contains("interval_hours"));

        let loaded =
            load_config_from_text("[updates]\ninterval_hours = 24\n", Path::new("config.toml"));
        assert_eq!(
            loaded.config.updates.interval(),
            std::time::Duration::from_secs(24 * 3600)
        );
    }

    #[test]
    fn pane_resize_debounce_applies_and_allows_immediate_forwarding() {
        let loaded =
            load_config_from_text("[pane]\nresize_debounce_ms = 0\n", Path::new("config.toml"));
        assert_eq!(loaded.config.pane.resize_debounce_ms, 0);
        assert!(loaded.warnings.is_empty());
    }

    #[test]
    fn pane_alert_border_applies_known_values_and_warns_on_unknown_mode() {
        let loaded = load_config_from_text(
            r#"
            [pane]
            alert_border = "pulse"
            [pane.alert]
            blocked = "warning"
            finished = "off"
            "#,
            Path::new("test.toml"),
        );
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert_eq!(loaded.config.pane.alert_border, AlertMode::Pulse);
        assert_eq!(
            loaded.config.pane.alert_colors.blocked,
            Some(BadgeColor::Warning)
        );
        assert_eq!(loaded.config.pane.alert_colors.finished, None);

        let loaded =
            load_config_from_text("[pane]\nalert_border = \"flash\"", Path::new("test.toml"));
        assert_eq!(loaded.config.pane.alert_border, AlertMode::Pulse);
        assert_eq!(loaded.warnings.len(), 1);
        assert!(
            loaded.warnings[0].contains("off, static, pulse"),
            "{:?}",
            loaded.warnings
        );
    }

    #[test]
    fn pane_alert_paint_applies_known_values_and_warns_on_unknown_paint() {
        let loaded =
            load_config_from_text("[pane]\nalert_paint = \"content\"", Path::new("test.toml"));
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert_eq!(
            loaded.config.pane.alert_paint,
            crate::state::PaneAlertPaint::Content
        );

        let loaded =
            load_config_from_text("[pane]\nalert_paint = \"glow\"", Path::new("test.toml"));
        assert_eq!(
            loaded.config.pane.alert_paint,
            crate::state::PaneAlertPaint::Both
        );
        assert_eq!(loaded.warnings.len(), 1);
        assert!(
            loaded.warnings[0].contains("border, content, both"),
            "{:?}",
            loaded.warnings
        );
    }

    #[test]
    fn environment_forward_trims_drops_empty_and_deduplicates_names() {
        let loaded = load_config_from_text(
            "[environment]\nforward = [\" CURSOR_API_KEY \", \"\", \"CURSOR_API_KEY\", \"SOME_CUSTOM_VAR\"]",
            Path::new("test.toml"),
        );
        assert_eq!(
            loaded.config.environment.forward,
            vec!["CURSOR_API_KEY", "SOME_CUSTOM_VAR"]
        );
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
    }

    #[test]
    fn file_config_parses_sounds() {
        let loaded = load_config_from_text(
            "[sounds]\nenabled = true\nblocked = false\nthrottle_ms = 10\nbell_file = \"~/bell.wav\"\nplayer = \"play\"",
            Path::new("test.toml"),
        );
        assert!(loaded.config.sounds.enabled);
        assert!(!loaded.config.sounds.blocked);
        assert_eq!(loaded.config.sounds.throttle_ms, 100);
        assert!(loaded.config.sounds.bell_file.is_some());
        assert_eq!(loaded.config.sounds.player.as_deref(), Some("play"));
    }

    #[test]
    fn link_handlers_and_hint_actions_load_with_validation() {
        let loaded = load_config_from_text(
            r#"
[[links.handlers]]
schemes = ["HTTP", "https"]
run = 'terminal-browser open "$ROZI_URL"'
keep_open = false
[[links.handlers]]
schemes = ["file"]
files = ["*.PNG", "*.gif"]
popup = 'chafa "$ROZI_FILE"'
[[links.handlers]]
schemes = ["file"]
popup = 'nvim "$ROZI_FILE"'
[[hints]]
pattern = '\bISSUE-[0-9]+\b'
on_open = { exec = 'lookup "$ROZI_HINT"' }
"#,
            Path::new("test.toml"),
        );
        assert!(!loaded.rejected);
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert_eq!(loaded.config.link_handlers[0].schemes, ["http", "https"]);
        assert_eq!(loaded.config.link_handlers[1].files, ["*.png", "*.gif"]);
        assert!(matches!(
            loaded.config.link_handlers[0].action,
            LinkAction::Inline(UserCommandAction::Run {
                keep_open: false,
                ..
            })
        ));
        assert!(loaded.config.hints[0].on_open.is_some());

        let loaded = load_config_from_text(
            r#"
[[links.handlers]]
schemes = ["bad:"]
exec = "true"
[[links.handlers]]
schemes = ["https"]
run = "true"
exec = "true"
[[links.handlers]]
schemes = ["file"]
exec = "true"
typo = true
[[links.handlers]]
schemes = ["https"]
files = ["*.png"]
exec = "true"
[[links.handlers]]
schemes = ["file"]
files = ["shots/*.png"]
exec = "true"
[[hints]]
pattern = "foo"
on_open = { send = "danger\n" }
"#,
            Path::new("test.toml"),
        );
        assert_eq!(loaded.config.link_handlers.len(), 1);
        assert!(loaded.config.hints.is_empty());
        assert!(
            loaded
                .warnings
                .iter()
                .any(|warning| warning.contains("typo"))
        );
        assert!(
            loaded
                .warnings
                .iter()
                .any(|warning| warning.contains("cannot use `send`"))
        );
        assert!(
            loaded
                .warnings
                .iter()
                .any(|warning| warning.contains("conflicting"))
        );
        assert!(
            loaded
                .warnings
                .iter()
                .any(|warning| warning.contains("valid URI schemes"))
        );
        for expected in ["without the `file` scheme", "file-name patterns"] {
            assert!(
                loaded
                    .warnings
                    .iter()
                    .any(|warning| warning.contains(expected)),
                "{expected}: {:?}",
                loaded.warnings
            );
        }
    }

    const REFERENCE_EXAMPLE: &str = include_str!("../../examples/config.toml");

    /// Strips the comment marker from `examples/config.toml` setting lines, which are written as
    /// a hash immediately followed by the key. Prose lines use a hash and a space, so alternative
    /// spellings mentioned in the surrounding text never become a second live copy of a key.
    fn activate_reference_example(text: &str) -> String {
        text.lines()
            .map(|line| match line.strip_prefix('#') {
                Some(setting) if !setting.starts_with([' ', '#']) => setting,
                _ => line,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// True once any leaf value survives: a table header alone sets nothing, but a key does.
    fn carries_a_value(value: &toml::Value) -> bool {
        match value {
            toml::Value::Table(table) => table.values().any(carries_a_value),
            toml::Value::Array(array) => array.iter().any(carries_a_value),
            _ => true,
        }
    }

    #[test]
    fn reference_example_ships_fully_commented_out() {
        let shipped: toml::Table =
            toml::from_str(REFERENCE_EXAMPLE).expect("reference example parses");
        let live: Vec<&str> = shipped
            .iter()
            .filter(|(_, value)| carries_a_value(value))
            .map(|(key, _)| key.as_str())
            .collect();
        assert!(
            live.is_empty(),
            "reference example must ship inert; these carry live values: {live:?}"
        );
    }

    /// Whoever asks what can start sees only entries that would, and the mistake is named.
    #[test]
    fn agent_launch_keeps_what_can_start_and_names_the_rest() {
        let loaded = load_config_from_text(
            r#"
            [[agents]]
            id = "mycoolagent"
            match = { names = ["mca"] }

            [agent_launch]
            agents = ["mycoolagent", "cluade", "claude", "claude"]
            custom = [
                { label = "Review", command = "claude /review" },
                { label = "Review", command = "codex review" },
                { label = "Empty" },
            ]

            [agent_launch.args]
            claude = ["--model", "opus"]
            gtp = ["--fast"]
            "#,
            Path::new("test.toml"),
        );
        let launch = &loaded.config.agent_launch;
        assert_eq!(launch.agents, ["mycoolagent", "claude"]);
        assert_eq!(launch.args.len(), 1);
        assert_eq!(launch.args["claude"], ["--model", "opus"]);
        assert_eq!(launch.custom.len(), 1);
        assert_eq!(launch.custom[0].command, "claude /review");
        assert_eq!(loaded.warnings.len(), 4, "{:?}", loaded.warnings);
    }

    #[test]
    fn agents_load_from_config_and_can_replace_a_builtin() {
        let loaded = load_config_from_text(
            r#"
            [[agents]]
            id = "mycoolagent"
            label = "My Cool Agent"
            match = { names = ["mca"] }

            [[agents.states]]
            state = "working"
            scope = "footer"
            screen = { any_of = ["thinking…"] }

            [[agents]]
            id = "claude"
            label = "Claude (mine)"
            "#,
            Path::new("test.toml"),
        );
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        let ids: Vec<_> = loaded.config.agents.iter().map(|a| a.id()).collect();
        assert_eq!(ids, ["mycoolagent", "claude"]);
        // The `claude` entry declared no `match`, so it inherited the built-in's process vocabulary
        // rather than being dropped as unmatchable.
        let claude = &loaded.config.agents[1];
        assert!(claude.names.contains(&"claude".to_string()));
        assert_eq!(claude.label(), "Claude (mine)");

        let catalog = crate::agent_detection::AgentCatalog::with_definitions(loaded.config.agents);
        assert_eq!(
            catalog.by_name("mca").map(|agent| agent.label()),
            Some("My Cool Agent")
        );
        assert_eq!(
            catalog.by_name("claude").map(|agent| agent.label()),
            Some("Claude (mine)"),
            "the config entry replaces the built-in rather than sitting behind it"
        );
        assert_eq!(
            catalog.by_name("codex").map(|agent| agent.label()),
            Some("Codex"),
            "untouched built-ins survive"
        );
    }

    #[test]
    fn frame_rate_clamps_out_of_range_values_with_a_warning() {
        let path = Path::new("test.toml");

        let loaded = load_config_from_text("", path);
        assert_eq!(loaded.config.frame_rate, tui_lipan::DEFAULT_FRAME_RATE);

        let loaded = load_config_from_text("frame_rate = 60\n", path);
        assert_eq!(loaded.config.frame_rate, 60);
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);

        let loaded = load_config_from_text("frame_rate = 6\n", path);
        assert_eq!(loaded.config.frame_rate, MIN_FRAME_RATE);
        assert_eq!(loaded.warnings.len(), 1, "{:?}", loaded.warnings);
        assert!(loaded.warnings[0].contains("frame_rate"));

        let loaded = load_config_from_text("frame_rate = 1000\n", path);
        assert_eq!(loaded.config.frame_rate, MAX_FRAME_RATE);
        assert_eq!(loaded.warnings.len(), 1, "{:?}", loaded.warnings);
    }

    #[test]
    fn obsolete_terminal_engine_warns_without_losing_other_session_settings() {
        for engine in ["native", "alacritty", "ghostty", "wezterm"] {
            let loaded = load_config_from_text(
                &format!("[session]\nterminal_engine = '{engine}'\nallow_takeover = false\n"),
                Path::new("test.toml"),
            );
            assert!(!loaded.rejected);
            assert!(!loaded.config.session.allow_takeover);
            assert_eq!(loaded.warnings.len(), 1, "{:?}", loaded.warnings);
            assert!(loaded.warnings[0].contains("Remove `terminal_engine` from [session]"));
        }
    }

    #[test]
    fn capture_keys_expand_the_directory_and_refuse_an_out_of_range_scale() {
        let path = Path::new("test.toml");

        let loaded = load_config_from_text("", path);
        assert_eq!(loaded.config.capture.dir, None);
        assert_eq!(loaded.config.capture.scale, 1);

        let loaded = load_config_from_text("[capture]\ndir = \"~/shots\"\nscale = 3\n", path);
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert_eq!(loaded.config.capture.dir, Some(expand_path("~/shots")));
        assert_ne!(loaded.config.capture.dir, Some(PathBuf::from("~/shots")));
        assert_eq!(loaded.config.capture.scale, 3);

        for scale in ["0", "4", "-1", "300"] {
            let loaded = load_config_from_text(&format!("[capture]\nscale = {scale}\n"), path);
            assert_eq!(loaded.config.capture.scale, 1, "scale {scale}");
            assert_eq!(loaded.warnings.len(), 1, "{:?}", loaded.warnings);
            assert!(
                loaded.warnings[0].contains("capture.scale"),
                "{:?}",
                loaded.warnings
            );
            assert!(!loaded.rejected, "one bad key keeps the rest of the file");
        }

        let loaded = load_config_from_text("[capture]\nformat = \"jpg\"\n", path);
        assert_eq!(loaded.warnings.len(), 1, "{:?}", loaded.warnings);
        assert!(
            loaded.warnings[0].contains("capture.format"),
            "{:?}",
            loaded.warnings
        );
    }

    #[test]
    fn recording_keys_read_durations_and_sizes_and_refuse_out_of_range_values() {
        let path = Path::new("test.toml");

        let loaded = load_config_from_text("", path);
        assert_eq!(loaded.config.recording, RecordingConfig::default());

        let loaded = load_config_from_text(
            "[recording]\ndir = \"~/recs\"\nmax_fps = 10\nduration = \"8h\"\nmax_bytes = \"512MiB\"\nui_indicator = false\n",
            path,
        );
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert_eq!(
            loaded.config.recording,
            RecordingConfig {
                dir: Some(expand_path("~/recs")),
                max_fps: 10,
                duration_ms: 8 * 3_600_000,
                max_bytes: 512 << 20,
                ui_indicator: false,
            }
        );

        for (key, value) in [
            ("max_fps", "0"),
            ("max_fps", "121"),
            ("duration", "\"8d\""),
            ("duration", "\"soon\""),
            ("max_bytes", "\"1KiB\""),
            ("max_bytes", "\"lots\""),
        ] {
            let loaded = load_config_from_text(&format!("[recording]\n{key} = {value}\n"), path);
            assert_eq!(
                loaded.config.recording,
                RecordingConfig::default(),
                "{key} = {value}"
            );
            assert_eq!(loaded.warnings.len(), 1, "{:?}", loaded.warnings);
            assert!(
                loaded.warnings[0].contains(&format!("recording.{key}")),
                "{:?}",
                loaded.warnings
            );
            assert!(!loaded.rejected, "one bad key keeps the rest of the file");
        }
    }

    #[test]
    fn workspace_animation_config_preserves_independent_timing() {
        let loaded = load_config_from_text(
            "[animations]\nworkspace = false\nworkspace_ms = 350\ngeometry_ms = 90\n",
            Path::new("test.toml"),
        );
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert!(!loaded.config.animations.workspace);
        assert_eq!(
            loaded.config.animations.workspace_duration,
            std::time::Duration::from_millis(350)
        );
        assert_eq!(
            loaded.config.animations.geometry_duration,
            std::time::Duration::from_millis(90)
        );
        let defaults = load_config_from_text("", Path::new("test.toml"));
        assert!(defaults.config.animations.workspace);
        assert_eq!(
            defaults.config.animations.workspace_duration,
            std::time::Duration::from_millis(220)
        );
    }

    #[test]
    fn session_animation_is_a_style_or_a_bool_and_an_unknown_one_is_reported() {
        use crate::layout::anim::SessionAnimationStyle;
        let defaults = load_config_from_text("", Path::new("test.toml"));
        assert_eq!(
            defaults.config.animations.session,
            SessionAnimationStyle::Portal
        );
        for (value, expected) in [
            ("\"Fade\"", SessionAnimationStyle::Fade),
            ("\"wave\"", SessionAnimationStyle::Wave),
            ("\"off\"", SessionAnimationStyle::Off),
            ("false", SessionAnimationStyle::Off),
            ("true", SessionAnimationStyle::Portal),
        ] {
            let loaded = load_config_from_text(
                &format!("[animations]\nsession = {value}\n"),
                Path::new("test.toml"),
            );
            assert!(loaded.warnings.is_empty(), "{value}: {:?}", loaded.warnings);
            assert_eq!(loaded.config.animations.session, expected, "{value}");
        }
        let unknown =
            load_config_from_text("[animations]\nsession = \"iris\"\n", Path::new("test.toml"));
        assert_eq!(
            unknown.config.animations.session,
            SessionAnimationStyle::Portal
        );
        assert!(
            unknown
                .warnings
                .iter()
                .any(|warning| warning.contains("animations.session") && warning.contains("iris")),
            "{:?}",
            unknown.warnings
        );
    }

    /// The flat overrides, end to end through the loader. A curve is a builtin name or CSS control
    /// points, and each geometry knob belongs to one style.
    #[test]
    fn animation_overrides_resolve_from_flat_keys() {
        let loaded = load_config_from_text(
            r#"
            [animations]
            pane_open_style = "portal"
            pane_close_style = "portal"
            geometry_ms = 180
            close_ms = 110
            curve = [0.16, 1.0, 0.3, 1.0]
            close_curve = "ease_in_quad"
            fade = false
            scale_from = 0.5
            portal_origin = [0.2, 0.8]
            scan_direction = "bottom-right"
            "#,
            Path::new("test.toml"),
        );
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);

        let animations = loaded.config.animations;
        let portal = animations.selected_animation(false);
        assert_eq!(portal.kind, crate::layout::anim::PaneAnimationStyle::Portal);
        assert_eq!(portal.open_duration, std::time::Duration::from_millis(180));
        assert!(matches!(
            portal.open_curve,
            tui_lipan::animation::Easing::CubicBezier(_)
        ));
        assert_eq!(portal.close_curve, tui_lipan::animation::Easing::EaseInQuad);
        assert!(!portal.fade);
        assert_eq!(portal.origin, [0.2, 0.8], "Portal reads portal_origin");

        // The knobs for the other styles were parsed and are simply waiting for their style. This
        // is the point of naming them per style rather than validating them against the selection.
        let mut switched = animations;
        switched.pane_open_style = crate::layout::anim::PaneAnimationStyle::Scale;
        switched.pane_close_style = crate::layout::anim::PaneAnimationStyle::Scale;
        assert_eq!(switched.selected_animation(false).scale_from, 0.5);
        switched.pane_open_style = crate::layout::anim::PaneAnimationStyle::Scan;
        switched.pane_close_style = crate::layout::anim::PaneAnimationStyle::Scan;
        assert_eq!(
            switched.selected_animation(false).scan_direction,
            crate::layout::anim::ScanDirection::BottomRight
        );
    }

    /// Omitting `close_curve` runs the open curve backwards, so one key retunes both directions.
    #[test]
    fn a_curve_without_a_closing_partner_reverses_itself() {
        let loaded = load_config_from_text(
            "[animations]\ncurve = \"ease_out_quad\"\n",
            Path::new("test.toml"),
        );
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        let spec = loaded.config.animations.selected_animation(false);
        assert_eq!(spec.open_curve, tui_lipan::animation::Easing::EaseOutQuad);
        assert_eq!(spec.close_curve, tui_lipan::animation::Easing::EaseInQuad);
    }

    /// An out-of-range value is a mistake, not a request to be silently corrected: quietly moving
    /// `1.1` to `1.0` would leave the author wondering why their config had no effect. Each key is
    /// independent, so one bad value does not cost the others.
    #[test]
    fn out_of_range_overrides_are_rejected_rather_than_clamped() {
        let loaded = load_config_from_text(
            r#"
            [animations]
            scale_from = 1.1
            portal_origin = [0.5, 2.0]
            scan_direction = "sideways"
            curve = "springy"
            close_curve = [0.2, 0.3, 0.4, 0.5]
            "#,
            Path::new("test.toml"),
        );
        assert_eq!(loaded.warnings.len(), 4, "{:?}", loaded.warnings);
        assert!(
            !loaded
                .warnings
                .iter()
                .any(|warning| warning.contains("Clamped"))
        );
        let overrides = loaded.config.animations.pane_overrides;
        assert_eq!(overrides.scale_from, None);
        assert_eq!(overrides.portal_origin, None);
        assert_eq!(overrides.scan_direction, None);
        assert_eq!(overrides.curve, None);
        assert!(
            overrides.close_curve.is_some(),
            "a valid key survives its neighbours being wrong"
        );
    }

    #[test]
    fn window_title_parses_at_the_top_level_and_trims() {
        assert_eq!(
            crate::config::Config::default().window_title,
            crate::config::DEFAULT_WINDOW_TITLE
        );
        let loaded =
            load_config_from_text("window_title = \"  {pane}  \"\n", Path::new("config.toml"));
        assert_eq!(loaded.config.window_title, "{pane}");
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        let loaded = load_config_from_text("window_title = \"\"\n", Path::new("config.toml"));
        assert!(loaded.config.window_title.is_empty());
    }

    #[test]
    fn nerd_icons_parses_at_the_top_level_and_defaults_on() {
        assert!(crate::config::Config::default().nerd_icons);
        let loaded = load_config_from_text("nerd_icons = false\n", Path::new("config.toml"));
        assert!(!loaded.config.nerd_icons);
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        let loaded = load_config_from_text("", Path::new("config.toml"));
        assert!(loaded.config.nerd_icons);
    }

    /// Guards `examples/config.toml` against silent drift. A renamed or dropped key is reported as
    /// unknown, and a renamed value token (a cap style, a layout name, a hook event) shows up as a
    /// warning.
    #[test]
    fn reference_example_is_a_valid_warning_free_config_once_uncommented() {
        let text = activate_reference_example(REFERENCE_EXAMPLE);
        let loaded = load_config_from_text(&text, Path::new("examples/config.toml"));

        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
    }

    #[test]
    fn remote_peers_validate_identities_remotes_and_bridge_defaults() {
        let valid = r#"
[remote]
identity = "laptop"

[remote.peers.workstation]
remote = "workstation"

[remote.peers.server]
remote = "deploy@prod.example.com:2222"
bridge = false
"#;
        let loaded = load_config_from_text(valid, Path::new("config.toml"));
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert_eq!(loaded.config.remote.identity.as_deref(), Some("laptop"));
        assert_eq!(
            loaded.config.remote.peers.get("workstation"),
            Some(&RemotePeerConfig {
                remote: "workstation".into(),
                bridge: true,
            })
        );
        assert_eq!(
            loaded.config.remote.peers.get("server"),
            Some(&RemotePeerConfig {
                remote: "deploy@prod.example.com:2222".into(),
                bridge: false,
            })
        );

        let invalid = r#"
[remote]
identity = "-bad-flag"

[remote.peers.missing_remote]
bridge = true

[remote.peers.hostile]
remote = "workstation; rm -rf /"
extra_key = 1
"#;
        let loaded = load_config_from_text(invalid, Path::new("config.toml"));
        assert_eq!(loaded.config.remote.identity, None);
        assert!(loaded.config.remote.peers.is_empty());
        assert!(
            loaded.warnings.len() >= 4,
            "expected warnings for invalid identity, missing remote, hostile remote, and unknown key: {:?}",
            loaded.warnings
        );
    }

    fn scan_with(temp: &Path, manifest: &str) -> super::super::extensions::ExtensionScan {
        let directory = temp.join("tasks");
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("extension.toml"), manifest).unwrap();
        super::super::extensions::scan_extensions_in(temp)
    }

    #[test]
    fn extension_link_handlers_follow_user_handlers_and_disappear_when_disabled() {
        let temp = tempfile::tempdir().unwrap();
        let manifest = r#"[extension]
id = "browser"
api = 1
[[commands]]
id = "open"
shell = "echo browser"
[[link_handlers]]
schemes = ["http", "https"]
command = "open"
"#;
        for (text, expected) in [
            ("", 1),
            (
                "[[links.handlers]]\nschemes = [\"https\"]\nexec = \"echo custom\"\n",
                2,
            ),
            ("[extensions]\ndisabled = [\"browser\"]\n", 0),
        ] {
            let loaded = load_config_from_text_with_extensions(
                text,
                Path::new("config.toml"),
                scan_with(temp.path(), manifest),
                Vec::new(),
            );
            assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
            assert_eq!(loaded.config.link_handlers.len(), expected);
            if expected == 2 {
                assert!(matches!(
                    loaded.config.link_handlers[0].action,
                    LinkAction::Inline(_)
                ));
                assert_eq!(
                    loaded.config.link_handlers[1].action,
                    LinkAction::Command("browser.open".into())
                );
            }
        }
    }

    #[test]
    fn extension_workbar_segments_respect_placement_overrides_and_hiding() {
        use crate::config::BadgeColor;
        let temp = tempfile::tempdir().unwrap();
        let load = |text| {
            load_config_from_text_with_extensions(
                text,
                Path::new("config.toml"),
                scan_with(
                    temp.path(),
                    r#"[extension]
id = "tools"
api = 1
[[workbar_segments]]
name = "open"
command = "echo open"
color = "info"
[[workbar_segments]]
name = "closed"
command = "echo closed"
interval = 5
"#,
                ),
                Vec::new(),
            )
        };
        let mut defaults = load("");
        assert!(defaults.warnings.is_empty(), "{:?}", defaults.warnings);
        let (generations, _) =
            crate::config::reconcile_generations(None, &mut defaults.config, &Default::default());
        let bar = defaults.config.workbar;
        for segment in &bar.extension_segments {
            assert!(segment.env.contains(&(
                crate::config::GENERATION_ENV.to_string(),
                generations["tools"].clone()
            )));
        }
        assert_eq!(bar.right.len(), 4);
        assert_eq!(bar.right[0].color, Some(BadgeColor::Info));
        assert_eq!(
            bar.command_specs()
                .iter()
                .map(|(_, secs)| *secs)
                .collect::<Vec<_>>(),
            [60, 5]
        );

        let loaded = load(
            r#"[workbar]
left = ["missing.item", "tools.open"]
center = [{ segment = "tools.open", color = "warning", priority = 99 }]
right = ["tools.closed"]
hidden_segments = ["tools.closed"]
"#,
        );
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        let bar = loaded.config.workbar;
        assert_eq!(bar.left.len(), 1);
        assert_eq!(bar.left[0].color, Some(BadgeColor::Info));
        assert_eq!(bar.center[0].color, Some(BadgeColor::Warning));
        assert_eq!(bar.center[0].priority, Some(99));
        assert!(bar.right.is_empty());
        assert_eq!(bar.command_specs().len(), 1);

        let disabled = load("[extensions]\ndisabled=['tools']\n[workbar]\nleft=['tools.open']");
        assert!(disabled.warnings.is_empty(), "{:?}", disabled.warnings);
        assert!(disabled.config.workbar.command_specs().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn workbar_polls_identical_commands_with_each_extensions_own_environment() {
        use crate::config::WorkbarCommand;
        crate::test_support::on_large_stack(|| {
            let temp = tempfile::tempdir().unwrap();
            for id in ["first", "second"] {
                let directory = temp.path().join(id);
                std::fs::create_dir(&directory).unwrap();
                std::fs::write(
                    directory.join("extension.toml"),
                    format!(
                        r#"
[extension]
id = "{id}"
api = 1
[settings]
value = 1
[[workbar_segments]]
name = "count"
command = 'test -d "$ROZI_EXTENSION_STATE_DIR" && echo "$ROZI_EXTENSION $ROZI_EXTENSION_CONFIG $ROZI_SOCKET $ROZI_BIN ${{ROZI_SESSION_NAME-unset}}"'
"#
                    ),
                )
                .unwrap();
            }
            let loaded = load_config_from_text_with_extensions(
                "[extensions.second]\nvalue=2",
                Path::new("config.toml"),
                super::super::extensions::scan_extensions_in(temp.path()),
                Vec::new(),
            );
            assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
            let mut backend = tui_lipan::TestBackend::new(crate::AppRoot::default());
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while backend.state().command_link.is_none() {
                backend.pump().unwrap();
                assert!(std::time::Instant::now() < deadline);
                std::thread::yield_now();
            }
            let socket = temp.path().join("client.sock");
            let binary = crate::platform::paths::current_binary().unwrap();
            backend.state_mut().control_socket_path = Some(socket.clone());
            backend.state_mut().current_mut().session_name = Some("active".into());
            backend.state_mut().config.workbar = loaded.config.workbar;
            let epoch = backend.state().workbar.command_epoch;
            for (command, _) in backend.state().config.workbar.command_specs() {
                backend
                    .dispatch(crate::Msg::WorkbarCommandPoll { command, epoch })
                    .unwrap();
            }
            while backend.state().workbar.command_output.len() < 2 {
                backend.pump().unwrap();
                assert!(
                    std::time::Instant::now() < deadline,
                    "missing workbar output"
                );
                std::thread::yield_now();
            }
            let state = backend.state_mut();
            let output = &state.workbar.command_output;
            assert_eq!(
                output[&WorkbarCommand::Extension("first.count".into())],
                format!(
                    r#"first {{"value":1}} {} {} unset"#,
                    socket.display(),
                    binary.display()
                )
            );
            assert_eq!(
                output[&WorkbarCommand::Extension("second.count".into())],
                format!(
                    r#"second {{"value":2}} {} {} unset"#,
                    socket.display(),
                    binary.display()
                )
            );
            state.workbar.reconcile(&state.config.workbar);
            assert!(state.workbar.command_output.is_empty());
        });
    }

    #[cfg(unix)]
    #[test]
    fn extension_sidebar_tabs_can_call_the_current_client() {
        crate::test_support::on_large_stack(|| {
            let temp = tempfile::tempdir().unwrap();
            let mut loaded = load_config_from_text_with_extensions(
                "",
                Path::new("config.toml"),
                scan_with(
                    temp.path(),
                    r#"[extension]
id = "tools"
api = 1
[[sidebar_tabs]]
name = "list"
label = "List"
command = 'echo "$ROZI_EXTENSION_GENERATION $ROZI_SOCKET $ROZI_BIN $ROZI_SESSION_NAME"'
[[sidebar_tabs]]
name = "start"
label = "Start"
entries = [{ label = "One", run = "true" }]
"#,
                ),
                Vec::new(),
            );
            assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
            let (generations, _) =
                crate::config::reconcile_generations(None, &mut loaded.config, &Default::default());
            let generation = &generations["tools"];
            let tabs: Vec<_> = loaded
                .config
                .sidebar
                .tabs
                .iter()
                .filter(|tab| tab.id().as_str().starts_with("tools."))
                .cloned()
                .collect();
            assert_eq!(tabs.len(), 2);
            // Rows and launcher entries start their command with the tab's own environment.
            for tab in &tabs {
                assert!(
                    tab.env().contains(&(
                        crate::config::GENERATION_ENV.to_string(),
                        generation.clone()
                    )),
                    "{}",
                    tab.id().as_str()
                );
            }

            let mut backend = tui_lipan::TestBackend::new(crate::AppRoot::default());
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while backend.state().command_link.is_none() {
                backend.pump().unwrap();
                assert!(std::time::Instant::now() < deadline);
                std::thread::yield_now();
            }
            let id = tabs[0].id();
            let socket = temp.path().join("client.sock");
            let binary = crate::platform::paths::current_binary().unwrap();
            let state = backend.state_mut();
            state.control_socket_path = Some(socket.clone());
            state.current_mut().session_name = Some("active".into());
            state.config.sidebar.tabs = tabs;
            state.sidebar.shown = [true, false];
            state.sidebar.panels[0].tabs = vec![id.clone()];
            state.sidebar.panels[0].active_tab = Some(id.clone());
            let epoch = state.sidebar.command_epoch;
            backend
                .dispatch(crate::Msg::SidebarCommandPoll {
                    epoch,
                    tab_id: id.clone(),
                })
                .unwrap();
            while !backend.state().sidebar.command_output.contains_key(&id) {
                backend.pump().unwrap();
                assert!(std::time::Instant::now() < deadline, "missing tab output");
                std::thread::yield_now();
            }
            assert_eq!(
                backend.state().sidebar.command_output[&id].rows[0].raw,
                format!(
                    "{generation} {} {} active",
                    socket.display(),
                    binary.display()
                )
            );
            backend.state_mut().sidebar.hide_all();
        });
    }

    #[test]
    fn user_context_menus_come_first_and_hide_extension_ones() {
        let temp = tempfile::tempdir().unwrap();
        let manifest = r#"[extension]
id = "tools"
api = 1
[[commands]]
id = "open"
shell = "true"
[[context_menus]]
name = "open"
label = "Open"
command = "open"
"#;
        let loaded = load_config_from_text_with_extensions(
            r#"
[mouse]
hidden_menus = ["tools.open"]
[[context_menus]]
label = "Lazygit"
on = ["pane", "empty-workspace"]
popup = "lazygit"
[[context_menus]]
label = "Say"
entries = [{ label = "Hi", send = "hi" }, { label = "Open", command = "tools.open" }]
[[context_menus]]
label = "Both"
run = "true"
entries = [{ label = "Hi", send = "hi" }]
[[context_menus]]
label = "Nothing"
"#,
            Path::new("config.toml"),
            scan_with(temp.path(), manifest),
            Vec::new(),
        );
        assert_eq!(loaded.warnings.len(), 2, "{:?}", loaded.warnings);
        assert!(loaded.warnings[0].starts_with("context_menus[2]"));
        assert!(loaded.warnings[1].starts_with("context_menus[3]"));
        let menus: Vec<_> = loaded
            .config
            .context_menus
            .iter()
            .map(|menu| (menu.label.as_str(), menu.hidden))
            .collect();
        assert_eq!(menus, [("Lazygit", false), ("Say", false), ("Open", true)]);
    }

    #[test]
    fn file_context_menus_keep_only_commands_on_the_files_host() {
        use crate::ops::context_menu::contributed::menus;
        use crate::state::{ContextMenuTarget, SidebarFileMenu, State};
        let temp = tempfile::tempdir().unwrap();
        let scan = scan_with(
            temp.path(),
            r#"[extension]
id = "tools"
api = 1
[[commands]]
id = "local"
exec = ["git"]
[[commands]]
id = "host"
placement = "active-session"
shell = "true"
[[context_menus]]
name = "tools"
label = "Tools"
on = ["file", "directory", "git-file"]
entries = [{ label = "Local", command = "local" }, { label = "Host", command = "host" }]
"#,
        );
        let hints = crate::config::authoring_hints(&scan.entries()[0]);
        assert_eq!(hints.len(), 1, "{hints:?}");
        assert!(hints[0].contains("`local`") && hints[0].contains("active-session"));
        let loaded = load_config_from_text_with_extensions(
            r#"[[context_menus]]
label = "Open"
on = ["file", "directory", "git-file"]
entries = [
    { label = "Run", run = "true" },
    { label = "Popup", popup = "true" },
    { label = "Exec", exec = "true" },
    { label = "Send", send = "hi" },
]
"#,
            Path::new("config.toml"),
            scan,
            Vec::new(),
        );
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        let local = &["Run", "Popup", "Exec", "Local", "Host"][..];
        for (remote, scratch, launcher, expected) in [
            (false, false, None, local),
            (false, true, None, local),
            (true, false, None, &["Run", "Popup", "Host"]),
            (true, true, None, &[]),
            (false, true, Some("pc"), &[]),
        ] {
            let mut state = State::new(loaded.config.clone(), Default::default());
            if let Some(host) = launcher {
                *state.current_mut() = crate::state::Attachment::new();
                state.launcher_scope =
                    Some(crate::session::remote::RemoteTarget::Alias(host.into()));
            }
            state.current_mut().remote_host = remote.then(|| "pc".into());
            state.scratch_visible = scratch;
            for (tab, directory) in [
                ("files", false),
                ("files", true),
                ("git", false),
                ("git", true),
            ] {
                let target = ContextMenuTarget::SidebarFile(SidebarFileMenu {
                    tab: crate::config::SidebarTabId::new(tab),
                    directory,
                    root: "/repo".into(),
                    path: "/repo/removed".into(),
                    epoch: state.runtime_epoch,
                    config_epoch: state.sidebar.config_epoch,
                });
                let offered = menus(&state, &target);
                if expected.is_empty() || (tab == "git" && directory) {
                    assert!(offered.is_empty(), "{offered:?}");
                } else {
                    let labels: Vec<_> = offered
                        .iter()
                        .flat_map(|menu| &menu.rows)
                        .map(|row| row.label.as_str())
                        .collect();
                    assert_eq!(labels, expected, "{remote} {scratch} {tab} {directory}");
                }
            }
        }
    }

    const NAVIGATION_MANIFEST: &str = "[extension]\nid = \"vim-rozi\"\napi = 1\n\
         [[navigation_targets]]\nname = \"vim\"\nprograms = [\"nvim\", \"zed\"]\n";

    #[test]
    fn extension_navigation_targets_augment_defaults_when_user_config_is_absent() {
        let temp = tempfile::tempdir().unwrap();
        let loaded = load_config_from_text_with_extensions(
            "",
            Path::new("config.toml"),
            scan_with(temp.path(), NAVIGATION_MANIFEST),
            Vec::new(),
        );

        assert!(loaded.config.navigation.is_split_editor("zed"));
        assert_eq!(
            loaded
                .config
                .navigation
                .editors
                .iter()
                .filter(|program| program.eq_ignore_ascii_case("nvim"))
                .count(),
            1
        );
        let nvim = loaded
            .config
            .navigation
            .registrations
            .iter()
            .find(|registration| registration.program == "nvim")
            .unwrap();
        assert_eq!(
            nvim.sources,
            [
                NavigationTargetSource::Builtin,
                NavigationTargetSource::Extension {
                    id: "vim-rozi".to_string(),
                    target: "vim".to_string(),
                },
            ]
        );

        let loaded = load_config_from_text_with_extensions(
            "[extensions]\ndisabled = [\"vim-rozi\"]\n",
            Path::new("config.toml"),
            scan_with(temp.path(), NAVIGATION_MANIFEST),
            Vec::new(),
        );
        assert!(!loaded.config.navigation.is_split_editor("zed"));
    }

    #[test]
    fn explicit_navigation_editors_completely_replace_extension_targets() {
        let temp = tempfile::tempdir().unwrap();
        for (text, expected) in [
            ("[navigation]\neditors = []\n", Vec::<String>::new()),
            ("[navigation]\neditors = [\"hx\"]\n", vec!["hx".to_string()]),
        ] {
            let loaded = load_config_from_text_with_extensions(
                text,
                Path::new("config.toml"),
                scan_with(temp.path(), NAVIGATION_MANIFEST),
                Vec::new(),
            );
            assert_eq!(loaded.config.navigation.editors, expected);
            assert!(!loaded.config.navigation.is_split_editor("zed"));
            assert!(
                loaded
                    .config
                    .navigation
                    .registrations
                    .iter()
                    .all(|registration| registration.sources == [NavigationTargetSource::User])
            );
        }
    }

    const KEY_MANIFEST: &str = "[extension]\nid = \"tasks\"\napi = 1\n\
         [[commands]]\nid = \"run\"\nsend = \"run\"\nkey = \"g r\"\n";
    const SUGGESTED_BINDING_MANIFEST: &str = "[extension]\nid = \"vim-rozi\"\napi = 1\n\
         [[suggested_keybindings]]\naction = \"smart-focus-left\"\nkey = \"ctrl-h\"\n\
         [[suggested_keybindings]]\naction = \"smart-focus-down\"\nkey = \"ctrl-j\"\n";

    fn keymap(text: &str) -> Config {
        let loaded = load_config_from_text(text, Path::new("config.toml"));
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        loaded.config
    }

    fn resolved(config: &Config, id: &str) -> Vec<String> {
        config.key_overrides[id]
            .iter()
            .map(KeyBinding::canonical_lowercase)
            .collect()
    }

    /// The source forms survive a write and a reload unchanged, and the input scheme they are
    /// resolved against comes from the same document.
    #[test]
    fn keymap_sources_round_trip_through_the_config_file() {
        let edit = super::super::KeymapEdit {
            overrides: vec![
                (
                    "spawn".to_string(),
                    Some(super::super::KeyOverrideSpec::replace(
                        ["enter", "scheme:ctrl-t", "prefix:x", "mod:y", "ctrl-a z"]
                            .map(|source| super::super::BindingExpr::parse(source).unwrap())
                            .to_vec(),
                    )),
                ),
                (
                    "close".to_string(),
                    Some(super::super::KeyOverrideSpec {
                        mode: super::super::OverrideMode::Add,
                        bindings: vec![super::super::BindingExpr::parse("mod:q").unwrap()],
                    }),
                ),
            ],
            prefix: Some(KeyBinding::from_str("ctrl-a").unwrap()),
            modifier: Some(WmModifier::Super),
            modifier_shortcuts: Some(true),
            ..Default::default()
        };
        let text = super::super::apply_keymap_edit("# mine\n[keys]\ncopy-mode = \"z\"\n", &edit);
        assert!(text.contains("# mine"), "{text}");
        assert!(text.contains("copy-mode = \"z\""), "{text}");
        let config = keymap(&text);
        assert_eq!(
            config.key_sources["spawn"],
            edit.overrides[0].1.clone().unwrap()
        );
        assert_eq!(
            config.key_sources["close"],
            edit.overrides[1].1.clone().unwrap()
        );
        assert_eq!(
            resolved(&config, "spawn"),
            [
                "ctrl+a enter",
                "super+enter",
                "ctrl+a ctrl+t",
                "ctrl+super+t",
                "ctrl+a x",
                "super+y",
                "ctrl+a z"
            ]
        );
        assert!(resolved(&config, "close").ends_with(&["super+q".to_string()]));
    }

    #[test]
    fn keymap_edit_clears_prefix_and_modifier_keys() {
        let source = "[input]\nprefix = \"ctrl-a\"\nmodifier = \"super\"\nmodifier_shortcuts = false\nwhich_key = \"long\"\n";
        let text = super::super::apply_keymap_edit(
            source,
            &super::super::KeymapEdit {
                clear_prefix: true,
                clear_modifier: true,
                clear_modifier_shortcuts: true,
                ..Default::default()
            },
        );
        assert!(!text.contains("prefix ="), "{text}");
        assert!(!text.contains("modifier ="), "{text}");
        assert!(!text.contains("modifier_shortcuts"), "{text}");
        assert!(text.contains("which_key = \"long\""), "{text}");
    }

    #[test]
    fn half_scheme_forms_follow_only_their_half() {
        let text = "[keys]\nspawn = \"prefix:n\"\nclose = \"mod:q\"\n";
        let default = keymap(text);
        assert_eq!(resolved(&default, "spawn"), ["ctrl+b n"]);
        assert_eq!(resolved(&default, "close"), ["alt+q"]);

        let moved = keymap(&format!(
            "[input]\nprefix = \"ctrl-a\"\nmodifier = \"super\"\n{text}"
        ));
        assert_eq!(resolved(&moved, "spawn"), ["ctrl+a n"]);
        assert_eq!(resolved(&moved, "close"), ["super+q"]);

        let mod_off = keymap(&format!("[input]\nmodifier_shortcuts = false\n{text}"));
        assert_eq!(resolved(&mod_off, "spawn"), ["ctrl+b n"]);
        assert!(resolved(&mod_off, "close").is_empty());
        // Turning Mod off keeps the remembered modifier.
        let super_off = keymap("[input]\nmodifier = \"super\"\nmodifier_shortcuts = false\n");
        assert_eq!(super_off.input.modifier, WmModifier::Super);
    }

    #[test]
    fn user_command_triggers_use_the_same_source_forms() {
        let config = keymap(
            "[keys]\n\"prefix:g\" = { run = \"lazygit\" }\n\"mod:h\" = { run = \"htop\" }\n",
        );
        let bindings = config
            .user_commands
            .iter()
            .map(|command| {
                command
                    .bindings
                    .iter()
                    .map(KeyBinding::canonical_lowercase)
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        assert!(
            bindings.contains(&vec!["ctrl+b g".to_string()]),
            "{bindings:?}"
        );
        assert!(
            bindings.contains(&vec!["alt+h".to_string()]),
            "{bindings:?}"
        );
    }

    fn collision_owners(baseline: &str, candidate: &str) -> Vec<(String, String)> {
        let baseline = keymap(baseline);
        let candidate = keymap(candidate);
        super::super::new_collisions(&baseline, &candidate)
            .into_iter()
            .map(|collision| {
                (
                    collision.first.owner.registry_id(&candidate),
                    collision.second.owner.registry_id(&candidate),
                )
            })
            .collect()
    }

    /// Every hard claim in the global command domain takes part: generated workspace commands,
    /// prefix forwarding, inline and named commands, and sequences that start with another.
    #[test]
    fn hard_collisions_span_the_whole_command_domain() {
        let involves = |pairs: &[(String, String)], owner: &str| {
            pairs
                .iter()
                .any(|(first, second)| first == owner || second == owner)
        };
        let workspace = collision_owners("", "[keys]\nclose = \"ctrl-b 1\"\n");
        assert!(involves(&workspace, "workspace.switch.1"), "{workspace:?}");

        let forward = collision_owners("", "[keys]\nclose = \"ctrl-b ctrl-b\"\n");
        assert!(
            involves(&forward, crate::commands::FORWARD_PREFIX_COMMAND_ID),
            "{forward:?}"
        );

        let inline = collision_owners(
            "[keys]\n\"ctrl-a g\" = { run = \"lazygit\" }\n",
            "[keys]\n\"ctrl-a g\" = { run = \"lazygit\" }\nclose = \"ctrl-a g\"\n",
        );
        assert!(involves(&inline, "user.0"), "{inline:?}");

        let named = "[[commands]]\nid = \"build\"\nrun = \"make\"\n";
        let named_collision = collision_owners(
            &format!("{named}[keys]\nbuild = \"ctrl-a y\"\n"),
            &format!("{named}[keys]\nbuild = \"ctrl-a y\"\nclose = \"ctrl-a y\"\n"),
        );
        assert!(
            involves(&named_collision, "command.build"),
            "{named_collision:?}"
        );

        let sequence = collision_owners(
            "",
            "[keys]\nclose = \"ctrl-a w x\"\ncopy-mode = \"ctrl-a w\"\n",
        );
        assert!(involves(&sequence, "copy-mode"), "{sequence:?}");

        // Aliases of one action never collide with each other.
        assert!(
            collision_owners("", "[keys]\nclose = [\"ctrl-a w\", \"ctrl-a w x\"]\n").is_empty()
        );
    }

    /// A collision that already existed does not block later edits, even once the prefix moves
    /// both of its chords.
    #[test]
    fn only_new_collisions_block() {
        let existing = "[keys]\nclose = \"ctrl-a 1\"\ncopy-mode = \"ctrl-a 1\"\n";
        assert!(collision_owners(existing, existing).is_empty());
        assert!(
            collision_owners(
                "[keys]\nclose = \"prefix:1\"\ncopy-mode = \"prefix:1\"\n",
                "[input]\nprefix = \"ctrl-a\"\n[keys]\nclose = \"prefix:1\"\ncopy-mode = \"prefix:1\"\n",
            )
            .is_empty()
        );

        // An existing conflict between two commands does not hide a new one on another binding.
        let masked = collision_owners(
            "[keys]\nclose = \"ctrl-x\"\ncopy-mode = \"ctrl-x\"\n",
            "[keys]\nclose = [\"ctrl-x\", \"ctrl-a x\"]\ncopy-mode = [\"ctrl-x\", \"ctrl-a x\"]\n",
        );
        assert_eq!(masked.len(), 1, "{masked:?}");

        // Nor a Prefix change that newly lines a literal up with a scheme binding of the same pair.
        let moved = collision_owners(
            "[keys]\nclose = [\"ctrl-x\", \"ctrl-a f5\"]\ncopy-mode = [\"ctrl-x\", \"prefix:f5\"]\n",
            "[input]\nprefix = \"ctrl-a\"\n\
             [keys]\nclose = [\"ctrl-x\", \"ctrl-a f5\"]\ncopy-mode = [\"ctrl-x\", \"prefix:f5\"]\n",
        );
        assert_eq!(moved.len(), 1, "{moved:?}");
    }

    /// With the Mod layer off, every form keeps its prefix half and loses its Mod half; turning
    /// the layer back on restores them without any change to the source.
    #[test]
    fn mod_off_drops_only_mod_halves_and_restores_them_from_source() {
        let keys = "[keys]\ncopy-mode = \"x\"\nsearch = \"scheme:ctrl-x\"\nspawn = \"prefix:x\"\nclose = \"mod:x\"\n";
        let off = keymap(&format!("[input]\nmodifier_shortcuts = false\n{keys}"));
        assert_eq!(resolved(&off, "copy-mode"), ["ctrl+b x"]);
        assert_eq!(resolved(&off, "search"), ["ctrl+b ctrl+x"]);
        assert_eq!(resolved(&off, "spawn"), ["ctrl+b x"]);
        assert!(resolved(&off, "close").is_empty());

        let on = keymap(keys);
        assert_eq!(on.key_sources, off.key_sources, "the source is untouched");
        assert_eq!(resolved(&on, "copy-mode"), ["ctrl+b x", "alt+x"]);
        assert_eq!(resolved(&on, "search"), ["ctrl+b ctrl+x", "ctrl+alt+x"]);
        assert_eq!(resolved(&on, "spawn"), ["ctrl+b x"]);
        assert_eq!(resolved(&on, "close"), ["alt+x"]);
    }

    /// Extension suggestions are the weakest claim: taking their chord suppresses them during the
    /// candidate load instead of blocking the user's edit.
    #[test]
    fn extension_suggestions_yield_instead_of_blocking() {
        let load = |text: &str| {
            let temp = tempfile::tempdir().unwrap();
            load_config_from_text_with_extensions(
                text,
                Path::new("config.toml"),
                scan_with(temp.path(), SUGGESTED_BINDING_MANIFEST),
                Vec::new(),
            )
            .config
        };
        let baseline = load("");
        let ctrl_h = KeyBinding::from_str("ctrl-h").unwrap();
        assert!(baseline.extension_action_key_defaults["smart-focus-left"].contains(&ctrl_h));
        let candidate = load("[keys]\nclose = \"ctrl-h\"\n");
        assert!(super::super::new_collisions(&baseline, &candidate).is_empty());
        assert!(
            !candidate
                .extension_action_key_defaults
                .get("smart-focus-left")
                .is_some_and(|bindings| bindings.contains(&ctrl_h))
        );
    }

    /// Losing part of an additive entry's generated defaults keeps every surviving expression
    /// semantic rather than freezing effective chords.
    #[test]
    fn subtraction_from_additive_entries_preserves_semantic_sources() {
        let config = keymap("[keys]\nspawn = { add = \"mod:m\" }\n");
        let taken = [KeyBinding::from_str("alt-enter").unwrap()];
        let remaining = super::super::effective_expressions(&config, "spawn")
            .iter()
            .filter_map(|expr| expr.without(&config.input, &taken))
            .map(|expr| expr.source())
            .collect::<Vec<_>>();
        assert!(
            remaining.contains(&"prefix:enter".to_string()),
            "{remaining:?}"
        );
        assert!(remaining.contains(&"mod:m".to_string()), "{remaining:?}");
        assert!(
            !remaining.iter().any(|source| source.contains("ctrl+b")),
            "{remaining:?}"
        );
    }

    #[test]
    fn extension_problem_count_survives_a_config_parse_failure() {
        let temp = tempfile::tempdir().unwrap();
        let loaded = load_config_from_text_with_extensions(
            "[",
            Path::new("config.toml"),
            scan_with(temp.path(), "[extension]\nid = \"invalid.id\"\napi = 1\n"),
            Vec::new(),
        );
        assert!(loaded.rejected);
        assert_eq!(loaded.config.extension_problems, 1);
    }

    /// A suggested chord is taken when nothing answers to it, and it is reachable as the command's
    /// shortcut rather than only from the palette.
    #[test]
    fn an_extension_chord_is_granted_when_the_prefix_space_is_free() {
        let temp = tempfile::tempdir().unwrap();
        let loaded = load_config_from_text_with_extensions(
            "",
            Path::new("config.toml"),
            scan_with(temp.path(), KEY_MANIFEST),
            Vec::new(),
        );
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        let granted = &loaded.config.extension_key_defaults["tasks.run"];
        assert_eq!(granted[0].canonical_lowercase(), "ctrl+b x g r");
    }

    /// The weakest claim in the system: anything that already answers to the chord keeps it, and the
    /// extension is told rather than silently ignored.
    #[test]
    fn an_extension_chord_yields_to_builtins_and_to_the_user() {
        // A user binding inside the extension space still outranks a suggestion.
        let temp = tempfile::tempdir().unwrap();
        let loaded = load_config_from_text_with_extensions(
            "[keys]\ntoggle-sidebar = \"ctrl-b x g r\"\n",
            Path::new("config.toml"),
            scan_with(temp.path(), KEY_MANIFEST),
            Vec::new(),
        );
        assert!(loaded.config.extension_key_defaults.is_empty());
        assert!(
            loaded
                .warnings
                .iter()
                .any(|warning| warning.contains("already uses")),
            "{:?}",
            loaded.warnings
        );

        // A `[keys]` entry for the same command decides it outright: no suggestion, no warning.
        let temp = tempfile::tempdir().unwrap();
        let loaded = load_config_from_text_with_extensions(
            "[keys]\n\"tasks.run\" = \"ctrl-a z\"\n",
            Path::new("config.toml"),
            scan_with(temp.path(), KEY_MANIFEST),
            Vec::new(),
        );
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert!(loaded.config.extension_key_defaults.is_empty());
        assert_eq!(
            loaded.config.key_overrides["tasks.run"][0].canonical_lowercase(),
            "ctrl+a z"
        );

        // A chord that merely starts with an existing one is still a conflict: the first step
        // would fire the other command before the second arrived.
        let temp = tempfile::tempdir().unwrap();
        let loaded = load_config_from_text_with_extensions(
            "[keys]\ntoggle-sidebar = \"ctrl-b x g\"\n",
            Path::new("config.toml"),
            scan_with(temp.path(), KEY_MANIFEST),
            Vec::new(),
        );
        assert!(loaded.config.extension_key_defaults.is_empty());
        assert!(
            loaded
                .warnings
                .iter()
                .any(|warning| warning.contains("already uses")),
            "{:?}",
            loaded.warnings
        );
    }

    #[test]
    fn suggested_action_bindings_apply_and_explicit_action_config_suppresses_them() {
        let temp = tempfile::tempdir().unwrap();
        let loaded = load_config_from_text_with_extensions(
            "",
            Path::new("config.toml"),
            scan_with(temp.path(), SUGGESTED_BINDING_MANIFEST),
            Vec::new(),
        );
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert_eq!(
            loaded.config.extension_action_key_defaults["smart-focus-left"][0]
                .canonical_lowercase(),
            "ctrl+h"
        );
        assert!(
            loaded
                .config
                .suggested_keybinding_resolutions
                .iter()
                .all(|binding| binding.status
                    == crate::config::ExtensionSuggestedKeybindingStatus::Active)
        );

        let loaded = load_config_from_text_with_extensions(
            "[keys]\nsmart-focus-left = []\n",
            Path::new("config.toml"),
            scan_with(temp.path(), SUGGESTED_BINDING_MANIFEST),
            Vec::new(),
        );
        assert!(
            !loaded
                .config
                .extension_action_key_defaults
                .contains_key("smart-focus-left")
        );
        assert_eq!(
            loaded
                .config
                .suggested_keybinding_resolutions
                .iter()
                .find(|binding| binding.action == "smart-focus-left")
                .unwrap()
                .status,
            crate::config::ExtensionSuggestedKeybindingStatus::Suppressed
        );
        assert!(
            loaded
                .config
                .extension_action_key_defaults
                .contains_key("smart-focus-down")
        );
    }

    /// The whole path an installed extension travels: scanned from disk, merged into the tab
    /// catalog, and placed in a panel so it is reachable without the user editing anything. The
    /// order matters — placement is resolved during the sidebar pass, so a tab merged after it
    /// would exist but belong to no panel.
    #[test]
    fn an_installed_extension_tab_is_merged_and_placed_by_the_loader() {
        let temp = tempfile::tempdir().unwrap();
        let directory = temp.path().join("git-tools");
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(
            directory.join("extension.toml"),
            "[extension]\nid = \"git-tools\"\napi = 1\n\
             [[sidebar_tabs]]\nname = \"agents\"\nlabel = \"Agents\"\n\
             entries = [{ label = \"rozi\", run = \"claude\" }]\n",
        )
        .unwrap();

        let loaded = load_config_from_text_with_extensions(
            "",
            Path::new("config.toml"),
            super::super::extensions::scan_extensions_in(temp.path()),
            Vec::new(),
        );
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        let id = SidebarTabId::new("git-tools.agents");
        assert!(loaded.config.sidebar.tabs.iter().any(|tab| tab.id() == id));
        assert!(
            loaded
                .config
                .sidebar
                .layout
                .left
                .panels
                .iter()
                .flat_map(|p| &p.tabs)
                .any(|placed| placed == id.as_str())
        );
        assert!(loaded.config.installed_extensions.contains("git-tools"));
    }

    /// An extension tab's settings are a view onto the extension's own: the picker edits
    /// `[extensions.<id>]`, the values are the merged ones its processes see, and a setting the tab
    /// does not name stays out of it.
    #[test]
    fn an_extension_tab_offers_the_settings_it_names() {
        let temp = tempfile::tempdir().unwrap();
        let directory = temp.path().join("tasks");
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(
            directory.join("extension.toml"),
            "[extension]\nid = \"tasks\"\napi = 1\n\
             [settings]\n\
             group = { default = \"status\", label = \"Group by\", choices = [\"status\", \"repo\"] }\n\
             rows = { default = 50, min = 1, max = 100 }\n\
             token = \"\"\n\
             [[sidebar_tabs]]\nname = \"jobs\"\nlabel = \"Jobs\"\nstream = true\n\
             settings = [\"rows\", \"group\"]\n",
        )
        .unwrap();

        let loaded = load_config_from_text_with_extensions(
            "[extensions.tasks]\ngroup = \"repo\"\n",
            Path::new("config.toml"),
            super::super::extensions::scan_extensions_in(temp.path()),
            Vec::new(),
        );
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        let group = &loaded.config.sidebar.tab_settings["tasks.jobs"];
        assert_eq!(
            group.owner,
            crate::config::SettingsOwner::Extension("tasks".into())
        );
        let keys: Vec<_> = group.specs.iter().map(|spec| spec.key.as_str()).collect();
        assert_eq!(keys, ["rows", "group"]);
        assert_eq!(
            group.values["group"],
            crate::config::SettingValue::String("repo".into())
        );
        assert!(group.overridden.contains("group"));
        assert!(!group.overridden.contains("rows"));
    }

    #[test]
    fn an_extension_tab_cannot_offer_a_setting_it_does_not_declare() {
        let temp = tempfile::tempdir().unwrap();
        let directory = temp.path().join("tasks");
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(
            directory.join("extension.toml"),
            "[extension]\nid = \"tasks\"\napi = 1\n\
             [settings]\nignore = [\"target\"]\n\
             [[sidebar_tabs]]\nname = \"jobs\"\nlabel = \"Jobs\"\nstream = true\n\
             settings = [\"missing\", \"ignore\"]\n",
        )
        .unwrap();
        let scan = super::super::extensions::scan_extensions_in(temp.path());
        let errors = &scan.extensions[0].info.errors;
        assert!(
            errors
                .iter()
                .any(|error| error.contains("does not declare")),
            "{errors:?}"
        );
        assert!(
            errors.iter().any(|error| error.contains("string list")),
            "{errors:?}"
        );
        assert_eq!(
            scan.extensions[0].info.status,
            crate::config::ExtensionStatus::Invalid
        );
    }

    #[test]
    fn activity_repository_worktrees_load_without_warnings() {
        let loaded = load_config_from_text(
            r#"[sidebar]
                tabs = ["activity"]

                [sidebar.settings.activity]
                worktrees = "repository"
            "#,
            Path::new("config.toml"),
        );
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert_eq!(
            loaded.config.sidebar.tabs,
            vec![SidebarTab::Activity {
                config: super::super::SidebarActivityConfig {
                    worktrees: super::super::WorktreeLayout::Repository,
                    agents: false,
                },
            }]
        );
    }

    #[test]
    fn sidebar_example_is_a_valid_warning_free_config() {
        let loaded = load_config_from_text(
            include_str!("../../examples/sidebar.toml"),
            Path::new("examples/sidebar.toml"),
        );
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert_eq!(loaded.config.sidebar.tabs.len(), 13);
        assert_eq!(loaded.config.sidebar.layout.left.panels.len(), 2);
    }

    #[test]
    fn default_navigation_recognizes_vim_family_case_insensitively() {
        let nav = NavigationConfig::default();
        assert!(nav.is_split_editor("nvim"));
        assert!(nav.is_split_editor("NVIM.EXE"));
        assert!(nav.is_split_editor("VIM"));
        assert!(nav.is_split_editor("vimdiff"));
        assert!(!nav.is_split_editor("bash"));
        assert!(!nav.is_split_editor("less"));
    }

    /// The whole chain, once per style: TOML text, through the selection, into the snapshot a real
    /// pane takes when it starts opening, and out the other side as something the renderer actually
    /// did. Each half of this is unit tested elsewhere; nothing else joins them, so settings that
    /// parse perfectly and reach no pixel would pass every other test.

    #[test]
    fn animation_settings_from_config_text_reach_the_rendered_pane() {
        // Renders the whole app, a view tree deeper than the default test stack holds.
        crate::test_support::on_large_stack(
            animation_settings_from_config_text_reach_the_rendered_pane_body,
        );
    }

    fn animation_settings_from_config_text_reach_the_rendered_pane_body() {
        use crate::AppRoot;
        use crate::layout::anim::PaneAnimationStyle;
        use tui_lipan::Rect;
        use tui_lipan::TestBackend;

        // One config carrying every style's knob at once, which is how a real one looks.
        const SETTINGS: &str = r#"
            geometry_ms = 400
            close_ms = 400
            curve = [0.16, 1.0, 0.3, 1.0]
            scale_from = 0.5
            portal_origin = [0.0, 0.0]
            scan_direction = "bottom-right"
        "#;

        for (name, kind) in [
            ("scale", PaneAnimationStyle::Scale),
            ("slide", PaneAnimationStyle::Slide),
            ("portal", PaneAnimationStyle::Portal),
            ("scan", PaneAnimationStyle::Scan),
        ] {
            let text = format!(
                "[animations]\npane_open_style = \"{name}\"\npane_close_style = \"{name}\"\n{SETTINGS}"
            );
            let loaded = load_config_from_text(&text, Path::new("test.toml"));
            assert!(loaded.warnings.is_empty(), "{name}: {:?}", loaded.warnings);

            crate::test_support::isolate_user_dirs();
            let mut backend = TestBackend::new(AppRoot::default());
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 100,
                h: 30,
            });
            let settled_terminal = {
                let state = backend.state_mut();
                state.config.animations = loaded.config.animations;
                let pane = &mut state.current_mut().workspaces[0].panes[0];
                pane.opening = false;
                pane.opening_animation = None;
                pane.keys.terminal.clone()
            };
            backend.render();
            let settled_rect = widget_rect(&backend, settled_terminal.as_ref())
                .expect("the settled pane has a terminal widget");

            // Exactly what a spawn does, so the snapshot comes from the loaded selection rather
            // than from anything this test hand-built.
            let snapshot = {
                let state = backend.state_mut();
                state.begin_pane_event(crate::layout::anim::GeometryAnimation::Spawn);
                let animations = state.config.animations;
                let pane = &mut state.current_mut().workspaces[0].panes[0];
                pane.opening = true;
                pane.begin_open_animation(animations);
                pane.opening_animation.expect("the spawn took a snapshot")
            };

            assert_eq!(snapshot.spec.kind, kind, "{name} selected the wrong kind");
            assert_eq!(
                snapshot.spec.open_duration,
                std::time::Duration::from_millis(400),
                "{name} lost its geometry_ms between the file and the pane"
            );

            backend.render();
            // An opening pane is parked at its starting value until its lifecycle settles, so the
            // effect only runs once the spawn timer reports back.
            let (id, generation) = {
                let pane = &backend.state().current().workspaces[0].panes[0];
                (pane.id, pane.pty_generation)
            };
            backend
                .dispatch(crate::Msg::FinishOpen(0, id, generation))
                .expect("finish the open");
            backend.render();
            let start_clip = widget_rect(&backend, "rozi-pane-clip-1");

            backend.advance(std::time::Duration::from_millis(200));
            backend.render();
            let mid_rect = widget_rect(&backend, settled_terminal.as_ref())
                .expect("the opening pane still has a terminal widget");
            assert_eq!(
                mid_rect, settled_rect,
                "{name} must not resize the terminal grid while it animates"
            );
            let mid_clip = widget_rect(&backend, "rozi-pane-clip-1");

            match kind {
                // Scale's clip *is* the animation: a centred window that opens over a pane which
                // never moves. Halfway through the recipe's 400 ms it must have grown from the
                // `scale_from` inset it started at.
                PaneAnimationStyle::Scale => {
                    let start = start_clip
                        .unwrap_or_else(|| panic!("{name} renders inside a clip wrapper"));
                    let mid = mid_clip.expect("the clip stays mounted for the whole transition");
                    assert!(
                        mid.w > start.w && mid.h > start.h,
                        "{name} clip never opened: {start:?} -> {mid:?}"
                    );
                }
                // Slide's clip is the destination tile, fixed at final size; the pane travels
                // inside it, so the wrapper itself must not move.
                PaneAnimationStyle::Slide => {
                    let start = start_clip
                        .unwrap_or_else(|| panic!("{name} renders inside a clip wrapper"));
                    assert_eq!(
                        mid_clip,
                        Some(start),
                        "{name} clips to a fixed tile, not to a shrinking window"
                    );
                }
                // All styles keep the same clip hierarchy. Paint effects and Off leave its
                // viewport at the settled allocation; only Scale changes the clip dimensions.
                PaneAnimationStyle::Particles
                | PaneAnimationStyle::Portal
                | PaneAnimationStyle::Scan
                | PaneAnimationStyle::Off => {
                    assert_eq!(mid_clip, start_clip, "{name} keeps the neutral clip fixed");
                    assert!(
                        mid_clip.is_some(),
                        "{name} keeps its presentation wrapper mounted"
                    );
                }
            }
        }
    }

    /// The chain in reverse. A close has one thing an open does not: the pane is already gone from
    /// the layout and only stays on screen because the retention timer says so - and that timer is
    /// computed from the same spec the effect is drawing with. If the two ever disagree, a pane
    /// vanishes mid-animation, which is the failure this pins.
    #[test]
    fn animation_settings_drive_a_close_through_to_the_prune() {
        // Renders the whole app, a view tree deeper than the default test stack holds.
        crate::test_support::on_large_stack(
            animation_settings_drive_a_close_through_to_the_prune_body,
        );
    }

    fn animation_settings_drive_a_close_through_to_the_prune_body() {
        use crate::AppRoot;
        use crate::state::Pane;
        use tui_lipan::TestBackend;
        use tui_lipan::{FloatRect, Rect};

        let loaded = load_config_from_text(
            r#"
            [animations]
            pane_open_style = "scale"
            pane_close_style = "scale"
            geometry_ms = 200
            close_ms = 600
            "#,
            Path::new("test.toml"),
        );
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);

        crate::test_support::isolate_user_dirs();
        let mut backend = TestBackend::new(AppRoot::default());
        backend.set_viewport(Rect {
            x: 0,
            y: 0,
            w: 100,
            h: 30,
        });
        let (id, generation) = {
            let state = backend.state_mut();
            state.config.animations = loaded.config.animations;
            // A second pane, so closing the first leaves a workspace to close it *into*.
            let mut neighbour = Pane::new(2, 100, FloatRect::default());
            neighbour.opening = false;
            neighbour.opening_animation = None;
            let workspace = state.active_workspace_mut();
            workspace.panes.push(neighbour);
            crate::layout::tiling::append_tiled_window(workspace, 2);
            let pane = &mut workspace.panes[0];
            pane.opening = false;
            pane.opening_animation = None;
            (pane.id, pane.pty_generation)
        };
        // Let the pane finish arriving before closing it. A close travels *from* wherever the open
        // left the scale transition, so a pane closed before it ever settled has nowhere to go.
        backend.render();
        backend.advance(std::time::Duration::from_millis(600));
        backend.render();
        let live = widget_rect(&backend, "rozi-pane-clip-1")
            .expect("the Scale wrapper stays mounted while settled to preserve its fade");

        backend
            .dispatch(crate::Msg::RunAction(crate::input::Action::Close))
            .expect("close the focused pane");

        let closing = {
            let pane = crate::pane::lifecycle::find_pane(backend.state(), id)
                .expect("a closing pane stays described until it is pruned");
            assert!(pane.closing);
            pane.closing_animation.expect("the close took a snapshot")
        };
        assert_eq!(
            closing.spec.close_duration,
            std::time::Duration::from_millis(600),
            "the close snapshot must carry the configured close_ms"
        );
        assert_eq!(
            crate::layout::anim::retained_pane_timeout_for_pane(
                backend.state().config.animations,
                crate::pane::lifecycle::find_pane(backend.state(), id).expect("closing pane"),
                backend.state().runtime_frame_rate(),
            ),
            std::time::Duration::from_millis(629),
            "retention has to outlast the effect it is retaining the pane for"
        );

        backend.render();
        let start = widget_rect(&backend, "rozi-pane-clip-1")
            .expect("a closing Scale pane renders inside a clip");
        assert_eq!(start, live, "the close starts from the settled rectangle");
        backend.advance(std::time::Duration::from_millis(300));
        backend.render();
        let mid = widget_rect(&backend, "rozi-pane-clip-1")
            .expect("the closing pane is still on screen halfway through its recipe");
        assert!(
            mid.w < start.w && mid.h < start.h,
            "the closing clip shrinks toward the pane's centre: {start:?} -> {mid:?}"
        );

        backend
            .dispatch(crate::Msg::PruneClosed(
                backend.state().runtime_epoch,
                id,
                generation,
            ))
            .expect("prune the closed pane");
        assert!(
            crate::pane::lifecycle::find_pane(backend.state(), id).is_none(),
            "the pane leaves the state once its retention elapses"
        );
        backend.render();
        assert!(
            widget_rect(&backend, "rozi-pane-clip-1").is_none(),
            "and leaves the screen with it"
        );
    }

    /// A floating pane has no tile edge to slide from, so Slide becomes Scale for it. That used to
    /// be decided by a flag on the spec; `resolved_animation` now derives it from the selection,
    /// and the two branches differ - a recipe keeps the timing its author wrote, a builtin takes
    /// Scale's own.
    #[test]
    fn a_floating_pane_falls_back_from_slide_to_scale_and_picks_up_scales_settings() {
        // Renders the whole app, a view tree deeper than the default test stack holds.
        crate::test_support::on_large_stack(
            a_floating_pane_falls_back_from_slide_to_scale_and_picks_up_scales_settings_body,
        );
    }

    fn a_floating_pane_falls_back_from_slide_to_scale_and_picks_up_scales_settings_body() {
        use crate::AppRoot;
        use tui_lipan::Rect;
        use tui_lipan::TestBackend;

        let loaded = load_config_from_text(
            r#"
            [animations]
            pane_open_style = "slide"
            pane_close_style = "slide"
            geometry_ms = 400
            close_ms = 120
            scale_from = 0.4
            "#,
            Path::new("test.toml"),
        );
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        let animations = loaded.config.animations;

        // Tiled, the selection is what the file said, and `scale_from` sits dormant.
        let tiled = animations.resolved_animation(false, false);
        assert_eq!(tiled.kind, crate::layout::anim::PaneAnimationStyle::Slide);
        assert_eq!(tiled.open_duration, std::time::Duration::from_millis(400));
        assert_eq!(
            tiled.close_duration,
            std::time::Duration::from_millis(400),
            "a tiled slide leaves on geometry_ms, in step with the tile taking its space"
        );

        // Floating, Slide is not something the pane can perform. It resolves to Scale *before*
        // anything else is applied, so it picks up Scale's close timing and Scale's knob.
        let floating = animations.resolved_animation(true, false);
        assert_eq!(
            floating.kind,
            crate::layout::anim::PaneAnimationStyle::Scale
        );
        assert_eq!(
            floating.close_duration,
            std::time::Duration::from_millis(120),
            "a floating fallback closes on Scale's own close_ms"
        );
        assert_eq!(
            floating.scale_from, 0.4,
            "and reads the knob belonging to the style it resolved to"
        );

        // And the fallback survives into the render: a floating pane opens inside a Scale clip
        // rather than travelling in from an edge it does not have.
        crate::test_support::isolate_user_dirs();
        let mut backend = TestBackend::new(AppRoot::default());
        backend.set_viewport(Rect {
            x: 0,
            y: 0,
            w: 100,
            h: 30,
        });
        let (id, generation) = {
            let state = backend.state_mut();
            state.config.animations = animations;
            state.begin_pane_event(crate::layout::anim::GeometryAnimation::Spawn);
            let animations = state.config.animations;
            let pane = &mut state.active_workspace_mut().panes[0];
            pane.floating = true;
            pane.floating_rect = tui_lipan::FloatRect {
                x: 10.0,
                y: 4.0,
                w: 60.0,
                h: 18.0,
            };
            pane.opening = true;
            pane.begin_open_animation(animations);
            let snapshot = pane.opening_animation.expect("the spawn took a snapshot");
            assert_eq!(
                snapshot.spec.kind,
                crate::layout::anim::PaneAnimationStyle::Scale,
                "a floating pane cannot slide"
            );
            (pane.id, pane.pty_generation)
        };
        backend.render();
        backend
            .dispatch(crate::Msg::FinishOpen(0, id, generation))
            .expect("finish the open");
        backend.render();
        let start = widget_rect(&backend, "rozi-pane-clip-1")
            .expect("the floating fallback renders inside a Scale clip");
        backend.advance(std::time::Duration::from_millis(200));
        backend.render();
        let mid = widget_rect(&backend, "rozi-pane-clip-1").expect("the clip stays mounted");
        assert!(
            mid.w > start.w && mid.h > start.h,
            "the fallback scales open rather than sliding: {start:?} -> {mid:?}"
        );
    }

    fn widget_rect(
        backend: &tui_lipan::TestBackend<crate::AppRoot>,
        key: &str,
    ) -> Option<tui_lipan::Rect> {
        backend
            .capture_ui_snapshot()
            .widgets
            .iter()
            .find(|widget| widget.key.as_ref().is_some_and(|k| k.as_ref() == key))
            .map(|widget| widget.rect)
    }
}

#[cfg(test)]
mod cursor_tests {
    use super::*;

    #[test]
    fn mouse_pointer_modes_load_and_invalid_values_warn() {
        for mode in super::super::MousePointer::all() {
            let loaded = load_config_from_text(
                &format!("[cursor]\npointer = \"{}\"", mode.id()),
                Path::new("config.toml"),
            );
            assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
            assert_eq!(loaded.config.cursor.pointer, *mode);
        }
        let loaded =
            load_config_from_text("[cursor]\npointer = \"wrong\"", Path::new("config.toml"));
        assert_eq!(
            loaded.config.cursor.pointer,
            super::super::MousePointer::All
        );
        assert_eq!(loaded.warnings.len(), 1);
        assert!(loaded.warnings[0].contains("cursor.pointer"));
    }

    #[test]
    fn cursor_blink_values_load_and_invalid_values_warn() {
        for value in super::super::CursorBlink::all() {
            let text = format!("[cursor]\nblink = \"{}\"", value.id());
            let loaded = load_config_from_text(&text, Path::new("config.toml"));
            assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
            assert_eq!(loaded.config.cursor.blink, *value);
        }
        let loaded = load_config_from_text("[cursor]\nblink = \"wrong\"", Path::new("config.toml"));
        assert_eq!(
            loaded.config.cursor.blink,
            super::super::CursorBlink::Inherit
        );
        assert_eq!(loaded.warnings.len(), 1);
        assert!(loaded.warnings[0].contains("cursor.blink"));
    }

    #[test]
    fn remote_ports_settings_default_true_and_accept_false_without_warnings() {
        let default_loaded = load_config_from_text("", Path::new("config.toml"));
        assert!(default_loaded.config.remote.ports.auto_forward_links);
        assert!(default_loaded.config.remote.ports.prefer_same_port);

        let loaded = load_config_from_text(
            "[remote.ports]\nauto_forward_links = false\nprefer_same_port = false\n",
            Path::new("config.toml"),
        );
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert!(!loaded.config.remote.ports.auto_forward_links);
        assert!(!loaded.config.remote.ports.prefer_same_port);
    }

    #[test]
    fn remote_predictive_echo_defaults_to_never_loads_values_and_warns_on_invalid() {
        let default_loaded = load_config_from_text("", Path::new("config.toml"));
        assert_eq!(
            default_loaded.config.remote.predictive_echo,
            PredictiveEcho::Never
        );

        for value in PredictiveEcho::all() {
            let text = format!("[remote]\npredictive_echo = \"{}\"\n", value.as_str());
            let loaded = load_config_from_text(&text, Path::new("config.toml"));
            assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
            assert_eq!(loaded.config.remote.predictive_echo, *value);
        }

        let loaded = load_config_from_text(
            "[remote]\npredictive_echo = \"sometimes\"\n",
            Path::new("config.toml"),
        );
        assert_eq!(loaded.config.remote.predictive_echo, PredictiveEcho::Never);
        assert_eq!(loaded.warnings.len(), 1);
        assert!(loaded.warnings[0].contains("remote.predictive_echo"));
    }
}
