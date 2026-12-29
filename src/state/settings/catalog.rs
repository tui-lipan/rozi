//! Every Settings row, described once: where it is listed, what it is called and found by, and how
//! its value is shown, changed, and saved. The Settings view, its search, and the apply and save
//! paths all read this table, so an ordinary toggle or choice needs no code anywhere else. Rows
//! with an editor of their own are [`SettingControl::Custom`] and are handled by name.

use std::path::PathBuf;

use tui_lipan::CapStyle;

use crate::config::{
    Config, CopyFeedback, CopyOnSelect, CursorBlink, MiddleClickPaste, MousePointer, RestoreMode,
    RightClickClipboardAction, SessionOnAttach, SessionPickerOpenOn, SessionStartup, WhichKey,
};
use crate::input::Action;
use crate::layout::anim::{
    CursorTrailMode, CursorTrailStyle, PaneAnimationStyle, PickerAnimationStyle,
    SessionAnimationStyle, ToastAnimationStyle,
};
use crate::layout::model::LayoutKind;
use crate::pane::chrome::PaneBorderMode;
use crate::state::{
    AlertMode, AlertPaint, PaneAlertPaint, PaneBorderStyle, badge_cap_styles, cap_style_label,
    cap_styles, named_cap_style_id,
};

use super::{DesktopSetting, SettingsAction, SettingsChoiceRing, SettingsTab};

/// A titled run of Settings rows, browsed under one tab. A group named like its tab opens the tab
/// without a heading of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsGroup {
    Appearance,
    Background,
    Borders,
    Titlebar,
    Pickers,
    Workbar,
    Sidebar,
    Animations,
    CursorTrail,
    Input,
    Clipboard,
    Alerts,
    Highlights,
    WorkspaceMarkers,
    DesktopNotifications,
    Sounds,
    Sessions,
    Workspaces,
    Confirmations,
    Updates,
    DesktopFont,
    DesktopWindow,
    DesktopFloating,
    DesktopMacos,
}

impl SettingsGroup {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Appearance => "Appearance",
            Self::Background => "Background",
            Self::Borders => "Borders",
            Self::Titlebar => "Titlebar",
            Self::Pickers => "Pickers",
            Self::Workbar => "Workbar",
            Self::Sidebar => "Sidebar",
            Self::Animations => "Animations",
            Self::CursorTrail => "Cursor trail",
            Self::Input => "Input",
            Self::Clipboard => "Clipboard",
            Self::Alerts => "Alerts",
            Self::Highlights => "Highlights",
            Self::WorkspaceMarkers => "Workspace markers",
            Self::DesktopNotifications => "Desktop notifications",
            Self::Sounds => "Sounds",
            Self::Sessions => "Sessions",
            Self::Workspaces => "Workspaces",
            Self::Confirmations => "Confirmations",
            Self::Updates => "Updates",
            Self::DesktopFont => "Font",
            Self::DesktopWindow => "Window",
            Self::DesktopFloating => "Floating panes",
            Self::DesktopMacos => "macOS",
        }
    }

    pub const fn tab(self) -> SettingsTab {
        match self {
            Self::Appearance
            | Self::Background
            | Self::Borders
            | Self::Titlebar
            | Self::Pickers => SettingsTab::Appearance,
            Self::DesktopFont
            | Self::DesktopWindow
            | Self::DesktopFloating
            | Self::DesktopMacos => SettingsTab::Desktop,
            Self::Workbar | Self::Sidebar => SettingsTab::Bars,
            Self::Animations | Self::CursorTrail => SettingsTab::Motion,
            Self::Input | Self::Clipboard => SettingsTab::Input,
            Self::Alerts
            | Self::Highlights
            | Self::WorkspaceMarkers
            | Self::DesktopNotifications
            | Self::Sounds => SettingsTab::Alerts,
            Self::Sessions | Self::Workspaces | Self::Confirmations | Self::Updates => {
                SettingsTab::Sessions
            }
        }
    }
}

/// One Settings row.
pub struct SettingSpec {
    pub action: SettingsAction,
    pub group: SettingsGroup,
    pub label: &'static str,
    /// Search terms the label and headings do not already carry. The row's group and tab names are
    /// added, and a multi-word query matches term by term across the label and every alias, so
    /// "workbar gap" needs no alias of its own. List synonyms, option values, and jargon only.
    pub aliases: &'static [&'static str],
    pub control: SettingControl,
}

impl SettingSpec {
    pub fn visible_in(&self, frontend: crate::config::InputFrontend) -> bool {
        match (&self.control, self.action) {
            (SettingControl::Desktop(setting), _) => setting.available_on(frontend),
            (_, SettingsAction::ToggleCopyToast | SettingsAction::ToggleDetachedTitlebar) => {
                frontend != crate::config::InputFrontend::Terminal
            }
            _ => true,
        }
    }
}

/// How a row's value is read, changed, and saved.
pub enum SettingControl {
    /// An on/off key: Enter flips it and saves it.
    Toggle {
        field: ConfigField<bool>,
        key: ConfigKey,
        effect: Option<SettingEffect>,
    },
    /// An on/off value flipped by a shared action, which also applies and saves it.
    ActionToggle {
        value: fn(&Config) -> bool,
        action: Action,
    },
    /// One value from a list: Enter opens a picker, Shift+Enter steps to the next value.
    Choice(&'static dyn ChoiceSetting),
    /// One value from a short list that Enter steps through without a picker.
    Cycle(&'static dyn ChoiceSetting),
    /// A row with an editor of its own, handled by name.
    Custom,
    Desktop(DesktopSetting),
}

/// A config value, read and written in place.
pub struct ConfigField<T: 'static> {
    pub get: fn(&Config) -> T,
    pub slot: fn(&mut Config) -> &mut T,
}

macro_rules! config_field {
    ($($path:ident).+) => {
        ConfigField {
            get: |config| config.$($path).+,
            slot: |config| &mut config.$($path).+,
        }
    };
}

/// Where a value lives in `config.toml`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConfigKey {
    pub section: &'static str,
    pub key: &'static str,
}

impl ConfigKey {
    pub const fn new(section: &'static str, key: &'static str) -> Self {
        Self { section, key }
    }

    pub fn save_flag(self, value: bool) -> Result<PathBuf, String> {
        crate::config::persist_section_flag(self.section, self.key, value)
    }

    pub fn save_string(self, value: &str) -> Result<PathBuf, String> {
        crate::config::persist_section_string(self.section, self.key, value)
    }
}

/// Runtime state that has to follow a changed value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingEffect {
    /// The framework's clipboard behavior.
    Clipboard,
    /// How long a prefix waits before showing its key hints.
    WhichKeyDelay,
    /// The session servers' sleep inhibition, which they read from the saved file.
    SleepPolicy,
    /// The release check, which has to be armed again when it is turned back on.
    UpdateCheck,
}

impl SettingEffect {
    /// Whether the effect reads the saved file, so it follows a successful save rather than the
    /// in-memory change.
    pub const fn after_save(self) -> bool {
        matches!(self, Self::SleepPolicy)
    }
}

/// A row whose value is one of a list.
pub trait ChoiceSetting: Sync {
    fn ring(&self, config: &Config) -> SettingsChoiceRing;
    /// The row's value text.
    fn status(&self, config: &Config) -> String;
    /// Write option `index` into live config without saving.
    fn apply(&self, config: &mut Config, index: usize) -> bool;
    fn save(&self, config: &Config) -> Result<PathBuf, String>;
    /// Whether highlighting an option previews it before Enter confirms.
    fn previews(&self) -> bool;
    fn effect(&self) -> Option<SettingEffect>;
}

/// The options of an [`EnumChoice`].
pub enum Choices<T: 'static> {
    Fixed(fn() -> &'static [T]),
    /// Options that depend on other settings.
    ForConfig(fn(&Config) -> Vec<T>),
}

/// How an [`EnumChoice`] is written to `config.toml`.
pub enum ChoiceSave<T: 'static> {
    /// One string key, written as the value's id.
    Key(ConfigKey, fn(T) -> &'static str),
    /// A save that touches more than one key.
    With(fn(&Config) -> Result<PathBuf, String>),
}

/// A choice between the values of one enum-valued config field.
pub struct EnumChoice<T: 'static> {
    /// The picker title.
    title: &'static str,
    choices: Choices<T>,
    field: ConfigField<T>,
    label: fn(T) -> &'static str,
    save: ChoiceSave<T>,
    preview: bool,
    effect: Option<SettingEffect>,
    /// Row text for a value that says more than the chosen option's label.
    status: Option<fn(&Config) -> String>,
}

impl<T: Copy + 'static> EnumChoice<T> {
    pub const fn new(
        title: &'static str,
        choices: Choices<T>,
        field: ConfigField<T>,
        label: fn(T) -> &'static str,
        save: ChoiceSave<T>,
    ) -> Self {
        Self {
            title,
            choices,
            field,
            label,
            save,
            preview: false,
            effect: None,
            status: None,
        }
    }

    /// Preview each highlighted option. For static appearance only: behavior and event-driven
    /// effects need confirmation.
    pub const fn previewed(mut self) -> Self {
        self.preview = true;
        self
    }

    pub const fn with_effect(mut self, effect: SettingEffect) -> Self {
        self.effect = Some(effect);
        self
    }

    pub const fn with_status(mut self, status: fn(&Config) -> String) -> Self {
        self.status = Some(status);
        self
    }

    fn options(&self, config: &Config) -> std::borrow::Cow<'static, [T]> {
        match self.choices {
            Choices::Fixed(all) => std::borrow::Cow::Borrowed(all()),
            Choices::ForConfig(all) => std::borrow::Cow::Owned(all(config)),
        }
    }
}

impl<T: Copy + PartialEq + Sync + 'static> ChoiceSetting for EnumChoice<T> {
    fn ring(&self, config: &Config) -> SettingsChoiceRing {
        let current = (self.field.get)(config);
        let options = self.options(config);
        SettingsChoiceRing {
            title: self.title,
            index: options
                .iter()
                .position(|candidate| *candidate == current)
                .unwrap_or(0),
            options: options
                .iter()
                .map(|value| (self.label)(*value).to_string())
                .collect(),
        }
    }

    fn status(&self, config: &Config) -> String {
        match self.status {
            Some(status) => status(config),
            None => (self.label)((self.field.get)(config)).to_string(),
        }
    }

    fn apply(&self, config: &mut Config, index: usize) -> bool {
        let Some(&value) = self.options(config).get(index) else {
            return false;
        };
        *(self.field.slot)(config) = value;
        true
    }

    fn save(&self, config: &Config) -> Result<PathBuf, String> {
        match self.save {
            ChoiceSave::Key(key, id) => key.save_string(id((self.field.get)(config))),
            ChoiceSave::With(save) => save(config),
        }
    }

    fn previews(&self) -> bool {
        self.preview
    }

    fn effect(&self) -> Option<SettingEffect> {
        self.effect
    }
}

const fn toggle(
    field: ConfigField<bool>,
    section: &'static str,
    key: &'static str,
) -> SettingControl {
    SettingControl::Toggle {
        field,
        key: ConfigKey::new(section, key),
        effect: None,
    }
}

const fn row(
    action: SettingsAction,
    group: SettingsGroup,
    label: &'static str,
    aliases: &'static [&'static str],
    control: SettingControl,
) -> SettingSpec {
    SettingSpec {
        action,
        group,
        label,
        aliases,
        control,
    }
}

fn save_pane_animation_styles(config: &Config) -> Result<PathBuf, String> {
    crate::config::persist_pane_animation_styles(
        config.animations.pane_open_style.id(),
        config.animations.pane_close_style.id(),
    )
}

fn save_default_layout(config: &Config) -> Result<PathBuf, String> {
    crate::config::persist_layout_default(config.layout.default)
}

fn pane_alert_status(config: &Config) -> String {
    let animations = &config.animations;
    config
        .pane
        .alert_border
        .status_label(animations.enabled, animations.focus_chrome)
}

fn workbar_alert_status(config: &Config) -> String {
    let animations = &config.animations;
    config
        .workbar
        .alert
        .mode
        .status_label(animations.enabled, animations.focus_chrome)
}

fn startup_choices(config: &Config) -> Vec<SessionStartup> {
    SessionStartup::choices(config.profile.default.is_some())
}

/// Every Settings row, in the order Settings lists them. A group's rows are consecutive.
pub static SETTINGS: &[SettingSpec] = {
    use SettingControl::{ActionToggle, Choice, Custom, Cycle};
    use SettingsAction::*;
    use SettingsGroup as G;

    &[
        // Appearance: the theme and the glyphs everything is drawn with.
        row(
            Theme,
            G::Appearance,
            "Theme",
            &["color scheme", "colour scheme"],
            Custom,
        ),
        row(
            ThemeDark,
            G::Appearance,
            "Dark theme",
            &["system", "appearance"],
            Custom,
        ),
        row(
            ThemeLight,
            G::Appearance,
            "Light theme",
            &["system", "appearance"],
            Custom,
        ),
        row(
            ToggleNerdIcons,
            G::Appearance,
            "Nerd icons",
            &["nerd font", "patched font", "glyphs"],
            ActionToggle {
                value: |config| config.nerd_icons,
                action: Action::ToggleNerdIcons,
            },
        ),
        // Panes: background
        row(
            ToggleBackgroundFollowsTerminal,
            G::Background,
            "Follows terminal",
            &["match terminal"],
            ActionToggle {
                value: |config| config.pane.background_follows_terminal,
                action: Action::ToggleBackgroundFollowsTerminal,
            },
        ),
        row(
            ToggleHighlightFocusedBackground,
            G::Background,
            "Highlight focused",
            &["active", "highlight"],
            ActionToggle {
                value: |config| config.pane.highlight_focused_background,
                action: Action::ToggleHighlightFocusedBackground,
            },
        ),
        row(
            EditPadding,
            G::Background,
            "Terminal padding",
            &["margins", "insets", "spacing"],
            Custom,
        ),
        row(
            EditUnfocusedDim,
            G::Background,
            "Unfocused dim",
            &["inactive", "fade", "focus", "opacity"],
            Custom,
        ),
        // Panes: borders
        row(
            CycleBorderMode,
            G::Borders,
            "Mode",
            &["merge", "borderless", "dividers"],
            Choice(
                &EnumChoice::new(
                    "Border mode",
                    Choices::Fixed(PaneBorderMode::all),
                    config_field!(pane.border_mode),
                    PaneBorderMode::label,
                    ChoiceSave::Key(ConfigKey::new("pane", "border_mode"), PaneBorderMode::id),
                )
                .previewed(),
            ),
        ),
        row(
            CycleBorderStyle,
            G::Borders,
            "Style",
            &["tiled", "rounded", "square", "dashed"],
            Choice(&border_choice(
                "Border style",
                config_field!(pane.border_style),
                "border_style",
            )),
        ),
        row(
            ToggleHighlightFocusedBorder,
            G::Borders,
            "Highlight focused",
            &["active", "highlight"],
            ActionToggle {
                value: |config| config.pane.highlight_focused_border,
                action: Action::ToggleHighlightFocusedBorder,
            },
        ),
        row(
            CycleFloatBorderStyle,
            G::Borders,
            "Floating",
            &["float", "popup"],
            Choice(&border_choice(
                "Floating border",
                config_field!(pane.float_border_style),
                "float_border_style",
            )),
        ),
        row(
            CycleScratchBorderStyle,
            G::Borders,
            "Scratchpad",
            &["scratch", "dropdown"],
            Choice(&border_choice(
                "Scratchpad border",
                config_field!(pane.scratch_border_style),
                "scratch_border_style",
            )),
        ),
        row(
            CycleFullscreenBorderStyle,
            G::Borders,
            "Fullscreen",
            &["full screen", "maximized", "maximised"],
            Choice(&border_choice(
                "Fullscreen border",
                config_field!(pane.fullscreen_border_style),
                "fullscreen_border_style",
            )),
        ),
        // Panes: titlebar
        row(
            ChooseTitlebar,
            G::Titlebar,
            "Layout",
            &["title bar", "show titles", "integrated", "inset"],
            Custom,
        ),
        row(
            CycleTitleStyle,
            G::Titlebar,
            "Shape",
            &["caps", "style", "pill"],
            Choice(&cap_choice(
                "Titlebar shape",
                Choices::Fixed(cap_styles),
                config_field!(pane.title_style),
                ConfigKey::new("pane", "title_style"),
            )),
        ),
        row(
            ToggleHighlightFocusedTitlebar,
            G::Titlebar,
            "Highlight focused",
            &["active", "highlight"],
            ActionToggle {
                value: |config| config.pane.highlight_focused_titlebar,
                action: Action::ToggleHighlightFocusedTitlebar,
            },
        ),
        row(
            ToggleAgentNames,
            G::Titlebar,
            "Agent names",
            &["handle", "codex", "claude", "number"],
            ActionToggle {
                value: |config| config.pane.show_agent_names,
                action: Action::ToggleAgentNames,
            },
        ),
        // Pickers
        row(
            CyclePickerBorderStyle,
            G::Pickers,
            "Border",
            &["palette", "modal", "overlay"],
            Choice(
                &EnumChoice::new(
                    "Picker border",
                    Choices::Fixed(PaneBorderStyle::all),
                    config_field!(pane.picker_border_style),
                    PaneBorderStyle::label,
                    ChoiceSave::Key(
                        ConfigKey::new("pane", "picker_border_style"),
                        PaneBorderStyle::id,
                    ),
                )
                .previewed(),
            ),
        ),
        row(
            TogglePickerTabBackground,
            G::Pickers,
            "Tab bar fill",
            &["palette", "tab strip", "tab bar", "background"],
            ActionToggle {
                value: |config| config.pane.picker_tab_background,
                action: Action::TogglePickerTabBackground,
            },
        ),
        row(
            CyclePickerTabStyle,
            G::Pickers,
            "Tab shape",
            &["palette", "caps", "style"],
            Choice(&cap_choice(
                "Picker tab shape",
                Choices::Fixed(badge_cap_styles),
                config_field!(pane.picker_tab_style),
                ConfigKey::new("pane", "picker_tab_style"),
            )),
        ),
        row(
            CyclePickerSelectionStyle,
            G::Pickers,
            "Selection shape",
            &["palette", "highlight", "caps", "style", "pill"],
            Choice(&cap_choice(
                "Picker selection shape",
                Choices::Fixed(badge_cap_styles),
                config_field!(pane.picker_selection_style),
                ConfigKey::new("pane", "picker_selection_style"),
            )),
        ),
        // Workbar. Position comes first: hiding the bar greys out the rows below it.
        row(
            ChooseWorkbar,
            G::Workbar,
            "Position",
            &["show", "hide", "top", "bottom"],
            Custom,
        ),
        row(
            ToggleWorkbarGap,
            G::Workbar,
            "Gap",
            &["spacing"],
            ActionToggle {
                value: |config| config.pane.workbar_gap,
                action: Action::ToggleWorkbarGap,
            },
        ),
        row(
            ToggleWorkbarBackground,
            G::Workbar,
            "Bar fill",
            &["strip", "background"],
            ActionToggle {
                value: |config| config.pane.workbar_background,
                action: Action::ToggleWorkbarBackground,
            },
        ),
        row(
            CycleWorkbarStyle,
            G::Workbar,
            "Bar shape",
            &["caps", "style", "pill"],
            Choice(&cap_choice(
                "Workbar shape",
                Choices::Fixed(cap_styles),
                config_field!(pane.workbar_style),
                ConfigKey::new("pane", "workbar_style"),
            )),
        ),
        row(
            CycleWorkbarBadgeStyle,
            G::Workbar,
            "Badge shape",
            &["badges", "chips", "caps", "style"],
            Choice(&cap_choice(
                "Workbar badge shape",
                Choices::Fixed(badge_cap_styles),
                config_field!(pane.workbar_badge_style),
                ConfigKey::new("pane", "workbar_badge_style"),
            )),
        ),
        row(
            CycleWorkbarTabStyle,
            G::Workbar,
            "Tab shape",
            &["workspace tabs", "caps", "style"],
            Choice(&cap_choice(
                "Workbar tab shape",
                Choices::Fixed(badge_cap_styles),
                config_field!(pane.workbar_tab_style),
                ConfigKey::new("pane", "workbar_tab_style"),
            )),
        ),
        row(
            ToggleWorkbarPowerline,
            G::Workbar,
            "Powerline",
            &["badge chain"],
            ActionToggle {
                value: |config| config.pane.workbar_powerline,
                action: Action::ToggleWorkbarPowerline,
            },
        ),
        // Sidebar
        row(
            ToggleSidebarStartup,
            G::Sidebar,
            "Open at startup",
            &["sidebar", "startup", "launch", "visibility"],
            Custom,
        ),
        row(
            SidebarTabs,
            G::Sidebar,
            "Tabs",
            &["sidebar", "tabs", "visibility"],
            Custom,
        ),
        row(
            SidebarLayoutPreset,
            G::Sidebar,
            "Layout preset",
            &["sidebar", "layout", "preset"],
            Custom,
        ),
        row(
            ToggleSidebarBackgroundFollowsCanvas,
            G::Sidebar,
            "Follows canvas",
            &["match canvas", "app background"],
            ActionToggle {
                value: |config| config.sidebar.background_follows_canvas,
                action: Action::ToggleSidebarBackgroundFollowsCanvas,
            },
        ),
        row(
            ToggleSidebarGap,
            G::Sidebar,
            "Gap",
            &["spacing"],
            ActionToggle {
                value: |config| config.sidebar.gap,
                action: Action::ToggleSidebarGap,
            },
        ),
        row(
            ToggleSidebarBackground,
            G::Sidebar,
            "Tab bar fill",
            &["tab strip", "background", "tab bar"],
            ActionToggle {
                value: |config| config.sidebar.background,
                action: Action::ToggleSidebarBackground,
            },
        ),
        row(
            CycleSidebarTabStyle,
            G::Sidebar,
            "Tab shape",
            &["caps", "style"],
            Choice(&cap_choice(
                "Sidebar tab shape",
                Choices::Fixed(badge_cap_styles),
                config_field!(sidebar.tab_style),
                ConfigKey::new("sidebar", "tab_style"),
            )),
        ),
        // Every motion control in one place, the master switch first: the rows below it grey out
        // when it is off, so they read as its dependents.
        row(
            ToggleAnimations,
            G::Animations,
            "Play animations",
            &["motion", "transitions", "effects"],
            ActionToggle {
                value: |config| config.animations.enabled,
                action: Action::ToggleAnimations,
            },
        ),
        row(
            ToggleWorkspaceAnimation,
            G::Animations,
            "Workspace switching",
            &["slide"],
            toggle(
                config_field!(animations.workspace),
                "animations",
                "workspace",
            ),
        ),
        row(
            CycleSessionAnimation,
            G::Animations,
            "Session switching",
            &["fade", "portal"],
            Choice(&EnumChoice::new(
                "Session switching animation",
                Choices::Fixed(SessionAnimationStyle::all),
                config_field!(animations.session),
                SessionAnimationStyle::label,
                ChoiceSave::Key(
                    ConfigKey::new("animations", "session"),
                    SessionAnimationStyle::id,
                ),
            )),
        ),
        row(
            CyclePickerAnimation,
            G::Animations,
            "Picker transitions",
            &["palette", "modal", "fade", "portal", "scan"],
            Choice(&EnumChoice::new(
                "Picker animation",
                Choices::Fixed(PickerAnimationStyle::all),
                config_field!(animations.picker),
                PickerAnimationStyle::label,
                ChoiceSave::Key(
                    ConfigKey::new("animations", "picker"),
                    PickerAnimationStyle::id,
                ),
            )),
        ),
        row(
            CycleToastAnimation,
            G::Animations,
            "Toasts",
            &["notification", "fade", "slide"],
            Choice(&EnumChoice::new(
                "Toast animation",
                Choices::Fixed(ToastAnimationStyle::all),
                config_field!(animations.toast),
                ToastAnimationStyle::label,
                ChoiceSave::Key(
                    ConfigKey::new("animations", "toast"),
                    ToastAnimationStyle::id,
                ),
            )),
        ),
        row(
            ToggleAgentHandoffAnimation,
            G::Animations,
            "Agent handoffs",
            &["ripple", "requests", "conversations"],
            toggle(
                config_field!(animations.agent_handoff),
                "animations",
                "agent_handoff",
            ),
        ),
        row(
            ToggleMinimizeAnimation,
            G::Animations,
            "Minimize",
            &["tray", "pill", "restore", "floating"],
            toggle(config_field!(animations.minimize), "animations", "minimize"),
        ),
        row(
            CyclePaneOpenAnimation,
            G::Animations,
            "Pane open",
            &["spawn", "scale", "slide", "portal", "scan", "particles"],
            Choice(&EnumChoice::new(
                "Pane open animation",
                Choices::Fixed(PaneAnimationStyle::all),
                config_field!(animations.pane_open_style),
                PaneAnimationStyle::label,
                ChoiceSave::With(save_pane_animation_styles),
            )),
        ),
        row(
            CyclePaneCloseAnimation,
            G::Animations,
            "Pane close",
            &["despawn", "scale", "slide", "portal", "scan", "particles"],
            Choice(&EnumChoice::new(
                "Pane close animation",
                Choices::Fixed(PaneAnimationStyle::all),
                config_field!(animations.pane_close_style),
                PaneAnimationStyle::label,
                ChoiceSave::With(save_pane_animation_styles),
            )),
        ),
        // The cursor trail, which also answers to the animation switch.
        row(
            CycleCursorTrailAnimation,
            G::CursorTrail,
            "Mode",
            &["smear", "trail", "animation", "focus", "jump"],
            Choice(&EnumChoice::new(
                "Cursor trail",
                Choices::Fixed(CursorTrailMode::all),
                config_field!(animations.cursor_trail.mode),
                CursorTrailMode::label,
                ChoiceSave::Key(
                    ConfigKey::new("animations.cursor_trail", "mode"),
                    CursorTrailMode::id,
                ),
            )),
        ),
        row(
            CycleCursorTrailStyle,
            G::CursorTrail,
            "Style",
            &["smear", "trail", "tint", "sparks", "particles"],
            Choice(&EnumChoice::new(
                "Cursor trail style",
                Choices::Fixed(CursorTrailStyle::all),
                config_field!(animations.cursor_trail.style),
                CursorTrailStyle::label,
                ChoiceSave::Key(
                    ConfigKey::new("animations.cursor_trail", "style"),
                    CursorTrailStyle::id,
                ),
            )),
        ),
        // Input: the pointer, the keyboard, and the text cursor.
        row(
            CycleMousePointer,
            G::Input,
            "Mouse pointer",
            &["cursor", "hover", "hand", "resize", "OSC 22", "pane apps"],
            Choice(&EnumChoice::new(
                "Mouse pointer",
                Choices::Fixed(MousePointer::all),
                config_field!(cursor.pointer),
                MousePointer::label,
                ChoiceSave::Key(ConfigKey::new("cursor", "pointer"), MousePointer::id),
            )),
        ),
        row(
            CycleWhichKey,
            G::Input,
            "Which-key",
            &["prefix hints", "key hints", "chord panel"],
            Choice(
                &EnumChoice::new(
                    "Which-key",
                    Choices::Fixed(WhichKey::all),
                    config_field!(input.which_key),
                    WhichKey::label,
                    ChoiceSave::Key(ConfigKey::new("input", "which_key"), WhichKey::id),
                )
                .with_effect(SettingEffect::WhichKeyDelay),
            ),
        ),
        row(
            ToggleFocusOnHover,
            G::Input,
            "Focus on hover",
            &["mouse"],
            ActionToggle {
                value: |config| config.pane.focus_on_hover,
                action: Action::ToggleFocusOnHover,
            },
        ),
        row(
            ToggleDropPreview,
            G::Input,
            "Drop preview",
            &["mouse", "drag", "move", "placeholder", "guide"],
            toggle(config_field!(pane.drop_preview), "pane", "drop_preview"),
        ),
        row(
            EditScrollMultiplier,
            G::Input,
            "Scroll multiplier",
            &["mouse", "wheel", "scrollback", "scroll speed"],
            Custom,
        ),
        row(
            CycleCursorBlink,
            G::Input,
            "Cursor blink",
            &["caret", "steady", "static", "blinking", "inherit"],
            Choice(&EnumChoice::new(
                "Cursor blink",
                Choices::Fixed(CursorBlink::all),
                config_field!(cursor.blink),
                CursorBlink::label,
                ChoiceSave::Key(ConfigKey::new("cursor", "blink"), CursorBlink::id),
            )),
        ),
        // Clipboard
        row(
            CycleCopyOnSelect,
            G::Clipboard,
            "Copy on selection",
            &["primary selection", "mouse"],
            Choice(
                &EnumChoice::new(
                    "Copy on selection",
                    Choices::Fixed(CopyOnSelect::all),
                    config_field!(clipboard.copy_on_select),
                    CopyOnSelect::label,
                    ChoiceSave::Key(
                        ConfigKey::new("clipboard", "copy_on_select"),
                        CopyOnSelect::id,
                    ),
                )
                .with_effect(SettingEffect::Clipboard),
            ),
        ),
        row(
            ToggleCopyToast,
            G::Clipboard,
            "Show copy toast",
            &["mouse", "selection", "confirmation", "notification"],
            toggle(
                config_field!(clipboard.copy_toast),
                "clipboard",
                "copy_toast",
            ),
        ),
        row(
            CycleMiddleClickPaste,
            G::Clipboard,
            "Middle-click paste",
            &["primary selection", "mouse"],
            Choice(
                &EnumChoice::new(
                    "Middle-click paste",
                    Choices::Fixed(MiddleClickPaste::all),
                    config_field!(clipboard.middle_click_paste),
                    MiddleClickPaste::label,
                    ChoiceSave::Key(
                        ConfigKey::new("clipboard", "middle_click_paste"),
                        MiddleClickPaste::id,
                    ),
                )
                .with_effect(SettingEffect::Clipboard),
            ),
        ),
        row(
            CycleRightClickClipboard,
            G::Clipboard,
            "Right-click action",
            &["copy", "paste", "mouse"],
            Choice(
                &EnumChoice::new(
                    "Right-click action",
                    Choices::Fixed(RightClickClipboardAction::all),
                    config_field!(clipboard.right_click),
                    RightClickClipboardAction::label,
                    ChoiceSave::Key(
                        ConfigKey::new("clipboard", "right_click"),
                        RightClickClipboardAction::id,
                    ),
                )
                .with_effect(SettingEffect::Clipboard),
            ),
        ),
        row(
            CycleCopyFeedback,
            G::Clipboard,
            "Copy feedback",
            &["highlight", "flash", "fade", "scan", "pulse", "blink"],
            Choice(
                &EnumChoice::new(
                    "Copy feedback",
                    Choices::Fixed(CopyFeedback::all),
                    config_field!(clipboard.copy_feedback),
                    CopyFeedback::label,
                    ChoiceSave::Key(
                        ConfigKey::new("clipboard", "copy_feedback"),
                        CopyFeedback::id,
                    ),
                )
                .with_effect(SettingEffect::Clipboard),
            ),
        ),
        row(
            ToggleCopyFeedbackOnSelect,
            G::Clipboard,
            "Highlight copy on selection",
            &["copy feedback", "mouse", "flash"],
            SettingControl::Toggle {
                field: config_field!(clipboard.copy_feedback_on_select),
                key: ConfigKey::new("clipboard", "copy_feedback_on_select"),
                effect: Some(SettingEffect::Clipboard),
            },
        ),
        row(
            ToggleClearSelectionAfterCopy,
            G::Clipboard,
            "Clear selection after copy",
            &["highlight", "deselect", "unselect"],
            SettingControl::Toggle {
                field: config_field!(clipboard.clear_selection_after_copy),
                key: ConfigKey::new("clipboard", "clear_selection_after_copy"),
                effect: Some(SettingEffect::Clipboard),
            },
        ),
        row(
            ToggleOsc52,
            G::Clipboard,
            "OSC 52",
            &["osc52", "ssh", "remote"],
            SettingControl::Toggle {
                field: config_field!(clipboard.enable_osc52),
                key: ConfigKey::new("clipboard", "enable_osc52"),
                effect: Some(SettingEffect::Clipboard),
            },
        ),
        row(
            ToggleDragAndDrop,
            G::Clipboard,
            "Drag and drop",
            &["drop", "files", "kitty"],
            toggle(
                config_field!(clipboard.drag_and_drop),
                "clipboard",
                "drag_and_drop",
            ),
        ),
        // Alerts
        row(
            ToggleBellUrgency,
            G::Alerts,
            "Bell urgency",
            &["urgent", "terminal"],
            toggle(config_field!(notifications.bell), "notifications", "bell"),
        ),
        // Highlights
        row(
            CycleAlertBorder,
            G::Highlights,
            "Pane effect",
            &["attention", "pulse", "agent"],
            Choice(
                &EnumChoice::new(
                    "Pane alert effect",
                    Choices::Fixed(AlertMode::all),
                    config_field!(pane.alert_border),
                    AlertMode::label,
                    ChoiceSave::Key(ConfigKey::new("pane", "alert_border"), AlertMode::id),
                )
                .with_status(pane_alert_status),
            ),
        ),
        row(
            CycleAlertPaint,
            G::Highlights,
            "Pane paint",
            &["tint", "content", "attention", "breathe"],
            Choice(&EnumChoice::new(
                "Pane alert paint",
                Choices::Fixed(PaneAlertPaint::all),
                config_field!(pane.alert_paint),
                PaneAlertPaint::label,
                ChoiceSave::Key(ConfigKey::new("pane", "alert_paint"), PaneAlertPaint::id),
            )),
        ),
        row(
            CycleWorkbarAlert,
            G::Highlights,
            "Workspace tab",
            &["attention", "pulse", "marker"],
            Choice(
                &EnumChoice::new(
                    "Workspace tab effect",
                    Choices::Fixed(AlertMode::all),
                    config_field!(workbar.alert.mode),
                    AlertMode::label,
                    ChoiceSave::Key(ConfigKey::new("workbar.alert", "mode"), AlertMode::id),
                )
                .with_status(workbar_alert_status),
            ),
        ),
        row(
            CycleWorkbarAlertPaint,
            G::Highlights,
            "Workspace tab paint",
            &["fill", "color", "colour"],
            Cycle(&EnumChoice::new(
                "Workspace tab paint",
                Choices::Fixed(AlertPaint::all),
                config_field!(workbar.alert.paint),
                AlertPaint::label,
                ChoiceSave::Key(ConfigKey::new("workbar.alert", "paint"), AlertPaint::id),
            )),
        ),
        // Workspace tab markers. Working and Idle are status, not alerts, but they share the
        // marker surface and its `workbar.alert` keys.
        row(
            ToggleMarkBell,
            G::WorkspaceMarkers,
            "Bell",
            &["marker"],
            toggle(config_field!(workbar.alert.bell), "workbar.alert", "bell"),
        ),
        row(
            ToggleMarkBlocked,
            G::WorkspaceMarkers,
            "Blocked",
            &["marker", "waiting"],
            toggle(
                config_field!(workbar.alert.blocked),
                "workbar.alert",
                "blocked",
            ),
        ),
        row(
            ToggleMarkFinished,
            G::WorkspaceMarkers,
            "Finished",
            &["marker", "done", "completed"],
            toggle(
                config_field!(workbar.alert.finished),
                "workbar.alert",
                "finished",
            ),
        ),
        row(
            ToggleMarkError,
            G::WorkspaceMarkers,
            "Failed",
            &["marker", "error", "failure"],
            toggle(config_field!(workbar.alert.error), "workbar.alert", "error"),
        ),
        row(
            ToggleMarkWorking,
            G::WorkspaceMarkers,
            "Working",
            &["marker", "busy", "running"],
            toggle(
                config_field!(workbar.alert.working),
                "workbar.alert",
                "working",
            ),
        ),
        row(
            ToggleMarkIdle,
            G::WorkspaceMarkers,
            "Idle",
            &["marker", "quiet"],
            toggle(config_field!(workbar.alert.idle), "workbar.alert", "idle"),
        ),
        // Desktop notifications
        row(
            ToggleDesktopEnabled,
            G::DesktopNotifications,
            "Show notifications",
            &["system", "notify-send", "popups"],
            toggle(
                config_field!(notifications.enabled),
                "notifications",
                "enabled",
            ),
        ),
        row(
            ToggleDesktopBlocked,
            G::DesktopNotifications,
            "Blocked",
            &["waiting", "agent prompt"],
            toggle(
                config_field!(notifications.pane_blocked),
                "notifications",
                "pane_blocked",
            ),
        ),
        row(
            ToggleDesktopDone,
            G::DesktopNotifications,
            "Finished",
            &["done"],
            toggle(
                config_field!(notifications.pane_done),
                "notifications",
                "pane_done",
            ),
        ),
        row(
            ToggleDesktopError,
            G::DesktopNotifications,
            "Failed",
            &["error", "failure"],
            toggle(
                config_field!(notifications.pane_error),
                "notifications",
                "pane_error",
            ),
        ),
        row(
            ToggleDesktopExit,
            G::DesktopNotifications,
            "Exit",
            &["quit"],
            toggle(
                config_field!(notifications.pane_exit),
                "notifications",
                "pane_exit",
            ),
        ),
        row(
            ToggleDesktopExitError,
            G::DesktopNotifications,
            "Exit with error",
            &["failure", "non-zero", "crash"],
            toggle(
                config_field!(notifications.pane_exit_error),
                "notifications",
                "pane_exit_error",
            ),
        ),
        // Sounds
        row(
            ToggleSoundEnabled,
            G::Sounds,
            "Play sounds",
            &["audio", "mute"],
            toggle(config_field!(sounds.enabled), "sounds", "enabled"),
        ),
        row(
            ToggleSoundBell,
            G::Sounds,
            "Bell",
            &["beep"],
            toggle(config_field!(sounds.bell), "sounds", "bell"),
        ),
        row(
            ToggleSoundBlocked,
            G::Sounds,
            "Blocked",
            &["waiting"],
            toggle(config_field!(sounds.blocked), "sounds", "blocked"),
        ),
        row(
            ToggleSoundDone,
            G::Sounds,
            "Finished",
            &["done"],
            toggle(config_field!(sounds.done), "sounds", "done"),
        ),
        row(
            ToggleSoundError,
            G::Sounds,
            "Failed",
            &["error", "failure", "exit with error", "non-zero", "crash"],
            toggle(config_field!(sounds.error), "sounds", "error"),
        ),
        // Session startup, attach behavior, and server policies.
        row(
            CycleStartupMode,
            G::Sessions,
            "Startup mode",
            &["launch", "picker", "ephemeral", "last session"],
            Choice(&EnumChoice::new(
                "Startup mode",
                Choices::ForConfig(startup_choices),
                config_field!(session.startup),
                SessionStartup::label,
                ChoiceSave::Key(ConfigKey::new("session", "startup"), SessionStartup::id),
            )),
        ),
        row(
            CycleSessionPickerOpenOn,
            G::Sessions,
            "Open Sessions on",
            &["picker", "current host", "all sessions"],
            Choice(&EnumChoice::new(
                "Open Sessions on",
                Choices::Fixed(SessionPickerOpenOn::all),
                config_field!(session.picker_open_on),
                SessionPickerOpenOn::label,
                ChoiceSave::Key(
                    ConfigKey::new("session", "picker_open_on"),
                    SessionPickerOpenOn::id,
                ),
            )),
        ),
        row(
            CycleSessionOnAttach,
            G::Sessions,
            "On shared attach",
            &["follow", "take", "control", "attach"],
            Choice(&EnumChoice::new(
                "On shared attach",
                Choices::Fixed(SessionOnAttach::all),
                config_field!(session.on_attach),
                SessionOnAttach::label,
                ChoiceSave::Key(
                    ConfigKey::new("session", "on_attach"),
                    SessionOnAttach::as_str,
                ),
            )),
        ),
        row(
            ToggleKeepAwakeWhileAgentsWork,
            G::Sessions,
            "Keep awake while agents work",
            &["sleep", "power", "inhibit"],
            SettingControl::Toggle {
                field: config_field!(session.keep_awake_while_agents_work),
                key: ConfigKey::new("session", "keep_awake_while_agents_work"),
                effect: Some(SettingEffect::SleepPolicy),
            },
        ),
        row(
            ToggleSessionAutosave,
            G::Sessions,
            "Layout autosave",
            &["restore"],
            toggle(config_field!(session.autosave), "session", "autosave"),
        ),
        row(
            ToggleSessionResurrect,
            G::Sessions,
            "Resurrect named sessions",
            &["restore", "restart"],
            toggle(config_field!(session.resurrect), "session", "resurrect"),
        ),
        row(
            CycleResurrectForeground,
            G::Sessions,
            "Commands after restart",
            &["rerun", "foreground", "restore", "resurrect"],
            Choice(&EnumChoice::new(
                "Commands after restart",
                Choices::Fixed(RestoreMode::all),
                config_field!(session.resurrect_foreground),
                RestoreMode::label,
                ChoiceSave::Key(
                    ConfigKey::new("session", "resurrect_foreground"),
                    RestoreMode::as_str,
                ),
            )),
        ),
        row(
            CycleResurrectAgents,
            G::Sessions,
            "Agents after restart",
            &["resume", "reopen", "conversation", "restore", "resurrect"],
            Choice(&EnumChoice::new(
                "Agents after restart",
                Choices::Fixed(RestoreMode::all),
                config_field!(session.resurrect_agents),
                RestoreMode::agent_label,
                ChoiceSave::Key(
                    ConfigKey::new("session", "resurrect_agents"),
                    RestoreMode::as_str,
                ),
            )),
        ),
        row(
            CycleResurrectPrograms,
            G::Sessions,
            "Programs after restart",
            &["resume", "osc 7577", "program", "restore", "resurrect"],
            Choice(&EnumChoice::new(
                "Programs after restart",
                Choices::Fixed(RestoreMode::all),
                config_field!(session.resurrect_programs),
                RestoreMode::label,
                ChoiceSave::Key(
                    ConfigKey::new("session", "resurrect_programs"),
                    RestoreMode::as_str,
                ),
            )),
        ),
        // Workspaces
        row(
            CycleDefaultLayout,
            G::Workspaces,
            "Default layout",
            &[
                "new workspace",
                "tiling",
                "dwindle",
                "master",
                "grid",
                "monocle",
                "spatial",
            ],
            Choice(&EnumChoice::new(
                "Default layout",
                Choices::Fixed(LayoutKind::all),
                config_field!(layout.default),
                LayoutKind::title,
                ChoiceSave::With(save_default_layout),
            )),
        ),
        row(
            ToggleHoldOnExit,
            G::Workspaces,
            "Keep exited shells",
            &["hold on exit", "exited", "dead pane", "close"],
            toggle(config_field!(pane.hold_on_exit), "pane", "hold_on_exit"),
        ),
        // Confirmations: whether rozi asks before a destructive action.
        row(
            ToggleConfirmClosePane,
            G::Confirmations,
            "Close running pane",
            &["ask", "prompt", "kill pane"],
            toggle(config_field!(confirm.close_pane), "confirm", "close_pane"),
        ),
        row(
            ToggleConfirmKillWorkspace,
            G::Confirmations,
            "Kill workspace",
            &["ask", "prompt"],
            toggle(
                config_field!(confirm.kill_workspace),
                "confirm",
                "kill_workspace",
            ),
        ),
        row(
            ToggleConfirmKillSession,
            G::Confirmations,
            "Kill session",
            &["ask", "prompt"],
            toggle(
                config_field!(confirm.kill_session),
                "confirm",
                "kill_session",
            ),
        ),
        row(
            ToggleConfirmQuitEphemeral,
            G::Confirmations,
            "Close temporary session",
            &["ask", "prompt", "ephemeral", "leave"],
            toggle(
                config_field!(confirm.quit_ephemeral),
                "confirm",
                "quit_ephemeral",
            ),
        ),
        row(
            ToggleConfirmNewTemporarySession,
            G::Confirmations,
            "Replace temporary session",
            &["ask", "prompt", "ephemeral", "new"],
            toggle(
                config_field!(confirm.new_temporary_session),
                "confirm",
                "new_temporary_session",
            ),
        ),
        row(
            ToggleConfirmLoadProfile,
            G::Confirmations,
            "Load profile",
            &["ask", "prompt", "replace"],
            toggle(
                config_field!(confirm.load_profile),
                "confirm",
                "load_profile",
            ),
        ),
        // Updates
        row(
            ToggleUpdateCheck,
            G::Updates,
            "Check for updates",
            &["release", "new version", "upgrade", "network"],
            SettingControl::Toggle {
                field: config_field!(updates.check),
                key: ConfigKey::new("updates", "check"),
                effect: Some(SettingEffect::UpdateCheck),
            },
        ),
        row(
            ToggleReleaseNotes,
            G::Updates,
            "Release notes",
            &["what's new", "changelog", "after update"],
            toggle(
                config_field!(updates.release_notes),
                "updates",
                "release_notes",
            ),
        ),
        row(
            DesktopFamily,
            G::DesktopFont,
            "Font family",
            &["typeface", "fallback", "monospace"],
            SettingControl::Desktop(DesktopSetting::Family),
        ),
        row(
            DesktopSize,
            G::DesktopFont,
            "Font size",
            &["points", "text size"],
            SettingControl::Desktop(DesktopSetting::Size),
        ),
        row(
            DesktopLigatures,
            G::DesktopFont,
            "Font ligatures",
            &["shaping", "glyph combinations"],
            SettingControl::Desktop(DesktopSetting::Ligatures),
        ),
        row(
            DesktopBackgroundOpacity,
            G::DesktopWindow,
            "Background opacity",
            &["transparency", "alpha", "translucent", "window"],
            SettingControl::Desktop(DesktopSetting::BackgroundOpacity),
        ),
        row(
            DesktopEffects,
            G::DesktopWindow,
            "Effects",
            &[
                "rounded corners",
                "shadow",
                "translucent",
                "smooth",
                "plain terminal look",
            ],
            SettingControl::Desktop(DesktopSetting::Effects),
        ),
        row(
            DesktopRoundedTiles,
            G::DesktopWindow,
            "Rounded tiles",
            &["rounded corners", "shadow", "tiled", "windows"],
            SettingControl::Desktop(DesktopSetting::RoundedTiles),
        ),
        row(
            ToggleDetachedTitlebar,
            G::DesktopWindow,
            "Detached bar",
            &["titlebar", "floating", "gap", "spacing", "separate"],
            toggle(
                config_field!(pane.detached_titlebar),
                "pane",
                "detached_titlebar",
            ),
        ),
        row(
            DesktopSecondInstance,
            G::DesktopWindow,
            "Second instance",
            &["launch", "new window"],
            SettingControl::Desktop(DesktopSetting::SecondInstance),
        ),
        row(
            DesktopFloatingActiveOpacity,
            G::DesktopFloating,
            "Focused floating opacity",
            &["transparency", "translucent", "active", "float"],
            SettingControl::Desktop(DesktopSetting::FloatingActiveOpacity),
        ),
        row(
            DesktopFloatingInactiveOpacity,
            G::DesktopFloating,
            "Unfocused floating opacity",
            &["transparency", "translucent", "inactive", "drag", "float"],
            SettingControl::Desktop(DesktopSetting::FloatingInactiveOpacity),
        ),
        row(
            DesktopTitlebar,
            G::DesktopMacos,
            "macOS title bar",
            &["window chrome", "caption"],
            SettingControl::Desktop(DesktopSetting::Titlebar),
        ),
        row(
            DesktopOptionAsAlt,
            G::DesktopMacos,
            "macOS Option as Alt",
            &["modifier key", "compose"],
            SettingControl::Desktop(DesktopSetting::OptionAsAlt),
        ),
    ]
};

/// A previewed end-cap style choice.
const fn cap_choice(
    title: &'static str,
    choices: Choices<CapStyle>,
    field: ConfigField<CapStyle>,
    key: ConfigKey,
) -> EnumChoice<CapStyle> {
    EnumChoice::new(
        title,
        choices,
        field,
        cap_style_label,
        ChoiceSave::Key(key, named_cap_style_id),
    )
    .previewed()
}

/// A previewed `[pane]` border style choice.
const fn border_choice(
    title: &'static str,
    field: ConfigField<PaneBorderStyle>,
    key: &'static str,
) -> EnumChoice<PaneBorderStyle> {
    EnumChoice::new(
        title,
        Choices::Fixed(PaneBorderStyle::all),
        field,
        PaneBorderStyle::label,
        ChoiceSave::Key(ConfigKey::new("pane", key), PaneBorderStyle::id),
    )
    .previewed()
}

impl SettingsAction {
    /// This row's entry in [`SETTINGS`].
    pub fn spec(self) -> &'static SettingSpec {
        SETTINGS
            .iter()
            .find(|spec| spec.action == self)
            .expect("every Settings action has a row in SETTINGS")
    }

    /// Every setting, in the order Settings lists them.
    pub fn all() -> impl Iterator<Item = Self> {
        SETTINGS.iter().map(|spec| spec.action)
    }

    /// The choice behind a list-valued row, for rows the table describes.
    pub fn choice(self) -> Option<&'static dyn ChoiceSetting> {
        match self.spec().control {
            SettingControl::Choice(choice) | SettingControl::Cycle(choice) => Some(choice),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_action_has_exactly_one_row() {
        for action in SettingsAction::ALL {
            assert_eq!(
                SETTINGS
                    .iter()
                    .filter(|spec| spec.action == *action)
                    .count(),
                1,
                "{action:?} must have exactly one row in SETTINGS"
            );
        }
    }

    #[test]
    fn a_groups_rows_are_consecutive() {
        let mut seen = Vec::new();
        for spec in SETTINGS {
            if seen.last() != Some(&spec.group) {
                assert!(
                    !seen.contains(&spec.group),
                    "{:?} is split by another group",
                    spec.group
                );
                seen.push(spec.group);
            }
        }
    }

    /// The group name is always searchable, so a row with no aliases of its own is reachable by
    /// its group alone.
    #[test]
    fn every_row_has_search_aliases_of_its_own() {
        for spec in SETTINGS {
            assert!(
                !spec.aliases.is_empty(),
                "{:?} is searchable only by its group name; give it aliases of its own",
                spec.action
            );
        }
    }

    /// A choice row's value text is the label of the option its picker opens on.
    #[test]
    fn a_choice_rows_status_names_its_current_option() {
        let config = Config::default();
        for spec in SETTINGS {
            let SettingControl::Choice(choice) = spec.control else {
                continue;
            };
            if matches!(
                spec.action,
                SettingsAction::CycleAlertBorder | SettingsAction::CycleWorkbarAlert
            ) {
                continue;
            }
            let ring = choice.ring(&config);
            assert_eq!(
                ring.options.get(ring.index),
                Some(&choice.status(&config)),
                "{:?}",
                spec.action
            );
        }
    }

    /// Applying each option and reading the ring back lands on that option, so the field a row
    /// writes is the field it reads.
    #[test]
    fn a_choice_reads_back_every_option_it_writes() {
        for spec in SETTINGS {
            let Some(choice) = spec.action.choice() else {
                continue;
            };
            let mut config = Config::default();
            let count = choice.ring(&config).options.len();
            assert!(count > 1, "{:?} has nothing to choose", spec.action);
            for index in 0..count {
                assert!(choice.apply(&mut config, index), "{:?}", spec.action);
                assert_eq!(choice.ring(&config).index, index, "{:?}", spec.action);
            }
            assert!(!choice.apply(&mut config, count), "{:?}", spec.action);
        }
    }

    #[test]
    fn a_toggle_reads_back_the_value_it_writes() {
        for spec in SETTINGS {
            let SettingControl::Toggle { field, .. } = &spec.control else {
                continue;
            };
            let mut config = Config::default();
            let before = (field.get)(&config);
            let slot = (field.slot)(&mut config);
            *slot = !*slot;
            assert_eq!((field.get)(&config), !before, "{:?}", spec.action);
        }
    }

    fn reset_saved_config() {
        let path = crate::config::config_path();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "").unwrap();
    }

    #[test]
    fn toggles_round_trip_through_their_config_keys() {
        let _guard = crate::test_support::lock_config_file();
        for spec in SETTINGS {
            let SettingControl::Toggle { field, key, .. } = &spec.control else {
                continue;
            };
            let mut config = Config::default();
            let before = (field.get)(&config);
            for value in [!before, before] {
                reset_saved_config();
                *(field.slot)(&mut config) = value;
                key.save_flag((field.get)(&config)).unwrap();
                let loaded = crate::config::load_config();
                assert!(!loaded.rejected, "{:?}: {:?}", spec.action, loaded.warnings);
                assert_eq!((field.get)(&loaded.config), value, "{:?}", spec.action);
            }
        }
    }

    #[test]
    fn choices_round_trip_through_their_config_keys() {
        let _guard = crate::test_support::lock_config_file();
        for spec in SETTINGS {
            let Some(choice) = spec.action.choice() else {
                continue;
            };
            let mut config = Config::default();
            for index in 0..choice.ring(&config).options.len() {
                reset_saved_config();
                assert!(choice.apply(&mut config, index), "{:?}", spec.action);
                choice.save(&config).unwrap();
                let loaded = crate::config::load_config();
                assert!(!loaded.rejected, "{:?}: {:?}", spec.action, loaded.warnings);
                assert_eq!(
                    choice.ring(&loaded.config).index,
                    index,
                    "{:?}",
                    spec.action
                );
            }
        }
    }
}
