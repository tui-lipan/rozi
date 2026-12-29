//! State for the first-launch welcome and interactive tutorial.

use crate::config::Config;
use crate::pane::chrome::{PaneBorderMode, PaneTitlebarMode};
use crate::pane::id::PaneId;
use crate::state::SettingsAction;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TutorialStage {
    /// Centered welcome card with the mark and one question: take the tour, or skip it.
    Welcome,
    /// The words rozi uses and the keys to start with, a page behind the welcome card.
    Reference,
    /// Compact live-preview preference card; workspace behind stays un-dimmed.
    Setup,
    /// Non-modal floating coach HUD in a corner while the user tries real actions in live panes.
    Practice,
    /// Compact wrap-up card summarizing the setup and key discovery shortcuts.
    Complete,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TutorialSetupRow {
    Theme,
    Borders,
    Titlebar,
    NerdIcons,
    Animations,
    Sounds,
    WorkbarPosition,
    WorkbarGap,
    DropPreview,
    FocusOnHover,
}

impl TutorialSetupRow {
    pub const ALL: [Self; 10] = [
        Self::Theme,
        Self::Borders,
        Self::Titlebar,
        Self::NerdIcons,
        Self::Animations,
        Self::Sounds,
        Self::WorkbarPosition,
        Self::WorkbarGap,
        Self::DropPreview,
        Self::FocusOnHover,
    ];

    /// The Settings row that changes the same thing, whose description this row shares.
    pub fn setting(self) -> SettingsAction {
        match self {
            Self::Theme => SettingsAction::Theme,
            Self::Borders => SettingsAction::CycleBorderMode,
            Self::Titlebar => SettingsAction::ChooseTitlebar,
            Self::NerdIcons => SettingsAction::ToggleNerdIcons,
            Self::Animations => SettingsAction::ToggleAnimations,
            Self::Sounds => SettingsAction::ToggleSoundEnabled,
            Self::WorkbarPosition => SettingsAction::ChooseWorkbar,
            Self::WorkbarGap => SettingsAction::ToggleWorkbarGap,
            Self::DropPreview => SettingsAction::ToggleDropPreview,
            Self::FocusOnHover => SettingsAction::ToggleFocusOnHover,
        }
    }

    pub fn index(self) -> usize {
        Self::ALL
            .iter()
            .position(|candidate| *candidate == self)
            .unwrap_or(0)
    }

    pub fn step(self, delta: isize) -> Self {
        let len = Self::ALL.len() as isize;
        let next = (self.index() as isize + delta).rem_euclid(len) as usize;
        Self::ALL[next]
    }
}

/// Snapshot of the setup preferences when Quick setup opened, so the user can reset experiments
/// back to where they started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TutorialSetupSnapshot {
    pub theme_name: String,
    pub show_workbar: bool,
    pub workbar_at_bottom: bool,
    pub workbar_gap: bool,
    pub show_titles: bool,
    pub titlebar: PaneTitlebarMode,
    pub border_mode: PaneBorderMode,
    pub nerd_icons: bool,
    pub animations_enabled: bool,
    pub sounds_enabled: bool,
    pub drop_preview: bool,
    pub focus_on_hover: bool,
}

impl TutorialSetupSnapshot {
    pub fn capture(config: &Config) -> Self {
        Self {
            theme_name: config.theme.name.clone(),
            show_workbar: config.pane.show_workbar,
            workbar_at_bottom: config.pane.workbar_at_bottom,
            workbar_gap: config.pane.workbar_gap,
            show_titles: config.pane.show_titles,
            titlebar: config.pane.titlebar,
            border_mode: config.pane.border_mode,
            nerd_icons: config.nerd_icons,
            animations_enabled: config.animations.enabled,
            sounds_enabled: config.sounds.enabled,
            drop_preview: config.pane.drop_preview,
            focus_on_hover: config.pane.focus_on_hover,
        }
    }

    pub fn matches(&self, config: &Config) -> bool {
        self.theme_name == config.theme.name
            && self.show_workbar == config.pane.show_workbar
            && self.workbar_at_bottom == config.pane.workbar_at_bottom
            && self.workbar_gap == config.pane.workbar_gap
            && self.show_titles == config.pane.show_titles
            && self.titlebar == config.pane.titlebar
            && self.border_mode == config.pane.border_mode
            && self.nerd_icons == config.nerd_icons
            && self.animations_enabled == config.animations.enabled
            && self.sounds_enabled == config.sounds.enabled
            && self.drop_preview == config.pane.drop_preview
            && self.focus_on_hover == config.pane.focus_on_hover
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TutorialTrack {
    /// Core 5-step first-launch interactive tour.
    #[default]
    Basics,
    /// Optional 6-step Level-2 tour covering workspaces, resize & layouts, float & scratchpad,
    /// sidebar, copy & hints, and sessions & extensions.
    Power,
}

impl TutorialTrack {
    pub const fn tasks(self) -> &'static [TutorialTask] {
        match self {
            Self::Basics => &TutorialTask::BASICS,
            Self::Power => &TutorialTask::POWER,
        }
    }

    pub const fn header_label(self) -> &'static str {
        match self {
            Self::Basics => "rozi tour",
            Self::Power => "power tour",
        }
    }

    /// Where the track stands in the whole tour, so finishing the first reads as halfway.
    pub const fn part_label(self) -> &'static str {
        match self {
            Self::Basics => "part 1 of 2",
            Self::Power => "part 2 of 2",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TutorialTask {
    // Basics track
    SpawnPane,
    SwitchFocus,
    RearrangePane,
    ClosePane,
    OpenPalette,
    // Power track
    SwitchWorkspace,
    ResizeAndLayouts,
    FloatingPanes,
    ScratchpadAndSidebar,
    CopyAndHints,
    SessionsAndExtensions,
}

impl TutorialTask {
    pub const ALL: [Self; 5] = Self::BASICS;

    pub const BASICS: [Self; 5] = [
        Self::SpawnPane,
        Self::SwitchFocus,
        Self::RearrangePane,
        Self::ClosePane,
        Self::OpenPalette,
    ];

    pub const POWER: [Self; 6] = [
        Self::SwitchWorkspace,
        Self::ResizeAndLayouts,
        Self::FloatingPanes,
        Self::ScratchpadAndSidebar,
        Self::CopyAndHints,
        Self::SessionsAndExtensions,
    ];

    pub const fn index(self) -> usize {
        match self {
            Self::SpawnPane | Self::SwitchWorkspace => 0,
            Self::SwitchFocus | Self::ResizeAndLayouts => 1,
            Self::RearrangePane | Self::FloatingPanes => 2,
            Self::ClosePane | Self::ScratchpadAndSidebar => 3,
            Self::OpenPalette | Self::CopyAndHints => 4,
            Self::SessionsAndExtensions => 5,
        }
    }

    pub const fn title(self) -> &'static str {
        match self {
            Self::SpawnPane => "Open a second pane",
            Self::SwitchFocus => "Switch between panes",
            Self::RearrangePane => "Drag or swap a pane",
            Self::ClosePane => "Close a pane",
            Self::OpenPalette => "Find any command",
            Self::SwitchWorkspace => "Switch workspaces",
            Self::ResizeAndLayouts => "Resize & layouts",
            Self::FloatingPanes => "Floating panes",
            Self::ScratchpadAndSidebar => "Scratchpad & sidebar",
            Self::CopyAndHints => "Copy mode & hints",
            Self::SessionsAndExtensions => "Sessions & extensions",
        }
    }

    pub const fn feedback(self) -> &'static str {
        match self {
            Self::SpawnPane => "Tiled side by side automatically",
            Self::SwitchFocus => "Focus follows both keys and pointer",
            Self::RearrangePane => "Rearranged live without losing your shell",
            Self::ClosePane => "Remaining panes expand to fill the space",
            Self::OpenPalette => "Every command and key can be customized",
            Self::SwitchWorkspace => "Nine clean workspaces inside one session",
            Self::ResizeAndLayouts => "Resize live or switch layouts anytime",
            Self::FloatingPanes => "Float, move, pin & minimize anywhere",
            Self::ScratchpadAndSidebar => "Drop-down shell & live workspace panel",
            Self::CopyAndHints => "Navigate scrollback and links without mouse",
            Self::SessionsAndExtensions => "Persistent sessions and plug-in extensions",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TutorialTaskStatus {
    Pending,
    Done,
    Skipped,
}

impl TutorialTaskStatus {
    pub const fn is_finished(self) -> bool {
        !matches!(self, Self::Pending)
    }
}

/// Input modality tracked for dual-mode live-practice tasks (keyboard + mouse).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TutorialInputKind {
    Keyboard,
    Mouse,
}

/// Two-part progress (`Key` + `Mouse`) for tasks that teach both input paths.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TutorialDualCheck {
    pub key: bool,
    pub mouse: bool,
}

impl TutorialDualCheck {
    pub fn mark(&mut self, kind: TutorialInputKind) -> bool {
        let slot = match kind {
            TutorialInputKind::Keyboard => &mut self.key,
            TutorialInputKind::Mouse => &mut self.mouse,
        };
        if *slot {
            return false;
        }
        *slot = true;
        true
    }

    pub const fn both_done(self) -> bool {
        self.key && self.mouse
    }
}

/// Discovery overlays tracked for the final `OpenPalette` task (`Command Palette` + `Keybindings`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TutorialDiscoveryKind {
    Palette,
    Keybindings,
}

/// Two-part progress (`Palette` + `Keybindings`) for the final discovery task.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TutorialDiscoveryCheck {
    pub palette: bool,
    pub keybindings: bool,
}

impl TutorialDiscoveryCheck {
    pub fn mark(&mut self, kind: TutorialDiscoveryKind) -> bool {
        let slot = match kind {
            TutorialDiscoveryKind::Palette => &mut self.palette,
            TutorialDiscoveryKind::Keybindings => &mut self.keybindings,
        };
        if *slot {
            return false;
        }
        *slot = true;
        true
    }

    pub const fn both_done(self) -> bool {
        self.palette && self.keybindings
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TutorialCorner {
    #[default]
    BottomRight,
    TopRight,
    BottomLeft,
    TopLeft,
}

impl TutorialCorner {
    pub const fn next(self) -> Self {
        match self {
            Self::BottomRight => Self::TopRight,
            Self::TopRight => Self::BottomLeft,
            Self::BottomLeft => Self::TopLeft,
            Self::TopLeft => Self::BottomRight,
        }
    }
}

/// Restorable backing values for an open Quick setup choice sub-picker so `Esc` undoes live
/// previews without overwriting remembered settings (such as `titlebar` when `Hidden` is previewed).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TutorialChoiceRestore {
    Borders(PaneBorderMode),
    Titlebar {
        show_titles: bool,
        titlebar: PaneTitlebarMode,
    },
    Workbar {
        show_workbar: bool,
        workbar_at_bottom: bool,
    },
}

/// Nested choice sub-picker open above Quick setup for settings with more than two options.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TutorialSetupChoice {
    pub row: TutorialSetupRow,
    pub title: &'static str,
    pub options: Vec<&'static str>,
    pub index: usize,
    pub original_index: usize,
    pub restore: TutorialChoiceRestore,
}

/// Progress and baseline snapshots for the optional Level-2 Power tour steps.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TutorialPowerChecks {
    pub home_workspace: usize,
    pub left_home: bool,
    pub returned_home: bool,
    pub resized: bool,
    pub layouts: bool,
    pub floated: bool,
    pub float_move_key: bool,
    pub float_move_mouse: bool,
    pub pinned: bool,
    pub minimized: bool,
    pub scratchpad: bool,
    pub initial_sidebar_shown: [bool; 2],
    pub sidebar_toggled: bool,
    pub sidebar_panel: bool,
    pub sessions: bool,
    pub extensions: bool,
}

impl TutorialPowerChecks {
    pub const fn floating_all_done(self) -> bool {
        self.floated
            && self.float_move_key
            && self.float_move_mouse
            && self.pinned
            && self.minimized
    }

    pub const fn scratch_sidebar_all_done(self) -> bool {
        self.scratchpad && self.sidebar_toggled && self.sidebar_panel
    }
}

/// What to point at when the user leaves the tour with some of it still unseen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TutorialReminder {
    /// The tour itself, for a new user who skipped or dropped the first part.
    Tour,
    /// The second part, for a user who closed the first part's wrap-up card.
    PowerTour,
}

#[derive(Clone, Debug)]
pub struct TutorialState {
    pub stage: TutorialStage,
    /// Opened by itself on a first install rather than asked for. Whoever asked for it knows where
    /// to find it again.
    pub first_launch: bool,
    pub track: TutorialTrack,
    pub setup_row: TutorialSetupRow,
    pub setup_snapshot: Option<TutorialSetupSnapshot>,
    /// Nested choice sub-picker (`Borders…`, `Titlebar…`, `Position…`) stacked on Quick setup.
    pub setup_choice: Option<TutorialSetupChoice>,
    /// Confirmation dialog shown when pressing `Esc` in Quick setup so it never closes silently.
    pub confirm_close: bool,
    /// Set if the user explicitly turned `Sounds` off during Quick setup; keeps tutorial chimes silent.
    pub sounds_muted_in_setup: bool,
    pub tasks: Vec<TutorialTaskStatus>,
    /// Sub-checks for `SwitchFocus` (keyboard navigation + mouse click/hover).
    pub switch_focus: TutorialDualCheck,
    /// Sub-checks for `RearrangePane` (keyboard swap/move/float + mouse drag/border resize).
    pub rearrange: TutorialDualCheck,
    /// Sub-checks for `OpenPalette` (Command Palette + Keybindings customization).
    pub discovery: TutorialDiscoveryCheck,
    /// Sub-checks and baselines for the optional Level-2 Power tour.
    pub power: TutorialPowerChecks,
    pub active_task: usize,
    /// When the active task just completed, holds focus on that task for a short celebration beat
    /// before advancing so the user sees it turn green `✓` in place.
    pub celebrating_step: Option<usize>,
    /// Monotonic token invalidating any earlier delayed-advance timer.
    pub advance_epoch: u64,
    pub known_panes: Vec<PaneId>,
    pub last_focused_pane: Option<PaneId>,
    pub last_feedback: Option<&'static str>,
    pub corner: TutorialCorner,
    /// Set once every task is finished while another modal (such as Command Palette from the final
    /// task) is still open; transitions to [`TutorialStage::Complete`] once that modal closes.
    pub pending_complete: bool,
}

impl TutorialState {
    pub fn welcome() -> Self {
        Self {
            stage: TutorialStage::Welcome,
            first_launch: false,
            track: TutorialTrack::Basics,
            setup_row: TutorialSetupRow::Theme,
            setup_snapshot: None,
            setup_choice: None,
            confirm_close: false,
            sounds_muted_in_setup: false,
            tasks: vec![TutorialTaskStatus::Pending; TutorialTrack::Basics.tasks().len()],
            switch_focus: TutorialDualCheck::default(),
            rearrange: TutorialDualCheck::default(),
            discovery: TutorialDiscoveryCheck::default(),
            power: TutorialPowerChecks::default(),
            active_task: 0,
            celebrating_step: None,
            advance_epoch: 0,
            known_panes: Vec::new(),
            last_focused_pane: None,
            last_feedback: None,
            corner: TutorialCorner::default(),
            pending_complete: false,
        }
    }

    pub fn reset_track(&mut self, track: TutorialTrack) {
        self.track = track;
        self.tasks = vec![TutorialTaskStatus::Pending; track.tasks().len()];
        self.switch_focus = TutorialDualCheck::default();
        self.rearrange = TutorialDualCheck::default();
        self.discovery = TutorialDiscoveryCheck::default();
        self.power = TutorialPowerChecks::default();
        self.active_task = 0;
        self.celebrating_step = None;
        self.advance_epoch = self.advance_epoch.wrapping_add(1);
        self.last_feedback = None;
        self.pending_complete = false;
    }

    pub const fn track_tasks(&self) -> &'static [TutorialTask] {
        self.track.tasks()
    }

    pub fn task_index(&self, task: TutorialTask) -> Option<usize> {
        self.track_tasks()
            .iter()
            .position(|candidate| *candidate == task)
    }

    pub const fn is_modal(&self) -> bool {
        !matches!(self.stage, TutorialStage::Practice)
    }

    /// What leaving now would miss. Quick setup's own close dialog already says how to come back.
    pub const fn reminder_on_close(&self) -> Option<TutorialReminder> {
        match (self.track, self.stage) {
            (TutorialTrack::Basics, TutorialStage::Complete) => Some(TutorialReminder::PowerTour),
            (_, TutorialStage::Welcome | TutorialStage::Reference)
            | (TutorialTrack::Basics, TutorialStage::Practice)
                if self.first_launch =>
            {
                Some(TutorialReminder::Tour)
            }
            _ => None,
        }
    }

    pub const fn previews_workspace(&self) -> bool {
        matches!(self.stage, TutorialStage::Setup)
    }

    pub fn completed_count(&self) -> usize {
        self.tasks
            .iter()
            .filter(|status| **status == TutorialTaskStatus::Done)
            .count()
    }

    pub fn finished_count(&self) -> usize {
        self.tasks
            .iter()
            .filter(|status| status.is_finished())
            .count()
    }

    pub fn all_tasks_finished(&self) -> bool {
        self.tasks.iter().all(|status| status.is_finished())
    }

    pub const fn subchecks(&self, task: TutorialTask) -> Option<(bool, bool)> {
        match task {
            TutorialTask::SwitchFocus => Some((self.switch_focus.key, self.switch_focus.mouse)),
            TutorialTask::RearrangePane => Some((self.rearrange.key, self.rearrange.mouse)),
            TutorialTask::OpenPalette => Some((self.discovery.palette, self.discovery.keybindings)),
            TutorialTask::SwitchWorkspace => Some((self.power.left_home, self.power.returned_home)),
            TutorialTask::ResizeAndLayouts => Some((self.power.resized, self.power.layouts)),
            TutorialTask::ScratchpadAndSidebar => {
                Some((self.power.scratchpad, self.power.sidebar_toggled))
            }
            TutorialTask::SessionsAndExtensions => {
                Some((self.power.sessions, self.power.extensions))
            }
            _ => None,
        }
    }

    pub fn current_task(&self) -> TutorialTask {
        let tasks = self.track_tasks();
        tasks.get(self.active_task).copied().unwrap_or(tasks[0])
    }

    pub fn advance_active_task(&mut self) {
        if let Some(next) = self
            .tasks
            .iter()
            .enumerate()
            .skip(self.active_task)
            .find(|(_, status)| **status == TutorialTaskStatus::Pending)
            .or_else(|| {
                self.tasks
                    .iter()
                    .enumerate()
                    .find(|(_, status)| **status == TutorialTaskStatus::Pending)
            })
            .map(|(index, _)| index)
        {
            self.active_task = next;
        }
    }

    pub fn setup_modified(&self, config: &Config) -> bool {
        self.setup_snapshot
            .as_ref()
            .is_some_and(|snapshot| !snapshot.matches(config))
    }
}
