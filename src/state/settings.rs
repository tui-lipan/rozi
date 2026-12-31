use tui_lipan::TextInput;

use crate::config::Config;
use crate::state::AlertMode;

use crate::pane::chrome::{PaneBorderMode, PaneTitlebarMode};

mod catalog;
mod desktop;
pub use desktop::DesktopSetting;
pub(crate) use desktop::{family_choice_value, family_choices};

pub use catalog::*;

/// Browsing category. Search always spans every category.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SettingsTab {
    #[default]
    Appearance,
    Bars,
    Motion,
    Input,
    Alerts,
    Sessions,
    Desktop,
    All,
}

impl SettingsTab {
    pub const ALL: [Self; 8] = [
        Self::Appearance,
        Self::Desktop,
        Self::Bars,
        Self::Motion,
        Self::Input,
        Self::Alerts,
        Self::Sessions,
        Self::All,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Appearance => "Appearance",
            Self::Bars => "Bars",
            Self::Motion => "Motion",
            Self::Input => "Input",
            Self::Alerts => "Alerts",
            Self::Sessions => "Sessions",
            Self::Desktop => "Desktop",
            Self::All => "All",
        }
    }

    pub fn index(self) -> usize {
        Self::ALL
            .iter()
            .position(|tab| *tab == self)
            .unwrap_or_default()
    }

    pub fn visible(frontend: crate::config::InputFrontend) -> Vec<Self> {
        Self::ALL
            .into_iter()
            .filter(|tab| {
                *tab != Self::Desktop || frontend != crate::config::InputFrontend::Terminal
            })
            .collect()
    }

    pub fn stepped(self, reverse: bool, frontend: crate::config::InputFrontend) -> Self {
        let tabs = Self::visible(frontend);
        let index = tabs.iter().position(|tab| *tab == self).unwrap_or_default();
        let step = if reverse { tabs.len() - 1 } else { 1 };
        tabs[(index + step) % tabs.len()]
    }
}

#[derive(Default)]
pub struct SettingsNavigation {
    pub tab: SettingsTab,
    pub query: TextInput,
    pub browse_selected: Option<SettingsAction>,
    tab_selected: [Option<SettingsAction>; SettingsTab::ALL.len()],
}

impl SettingsNavigation {
    pub fn with_tab(tab: SettingsTab) -> Self {
        Self {
            tab,
            ..Default::default()
        }
    }

    pub fn remembered(&self, tab: SettingsTab) -> Option<SettingsAction> {
        self.tab_selected[tab.index()]
    }

    pub fn remember(&mut self, tab: SettingsTab, selected: Option<SettingsAction>) {
        self.tab_selected[tab.index()] = selected;
    }
}

pub fn assign_settings_selection(state: &mut super::State, selected: Option<SettingsAction>) {
    state.settings_selected = selected;
    let navigation = &mut state.settings_navigation;
    if navigation.query.text().is_empty() {
        let tab = navigation.tab;
        navigation.remember(tab, selected);
    }
}

// Keep the test oracle independent of SETTINGS while making new variants automatic.
macro_rules! settings_actions {
    ($($action:ident),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum SettingsAction {
            $($action),+
        }

        impl SettingsAction {
            #[cfg(test)]
            const ALL: &'static [Self] = &[$(Self::$action),+];
        }
    };
}

settings_actions! {
    Theme,
    ThemeDark,
    ThemeLight,
    EditPadding,
    ToggleAnimations,
    ToggleWorkspaceAnimation,
    CycleSessionAnimation,
    CyclePickerAnimation,
    CycleToastAnimation,
    ToggleAgentHandoffAnimation,
    ToggleMinimizeAnimation,
    CycleCursorTrailAnimation,
    CycleCursorTrailStyle,
    ToggleNerdIcons,
    CycleWhichKey,
    CycleCursorBlink,
    CyclePredictiveEcho,
    CycleMousePointer,
    CycleCopyOnSelect,
    ToggleCopyToast,
    CycleMiddleClickPaste,
    CycleRightClickClipboard,
    CycleCopyFeedback,
    ToggleCopyFeedbackOnSelect,
    ToggleClearSelectionAfterCopy,
    ToggleOsc52,
    ToggleFocusOnHover,
    ToggleDropPreview,
    EditScrollMultiplier,
    ToggleBackgroundFollowsTerminal,
    EditUnfocusedDim,
    ChooseTitlebar,
    ToggleDetachedTitlebar,
    CycleTitleStyle,
    ChooseWorkbar,
    ToggleWorkbarGap,
    ToggleWorkbarBackground,
    CycleWorkbarStyle,
    CycleWorkbarBadgeStyle,
    CycleWorkbarTabStyle,
    ToggleWorkbarPowerline,
    ToggleHighlightFocusedBackground,
    ToggleHighlightFocusedBorder,
    ToggleHighlightFocusedTitlebar,
    ToggleAgentNames,
    CycleBorderMode,
    CycleBorderStyle,
    CycleFloatBorderStyle,
    CycleScratchBorderStyle,
    CycleFullscreenBorderStyle,
    CyclePickerBorderStyle,
    TogglePickerTabBackground,
    CyclePickerTabStyle,
    CyclePickerSelectionStyle,
    CyclePaneOpenAnimation,
    CyclePaneCloseAnimation,
    ToggleSidebarBackgroundFollowsCanvas,
    ToggleSidebarStartup,
    SidebarTabs,
    SidebarLayoutPreset,
    ToggleSidebarGap,
    ToggleSidebarBackground,
    CycleSidebarTabStyle,
    ToggleBellUrgency,
    CycleAlertBorder,
    CycleAlertPaint,
    CycleWorkbarAlert,
    CycleWorkbarAlertPaint,
    ToggleMarkBell,
    ToggleMarkBlocked,
    ToggleMarkError,
    ToggleMarkFinished,
    ToggleMarkWorking,
    ToggleMarkIdle,
    ToggleDesktopEnabled,
    ToggleDesktopBlocked,
    ToggleDesktopDone,
    ToggleDesktopError,
    ToggleDesktopExit,
    ToggleDesktopExitError,
    ToggleSoundEnabled,
    ToggleSoundBell,
    ToggleSoundBlocked,
    ToggleSoundDone,
    ToggleSoundError,
    CycleStartupMode,
    CycleSessionPickerOpenOn,
    ToggleSessionAutosave,
    ToggleKeepAwakeWhileAgentsWork,
    ToggleSessionResurrect,
    CycleResurrectForeground,
    CycleResurrectAgents,
    CycleResurrectPrograms,
    CycleSessionOnAttach,
    CycleDefaultLayout,
    ToggleHoldOnExit,
    ToggleDragAndDrop,
    ToggleConfirmClosePane,
    ToggleConfirmKillWorkspace,
    ToggleConfirmKillSession,
    ToggleConfirmQuitEphemeral,
    ToggleConfirmNewTemporarySession,
    ToggleConfirmLoadProfile,
    ToggleUpdateCheck,
    ToggleReleaseNotes,
    DesktopFamily,
    DesktopSize,
    DesktopLigatures,
    DesktopBackgroundOpacity,
    DesktopTitlebar,
    DesktopOptionAsAlt,
    DesktopSecondInstance,
    DesktopEffects,
    DesktopPaneEffects,
    ToggleRoundedWorkbar,
    DesktopFloatingActiveOpacity,
    DesktopFloatingInactiveOpacity,
}

impl SettingsAction {
    /// Multi-value rows. Enter opens a compact picker; Shift+Enter cycles the live value.
    pub fn choice_ring(self, config: &Config) -> Option<SettingsChoiceRing> {
        if let SettingControl::Desktop(setting) = self.spec().control {
            if !setting.available_on(config.input.frontend) {
                return None;
            }
            return setting.choice(self.spec().label, config);
        }
        if let Some(choice) = self.choice() {
            return Some(choice.ring(config));
        }
        match self {
            Self::ChooseTitlebar => Some(titlebar_choice_ring(&config.pane)),
            Self::ChooseWorkbar => Some(workbar_choice_ring(&config.pane)),
            Self::SidebarLayoutPreset => Some(SettingsChoiceRing {
                title: "Layout preset",
                options: std::iter::once("Default layout".to_string())
                    .chain(
                        config
                            .sidebar
                            .presets
                            .iter()
                            .map(|preset| preset.label.clone()),
                    )
                    .collect(),
                index: 0,
            }),
            _ => None,
        }
    }

    /// Whether the Settings label should wear `…`. That mark is for rows whose compact picker
    /// lists more than two options, so Enter is visible on the row; two-option toggles stay
    /// unmarked.
    pub fn shows_choice_ellipsis(self, config: &Config) -> bool {
        matches!(
            self,
            Self::SidebarTabs | Self::SidebarLayoutPreset | Self::DesktopFamily
        ) || self
            .choice_ring(config)
            .is_some_and(|ring| ring.options.len() > 2)
    }

    /// Preview only static appearance choices; behavior and event-driven effects need confirmation.
    pub fn previews_choice(self) -> bool {
        matches!(
            self,
            Self::ChooseTitlebar
                | Self::ChooseWorkbar
                | Self::DesktopFamily
                | Self::DesktopPaneEffects
                | Self::DesktopLigatures
        ) || self.choice().is_some_and(|choice| choice.previews())
    }

    /// Write `index` into live config without persisting.
    pub fn apply_choice(self, config: &mut Config, index: usize) -> bool {
        if let SettingControl::Desktop(setting) = self.spec().control {
            return setting.apply_choice(config, index);
        }
        if let Some(choice) = self.choice() {
            return choice.apply(config, index);
        }
        match self {
            Self::ChooseTitlebar => apply_titlebar_choice(config, index),
            Self::ChooseWorkbar => apply_workbar_choice(config, index),
            Self::SidebarLayoutPreset => index <= config.sidebar.presets.len(),
            _ => false,
        }
    }

    pub fn associated_action(self) -> Option<crate::input::Action> {
        use crate::input::Action;
        if let super::SettingControl::ActionToggle { action, .. } = self.spec().control {
            return Some(action);
        }
        match self {
            Self::Theme => Some(Action::OpenThemePicker),
            Self::ChooseTitlebar => Some(Action::CycleTitlebar),
            Self::CycleTitleStyle => Some(Action::CycleTitleStyle),
            Self::ChooseWorkbar => Some(Action::ToggleWorkbar),
            Self::CycleWorkbarStyle => Some(Action::CycleWorkbarStyle),
            Self::CycleWorkbarBadgeStyle => Some(Action::CycleWorkbarBadgeStyle),
            Self::CycleWorkbarTabStyle => Some(Action::CycleWorkbarTabStyle),
            Self::CycleBorderMode => Some(Action::CycleBorderMode),
            Self::CycleBorderStyle => Some(Action::CycleBorderStyle),
            Self::CycleFloatBorderStyle => Some(Action::CycleFloatBorderStyle),
            Self::CycleScratchBorderStyle => Some(Action::CycleScratchBorderStyle),
            Self::CycleFullscreenBorderStyle => Some(Action::CycleFullscreenBorderStyle),
            Self::CyclePickerBorderStyle => Some(Action::CyclePickerBorderStyle),
            Self::CyclePickerTabStyle => Some(Action::CyclePickerTabStyle),
            Self::CyclePickerSelectionStyle => Some(Action::CyclePickerSelectionStyle),
            Self::SidebarTabs => Some(Action::SidebarTabs),
            Self::CycleSidebarTabStyle => Some(Action::CycleSidebarTabStyle),
            Self::CycleAlertBorder => Some(Action::CycleAlertBorder),
            Self::CycleWorkbarAlert => Some(Action::CycleWorkbarAlert),
            Self::CycleWorkbarAlertPaint => Some(Action::CycleWorkbarAlertPaint),
            _ => None,
        }
    }

    pub fn disabled_reason_for_state(
        self,
        state: &super::State,
    ) -> Option<std::borrow::Cow<'static, str>> {
        if let Some(reason) = self
            .associated_action()
            .and_then(|action| crate::commands::action_disabled_reason(action, state))
        {
            return Some(std::borrow::Cow::Owned(reason));
        }
        if self == Self::ToggleKeepAwakeWhileAgentsWork && state.current().remote_target.is_some() {
            Some(std::borrow::Cow::Borrowed("Configure on remote host"))
        } else {
            self.disabled_reason(&state.config)
                .map(std::borrow::Cow::Borrowed)
        }
    }

    pub fn disabled_reason(self, config: &Config) -> Option<&'static str> {
        if !self.spec().visible_in(config.input.frontend) {
            return Some(
                if config.input.frontend == crate::config::InputFrontend::Terminal {
                    "Requires the desktop app"
                } else {
                    "Requires macOS"
                },
            );
        }
        let pane = &config.pane;
        match self {
            Self::DesktopFloatingActiveOpacity
            | Self::DesktopFloatingInactiveOpacity
            | Self::DesktopPaneEffects
            | Self::ToggleRoundedWorkbar
            | Self::ToggleDetachedTitlebar
                if config.desktop_effects == crate::config::DesktopEffects::Plain =>
            {
                Some("Needs full effects")
            }
            Self::DesktopFloatingActiveOpacity
            | Self::DesktopFloatingInactiveOpacity
            | Self::ToggleDetachedTitlebar
                if config.desktop_pane_effects == crate::config::DesktopPaneEffects::Off =>
            {
                Some("Needs pane effects")
            }
            Self::ToggleDetachedTitlebar if pane.border_mode != PaneBorderMode::Separate => {
                Some("Needs separate borders")
            }
            Self::CycleTitleStyle | Self::ToggleDetachedTitlebar if !pane.show_titles => {
                Some("Needs titlebar")
            }
            Self::ToggleDetachedTitlebar if pane.titlebar != PaneTitlebarMode::Bar => {
                Some("Needs Bar layout")
            }
            Self::CycleTitleStyle if !pane.titlebar.fills_strip() => {
                Some("Unsupported in this layout")
            }
            Self::ToggleHighlightFocusedBorder if pane.border_mode == PaneBorderMode::None => {
                Some("Needs pane borders")
            }
            // The content tint needs no frame, so only a border-only paint loses its surface.
            Self::CycleAlertBorder
                if pane.border_mode == PaneBorderMode::None
                    && !pane.alert_paint.paints_content() =>
            {
                Some("Needs pane borders")
            }
            Self::CycleBorderStyle | Self::CycleFullscreenBorderStyle
                if !pane.border_mode.draws_frames() =>
            {
                Some("Unsupported in this mode")
            }
            Self::CycleFloatBorderStyle | Self::CycleScratchBorderStyle
                if !pane.border_mode.draws_frames() && !pane.keep_special_borders =>
            {
                Some("Unsupported in this mode")
            }
            Self::CyclePaneOpenAnimation
            | Self::CyclePaneCloseAnimation
            | Self::ToggleWorkspaceAnimation
            | Self::CycleSessionAnimation
            | Self::CyclePickerAnimation
            | Self::CycleToastAnimation
            | Self::ToggleAgentHandoffAnimation
            | Self::ToggleMinimizeAnimation
            | Self::CycleCursorTrailAnimation
            | Self::CycleCursorTrailStyle
                if !config.animations.enabled =>
            {
                Some("Needs animations")
            }
            Self::CycleCursorTrailStyle
                if config.animations.cursor_trail.mode
                    == crate::layout::anim::CursorTrailMode::Off =>
            {
                Some("Needs cursor trail")
            }
            Self::ToggleWorkbarGap
            | Self::ToggleWorkbarBackground
            | Self::ToggleRoundedWorkbar
            | Self::CycleWorkbarStyle
            | Self::CycleWorkbarBadgeStyle
            | Self::CycleWorkbarTabStyle
            | Self::ToggleWorkbarPowerline
            | Self::CycleWorkbarAlert
            | Self::CycleWorkbarAlertPaint
            | Self::ToggleMarkBell
            | Self::ToggleMarkBlocked
            | Self::ToggleMarkError
            | Self::ToggleMarkFinished
            | Self::ToggleMarkWorking
            | Self::ToggleMarkIdle
                if !pane.show_workbar =>
            {
                Some("Needs workbar")
            }
            Self::ToggleRoundedWorkbar if !pane.workbar_background => Some("Needs bar fill"),
            Self::ToggleRoundedWorkbar
                if config
                    .effective_cap_style(pane.workbar_style)
                    .chars()
                    .is_some() =>
            {
                Some("Needs padded bar")
            }
            // With the tab effect off, no workspace tab is marked or painted at all.
            Self::CycleWorkbarAlertPaint
            | Self::ToggleMarkBell
            | Self::ToggleMarkBlocked
            | Self::ToggleMarkError
            | Self::ToggleMarkFinished
            | Self::ToggleMarkWorking
            | Self::ToggleMarkIdle
                if config.workbar.alert.mode == AlertMode::Off =>
            {
                Some("Needs workspace tab effect")
            }
            Self::CycleAlertPaint if pane.alert_border == AlertMode::Off => {
                Some("Needs pane effect")
            }
            Self::ToggleCopyFeedbackOnSelect
                if config.clipboard.copy_feedback == crate::config::CopyFeedback::Off =>
            {
                Some("Needs copy feedback")
            }
            Self::ToggleDesktopBlocked
            | Self::ToggleDesktopDone
            | Self::ToggleDesktopError
            | Self::ToggleDesktopExit
            | Self::ToggleDesktopExitError
                if !config.notifications.enabled =>
            {
                Some("Needs notifications")
            }
            Self::ToggleSoundBell
            | Self::ToggleSoundBlocked
            | Self::ToggleSoundDone
            | Self::ToggleSoundError
                if !config.sounds.enabled =>
            {
                Some("Needs sound")
            }
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct SettingsChoiceRing {
    pub title: &'static str,
    pub options: Vec<String>,
    pub index: usize,
}

fn titlebar_choice_ring(pane: &crate::config::PaneConfig) -> SettingsChoiceRing {
    let index = if pane.show_titles {
        PaneTitlebarMode::all()
            .iter()
            .position(|mode| *mode == pane.titlebar)
            .map(|index| index + 1)
            .unwrap_or(1)
    } else {
        0
    };
    SettingsChoiceRing {
        title: "Layout",
        options: ["Hidden", "Bar", "Border", "Integrated", "Inset"]
            .into_iter()
            .map(str::to_string)
            .collect(),
        index,
    }
}

fn workbar_choice_ring(pane: &crate::config::PaneConfig) -> SettingsChoiceRing {
    let index = if !pane.show_workbar {
        0
    } else if pane.workbar_at_bottom {
        2
    } else {
        1
    };
    SettingsChoiceRing {
        title: "Position",
        options: ["Hidden", "Top", "Bottom"]
            .into_iter()
            .map(str::to_string)
            .collect(),
        index,
    }
}

fn apply_titlebar_choice(config: &mut Config, index: usize) -> bool {
    match index {
        0 => {
            config.pane.show_titles = false;
            true
        }
        n => {
            let Some(&mode) = PaneTitlebarMode::all().get(n - 1) else {
                return false;
            };
            config.pane.show_titles = true;
            config.pane.titlebar = mode;
            true
        }
    }
}

fn apply_workbar_choice(config: &mut Config, index: usize) -> bool {
    match index {
        0 => {
            config.pane.show_workbar = false;
            true
        }
        1 => {
            config.pane.show_workbar = true;
            config.pane.workbar_at_bottom = false;
            true
        }
        2 => {
            config.pane.show_workbar = true;
            config.pane.workbar_at_bottom = true;
            true
        }
        _ => false,
    }
}

/// Backing config captured when a choice picker opens. Esc restores this exactly.
///
/// A single-field row stores its original index. A composite row stores every key it can change,
/// because Hidden is one visible choice that must not overwrite the remembered layout or position.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettingsChoiceSnapshot {
    Index(usize),
    Titlebar {
        show_titles: bool,
        titlebar: PaneTitlebarMode,
    },
    Workbar {
        show_workbar: bool,
        workbar_at_bottom: bool,
    },
    DesktopFamilies(Vec<String>),
}

impl SettingsChoiceSnapshot {
    fn capture(action: SettingsAction, config: &Config) -> Self {
        match action {
            SettingsAction::ChooseTitlebar => Self::Titlebar {
                show_titles: config.pane.show_titles,
                titlebar: config.pane.titlebar,
            },
            SettingsAction::ChooseWorkbar => Self::Workbar {
                show_workbar: config.pane.show_workbar,
                workbar_at_bottom: config.pane.workbar_at_bottom,
            },
            SettingsAction::DesktopFamily => {
                Self::DesktopFamilies(config.desktop_font.families.clone())
            }
            _ => Self::Index(
                action
                    .choice_ring(config)
                    .map(|ring| ring.index)
                    .unwrap_or(0),
            ),
        }
    }

    fn unchanged(&self, editor_index: usize, config: &Config) -> bool {
        match self {
            Self::Index(original) => editor_index == *original,
            Self::Titlebar {
                show_titles,
                titlebar,
            } => config.pane.show_titles == *show_titles && config.pane.titlebar == *titlebar,
            Self::Workbar {
                show_workbar,
                workbar_at_bottom,
            } => {
                config.pane.show_workbar == *show_workbar
                    && config.pane.workbar_at_bottom == *workbar_at_bottom
            }
            Self::DesktopFamilies(families) => config.desktop_font.families == *families,
        }
    }

    fn restore(self, action: SettingsAction, config: &mut Config) {
        match self {
            Self::Index(index) => {
                action.apply_choice(config, index);
            }
            Self::Titlebar {
                show_titles,
                titlebar,
            } => {
                config.pane.show_titles = show_titles;
                config.pane.titlebar = titlebar;
            }
            Self::Workbar {
                show_workbar,
                workbar_at_bottom,
            } => {
                config.pane.show_workbar = show_workbar;
                config.pane.workbar_at_bottom = workbar_at_bottom;
            }
            Self::DesktopFamilies(families) => {
                config.desktop_font.families = families;
            }
        }
    }
}

/// Pending multi-value choice. Appearance highlights preview; Enter applies and persists.
pub struct SettingsChoiceEditor {
    pub action: SettingsAction,
    pub title: &'static str,
    pub options: Vec<String>,
    pub index: usize,
    pub original_index: usize,
    pub snapshot: SettingsChoiceSnapshot,
}

impl SettingsChoiceEditor {
    pub fn from_ring(action: SettingsAction, ring: SettingsChoiceRing, config: &Config) -> Self {
        Self {
            action,
            title: ring.title,
            options: ring.options,
            index: ring.index,
            original_index: ring.index,
            snapshot: SettingsChoiceSnapshot::capture(action, config),
        }
    }

    pub fn desktop_families_at(&self, index: usize) -> Option<Vec<String>> {
        if self.action != SettingsAction::DesktopFamily || index >= self.options.len() {
            return None;
        }
        if index == self.original_index
            && let SettingsChoiceSnapshot::DesktopFamilies(original) = &self.snapshot
        {
            return Some(original.clone());
        }
        Some(if index == 0 {
            Vec::new()
        } else {
            vec![self.options[index].clone()]
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AbandonedSettingsEffect {
    WhichKeyDelay(std::time::Duration),
    DesktopFont,
}

/// Drop a live-preview picker and restore the value from before it opened.
pub fn abandon_settings_choice(state: &mut super::State) -> Option<AbandonedSettingsEffect> {
    let effect = clear_settings_choice_preview(state);
    state.settings_choice = None;
    effect
}

/// Restore all backing keys, including hidden layout choices, without closing the picker.
pub(crate) fn clear_settings_choice_preview(
    state: &mut super::State,
) -> Option<AbandonedSettingsEffect> {
    let editor = state.settings_choice.as_mut()?;
    let index = std::mem::replace(&mut editor.index, editor.original_index);
    if !editor.action.previews_choice() || editor.snapshot.unchanged(index, &state.config) {
        return None;
    }
    editor
        .snapshot
        .clone()
        .restore(editor.action, &mut state.config);
    match editor.action {
        SettingsAction::CycleWhichKey => Some(AbandonedSettingsEffect::WhichKeyDelay(
            state.config.input.which_key.reveal_delay(),
        )),
        SettingsAction::DesktopFamily | SettingsAction::DesktopLigatures => {
            Some(AbandonedSettingsEffect::DesktopFont)
        }
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SettingsNumberValue {
    Whole(u16),
    Decimal(f32),
}

/// One bounded numeric field of a [`SettingsNumberEditor`].
pub struct SettingsNumberField {
    pub label: &'static str,
    pub unit: &'static str,
    pub input: TextInput,
    min: u16,
    max: u16,
    pub(crate) decimal: bool,
}

impl SettingsNumberField {
    fn new(
        label: &'static str,
        unit: &'static str,
        value: Option<u16>,
        min: u16,
        max: u16,
    ) -> Self {
        Self::with_format(
            label,
            unit,
            value.map(|value| value.to_string()),
            min,
            max,
            false,
        )
    }

    fn with_format(
        label: &'static str,
        unit: &'static str,
        value: Option<String>,
        min: u16,
        max: u16,
        decimal: bool,
    ) -> Self {
        let selected = value.is_some();
        let mut input = TextInput::new(value.unwrap_or_default());
        if selected {
            // Selected, so the first keystroke replaces the current value.
            input.set_anchor(Some(0));
        }
        Self {
            label,
            unit,
            input,
            min,
            max,
            decimal,
        }
    }

    /// Allow incomplete text and values below the minimum while typing.
    pub fn accepts(&self, text: &str) -> bool {
        text.is_empty()
            || if self.decimal {
                text == "."
                    || (text
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || byte == b'.')
                        && text
                            .parse::<f32>()
                            .is_ok_and(|value| value <= f32::from(self.max)))
            } else {
                text.bytes().all(|byte| byte.is_ascii_digit())
                    && text.parse::<u16>().is_ok_and(|value| value <= self.max)
            }
    }

    pub fn value(&self) -> Option<SettingsNumberValue> {
        let text = self.input.text();
        if self.decimal {
            let range = f32::from(self.min)..=f32::from(self.max);
            text.parse()
                .ok()
                .filter(|value| range.contains(value))
                .map(SettingsNumberValue::Decimal)
        } else {
            text.parse()
                .ok()
                .filter(|value| (self.min..=self.max).contains(value))
                .map(SettingsNumberValue::Whole)
        }
    }

    pub fn bounds(&self) -> (u16, u16) {
        (self.min, self.max)
    }

    pub fn range_hint(&self) -> String {
        format!("Enter {} to {}", self.min, self.max)
    }

    pub fn slider_value(&self) -> f64 {
        self.input.text().parse().unwrap_or(f64::from(self.min))
    }

    pub fn step(&mut self, direction: i8) {
        let step = if self.decimal { 0.5 } else { 1.0 };
        let min = f32::from(self.min);
        let max = f32::from(self.max);
        let value = self.input.text().parse().unwrap_or(min);
        self.set_value((value + f32::from(direction) * step).clamp(min, max));
    }

    pub fn set_value(&mut self, value: impl ToString) {
        self.input = TextInput::new(value.to_string());
        self.input.set_anchor(Some(0));
    }
}

/// Draft values for a Settings row. Validate every field before applying the draft.
pub struct SettingsNumberEditor {
    pub action: SettingsAction,
    pub title: &'static str,
    pub fields: Vec<SettingsNumberField>,
    pub invalid_field: Option<usize>,
    /// An existing four-sided value needs explicit input before it becomes symmetric.
    pub asymmetric_padding: Option<(u16, u16, u16, u16)>,
    /// Says what a lone field's draft value means, in place of a label that would only repeat the
    /// title.
    pub describe: Option<fn(SettingsNumberValue) -> &'static str>,
}

impl SettingsNumberEditor {
    pub fn for_action(action: SettingsAction, config: &Config) -> Option<Self> {
        match action {
            SettingsAction::EditPadding => Some(Self::padding(config.pane.padding)),
            SettingsAction::EditScrollMultiplier => {
                Some(Self::scroll_multiplier(config.input.scroll_multiplier))
            }
            SettingsAction::EditUnfocusedDim => {
                Some(Self::unfocused_dim(config.pane.unfocused_dim))
            }
            SettingsAction::DesktopSize => Some(Self {
                action,
                title: action.spec().label,
                fields: vec![SettingsNumberField::with_format(
                    "Font size",
                    " pt",
                    Some(config.desktop_font.points.to_string()),
                    tui_lipan::host::WindowFont::MIN_POINTS as u16,
                    tui_lipan::host::WindowFont::MAX_POINTS as u16,
                    true,
                )],
                invalid_field: None,
                asymmetric_padding: None,
                describe: Some(describe_font_size),
            }),
            SettingsAction::DesktopBackgroundOpacity => Some(Self {
                action,
                title: action.spec().label,
                fields: vec![SettingsNumberField::new(
                    "Background opacity",
                    "%",
                    Some((config.desktop_background_opacity * 100.0).round() as u16),
                    10,
                    100,
                )],
                invalid_field: None,
                asymmetric_padding: None,
                describe: Some(describe_background_opacity),
            }),
            SettingsAction::DesktopFloatingActiveOpacity
            | SettingsAction::DesktopFloatingInactiveOpacity => {
                let opacity = if action == SettingsAction::DesktopFloatingActiveOpacity {
                    config.desktop_floating_active_opacity
                } else {
                    config.desktop_floating_inactive_opacity
                };
                Some(Self {
                    action,
                    title: action.spec().label,
                    fields: vec![SettingsNumberField::new(
                        "Opacity",
                        "%",
                        Some((opacity * 100.0).round() as u16),
                        30,
                        100,
                    )],
                    invalid_field: None,
                    asymmetric_padding: None,
                    describe: Some(describe_background_opacity),
                })
            }
            _ => None,
        }
    }

    pub fn padding(padding: (u16, u16, u16, u16)) -> Self {
        let symmetric = padding.0 == padding.2 && padding.1 == padding.3;
        let max = crate::config::MAX_PANE_PADDING;
        Self {
            action: SettingsAction::EditPadding,
            title: "Terminal padding",
            fields: vec![
                SettingsNumberField::new(
                    "Vertical",
                    " rows",
                    symmetric.then_some(padding.0),
                    0,
                    max,
                ),
                SettingsNumberField::new(
                    "Horizontal",
                    " cols",
                    symmetric.then_some(padding.1),
                    0,
                    max,
                ),
            ],
            invalid_field: None,
            asymmetric_padding: (!symmetric).then_some(padding),
            describe: None,
        }
    }

    pub fn scroll_multiplier(multiplier: u16) -> Self {
        Self {
            action: SettingsAction::EditScrollMultiplier,
            title: "Scroll multiplier",
            fields: vec![SettingsNumberField::new(
                "Scroll multiplier",
                "×",
                Some(multiplier),
                crate::config::INPUT_MIN_SCROLL_MULTIPLIER,
                crate::config::INPUT_MAX_SCROLL_MULTIPLIER,
            )],
            invalid_field: None,
            asymmetric_padding: None,
            describe: Some(describe_scroll_multiplier),
        }
    }

    /// Edited as a whole percentage, since the fields take whole numbers; the config holds the
    /// fraction.
    pub fn unfocused_dim(dim: f32) -> Self {
        Self {
            action: SettingsAction::EditUnfocusedDim,
            title: "Unfocused dim",
            fields: vec![SettingsNumberField::new(
                "Unfocused dim",
                "%",
                Some(unfocused_dim_percent(dim)),
                0,
                100,
            )],
            invalid_field: None,
            asymmetric_padding: None,
            describe: Some(describe_unfocused_dim),
        }
    }

    /// What the lone field's draft value means, or nothing while it is incomplete or out of range.
    pub fn description(&self) -> Option<&'static str> {
        let [field] = self.fields.as_slice() else {
            return None;
        };
        Some((self.describe?)(field.value()?))
    }

    pub fn uses_slider(&self) -> bool {
        matches!(
            self.action,
            SettingsAction::DesktopBackgroundOpacity
                | SettingsAction::DesktopFloatingActiveOpacity
                | SettingsAction::DesktopFloatingInactiveOpacity
                | SettingsAction::EditUnfocusedDim
        )
    }

    pub fn clear_field_error(&mut self, field: usize) {
        if self.invalid_field == Some(field) && self.fields[field].value().is_some() {
            self.invalid_field = None;
        }
    }
}

pub fn scroll_multiplier_label(multiplier: u16) -> String {
    format!("{multiplier}×")
}

impl SettingsNumberValue {
    fn as_f32(self) -> f32 {
        match self {
            Self::Whole(value) => f32::from(value),
            Self::Decimal(value) => value,
        }
    }
}

fn describe_font_size(value: SettingsNumberValue) -> &'static str {
    match value.as_f32() {
        points if points < 9.0 => "Very small",
        points if points < 11.0 => "Compact",
        points if points < 14.0 => "Standard",
        points if points < 18.0 => "Comfortable",
        points if points < 28.0 => "Large",
        _ => "Presentation size",
    }
}

fn describe_scroll_multiplier(value: SettingsNumberValue) -> &'static str {
    match value.as_f32() {
        times if times <= 1.0 => "Terminal's own speed",
        times if times < 5.0 => "Accelerated scrolling",
        times if times < 10.0 => "Fast scrolling",
        times if times < 25.0 => "Very fast scrolling",
        _ => "Whole screens at once",
    }
}

fn describe_background_opacity(value: SettingsNumberValue) -> &'static str {
    match value.as_f32() {
        percent if percent >= 100.0 => "Opaque",
        percent if percent >= 85.0 => "Slightly translucent",
        percent if percent >= 60.0 => "Translucent",
        percent if percent >= 30.0 => "Mostly see-through",
        _ => "Almost clear",
    }
}

fn describe_unfocused_dim(value: SettingsNumberValue) -> &'static str {
    match value.as_f32() {
        percent if percent <= 0.0 => "Off",
        percent if percent < 15.0 => "Barely dimmed",
        percent if percent < 40.0 => "Gently dimmed",
        percent if percent < 70.0 => "Strongly dimmed",
        percent if percent < 100.0 => "Nearly hidden",
        _ => "Hidden",
    }
}

fn unfocused_dim_percent(dim: f32) -> u16 {
    (dim * 100.0).round() as u16
}

impl super::State {
    pub(crate) fn editing_font_size(&self) -> bool {
        self.settings_number_editor
            .as_ref()
            .is_some_and(|editor| editor.action == SettingsAction::DesktopSize)
    }

    /// The size in the open font size editor, once it is a complete one.
    pub(crate) fn font_size_draft(&self) -> Option<f32> {
        let editor = self.settings_number_editor.as_ref()?;
        if editor.action != SettingsAction::DesktopSize {
            return None;
        }
        match editor.fields.first()?.value()? {
            SettingsNumberValue::Decimal(points) => Some(points),
            SettingsNumberValue::Whole(points) => Some(f32::from(points)),
        }
    }

    /// The configured desktop font, at the size being previewed if there is one.
    pub(crate) fn shown_desktop_font(&self) -> tui_lipan::host::WindowFont {
        let mut font = self.config.desktop_font.clone();
        if let Some(points) = self.font_size_preview {
            font.points = points;
        }
        font
    }

    /// The pane dim currently being edited. Incomplete input previews the saved value.
    pub(crate) fn unfocused_dim_preview(&self) -> Option<f32> {
        let editor = self.settings_number_editor.as_ref()?;
        if !self.show_settings || editor.action != SettingsAction::EditUnfocusedDim {
            return None;
        }
        let dim = match editor.fields.first().and_then(SettingsNumberField::value) {
            Some(SettingsNumberValue::Whole(percent)) => f32::from(percent) / 100.0,
            _ => self.config.pane.unfocused_dim,
        };
        Some(dim)
    }
}

pub fn unfocused_dim_label(dim: f32) -> String {
    match unfocused_dim_percent(dim) {
        0 => "Off".to_string(),
        percent => format!("{percent}%"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn symmetric_padding_prefills_and_asymmetric_padding_requires_explicit_normalization() {
        let symmetric = SettingsNumberEditor::padding((2, 1, 2, 1));
        assert_eq!(symmetric.fields[0].input.text(), "2");
        assert_eq!(symmetric.fields[1].input.text(), "1");
        assert!(symmetric.asymmetric_padding.is_none());

        let asymmetric = SettingsNumberEditor::padding((1, 2, 3, 4));
        assert!(asymmetric.fields[0].input.text().is_empty());
        assert!(asymmetric.fields[1].input.text().is_empty());
        assert_eq!(asymmetric.asymmetric_padding, Some((1, 2, 3, 4)));
    }

    #[test]
    fn scroll_multiplier_field_types_within_range_and_applies_only_valid_values() {
        let mut editor = SettingsNumberEditor::scroll_multiplier(3);
        assert_eq!(editor.fields.len(), 1);
        let field = &mut editor.fields[0];
        assert_eq!(field.input.text(), "3");
        assert_eq!(field.value(), Some(SettingsNumberValue::Whole(3)));

        assert!(field.accepts("") && field.accepts("0") && field.accepts("50"));
        assert!(!field.accepts("51") && !field.accepts("4a") && !field.accepts("-1"));

        field.input = TextInput::new("0".to_string());
        assert_eq!(field.value(), None, "below the minimum is refused on apply");
        field.input = TextInput::new(String::new());
        assert_eq!(field.value(), None);
        assert_eq!(field.range_hint(), "Enter 1 to 50");

        assert_eq!(scroll_multiplier_label(3), "3×");
        assert!(!SettingsAction::EditScrollMultiplier.shows_choice_ellipsis(&Config::default()));
    }

    #[test]
    fn unfocused_dim_is_edited_and_labelled_as_a_percentage() {
        let editor = SettingsNumberEditor::unfocused_dim(0.25);
        let field = &editor.fields[0];
        assert_eq!(field.input.text(), "25");
        assert!(field.accepts("0") && field.accepts("100") && !field.accepts("101"));
        assert_eq!(field.range_hint(), "Enter 0 to 100");

        assert_eq!(unfocused_dim_label(0.0), "Off");
        assert_eq!(unfocused_dim_label(0.25), "25%");
        assert_eq!(unfocused_dim_label(1.0), "100%");
        assert!(!SettingsAction::EditUnfocusedDim.shows_choice_ellipsis(&Config::default()));
    }

    #[test]
    fn multi_value_rows_advertise_a_choice_picker() {
        let config = Config::default();
        assert!(SettingsAction::CycleWhichKey.shows_choice_ellipsis(&config));
        assert!(SettingsAction::CycleCopyOnSelect.shows_choice_ellipsis(&config));
        assert!(SettingsAction::CycleMiddleClickPaste.shows_choice_ellipsis(&config));
        assert!(SettingsAction::CycleRightClickClipboard.shows_choice_ellipsis(&config));
        assert!(SettingsAction::CyclePaneOpenAnimation.shows_choice_ellipsis(&config));
        assert!(SettingsAction::ChooseTitlebar.shows_choice_ellipsis(&config));
        assert!(SettingsAction::ChooseWorkbar.shows_choice_ellipsis(&config));
        assert!(SettingsAction::CycleStartupMode.shows_choice_ellipsis(&config));
        assert!(!SettingsAction::ToggleAnimations.shows_choice_ellipsis(&config));
        assert!(!SettingsAction::CycleWorkbarAlertPaint.shows_choice_ellipsis(&config));
        assert!(!SettingsAction::Theme.shows_choice_ellipsis(&config));
    }

    /// Every motion row below the master switch greys out with it, and only with it.
    #[test]
    fn animation_rows_need_animations() {
        let rows = [
            SettingsAction::ToggleWorkspaceAnimation,
            SettingsAction::CycleSessionAnimation,
            SettingsAction::CyclePickerAnimation,
            SettingsAction::CycleToastAnimation,
            SettingsAction::ToggleAgentHandoffAnimation,
            SettingsAction::ToggleMinimizeAnimation,
            SettingsAction::CycleCursorTrailAnimation,
            SettingsAction::CycleCursorTrailStyle,
            SettingsAction::CyclePaneOpenAnimation,
            SettingsAction::CyclePaneCloseAnimation,
        ];
        let mut config = Config::default();
        config.animations.enabled = true;
        // With a trail on, so its own rows answer only to the master switch.
        config.animations.cursor_trail.mode = crate::layout::anim::CursorTrailMode::Jump;
        for action in rows {
            assert_eq!(action.disabled_reason(&config), None, "{action:?}");
        }
        config.animations.enabled = false;
        for action in rows {
            assert_eq!(
                action.disabled_reason(&config),
                Some("Needs animations"),
                "{action:?}"
            );
        }
    }

    #[test]
    fn rounded_workbar_needs_a_filled_padded_bar_but_no_pane_effects() {
        use crate::config::{DesktopPaneEffects, InputFrontend};
        let action = SettingsAction::ToggleRoundedWorkbar;
        let mut config = Config::default();
        assert!(!action.spec().visible_in(InputFrontend::Terminal));
        config.input.frontend = InputFrontend::Desktop;
        config.desktop_pane_effects = DesktopPaneEffects::Off;
        assert_eq!(action.disabled_reason(&config), None);
        config.pane.show_workbar = false;
        assert_eq!(action.disabled_reason(&config), Some("Needs workbar"));
        config.pane.show_workbar = true;
        config.pane.workbar_background = false;
        assert_eq!(action.disabled_reason(&config), Some("Needs bar fill"));
        config.pane.workbar_background = true;
        config.pane.workbar_style = tui_lipan::CapStyle::Round;
        assert_eq!(action.disabled_reason(&config), Some("Needs padded bar"));
        config.nerd_icons = false;
        assert_eq!(
            action.disabled_reason(&config),
            None,
            "Round falls back to padded"
        );
    }

    #[test]
    fn settings_dependencies_cover_appearance_and_alert_rows() {
        let mut config = Config::default();
        for mode in [PaneBorderMode::None, PaneBorderMode::Dividers] {
            config.pane.border_mode = mode;
            assert_eq!(
                SettingsAction::CycleBorderStyle.disabled_reason(&config),
                Some("Unsupported in this mode")
            );
            assert_eq!(
                SettingsAction::CycleFullscreenBorderStyle.disabled_reason(&config),
                Some("Unsupported in this mode")
            );
            assert_eq!(
                SettingsAction::CycleFloatBorderStyle.disabled_reason(&config),
                None
            );
            assert_eq!(
                SettingsAction::CycleScratchBorderStyle.disabled_reason(&config),
                None
            );
        }
        config.pane.keep_special_borders = false;
        assert_eq!(
            SettingsAction::CycleFloatBorderStyle.disabled_reason(&config),
            Some("Unsupported in this mode")
        );
        assert_eq!(
            SettingsAction::CycleScratchBorderStyle.disabled_reason(&config),
            Some("Unsupported in this mode")
        );
        config.pane.keep_special_borders = true;
        config.pane.border_mode = PaneBorderMode::None;
        assert_eq!(
            SettingsAction::ToggleHighlightFocusedBorder.disabled_reason(&config),
            Some("Needs pane borders")
        );
        assert_eq!(
            SettingsAction::CycleAlertBorder.disabled_reason(&config),
            None,
            "the default paint still tints content without borders"
        );
        config.pane.alert_paint = crate::state::PaneAlertPaint::Border;
        assert_eq!(
            SettingsAction::CycleAlertBorder.disabled_reason(&config),
            Some("Needs pane borders")
        );
        config.pane.border_mode = PaneBorderMode::Dividers;
        assert_eq!(
            SettingsAction::ToggleHighlightFocusedBorder.disabled_reason(&config),
            None
        );
        assert_eq!(
            SettingsAction::CycleAlertBorder.disabled_reason(&config),
            None
        );
        config.pane.show_workbar = false;
        assert_eq!(
            SettingsAction::ToggleWorkbarBackground.disabled_reason(&config),
            Some("Needs workbar")
        );
        config.pane.show_workbar = true;
        assert_eq!(
            SettingsAction::ToggleWorkbarBackground.disabled_reason(&config),
            None
        );

        // Rows whose effect is drawn by another row's surface grey out with it.
        config.workbar.alert.mode = AlertMode::Off;
        for action in [
            SettingsAction::ToggleMarkWorking,
            SettingsAction::CycleWorkbarAlertPaint,
        ] {
            assert_eq!(
                action.disabled_reason(&config),
                Some("Needs workspace tab effect"),
                "{action:?}"
            );
        }
        config.pane.alert_border = AlertMode::Off;
        assert_eq!(
            SettingsAction::CycleAlertPaint.disabled_reason(&config),
            Some("Needs pane effect")
        );
        config.clipboard.copy_feedback = crate::config::CopyFeedback::Off;
        assert_eq!(
            SettingsAction::ToggleCopyFeedbackOnSelect.disabled_reason(&config),
            Some("Needs copy feedback")
        );
    }

    #[test]
    fn hidden_titlebar_and_workbar_choices_keep_the_remembered_value() {
        let mut config = Config::default();
        config.pane.show_titles = true;
        config.pane.titlebar = PaneTitlebarMode::Inset;
        assert!(SettingsAction::ChooseTitlebar.apply_choice(&mut config, 0));
        assert!(!config.pane.show_titles);
        assert_eq!(config.pane.titlebar, PaneTitlebarMode::Inset);
        let hidden = SettingsAction::ChooseTitlebar
            .choice_ring(&config)
            .expect("titlebar choices");
        assert_eq!(
            hidden.options,
            ["Hidden", "Bar", "Border", "Integrated", "Inset"]
        );
        assert_eq!(hidden.index, 0);

        assert!(SettingsAction::ChooseTitlebar.apply_choice(&mut config, 3));
        assert!(config.pane.show_titles);
        assert_eq!(config.pane.titlebar, PaneTitlebarMode::Integrated);
        assert!(SettingsAction::ChooseTitlebar.apply_choice(&mut config, 0));
        assert!(!config.pane.show_titles);
        assert_eq!(config.pane.titlebar, PaneTitlebarMode::Integrated);

        config.pane.show_workbar = true;
        config.pane.workbar_at_bottom = true;
        assert!(SettingsAction::ChooseWorkbar.apply_choice(&mut config, 0));
        assert!(!config.pane.show_workbar);
        assert!(config.pane.workbar_at_bottom);
        let workbar = SettingsAction::ChooseWorkbar
            .choice_ring(&config)
            .expect("workbar choices");
        assert_eq!(workbar.options, ["Hidden", "Top", "Bottom"]);
        assert_eq!(workbar.index, 0);

        assert!(SettingsAction::ChooseWorkbar.apply_choice(&mut config, 1));
        assert!(config.pane.show_workbar);
        assert!(!config.pane.workbar_at_bottom);
        assert!(SettingsAction::ChooseWorkbar.apply_choice(&mut config, 2));
        assert!(config.pane.show_workbar);
        assert!(config.pane.workbar_at_bottom);
    }

    #[test]
    fn cancelling_a_hidden_choice_preview_restores_both_keys() {
        let mut config = Config::default();
        config.pane.show_titles = false;
        config.pane.titlebar = PaneTitlebarMode::Inset;
        config.pane.show_workbar = false;
        config.pane.workbar_at_bottom = true;
        let mut state = crate::state::State::new(config, Default::default());

        for (action, preview) in [
            (SettingsAction::ChooseTitlebar, 1),
            (SettingsAction::ChooseWorkbar, 1),
        ] {
            let ring = action.choice_ring(&state.config).expect("choice ring");
            state.settings_choice =
                Some(SettingsChoiceEditor::from_ring(action, ring, &state.config));
            assert!(action.apply_choice(&mut state.config, preview));
            state.settings_choice.as_mut().expect("editor").index = preview;
            abandon_settings_choice(&mut state);
        }

        assert!(!state.config.pane.show_titles);
        assert_eq!(state.config.pane.titlebar, PaneTitlebarMode::Inset);
        assert!(!state.config.pane.show_workbar);
        assert!(state.config.pane.workbar_at_bottom);
    }
}
