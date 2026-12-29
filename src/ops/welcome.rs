//! The welcome card and interactive quick tour: a first install's introduction to rozi, live
//! appearance setup, and a non-modal floating coach HUD that watches real pane actions.

use std::fs;
use std::path::Path;
use std::time::Duration;

use tui_lipan::prelude::*;

use crate::AppRoot;
use crate::layout::model::{LayoutKind, SplitAxis};
use crate::layout::tiling::DwindleTree;
use crate::ops::focus::{
    request_current_pane_focus, request_dialog_answer_focus, request_welcome_focus,
};
use crate::pane::chrome::{PaneBorderMode, PaneTitlebarMode};
use crate::pane::id::PaneId;
use crate::pane::pty_events::{ANNOUNCEMENT_TOAST_SECS, ToastBody, dismiss_tour_reminder};
use crate::state::{
    Mode, Pane, TUTORIAL_THEME_PRESETS, ToastChannel, TutorialChoiceRestore, TutorialDiscoveryKind,
    TutorialInputKind, TutorialReminder, TutorialSetupChoice, TutorialSetupRow,
    TutorialSetupSnapshot, TutorialStage, TutorialState, TutorialTask, TutorialTaskStatus,
    TutorialTrack, Workspace,
};

/// Brief pause after completing a live-practice task so the user sees the step turn green `✓`
/// before the HUD smoothly advances to the next step.
const STEP_ADVANCE_DELAY: Duration = Duration::from_millis(950);

/// Reserved high `PaneId`s for the virtual 3-pane Quick setup preview so transition keys never
/// collide with real session panes or `POPUP_PANE_ID`.
const PREVIEW_PANE_LEFT: PaneId = u32::MAX - 10;
const PREVIEW_PANE_TOP_RIGHT: PaneId = u32::MAX - 11;
const PREVIEW_PANE_BOTTOM_RIGHT: PaneId = u32::MAX - 12;

/// Present in the state directory from a first install until one client has shown the card. Its
/// removal is the claim, so several clients starting together show it once, and a client that quit
/// before its first session leaves it for the next launch.
const PENDING_FILE: &str = "welcome-pending";

/// Where the card's "open guide" action leads.
pub(crate) const GUIDE_URL: &str = "https://rozi.tui-lipan.dev/getting-started";

/// Messages driving the interactive welcome and quick tour.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TutorialMsg {
    /// Enter Step 1 (Quick setup) from Welcome or re-enter it from Complete.
    StartSetup,
    /// Jump into Step 2 (Live practice coach HUD).
    StartPractice,
    /// Launch the optional 6-step Level-2 Power tour (from Complete or Command Palette).
    StartPowerTour,
    /// Start the tour from the reminder toast a skipped welcome leaves.
    StartFromReminder,
    /// Open the page of words and keys behind the welcome card.
    OpenReference,
    /// Return from Quick setup, or the words and keys, to Welcome.
    BackToWelcome,
    /// Return from Live practice HUD to Quick setup.
    BackToSetup,
    /// Jump straight to Complete from Live practice HUD.
    FinishPractice,
    /// Move the highlighted row in Quick setup by `delta` (`-1` / `1`).
    SetupMove(isize),
    /// Highlight a specific Quick setup row (for pointer clicks / list selection).
    SetupSelect(TutorialSetupRow),
    /// Cycle the value of a Quick setup row left (`-1`) or right (`1`).
    SetupStep(TutorialSetupRow, isize),
    /// Activate a Quick setup row (`Enter` / `Space` / list click).
    SetupActivate(TutorialSetupRow),
    /// Open the full searchable Theme picker and return to Quick setup afterwards.
    SetupOpenThemePicker,
    /// Highlight an option in the Quick setup choice sub-picker (live preview, not persisted yet).
    SetupChoicePreview(usize),
    /// Commit and persist the selected option in the Quick setup choice sub-picker.
    SetupChoiceCommit(usize),
    /// Cancel the Quick setup choice sub-picker and restore its pre-preview value.
    SetupChoiceCancel,
    /// Request closing Quick setup via `Esc` — opens a confirmation dialog instead of closing immediately.
    SetupRequestClose,
    /// Dismiss the close confirmation dialog and return to Quick setup.
    SetupCancelClose,
    /// Move focus to one of the buttons of the card or dialog on screen.
    FocusAnswer(usize),
    /// Undo all Quick setup changes made during this tutorial session.
    SetupReset,
    /// Skip the current active practice task.
    SkipTask,
    /// Advance to the next pending task (or Complete) after the post-completion celebration beat.
    AdvanceCompletedStep { epoch: u64 },
    /// Cycle which corner the floating practice HUD sits in.
    CycleCorner,
    /// Close the tutorial and open Settings for deeper customization.
    OpenSettings,
}

/// Decide at startup whether this launch should welcome the user once a session is on screen.
///
/// `first_install` comes from [`crate::ops::release_notes::record_startup`]. A config file that is
/// already there marks someone who used rozi elsewhere and brought their settings along, so they
/// are not introduced to it again.
pub(crate) fn due_at_startup(first_install: bool) -> bool {
    let env = crate::platform::paths::PlatformEnv::from_process();
    let Some(state_dir) = crate::platform::paths::state_dir_if_available(&env) else {
        return false;
    };
    let configured = crate::config::config_path().exists();
    due_in(&state_dir, first_install && !configured)
}

fn due_in(state_dir: &Path, welcome_now: bool) -> bool {
    let pending = state_dir.join(PENDING_FILE);
    if welcome_now {
        let _ = crate::platform::persist::create_private_file(&pending, false);
    }
    pending.exists()
}

/// Take the pending welcome for this client alone.
fn claim_in(state_dir: &Path) -> bool {
    fs::remove_file(state_dir.join(PENDING_FILE)).is_ok()
}

fn claim() -> bool {
    let env = crate::platform::paths::PlatformEnv::from_process();
    crate::platform::paths::state_dir_if_available(&env).is_some_and(|dir| claim_in(&dir))
}

/// Open the card the startup decision held back, once a session is on screen and no other dialog
/// is: until then the user is still choosing where to start, and the card would be in the way.
///
/// Checked after every update, so it costs one flag test until it fires, and fires once.
pub(crate) fn show_if_due(ctx: &mut Context<AppRoot>) -> bool {
    if !ctx.state.welcome_due
        || ctx.state.has_modal_overlay()
        || !ctx.state.current().session_attached
    {
        return false;
    }
    ctx.state.welcome_due = false;
    if !claim() {
        return false;
    }
    open_welcome_stage(ctx);
    if let Some(tutorial) = ctx.state.tutorial.as_mut() {
        tutorial.first_launch = true;
    }
    true
}

/// Open the interactive tutorial on demand (from Command Palette or a keybinding).
pub(crate) fn open(ctx: &mut Context<AppRoot>) -> Update {
    if !ctx.state.current().session_attached {
        return Update::none();
    }
    ctx.state.welcome_due = false;
    ctx.state.overlay_return = None;
    open_welcome_stage(ctx);
    Update::full()
}

/// Open the optional Level-2 Power features tour directly from Command Palette or a keybinding.
pub(crate) fn open_power_tutorial(ctx: &mut Context<AppRoot>) -> Update {
    if !ctx.state.current().session_attached {
        return Update::none();
    }
    ctx.state.welcome_due = false;
    ctx.state.overlay_return = None;
    enter_power_practice(ctx)
}

fn open_welcome_stage(ctx: &mut Context<AppRoot>) {
    dismiss_tour_reminder(ctx);
    ctx.state.tutorial = Some(TutorialState::welcome());
    ctx.state.tutorial_preview = None;
    ctx.state.keybindings = None;
    ctx.state.show_palette = false;
    ctx.state.show_settings = false;
    ctx.state.show_theme_picker = false;
    ctx.state.search = None;
    ctx.state.mode = Mode::Normal;
    ctx.state.commands_dirty = true;
    request_card_answer_focus(ctx);
}

/// The Welcome and Complete cards ask a question, and `Enter` answers it by going on.
fn request_card_answer_focus(ctx: &mut Context<AppRoot>) {
    request_dialog_answer_focus(ctx, crate::view::DIALOG_AFFIRM);
}

pub(crate) fn close(ctx: &mut Context<AppRoot>) -> Update {
    ctx.state.tutorial_preview = None;
    let Some(tutorial) = ctx.state.tutorial.take() else {
        return Update::none();
    };
    if let Some(reminder) = tutorial.reminder_on_close() {
        remind(ctx, reminder);
    }
    if matches!(
        ctx.state.overlay_return,
        Some(crate::state::OverlayOrigin::TutorialSetup)
    ) {
        ctx.state.overlay_return = None;
    }
    ctx.state.commands_dirty = true;
    request_current_pane_focus(ctx);
    Update::full()
}

pub(crate) fn open_guide(ctx: &mut Context<AppRoot>) -> Update {
    match tui_lipan::utils::open_url(GUIDE_URL) {
        Ok(()) => Update::none(),
        Err(error) => {
            crate::pane::pty_events::notify_error(ctx, "Could not open link", error.to_string());
            Update::full()
        }
    }
}

pub(crate) fn handle(ctx: &mut Context<AppRoot>, msg: TutorialMsg) -> Update {
    match msg {
        TutorialMsg::StartSetup => enter_setup(ctx),
        TutorialMsg::StartPractice => enter_practice(ctx),
        TutorialMsg::StartPowerTour => enter_power_practice(ctx),
        TutorialMsg::StartFromReminder => start_from_reminder(ctx),
        TutorialMsg::OpenReference => open_reference(ctx),
        TutorialMsg::BackToWelcome => back_to_welcome(ctx),
        TutorialMsg::BackToSetup => enter_setup(ctx),
        TutorialMsg::FinishPractice => enter_complete(ctx),
        TutorialMsg::SetupMove(delta) => setup_move(ctx, delta),
        TutorialMsg::SetupSelect(row) => setup_select(ctx, row),
        TutorialMsg::SetupStep(row, delta) => setup_step(ctx, row, delta),
        TutorialMsg::SetupActivate(row) => setup_activate(ctx, row),
        TutorialMsg::SetupOpenThemePicker => open_theme_picker(ctx),
        TutorialMsg::SetupChoicePreview(index) => setup_choice_preview(ctx, index),
        TutorialMsg::SetupChoiceCommit(index) => setup_choice_commit(ctx, index),
        TutorialMsg::SetupChoiceCancel => setup_choice_cancel(ctx),
        TutorialMsg::SetupRequestClose => setup_request_close(ctx),
        TutorialMsg::SetupCancelClose => setup_cancel_close(ctx),
        TutorialMsg::FocusAnswer(index) => {
            ctx.request_focus(crate::view::dialog_answer_key(index));
            Update::full()
        }
        TutorialMsg::SetupReset => setup_reset(ctx),
        TutorialMsg::SkipTask => skip_task(ctx),
        TutorialMsg::AdvanceCompletedStep { epoch } => advance_completed_step(ctx, epoch),
        TutorialMsg::CycleCorner => cycle_corner(ctx),
        TutorialMsg::OpenSettings => open_settings_from_complete(ctx),
    }
}

fn enter_setup(ctx: &mut Context<AppRoot>) -> Update {
    let snapshot = TutorialSetupSnapshot::capture(&ctx.state.config);
    let tutorial = ctx
        .state
        .tutorial
        .get_or_insert_with(TutorialState::welcome);
    if tutorial.setup_snapshot.is_none() {
        tutorial.setup_snapshot = Some(snapshot);
    }
    tutorial.stage = TutorialStage::Setup;
    tutorial.pending_complete = false;
    if ctx.state.tutorial_preview.is_none() {
        ctx.state.tutorial_preview = Some(build_setup_preview_workspace(&ctx.state));
    }
    ctx.state.commands_dirty = true;
    request_welcome_focus(ctx);
    Update::full()
}

fn start_from_reminder(ctx: &mut Context<AppRoot>) -> Update {
    if !ctx.state.current().session_attached {
        return Update::none();
    }
    let _ = open(ctx);
    enter_setup(ctx)
}

/// Leave a toast saying what the tour still holds and how to get there. Closing a card is often a
/// reflex, so this is where many users first read that there is a tour.
fn remind(ctx: &mut Context<AppRoot>, reminder: TutorialReminder) {
    let (title, what, on_click) = match reminder {
        TutorialReminder::Tour => (
            "The tour is here when you want it",
            "Five basic steps, tried in your own panes.",
            crate::Msg::Tutorial(TutorialMsg::StartFromReminder),
        ),
        TutorialReminder::PowerTour => (
            "Part 2 of the tour is still waiting",
            "Workspaces, layouts, floating panes and more, in six steps.",
            crate::Msg::RunAction(crate::input::Action::OpenPowerTutorial),
        ),
    };
    let hint = match crate::view::preferred_shortcut(
        ctx,
        "command-palette",
        &ctx.state.config.input.prefix.label(),
    ) {
        Some(keys) => format!("Click, or press `{keys}` and type `tour`"),
        None => "Click to start".to_string(),
    };
    crate::pane::pty_events::notify_tour_reminder(
        ctx,
        title,
        ToastBody::new(what).hint(hint),
        on_click,
    );
    // The usage count notice also waits for the tour to close. Give the reminder its own moment.
    if ctx.state.usage_count_notice_due
        && let Some(link) = ctx.state.command_link.clone()
    {
        ctx.state.usage_count_notice_due = false;
        link.send_after(
            Duration::from_secs_f64(ANNOUNCEMENT_TOAST_SECS),
            crate::Msg::UsageCountNotice,
        );
    }
}

fn open_reference(ctx: &mut Context<AppRoot>) -> Update {
    let Some(tutorial) = ctx.state.tutorial.as_mut() else {
        return Update::none();
    };
    tutorial.stage = TutorialStage::Reference;
    ctx.state.commands_dirty = true;
    request_welcome_focus(ctx);
    Update::full()
}

fn back_to_welcome(ctx: &mut Context<AppRoot>) -> Update {
    ctx.state.tutorial_preview = None;
    let Some(tutorial) = ctx.state.tutorial.as_mut() else {
        return Update::none();
    };
    tutorial.setup_choice = None;
    tutorial.confirm_close = false;
    tutorial.stage = TutorialStage::Welcome;
    tutorial.pending_complete = false;
    ctx.state.commands_dirty = true;
    request_card_answer_focus(ctx);
    Update::full()
}

fn enter_practice(ctx: &mut Context<AppRoot>) -> Update {
    ctx.state.tutorial_preview = None;
    let live_panes = active_live_panes(&ctx.state);
    let focused = ctx.state.focused_pane();
    let tutorial = ctx
        .state
        .tutorial
        .get_or_insert_with(TutorialState::welcome);
    if tutorial.track != TutorialTrack::Basics {
        tutorial.reset_track(TutorialTrack::Basics);
    }
    tutorial.setup_choice = None;
    tutorial.confirm_close = false;
    tutorial.celebrating_step = None;
    tutorial.advance_epoch = tutorial.advance_epoch.wrapping_add(1);
    tutorial.stage = TutorialStage::Practice;
    tutorial.known_panes = live_panes;
    tutorial.last_focused_pane = focused;
    tutorial.pending_complete = false;
    tutorial.advance_active_task();
    ctx.state.commands_dirty = true;
    request_current_pane_focus(ctx);
    Update::full()
}

fn enter_power_practice(ctx: &mut Context<AppRoot>) -> Update {
    dismiss_tour_reminder(ctx);
    ctx.state.tutorial_preview = None;
    ctx.state.keybindings = None;
    ctx.state.show_palette = false;
    ctx.state.show_settings = false;
    ctx.state.show_theme_picker = false;
    ctx.state.search = None;
    ctx.state.mode = Mode::Normal;
    let live_panes = active_live_panes(&ctx.state);
    let focused = ctx.state.focused_pane();
    let home_workspace = ctx.state.current().active_workspace;
    let initial_sidebar_shown = ctx.state.sidebar.shown;
    let tutorial = ctx
        .state
        .tutorial
        .get_or_insert_with(TutorialState::welcome);
    tutorial.reset_track(TutorialTrack::Power);
    tutorial.setup_choice = None;
    tutorial.confirm_close = false;
    tutorial.stage = TutorialStage::Practice;
    tutorial.known_panes = live_panes;
    tutorial.last_focused_pane = focused;
    tutorial.power.home_workspace = home_workspace;
    tutorial.power.initial_sidebar_shown = initial_sidebar_shown;
    ctx.state.commands_dirty = true;
    request_current_pane_focus(ctx);
    Update::full()
}

fn enter_complete(ctx: &mut Context<AppRoot>) -> Update {
    ctx.state.tutorial_preview = None;
    let Some(tutorial) = ctx.state.tutorial.as_mut() else {
        return Update::none();
    };
    tutorial.stage = TutorialStage::Complete;
    tutorial.pending_complete = false;
    ctx.state.commands_dirty = true;
    request_card_answer_focus(ctx);
    Update::full()
}

/// Build the virtual 3-pane Dwindle workspace shown behind Quick setup (1 focused pane on the left
/// and 2 unfocused panes stacked on the right) with ANSI-colored sample content so theme, border,
/// titlebar, nerd-icon, and workbar changes are immediately visible across real split seams.
fn build_setup_preview_workspace(state: &crate::state::State) -> Workspace {
    let mut ws = Workspace::new(0);
    ws.layout_kind = LayoutKind::Dwindle;
    ws.focused_pane = Some(PREVIEW_PANE_LEFT);
    ws.tile_tree = Some(DwindleTree::Split {
        axis: SplitAxis::Horizontal,
        ratio: 0.5,
        first: Box::new(DwindleTree::Leaf(PREVIEW_PANE_LEFT)),
        second: Box::new(DwindleTree::Split {
            axis: SplitAxis::Vertical,
            ratio: 0.5,
            first: Box::new(DwindleTree::Leaf(PREVIEW_PANE_TOP_RIGHT)),
            second: Box::new(DwindleTree::Leaf(PREVIEW_PANE_BOTTOM_RIGHT)),
        }),
    });

    let left_content = concat!(
        "\x1b[?25l",
        "  \x1b[2m1\x1b[0m  \x1b[35muse\x1b[0m rozi::layout::Grid;\r\n",
        "  \x1b[2m2\x1b[0m\r\n",
        "  \x1b[2m3\x1b[0m  \x1b[36mfn\x1b[0m \x1b[33marrange\x1b[0m(panes: \x1b[35musize\x1b[0m) {\r\n",
        "  \x1b[2m4\x1b[0m      \x1b[2m// live theme & borders\x1b[0m\r\n",
        "  \x1b[2m5\x1b[0m      \x1b[36mlet\x1b[0m mode = \x1b[33mLayout::Dwindle\x1b[0m;\r\n",
        "  \x1b[2m6\x1b[0m      \x1b[36mlet\x1b[0m focus = \x1b[32m\"active pane\"\x1b[0m;\r\n",
        "  \x1b[2m7\x1b[0m      \x1b[36mlet\x1b[0m split = \x1b[33m0.50\x1b[0m;\r\n",
        "  \x1b[2m8\x1b[0m      \x1b[33mGrid::tile\x1b[0m(mode, panes);\r\n",
        "  \x1b[2m9\x1b[0m  }\r\n",
    );
    let top_right_content = concat!(
        "\x1b[?25l",
        "\x1b[36m●\x1b[0m \x1b[1mwatching\x1b[0m src/ \x1b[2m(3 panes)\x1b[0m\r\n",
        "\x1b[32m✓\x1b[0m built in \x1b[33m142ms\x1b[0m\r\n",
        "\r\n",
        "\x1b[2m09:42\x1b[0m \x1b[32m200\x1b[0m GET /api/sessions  \x1b[2m4ms\x1b[0m\r\n",
        "\x1b[2m09:42\x1b[0m \x1b[32m200\x1b[0m GET /api/panes     \x1b[2m2ms\x1b[0m\r\n",
        "\x1b[2m09:42\x1b[0m \x1b[36m●\x1b[0m ready on \x1b[33m:3000\x1b[0m\r\n",
    );
    let bottom_right_content = concat!(
        "\x1b[?25l",
        "\x1b[32m$\x1b[0m rozi status\r\n",
        "\x1b[32m●\x1b[0m \x1b[1mdev\x1b[0m  \x1b[2m3 panes\x1b[0m\r\n",
        "\x1b[32m$\x1b[0m \r\n",
    );

    let highlight_bg = state.config.pane.highlight_focused_background;
    for (id, title, content, focused) in [
        (PREVIEW_PANE_LEFT, "~/project · editor", left_content, true),
        (
            PREVIEW_PANE_TOP_RIGHT,
            "server · dev",
            top_right_content,
            false,
        ),
        (
            PREVIEW_PANE_BOTTOM_RIGHT,
            "~/project · shell",
            bottom_right_content,
            false,
        ),
    ] {
        let mut pane = Pane::new_local(id, 64, tui_lipan::FloatRect::default());
        pane.title = title.to_string();
        pane.opening = false;
        let bg = crate::ops::theme::pane_frame_background(&state.theme, focused, highlight_bg);
        pane.terminal
            .set_palette(tui_lipan::TerminalColorPalette::from_theme(
                &state.theme,
                bg,
            ));
        pane.terminal.with_screen_mut(|screen| {
            screen.process_bytes(content.as_bytes());
        });
        ws.panes.push(pane);
    }
    ws
}

fn select_row(ctx: &mut Context<AppRoot>, row: TutorialSetupRow) {
    if let Some(tutorial) = ctx.state.tutorial.as_mut() {
        tutorial.setup_row = row;
    }
}

fn setup_move(ctx: &mut Context<AppRoot>, delta: isize) -> Update {
    let Some(tutorial) = ctx.state.tutorial.as_mut() else {
        return Update::none();
    };
    if tutorial.stage != TutorialStage::Setup {
        return Update::none();
    }
    tutorial.setup_row = tutorial.setup_row.step(delta);
    Update::full()
}

fn setup_select(ctx: &mut Context<AppRoot>, row: TutorialSetupRow) -> Update {
    let Some(tutorial) = ctx.state.tutorial.as_mut() else {
        return Update::none();
    };
    if tutorial.stage != TutorialStage::Setup {
        return Update::none();
    }
    tutorial.setup_row = row;
    Update::full()
}

fn setup_activate(ctx: &mut Context<AppRoot>, row: TutorialSetupRow) -> Update {
    if !ctx
        .state
        .tutorial
        .as_ref()
        .is_some_and(|t| t.stage == TutorialStage::Setup)
    {
        return Update::none();
    }
    select_row(ctx, row);
    match row {
        TutorialSetupRow::Theme => open_theme_picker(ctx),
        TutorialSetupRow::Borders
        | TutorialSetupRow::Titlebar
        | TutorialSetupRow::WorkbarPosition => open_setup_choice(ctx, row),
        other => setup_step(ctx, other, 1),
    }
}

fn open_setup_choice(ctx: &mut Context<AppRoot>, row: TutorialSetupRow) -> Update {
    let pane = &ctx.state.config.pane;
    let choice = match row {
        TutorialSetupRow::Borders => {
            let index = PaneBorderMode::all()
                .iter()
                .position(|mode| *mode == pane.border_mode)
                .unwrap_or(0);
            TutorialSetupChoice {
                row,
                title: "Mode",
                options: PaneBorderMode::all()
                    .iter()
                    .map(|mode| mode.label())
                    .collect(),
                index,
                original_index: index,
                restore: TutorialChoiceRestore::Borders(pane.border_mode),
            }
        }
        TutorialSetupRow::Titlebar => {
            let index = titlebar_choice_index(pane);
            TutorialSetupChoice {
                row,
                title: "Layout",
                options: vec!["Bar", "Border", "Integrated", "Inset", "Hidden"],
                index,
                original_index: index,
                restore: TutorialChoiceRestore::Titlebar {
                    show_titles: pane.show_titles,
                    titlebar: pane.titlebar,
                },
            }
        }
        TutorialSetupRow::WorkbarPosition => {
            let index = workbar_choice_index(pane);
            TutorialSetupChoice {
                row,
                title: "Position",
                options: vec!["Top", "Bottom", "Hidden"],
                index,
                original_index: index,
                restore: TutorialChoiceRestore::Workbar {
                    show_workbar: pane.show_workbar,
                    workbar_at_bottom: pane.workbar_at_bottom,
                },
            }
        }
        _ => return Update::none(),
    };
    if let Some(tutorial) = ctx.state.tutorial.as_mut() {
        tutorial.confirm_close = false;
        tutorial.setup_choice = Some(choice);
    }
    ctx.request_focus(crate::view::settings_choice_key());
    Update::full()
}

fn apply_setup_choice_value(
    ctx: &mut Context<AppRoot>,
    row: TutorialSetupRow,
    index: usize,
    persist: bool,
) {
    match row {
        TutorialSetupRow::Borders => {
            if let Some(&mode) = PaneBorderMode::all().get(index) {
                ctx.state.config.pane.border_mode = mode;
                if persist
                    && let Err(err) = crate::config::persist_pane_string("border_mode", mode.id())
                {
                    preference_error(ctx, err);
                }
            }
        }
        TutorialSetupRow::Titlebar => {
            if let Some(&mode) = PaneTitlebarMode::all().get(index) {
                ctx.state.config.pane.show_titles = true;
                ctx.state.config.pane.titlebar = mode;
                if persist {
                    let quoted = format!("\"{}\"", mode.id());
                    if let Err(err) = crate::config::persist_section_values(
                        "pane",
                        &[("show_titles", "true"), ("titlebar", &quoted)],
                    ) {
                        preference_error(ctx, err);
                    }
                }
            } else if index == 4 {
                ctx.state.config.pane.show_titles = false;
                if persist && let Err(err) = crate::config::persist_pane_flag("show_titles", false)
                {
                    preference_error(ctx, err);
                }
            }
        }
        TutorialSetupRow::WorkbarPosition => match index {
            0 => {
                ctx.state.config.pane.show_workbar = true;
                ctx.state.config.pane.workbar_at_bottom = false;
                if persist
                    && let Err(err) = crate::config::persist_section_values(
                        "pane",
                        &[("show_workbar", "true"), ("workbar_at_bottom", "false")],
                    )
                {
                    preference_error(ctx, err);
                }
            }
            1 => {
                ctx.state.config.pane.show_workbar = true;
                ctx.state.config.pane.workbar_at_bottom = true;
                if persist
                    && let Err(err) = crate::config::persist_section_values(
                        "pane",
                        &[("show_workbar", "true"), ("workbar_at_bottom", "true")],
                    )
                {
                    preference_error(ctx, err);
                }
            }
            2 => {
                ctx.state.config.pane.show_workbar = false;
                if persist && let Err(err) = crate::config::persist_pane_flag("show_workbar", false)
                {
                    preference_error(ctx, err);
                }
            }
            _ => {}
        },
        _ => {}
    }
}

fn setup_choice_preview(ctx: &mut Context<AppRoot>, index: usize) -> Update {
    let Some(row) = ctx
        .state
        .tutorial
        .as_mut()
        .and_then(|t| t.setup_choice.as_mut())
        .and_then(|choice| {
            (index < choice.options.len()).then(|| {
                choice.index = index;
                choice.row
            })
        })
    else {
        return Update::none();
    };
    apply_setup_choice_value(ctx, row, index, false);
    Update::full()
}

fn setup_choice_commit(ctx: &mut Context<AppRoot>, index: usize) -> Update {
    let Some(choice) = ctx
        .state
        .tutorial
        .as_mut()
        .and_then(|t| t.setup_choice.take())
    else {
        return Update::none();
    };
    if index != choice.original_index {
        apply_setup_choice_value(ctx, choice.row, index, true);
    } else {
        // Restore exact backing config if the user previewed other options and came back.
        restore_setup_choice(&mut ctx.state.config, &choice.restore);
    }
    request_welcome_focus(ctx);
    Update::full()
}

fn setup_choice_cancel(ctx: &mut Context<AppRoot>) -> Update {
    let Some(choice) = ctx
        .state
        .tutorial
        .as_mut()
        .and_then(|t| t.setup_choice.take())
    else {
        return Update::none();
    };
    restore_setup_choice(&mut ctx.state.config, &choice.restore);
    request_welcome_focus(ctx);
    Update::full()
}

fn restore_setup_choice(config: &mut crate::config::Config, restore: &TutorialChoiceRestore) {
    match *restore {
        TutorialChoiceRestore::Borders(mode) => config.pane.border_mode = mode,
        TutorialChoiceRestore::Titlebar {
            show_titles,
            titlebar,
        } => {
            config.pane.show_titles = show_titles;
            config.pane.titlebar = titlebar;
        }
        TutorialChoiceRestore::Workbar {
            show_workbar,
            workbar_at_bottom,
        } => {
            config.pane.show_workbar = show_workbar;
            config.pane.workbar_at_bottom = workbar_at_bottom;
        }
    }
}

fn setup_request_close(ctx: &mut Context<AppRoot>) -> Update {
    let Some(tutorial) = ctx.state.tutorial.as_mut() else {
        return Update::none();
    };
    if tutorial.stage != TutorialStage::Setup {
        return close(ctx);
    }
    if tutorial.setup_choice.is_some() {
        return setup_choice_cancel(ctx);
    }
    if tutorial.confirm_close {
        return setup_cancel_close(ctx);
    }
    tutorial.confirm_close = true;
    ctx.request_focus(crate::view::dialog_answer_key(crate::view::DIALOG_AFFIRM));
    Update::full()
}

fn setup_cancel_close(ctx: &mut Context<AppRoot>) -> Update {
    let Some(tutorial) = ctx.state.tutorial.as_mut() else {
        return Update::none();
    };
    if !tutorial.confirm_close {
        return Update::none();
    }
    tutorial.confirm_close = false;
    request_welcome_focus(ctx);
    Update::full()
}

fn setup_step(ctx: &mut Context<AppRoot>, row: TutorialSetupRow, delta: isize) -> Update {
    if !ctx
        .state
        .tutorial
        .as_ref()
        .is_some_and(|t| t.stage == TutorialStage::Setup)
    {
        return Update::none();
    }
    select_row(ctx, row);
    match row {
        TutorialSetupRow::Theme => step_theme(ctx, delta),
        TutorialSetupRow::Borders => {
            let all = PaneBorderMode::all();
            let current = all
                .iter()
                .position(|mode| *mode == ctx.state.config.pane.border_mode)
                .unwrap_or(0);
            let next = (current as isize + delta).rem_euclid(all.len() as isize) as usize;
            apply_border_mode(ctx, all[next]);
            Update::full()
        }
        TutorialSetupRow::Titlebar => {
            let current = titlebar_choice_index(&ctx.state.config.pane);
            let next = (current as isize + delta).rem_euclid(5) as usize;
            apply_titlebar_choice(ctx, next);
            Update::full()
        }
        TutorialSetupRow::NerdIcons => {
            let next = !ctx.state.config.nerd_icons;
            apply_nerd_icons(ctx, next);
            Update::full()
        }
        TutorialSetupRow::Animations => {
            let next = !ctx.state.config.animations.enabled;
            apply_animations_enabled(ctx, next);
            Update::full()
        }
        TutorialSetupRow::Sounds => {
            let next = !ctx.state.config.sounds.enabled;
            apply_sounds_enabled(ctx, next);
            Update::full()
        }
        TutorialSetupRow::WorkbarPosition => {
            let current = workbar_choice_index(&ctx.state.config.pane);
            let next = (current as isize + delta).rem_euclid(3) as usize;
            apply_workbar_choice(ctx, next);
            Update::full()
        }
        TutorialSetupRow::WorkbarGap => {
            if !ctx.state.config.pane.show_workbar {
                return Update::none();
            }
            let next = !ctx.state.config.pane.workbar_gap;
            apply_workbar_gap(ctx, next);
            Update::full()
        }
        TutorialSetupRow::DropPreview => {
            let next = !ctx.state.config.pane.drop_preview;
            apply_drop_preview(ctx, next);
            Update::full()
        }
        TutorialSetupRow::FocusOnHover => {
            let next = !ctx.state.config.pane.focus_on_hover;
            apply_focus_on_hover(ctx, next);
            Update::full()
        }
    }
}

/// Workbar position index for Quick setup: `0 = Top`, `1 = Bottom`, `2 = Hidden`.
pub(crate) fn workbar_choice_index(pane: &crate::config::PaneConfig) -> usize {
    if !pane.show_workbar {
        2
    } else if pane.workbar_at_bottom {
        1
    } else {
        0
    }
}

/// Titlebar mode index for Quick setup: `0..4 = Bar/Border/Integrated/Inset`, `4 = Hidden`.
pub(crate) fn titlebar_choice_index(pane: &crate::config::PaneConfig) -> usize {
    if !pane.show_titles {
        4
    } else {
        PaneTitlebarMode::all()
            .iter()
            .position(|mode| *mode == pane.titlebar)
            .unwrap_or(0)
    }
}

fn step_theme(ctx: &mut Context<AppRoot>, delta: isize) -> Update {
    let current = ctx.state.config.theme.name.as_str();
    let len = TUTORIAL_THEME_PRESETS.len() as isize;
    let index = TUTORIAL_THEME_PRESETS
        .iter()
        .position(|candidate| candidate.eq_ignore_ascii_case(current));
    let next = match index {
        Some(pos) => (pos as isize + delta).rem_euclid(len) as usize,
        None if delta >= 0 => 0,
        None => TUTORIAL_THEME_PRESETS.len() - 1,
    };
    let name = TUTORIAL_THEME_PRESETS[next].to_string();
    apply_theme_name(ctx, name)
}

fn apply_theme_name(ctx: &mut Context<AppRoot>, name: String) -> Update {
    let resolved = crate::ops::theme::resolve_configured(ctx, &name);
    let start_tick = crate::ops::theme::install_theme_watcher(ctx, resolved.watch_path.as_deref());
    ctx.state.config.theme.name = name.clone();
    crate::ops::theme::apply_resolved_theme(ctx, resolved.theme);
    if let Err(err) = crate::config::persist_theme_name(&name) {
        preference_error(ctx, err);
    }
    if start_tick {
        Update::full_with_command(crate::schedule_theme_tick(ctx.link()))
    } else {
        Update::full()
    }
}

fn apply_workbar_choice(ctx: &mut Context<AppRoot>, choice: usize) {
    match choice {
        0 => {
            ctx.state.config.pane.show_workbar = true;
            ctx.state.config.pane.workbar_at_bottom = false;
            if let Err(err) = crate::config::persist_section_values(
                "pane",
                &[("show_workbar", "true"), ("workbar_at_bottom", "false")],
            ) {
                preference_error(ctx, err);
            }
        }
        1 => {
            ctx.state.config.pane.show_workbar = true;
            ctx.state.config.pane.workbar_at_bottom = true;
            if let Err(err) = crate::config::persist_section_values(
                "pane",
                &[("show_workbar", "true"), ("workbar_at_bottom", "true")],
            ) {
                preference_error(ctx, err);
            }
        }
        2 => {
            ctx.state.config.pane.show_workbar = false;
            if let Err(err) = crate::config::persist_pane_flag("show_workbar", false) {
                preference_error(ctx, err);
            }
        }
        _ => {}
    }
}

fn apply_titlebar_choice(ctx: &mut Context<AppRoot>, choice: usize) {
    if let Some(&mode) = PaneTitlebarMode::all().get(choice) {
        ctx.state.config.pane.show_titles = true;
        ctx.state.config.pane.titlebar = mode;
        let quoted = format!("\"{}\"", mode.id());
        if let Err(err) = crate::config::persist_section_values(
            "pane",
            &[("show_titles", "true"), ("titlebar", &quoted)],
        ) {
            preference_error(ctx, err);
        }
    } else if choice == 4 {
        ctx.state.config.pane.show_titles = false;
        if let Err(err) = crate::config::persist_pane_flag("show_titles", false) {
            preference_error(ctx, err);
        }
    }
}

fn apply_border_mode(ctx: &mut Context<AppRoot>, mode: PaneBorderMode) {
    ctx.state.config.pane.border_mode = mode;
    if let Err(err) = crate::config::persist_pane_string("border_mode", mode.id()) {
        preference_error(ctx, err);
    }
}

fn apply_workbar_gap(ctx: &mut Context<AppRoot>, enabled: bool) {
    ctx.state.config.pane.workbar_gap = enabled;
    if let Err(err) = crate::config::persist_pane_flag("workbar_gap", enabled) {
        preference_error(ctx, err);
    }
}

fn apply_nerd_icons(ctx: &mut Context<AppRoot>, enabled: bool) {
    ctx.state.config.nerd_icons = enabled;
    if let Err(err) = crate::config::persist_top_level_flag("nerd_icons", enabled) {
        preference_error(ctx, err);
    }
}

fn apply_animations_enabled(ctx: &mut Context<AppRoot>, enabled: bool) {
    ctx.state.config.animations.enabled = enabled;
    if let Err(err) = crate::config::persist_animation_flag("enabled", enabled) {
        preference_error(ctx, err);
    }
    ctx.set_clipboard_config(crate::app::clipboard_config(&ctx.state.config));
}

fn apply_sounds_enabled(ctx: &mut Context<AppRoot>, enabled: bool) {
    ctx.state.config.sounds.enabled = enabled;
    if let Some(tutorial) = ctx.state.tutorial.as_mut() {
        tutorial.sounds_muted_in_setup = !enabled;
    }
    if let Err(err) = crate::config::persist_section_flag("sounds", "enabled", enabled) {
        preference_error(ctx, err);
    }
}

fn apply_drop_preview(ctx: &mut Context<AppRoot>, enabled: bool) {
    ctx.state.config.pane.drop_preview = enabled;
    if let Err(err) = crate::config::persist_pane_flag("drop_preview", enabled) {
        preference_error(ctx, err);
    }
}

fn apply_focus_on_hover(ctx: &mut Context<AppRoot>, enabled: bool) {
    ctx.state.config.pane.focus_on_hover = enabled;
    if let Err(err) = crate::config::persist_pane_flag("focus_on_hover", enabled) {
        preference_error(ctx, err);
    }
}

fn open_theme_picker(ctx: &mut Context<AppRoot>) -> Update {
    select_row(ctx, TutorialSetupRow::Theme);
    crate::ops::theme::open_theme_picker(ctx)
}

fn setup_reset(ctx: &mut Context<AppRoot>) -> Update {
    let Some(snapshot) = ctx
        .state
        .tutorial
        .as_ref()
        .filter(|t| t.stage == TutorialStage::Setup)
        .and_then(|t| t.setup_snapshot.clone())
    else {
        return Update::none();
    };
    if snapshot.matches(&ctx.state.config) {
        return Update::none();
    }
    let mut update = Update::full();
    if ctx.state.config.theme.name != snapshot.theme_name {
        update = update.merge(apply_theme_name(ctx, snapshot.theme_name));
    }
    if ctx.state.config.pane.show_workbar != snapshot.show_workbar
        || ctx.state.config.pane.workbar_at_bottom != snapshot.workbar_at_bottom
    {
        let choice = if !snapshot.show_workbar {
            2
        } else if snapshot.workbar_at_bottom {
            1
        } else {
            0
        };
        apply_workbar_choice(ctx, choice);
    }
    if ctx.state.config.pane.workbar_gap != snapshot.workbar_gap {
        apply_workbar_gap(ctx, snapshot.workbar_gap);
    }
    if ctx.state.config.pane.show_titles != snapshot.show_titles
        || ctx.state.config.pane.titlebar != snapshot.titlebar
    {
        let choice = if !snapshot.show_titles {
            4
        } else {
            PaneTitlebarMode::all()
                .iter()
                .position(|mode| *mode == snapshot.titlebar)
                .unwrap_or(0)
        };
        apply_titlebar_choice(ctx, choice);
    }
    if ctx.state.config.pane.border_mode != snapshot.border_mode {
        apply_border_mode(ctx, snapshot.border_mode);
    }
    if ctx.state.config.nerd_icons != snapshot.nerd_icons {
        apply_nerd_icons(ctx, snapshot.nerd_icons);
    }
    if ctx.state.config.animations.enabled != snapshot.animations_enabled {
        apply_animations_enabled(ctx, snapshot.animations_enabled);
    }
    if ctx.state.config.sounds.enabled != snapshot.sounds_enabled {
        apply_sounds_enabled(ctx, snapshot.sounds_enabled);
        if let Some(tutorial) = ctx.state.tutorial.as_mut() {
            tutorial.sounds_muted_in_setup = false;
        }
    }
    if ctx.state.config.pane.drop_preview != snapshot.drop_preview {
        apply_drop_preview(ctx, snapshot.drop_preview);
    }
    if ctx.state.config.pane.focus_on_hover != snapshot.focus_on_hover {
        apply_focus_on_hover(ctx, snapshot.focus_on_hover);
    }
    update
}

fn skip_task(ctx: &mut Context<AppRoot>) -> Update {
    let Some(tutorial) = ctx.state.tutorial.as_mut() else {
        return Update::none();
    };
    if tutorial.stage != TutorialStage::Practice {
        return Update::none();
    }
    tutorial.celebrating_step = None;
    tutorial.advance_epoch = tutorial.advance_epoch.wrapping_add(1);
    let index = tutorial.active_task;
    if let Some(status) = tutorial.tasks.get_mut(index)
        && *status == TutorialTaskStatus::Pending
    {
        *status = TutorialTaskStatus::Skipped;
    }
    tutorial.last_feedback = None;
    if tutorial.all_tasks_finished() {
        return enter_complete(ctx);
    }
    tutorial.advance_active_task();
    Update::full()
}

fn advance_completed_step(ctx: &mut Context<AppRoot>, epoch: u64) -> Update {
    let has_modal = ctx.state.has_modal_overlay();
    let Some(tutorial) = ctx.state.tutorial.as_mut() else {
        return Update::none();
    };
    if tutorial.stage != TutorialStage::Practice || tutorial.advance_epoch != epoch {
        return Update::none();
    }
    if tutorial.all_tasks_finished() {
        if has_modal {
            // Keep the final step glowing green until the user closes Command Palette / Keybindings
            // instead of clearing `celebrating_step` and collapsing the card mid-modal.
            tutorial.pending_complete = true;
            return Update::full();
        }
        tutorial.celebrating_step = None;
        return enter_complete(ctx);
    }
    tutorial.celebrating_step = None;
    tutorial.advance_active_task();
    Update::full()
}

fn cycle_corner(ctx: &mut Context<AppRoot>) -> Update {
    let Some(tutorial) = ctx.state.tutorial.as_mut() else {
        return Update::none();
    };
    if tutorial.stage != TutorialStage::Practice {
        return Update::none();
    }
    tutorial.corner = tutorial.corner.next();
    Update::full()
}

fn open_settings_from_complete(ctx: &mut Context<AppRoot>) -> Update {
    let _ = close(ctx);
    ctx.state.overlay_return = None;
    crate::actions::execute_action(ctx, crate::input::Action::OpenSettings)
}

fn preference_error(ctx: &mut Context<AppRoot>, err: String) {
    crate::pane::pty_events::notify_on(
        ctx,
        ToastChannel::PreferenceSave,
        Some("Preference not saved".to_string()),
        err,
    );
}

fn active_live_panes(state: &crate::state::State) -> Vec<PaneId> {
    state
        .active_workspace_ref()
        .panes
        .iter()
        .filter(|pane| !pane.closing)
        .map(|pane| pane.id)
        .collect()
}

/// Record an intentional focus switch (keyboard navigation or mouse click/hover) for the dual-mode
/// `SwitchFocus` task. Completes the task once both keyboard and mouse have been tried.
pub(crate) fn note_focus_switch(ctx: &mut Context<AppRoot>, kind: TutorialInputKind) {
    let both_done = {
        let Some(tutorial) = ctx.state.tutorial.as_mut() else {
            return;
        };
        if tutorial.stage != TutorialStage::Practice {
            return;
        }
        tutorial.switch_focus.mark(kind);
        tutorial.switch_focus.both_done()
    };
    if both_done {
        complete_task(ctx, TutorialTask::SwitchFocus);
    }
}

/// Record a real pane rearrangement (keyboard swap/move/float/flip or mouse drag/split resize)
/// for the dual-mode `RearrangePane` task. Completes once both keyboard and mouse have been tried.
pub(crate) fn note_rearrange(ctx: &mut Context<AppRoot>, kind: TutorialInputKind) {
    let both_done = {
        let Some(tutorial) = ctx.state.tutorial.as_mut() else {
            return;
        };
        if tutorial.stage != TutorialStage::Practice {
            return;
        }
        tutorial.rearrange.mark(kind);
        tutorial.rearrange.both_done()
    };
    if both_done {
        complete_task(ctx, TutorialTask::RearrangePane);
    }
}

/// Record a resize gesture (Resize mode, `AdjustRatio`, or mouse split drag) for the Power tour.
pub(crate) fn note_power_resize(ctx: &mut Context<AppRoot>) {
    let both_done = {
        let Some(tutorial) = ctx.state.tutorial.as_mut() else {
            return;
        };
        if tutorial.stage != TutorialStage::Practice || tutorial.track != TutorialTrack::Power {
            return;
        }
        tutorial.power.resized = true;
        tutorial.power.resized && tutorial.power.layouts
    };
    if both_done {
        complete_task(ctx, TutorialTask::ResizeAndLayouts);
    }
}

/// Record cycling or opening the layout picker for the Power tour.
pub(crate) fn note_power_layouts(ctx: &mut Context<AppRoot>) {
    let both_done = {
        let Some(tutorial) = ctx.state.tutorial.as_mut() else {
            return;
        };
        if tutorial.stage != TutorialStage::Practice || tutorial.track != TutorialTrack::Power {
            return;
        }
        tutorial.power.layouts = true;
        tutorial.power.resized && tutorial.power.layouts
    };
    if both_done {
        complete_task(ctx, TutorialTask::ResizeAndLayouts);
    }
}

/// Record floating / un-floating a pane for the Power tour.
pub(crate) fn note_power_float(ctx: &mut Context<AppRoot>) {
    let all_done = {
        let Some(tutorial) = ctx.state.tutorial.as_mut() else {
            return;
        };
        if tutorial.stage != TutorialStage::Practice || tutorial.track != TutorialTrack::Power {
            return;
        }
        tutorial.power.floated = true;
        tutorial.power.floating_all_done()
    };
    if all_done {
        complete_task(ctx, TutorialTask::FloatingPanes);
    }
}

/// Record moving a floating pane via keyboard (`prefix + Shift+h/j/k/l` / arrows) or mouse drag.
pub(crate) fn note_power_float_move(ctx: &mut Context<AppRoot>, kind: TutorialInputKind) {
    let all_done = {
        let Some(tutorial) = ctx.state.tutorial.as_mut() else {
            return;
        };
        if tutorial.stage != TutorialStage::Practice || tutorial.track != TutorialTrack::Power {
            return;
        }
        tutorial.power.floated = true;
        match kind {
            TutorialInputKind::Keyboard => tutorial.power.float_move_key = true,
            TutorialInputKind::Mouse => tutorial.power.float_move_mouse = true,
        }
        tutorial.power.floating_all_done()
    };
    if all_done {
        complete_task(ctx, TutorialTask::FloatingPanes);
    }
}

/// Record pinning / unpinning a floating pane across workspaces for the Power tour.
pub(crate) fn note_power_pin(ctx: &mut Context<AppRoot>) {
    let all_done = {
        let Some(tutorial) = ctx.state.tutorial.as_mut() else {
            return;
        };
        if tutorial.stage != TutorialStage::Practice || tutorial.track != TutorialTrack::Power {
            return;
        }
        tutorial.power.floated = true;
        tutorial.power.pinned = true;
        tutorial.power.floating_all_done()
    };
    if all_done {
        complete_task(ctx, TutorialTask::FloatingPanes);
    }
}

/// Record creating a new sidebar panel (e.g. by dragging a sidebar tab onto a drop zone).
pub(crate) fn note_power_sidebar_panel(ctx: &mut Context<AppRoot>) {
    let all_done = {
        let Some(tutorial) = ctx.state.tutorial.as_mut() else {
            return;
        };
        if tutorial.stage != TutorialStage::Practice || tutorial.track != TutorialTrack::Power {
            return;
        }
        tutorial.power.sidebar_toggled = true;
        tutorial.power.sidebar_panel = true;
        tutorial.power.scratch_sidebar_all_done()
    };
    if all_done {
        complete_task(ctx, TutorialTask::ScratchpadAndSidebar);
    }
}

fn complete_task(ctx: &mut Context<AppRoot>, task: TutorialTask) -> bool {
    let Some(index) = ctx.state.tutorial.as_ref().and_then(|t| t.task_index(task)) else {
        return false;
    };
    let already_done = ctx
        .state
        .tutorial
        .as_ref()
        .is_none_or(|t| t.tasks.get(index) == Some(&TutorialTaskStatus::Done));
    if already_done {
        return false;
    }

    let link = ctx.state.command_link.clone();
    let has_modal = ctx.state.has_modal_overlay();
    if let Some(tutorial) = ctx.state.tutorial.as_mut() {
        tutorial.tasks[index] = TutorialTaskStatus::Done;
        tutorial.last_feedback = Some(task.feedback());
        if index == tutorial.active_task {
            if tutorial.all_tasks_finished() && has_modal {
                // Final step completed while a modal (e.g. Command Palette / Sessions / Extensions)
                // is open: keep the HUD celebrating in place and open Complete once it closes.
                tutorial.celebrating_step = Some(index);
                tutorial.pending_complete = true;
                tutorial.advance_epoch = tutorial.advance_epoch.wrapping_add(1);
            } else if let Some(link) = link {
                tutorial.celebrating_step = Some(index);
                tutorial.advance_epoch = tutorial.advance_epoch.wrapping_add(1);
                let epoch = tutorial.advance_epoch;
                link.send_after(
                    STEP_ADVANCE_DELAY,
                    crate::Msg::Tutorial(TutorialMsg::AdvanceCompletedStep { epoch }),
                );
            } else {
                tutorial.celebrating_step = None;
                tutorial.advance_active_task();
            }
        } else if tutorial.celebrating_step.is_none() {
            tutorial.advance_active_task();
        }
    }
    crate::ops::sound::tutorial_cue(ctx, crate::platform::sound::Cue::Done);
    true
}

fn note_discovery(ctx: &mut Context<AppRoot>, kind: TutorialDiscoveryKind) -> bool {
    let (marked, both_done) = {
        let Some(tutorial) = ctx.state.tutorial.as_mut() else {
            return false;
        };
        if tutorial.stage != TutorialStage::Practice {
            return false;
        }
        let marked = tutorial.discovery.mark(kind);
        (marked, tutorial.discovery.both_done())
    };
    let completed = if both_done {
        complete_task(ctx, TutorialTask::OpenPalette)
    } else {
        false
    };
    marked || completed
}

/// Watch real workspace state while the non-modal practice HUD is open and check off tasks live.
///
/// Called once at the tail of `update` — costs a single `Option` check when no tutorial is active.
pub(crate) fn observe_practice(ctx: &mut Context<AppRoot>) -> bool {
    let track = match ctx.state.tutorial.as_ref() {
        Some(tutorial) if tutorial.stage == TutorialStage::Practice => tutorial.track,
        _ => return false,
    };

    let live_panes = active_live_panes(&ctx.state);
    let focused = ctx.state.focused_pane();
    let has_modal = ctx.state.has_modal_overlay();

    let mut changed = match track {
        TutorialTrack::Basics => observe_basics_practice(ctx, &live_panes),
        TutorialTrack::Power => observe_power_practice(ctx),
    };

    let Some(tutorial) = ctx.state.tutorial.as_mut() else {
        return changed;
    };
    tutorial.known_panes = live_panes;
    tutorial.last_focused_pane = focused;

    // Once every task is finished, move to Complete — waiting while a modal (such as Command
    // Palette, Sessions, or Extensions) is open, then transitioning cleanly as soon as it closes.
    if tutorial.all_tasks_finished() {
        if has_modal {
            tutorial.pending_complete = true;
        } else if tutorial.pending_complete || tutorial.celebrating_step.is_none() {
            tutorial.stage = TutorialStage::Complete;
            tutorial.celebrating_step = None;
            tutorial.pending_complete = false;
            ctx.state.commands_dirty = true;
            request_card_answer_focus(ctx);
            changed = true;
        }
    }

    changed
}

fn observe_basics_practice(ctx: &mut Context<AppRoot>, live_panes: &[PaneId]) -> bool {
    let palette_open = ctx.state.show_palette;
    let keybindings_open = ctx.state.keybindings.is_some();
    let known_panes = {
        let Some(tutorial) = ctx.state.tutorial.as_ref() else {
            return false;
        };
        tutorial.known_panes.clone()
    };

    let mut changed = false;

    // 1. Detect newly spawned panes.
    let spawned = live_panes.iter().any(|id| !known_panes.contains(id));
    if spawned {
        changed |= complete_task(ctx, TutorialTask::SpawnPane);
    }

    // 2. Detect closed panes.
    let closed = known_panes.iter().any(|id| !live_panes.contains(id));
    if closed {
        changed |= complete_task(ctx, TutorialTask::ClosePane);
    }

    // 3. Detect opening Command Palette and Keybindings (both sub-checks for the final task).
    if palette_open {
        changed |= note_discovery(ctx, TutorialDiscoveryKind::Palette);
    }
    if keybindings_open {
        changed |= note_discovery(ctx, TutorialDiscoveryKind::Keybindings);
    }

    changed
}

fn observe_power_practice(ctx: &mut Context<AppRoot>) -> bool {
    let active_workspace = ctx.state.current().active_workspace;
    let layout_picker_open = ctx.state.show_layout_picker;
    let any_minimized = ctx
        .state
        .active_workspace_ref()
        .panes
        .iter()
        .any(|pane| pane.minimized && !pane.closing);
    let scratch_open = ctx.state.scratch_visible;
    let sidebar_shown = ctx.state.sidebar.shown;
    let copy_or_hint = ctx.state.copy_mode.is_some() || ctx.state.hint_mode.is_some();
    let sessions_open = ctx.state.show_session_picker;
    let extensions_open = ctx.state.extensions.is_some();

    let (
        ws_done,
        ws_marked,
        resize_done,
        resize_marked,
        float_done,
        float_marked,
        scratch_sidebar_done,
        scratch_sidebar_marked,
        sess_ext_done,
        sess_ext_marked,
    ) = {
        let Some(tutorial) = ctx.state.tutorial.as_mut() else {
            return false;
        };
        let p = &mut tutorial.power;

        let mut ws_marked = false;
        if active_workspace != p.home_workspace && !p.left_home {
            p.left_home = true;
            ws_marked = true;
        }
        if p.left_home && active_workspace == p.home_workspace && !p.returned_home {
            p.returned_home = true;
            ws_marked = true;
        }
        let ws_done = p.left_home && p.returned_home;

        // `resized` is only recorded on an actual resize action (resize keys in Resize mode,
        // `AdjustRatio`, or pointer split/corner resize), never merely for entering Resize mode.
        let mut resize_marked = false;
        if layout_picker_open && !p.layouts {
            p.layouts = true;
            resize_marked = true;
        }
        let resize_done = p.resized && p.layouts;

        let mut float_marked = false;
        if any_minimized && !p.minimized {
            p.floated = true;
            p.minimized = true;
            float_marked = true;
        }
        let float_done = p.floating_all_done();

        let mut scratch_sidebar_marked = false;
        if scratch_open && !p.scratchpad {
            p.scratchpad = true;
            scratch_sidebar_marked = true;
        }
        if sidebar_shown != p.initial_sidebar_shown && !p.sidebar_toggled {
            p.sidebar_toggled = true;
            scratch_sidebar_marked = true;
        }
        let scratch_sidebar_done = p.scratch_sidebar_all_done();

        let mut sess_ext_marked = false;
        if sessions_open && !p.sessions {
            p.sessions = true;
            sess_ext_marked = true;
        }
        if extensions_open && !p.extensions {
            p.extensions = true;
            sess_ext_marked = true;
        }
        let sess_ext_done = p.sessions && p.extensions;

        (
            ws_done,
            ws_marked,
            resize_done,
            resize_marked,
            float_done,
            float_marked,
            scratch_sidebar_done,
            scratch_sidebar_marked,
            sess_ext_done,
            sess_ext_marked,
        )
    };

    let mut changed =
        ws_marked || resize_marked || float_marked || scratch_sidebar_marked || sess_ext_marked;
    if ws_done {
        changed |= complete_task(ctx, TutorialTask::SwitchWorkspace);
    }
    if resize_done {
        changed |= complete_task(ctx, TutorialTask::ResizeAndLayouts);
    }
    if float_done {
        changed |= complete_task(ctx, TutorialTask::FloatingPanes);
    }
    if scratch_sidebar_done {
        changed |= complete_task(ctx, TutorialTask::ScratchpadAndSidebar);
    }
    if copy_or_hint {
        changed |= complete_task(ctx, TutorialTask::CopyAndHints);
    }
    if sess_ext_done {
        changed |= complete_task(ctx, TutorialTask::SessionsAndExtensions);
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_welcome_waits_for_one_client_to_claim_it() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path()).unwrap();

        // Nothing is due before a first install wrote the pending marker.
        assert!(!due_in(root.path(), false));
        assert!(due_in(root.path(), true));
        // A client that quit before showing it leaves it for the next launch.
        assert!(due_in(root.path(), false));
        assert!(claim_in(root.path()));
        assert!(!claim_in(root.path()));
        assert!(!due_in(root.path(), false));
    }
}

#[cfg(test)]
mod app_tests {
    use super::*;
    use crate::Msg;
    use crate::input::Action;
    use crate::state::{OverlayOrigin, Pane, TutorialCorner};
    use std::str::FromStr;
    use std::sync::{Mutex, MutexGuard};
    use tui_lipan::TestBackend;

    /// Every test here shares this process's scratch state directory, and with it the one pending
    /// file.
    static PENDING: Mutex<()> = Mutex::new(());

    fn pending_welcome() -> MutexGuard<'static, ()> {
        let guard = PENDING
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        crate::test_support::isolate_user_dirs();
        let env = crate::platform::paths::PlatformEnv::from_process();
        let state_dir = crate::platform::paths::state_dir_if_available(&env).unwrap();
        fs::create_dir_all(&state_dir).unwrap();
        assert!(due_in(&state_dir, true));
        guard
    }

    fn backend() -> TestBackend<AppRoot> {
        let mut backend = TestBackend::new(AppRoot::default());
        backend.set_viewport(Rect {
            x: 0,
            y: 0,
            w: 110,
            h: 40,
        });
        let state = backend.state_mut();
        state.config.animations.picker = crate::layout::anim::PickerAnimationStyle::Off;
        state.welcome_due = true;
        backend
    }

    fn frame(backend: &mut TestBackend<AppRoot>) -> String {
        backend.render();
        backend.capture_frame().to_fixed_grid_lines().join("\n")
    }

    fn press(backend: &mut TestBackend<AppRoot>, code: KeyCode) {
        backend.render();
        backend
            .send_key(KeyEvent::new(code, KeyMods::NONE))
            .unwrap();
    }

    fn tour_reminder(backend: &TestBackend<AppRoot>) -> Option<String> {
        backend
            .state()
            .replaceable_toasts
            .get(&crate::pane::pty_events::ToastKey::Channel(
                ToastChannel::TourReminder,
            ))
            .map(|toast| toast.content().to_string())
    }

    #[test]
    fn the_welcome_waits_for_a_session_and_a_free_screen_then_shows_once() {
        crate::test_support::on_large_stack(|| {
            let _pending = pending_welcome();
            let mut backend = backend();
            backend.dispatch(Msg::RefreshPaintLayers).unwrap();
            assert!(
                !backend.state().tutorial_modal_open(),
                "nothing shows while the user is still choosing a session"
            );

            backend.state_mut().current_mut().session_attached = true;
            backend.state_mut().show_palette = true;
            backend.dispatch(Msg::RefreshPaintLayers).unwrap();
            assert!(
                !backend.state().tutorial_modal_open(),
                "an open dialog keeps the screen"
            );

            backend.dispatch(Msg::ClosePalette).unwrap();
            assert!(backend.state().tutorial_modal_open());
            assert_eq!(backend.state().modal_overlay(), Some("welcome"));

            backend.render();
            backend
                .send_key(KeyEvent::new(KeyCode::Esc, KeyMods::NONE))
                .unwrap();
            assert!(!backend.state().tutorial_active());
            let reminder = tour_reminder(&backend).expect("skipping leaves a way back");
            assert!(reminder.contains("Ctrl+A p"), "{reminder}");

            // The toast's click starts the tour, and the toast has nothing left to say.
            backend
                .dispatch(Msg::Tutorial(TutorialMsg::StartFromReminder))
                .unwrap();
            assert_eq!(
                backend.state().tutorial.as_ref().map(|t| t.stage),
                Some(TutorialStage::Setup)
            );
            assert!(tour_reminder(&backend).is_none());
            backend.dispatch(Msg::CloseWelcome).unwrap();

            // Whoever opened the card themselves knows where to find it.
            backend
                .dispatch(Msg::RunAction(Action::OpenTutorial))
                .unwrap();
            press(&mut backend, KeyCode::Esc);
            assert!(!backend.state().tutorial_active());
            assert!(tour_reminder(&backend).is_none());

            // Another client starting alongside finds the welcome already taken.
            let mut other = self::backend();
            other.state_mut().current_mut().session_attached = true;
            other.dispatch(Msg::RefreshPaintLayers).unwrap();
            assert!(!other.state().tutorial_active());
            assert!(!other.state().welcome_due);
        });
    }

    /// The answers are the point of both cards, so no terminal size may push them off the card.
    #[test]
    fn the_cards_keep_their_answers_on_small_screens() {
        crate::test_support::on_large_stack(|| {
            let _pending = pending_welcome();
            let mut backend = backend();
            backend.state_mut().config.animations.enabled = false;
            backend.state_mut().current_mut().session_attached = true;
            for (w, h) in [(140, 42), (80, 24), (78, 23), (77, 22), (60, 16)] {
                backend.set_viewport(Rect { x: 0, y: 0, w, h });
                backend
                    .dispatch(Msg::RunAction(Action::OpenTutorial))
                    .unwrap();
                let shown = frame(&mut backend);
                for text in ["Take the tour.", "Skip for now", "Start the tour"] {
                    assert!(shown.contains(text), "{text} at {w}x{h}:\n{shown}");
                }
                assert_eq!(shown.contains("▀"), w >= 78 && h >= 23, "{w}x{h}:\n{shown}");

                backend
                    .dispatch(Msg::Tutorial(TutorialMsg::FinishPractice))
                    .unwrap();
                let shown = frame(&mut backend);
                for text in ["Part 1 of 2 done", "Start working", "Continue to part 2"] {
                    assert!(shown.contains(text), "{text} at {w}x{h}:\n{shown}");
                }
            }
        });
    }

    #[test]
    fn the_welcome_explains_the_words_and_shows_the_keys_as_bound() {
        crate::test_support::on_large_stack(|| {
            let _pending = pending_welcome();
            let mut backend = backend();
            // An unbound command takes no row rather than naming a key that does nothing.
            backend
                .state_mut()
                .config
                .key_overrides
                .insert("close".to_string(), Vec::new());
            // A key moved off the prefix keeps its whole chord; one moved within it shows its key.
            backend.state_mut().config.key_overrides.insert(
                "command-palette".to_string(),
                vec![tui_lipan::KeyBinding::from_str("alt-o").unwrap()],
            );
            backend.state_mut().config.key_overrides.insert(
                "help".to_string(),
                vec![tui_lipan::KeyBinding::from_str("ctrl-a i").unwrap()],
            );
            backend.state_mut().commands_dirty = true;
            backend.state_mut().current_mut().session_attached = true;
            backend.dispatch(Msg::RefreshPaintLayers).unwrap();
            assert!(frame(&mut backend).contains("Welcome to rozi"));
            press(&mut backend, KeyCode::Char('w'));

            for (width, height) in [(140, 42), (90, 40)] {
                backend.set_viewport(Rect {
                    x: 0,
                    y: 0,
                    w: width,
                    h: height,
                });
                let shown = frame(&mut backend);
                let row = |key: &str, does: &str| {
                    shown
                        .lines()
                        .any(|line| line.contains(&format!(" {key} ")) && line.contains(does))
                };
                for word in ["session", "ephemeral", "pane", "workspace"] {
                    assert!(shown.contains(&format!(" {word} ")), "{word}:\n{shown}");
                }
                assert!(
                    shown.contains("Keyboard: tap Ctrl+A, then a key below"),
                    "{shown}"
                );
                assert!(shown.contains("(pause for hints)"), "{shown}");
                assert!(shown.contains("hold Alt+key."), "{shown}");
                assert!(shown.contains("Mouse: point or click to focus"), "{shown}");
                assert!(shown.contains("Ctrl+RMB for menu"), "{shown}");
                assert!(shown.contains("capital hints mean Shift"), "{shown}");
                assert!(row("Enter", "open a new pane"), "{shown}");
                assert!(row("h j k l", "move between panes"), "{shown}");
                assert!(row("1-9", "switch workspace"), "{shown}");
                assert!(row("s", "pick a session"), "{shown}");
                assert!(row("Alt+O", "find any command"), "{shown}");
                assert!(row("i", "see every key"), "{shown}");
                assert!(!shown.contains("close current pane"), "{shown}");
            }
            press(&mut backend, KeyCode::Esc);
            assert_eq!(
                backend.state().tutorial.as_ref().map(|t| t.stage),
                Some(TutorialStage::Welcome),
                "leaving the words returns to the question"
            );
        });
    }

    /// The held modifier and the which-key strip are mentioned only while the config has them on.
    #[test]
    fn the_welcome_leaves_out_shortcuts_that_are_turned_off() {
        crate::test_support::on_large_stack(|| {
            let _pending = pending_welcome();
            let mut backend = backend();
            let input = &mut backend.state_mut().config.input;
            input.modifier_shortcuts = false;
            input.which_key = crate::config::WhichKey::Off;
            backend.state_mut().commands_dirty = true;
            backend.state_mut().current_mut().session_attached = true;
            backend.dispatch(Msg::RefreshPaintLayers).unwrap();
            press(&mut backend, KeyCode::Char('w'));

            let shown = frame(&mut backend);
            assert!(
                shown.contains("Keyboard: tap Ctrl+A, then a key below"),
                "{shown}"
            );
            assert!(!shown.contains("hold Alt"), "{shown}");
            assert!(!shown.contains("pause for hints"), "{shown}");
        });
    }

    #[test]
    fn setup_applies_preferences_live_and_supports_reset_and_theme_picker_return() {
        crate::test_support::on_large_stack(|| {
            let _pending = pending_welcome();
            let mut backend = backend();
            backend.state_mut().current_mut().session_attached = true;
            backend.dispatch(Msg::RefreshPaintLayers).unwrap();
            backend.render();

            // Enter on Welcome starts Quick setup with a 3-pane virtual preview backdrop.
            backend
                .send_key(KeyEvent::new(KeyCode::Enter, KeyMods::NONE))
                .unwrap();
            assert_eq!(
                backend.state().tutorial.as_ref().map(|t| t.stage),
                Some(TutorialStage::Setup)
            );
            assert!(backend.state().tutorial_previews_workspace());
            assert_eq!(
                backend
                    .state()
                    .tutorial_preview
                    .as_ref()
                    .map(|ws| ws.panes.len()),
                Some(3)
            );
            let setup_frame = frame(&mut backend);
            assert!(setup_frame.contains("Quick setup"), "{setup_frame}");
            assert!(setup_frame.contains("Appearance"), "{setup_frame}");
            assert!(setup_frame.contains("Workbar"), "{setup_frame}");
            assert!(setup_frame.contains("Mouse & Drag"), "{setup_frame}");
            assert!(setup_frame.contains("Nerd icons"), "{setup_frame}");
            assert!(setup_frame.contains("Animations"), "{setup_frame}");
            assert!(setup_frame.contains("Drop preview"), "{setup_frame}");
            assert!(setup_frame.contains("Focus on hover"), "{setup_frame}");
            // Real 3-pane preview content is visible behind Quick setup.
            assert!(setup_frame.contains("server"), "{setup_frame}");

            // Row 0: Theme -> cycle right.
            let initial_theme = backend.state().config.theme.name.clone();
            let initial_nerd = backend.state().config.nerd_icons;
            let initial_anim = backend.state().config.animations.enabled;
            backend
                .send_key(KeyEvent::new(KeyCode::Right, KeyMods::NONE))
                .unwrap();
            assert_ne!(backend.state().config.theme.name, initial_theme);

            // Row 1: Borders -> Merged.
            backend
                .send_key(KeyEvent::new(KeyCode::Down, KeyMods::NONE))
                .unwrap();
            backend
                .send_key(KeyEvent::new(KeyCode::Right, KeyMods::NONE))
                .unwrap();
            assert_eq!(
                backend.state().config.pane.border_mode,
                PaneBorderMode::Merged
            );

            // Row 2: Titlebar -> Border.
            backend
                .send_key(KeyEvent::new(KeyCode::Down, KeyMods::NONE))
                .unwrap();
            backend
                .send_key(KeyEvent::new(KeyCode::Right, KeyMods::NONE))
                .unwrap();
            assert_eq!(
                backend.state().config.pane.titlebar,
                PaneTitlebarMode::Border
            );

            // Row 3: Nerd icons -> toggle.
            backend
                .send_key(KeyEvent::new(KeyCode::Down, KeyMods::NONE))
                .unwrap();
            backend
                .send_key(KeyEvent::new(KeyCode::Enter, KeyMods::NONE))
                .unwrap();
            assert_eq!(backend.state().config.nerd_icons, !initial_nerd);

            // Row 4: Animations -> toggle.
            backend
                .send_key(KeyEvent::new(KeyCode::Down, KeyMods::NONE))
                .unwrap();
            backend
                .send_key(KeyEvent::new(KeyCode::Enter, KeyMods::NONE))
                .unwrap();
            assert_eq!(backend.state().config.animations.enabled, !initial_anim);

            // Row 5: Sounds -> enable.
            let initial_sounds = backend.state().config.sounds.enabled;
            backend
                .send_key(KeyEvent::new(KeyCode::Down, KeyMods::NONE))
                .unwrap();
            backend
                .send_key(KeyEvent::new(KeyCode::Enter, KeyMods::NONE))
                .unwrap();
            assert_eq!(backend.state().config.sounds.enabled, !initial_sounds);

            // Row 6: Workbar position -> Bottom.
            backend
                .send_key(KeyEvent::new(KeyCode::Down, KeyMods::NONE))
                .unwrap();
            backend
                .send_key(KeyEvent::new(KeyCode::Right, KeyMods::NONE))
                .unwrap();
            assert!(backend.state().config.pane.show_workbar);
            assert!(backend.state().config.pane.workbar_at_bottom);

            // Row 6: Workbar gap -> disable.
            backend
                .send_key(KeyEvent::new(KeyCode::Down, KeyMods::NONE))
                .unwrap();
            backend
                .send_key(KeyEvent::new(KeyCode::Enter, KeyMods::NONE))
                .unwrap();
            assert!(!backend.state().config.pane.workbar_gap);

            // Row 7: Drop preview -> enable.
            backend
                .send_key(KeyEvent::new(KeyCode::Down, KeyMods::NONE))
                .unwrap();
            backend
                .send_key(KeyEvent::new(KeyCode::Enter, KeyMods::NONE))
                .unwrap();
            assert!(backend.state().config.pane.drop_preview);

            // Row 8: Focus on hover -> disable.
            backend
                .send_key(KeyEvent::new(KeyCode::Down, KeyMods::NONE))
                .unwrap();
            backend
                .send_key(KeyEvent::new(KeyCode::Char(' '), KeyMods::NONE))
                .unwrap();
            assert!(!backend.state().config.pane.focus_on_hover);

            // Open full Theme picker with `t`: 3-pane preview stays alive behind it, and cancel
            // returns straight back to Setup.
            backend.render();
            backend
                .send_key(KeyEvent::new(KeyCode::Char('t'), KeyMods::NONE))
                .unwrap();
            assert!(backend.state().show_theme_picker);
            assert_eq!(
                backend.state().overlay_return,
                Some(OverlayOrigin::TutorialSetup)
            );
            assert!(!backend.state().tutorial_modal_open());
            assert!(backend.state().tutorial_preview.is_some());

            backend.dispatch(Msg::CloseThemePicker).unwrap();
            assert!(!backend.state().show_theme_picker);
            assert!(backend.state().tutorial_modal_open());
            assert_eq!(
                backend.state().tutorial.as_ref().map(|t| t.stage),
                Some(TutorialStage::Setup)
            );

            // Reset restores all modified setup settings cleanly.
            backend.render();
            backend
                .send_key(KeyEvent::new(KeyCode::Char('r'), KeyMods::NONE))
                .unwrap();
            assert_eq!(backend.state().config.theme.name, initial_theme);
            assert!(!backend.state().config.pane.workbar_at_bottom);
            assert!(backend.state().config.pane.workbar_gap);
            assert_eq!(backend.state().config.pane.titlebar, PaneTitlebarMode::Bar);
            assert_eq!(
                backend.state().config.pane.border_mode,
                PaneBorderMode::Separate
            );
            assert_eq!(backend.state().config.nerd_icons, initial_nerd);
            assert_eq!(backend.state().config.animations.enabled, initial_anim);
            assert_eq!(backend.state().config.sounds.enabled, initial_sounds);
            assert!(!backend.state().config.pane.drop_preview);
            assert!(backend.state().config.pane.focus_on_hover);

            // Continuing to Practice drops the virtual preview workspace cleanly.
            backend
                .send_key(KeyEvent::new(KeyCode::Tab, KeyMods::NONE))
                .unwrap();
            assert_eq!(
                backend.state().tutorial.as_ref().map(|t| t.stage),
                Some(TutorialStage::Practice)
            );
            assert!(backend.state().tutorial_preview.is_none());
        });
    }

    #[test]
    fn setup_multi_option_rows_open_choice_subpicker_and_esc_asks_confirmation() {
        crate::test_support::on_large_stack(|| {
            let _pending = pending_welcome();
            let mut backend = backend();
            backend.state_mut().current_mut().session_attached = true;
            backend.dispatch(Msg::RefreshPaintLayers).unwrap();
            backend.render();

            // Enter Quick setup.
            backend
                .send_key(KeyEvent::new(KeyCode::Enter, KeyMods::NONE))
                .unwrap();
            backend.render();

            // Move to Borders… (Row 1) and press Enter -> opens nested choice sub-picker.
            backend
                .send_key(KeyEvent::new(KeyCode::Down, KeyMods::NONE))
                .unwrap();
            backend
                .send_key(KeyEvent::new(KeyCode::Enter, KeyMods::NONE))
                .unwrap();
            assert_eq!(
                backend
                    .state()
                    .tutorial
                    .as_ref()
                    .and_then(|t| t.setup_choice.as_ref())
                    .map(|c| (c.row, c.title)),
                Some((TutorialSetupRow::Borders, "Mode"))
            );
            let choice_frame = frame(&mut backend);
            assert!(choice_frame.contains("Separate"), "{choice_frame}");
            assert!(choice_frame.contains("Merged"), "{choice_frame}");
            assert!(choice_frame.contains("current"), "{choice_frame}");

            // Down previews Merged live, Esc cancels and restores Separate.
            backend
                .send_key(KeyEvent::new(KeyCode::Down, KeyMods::NONE))
                .unwrap();
            assert_eq!(
                backend.state().config.pane.border_mode,
                PaneBorderMode::Merged
            );
            backend
                .send_key(KeyEvent::new(KeyCode::Esc, KeyMods::NONE))
                .unwrap();
            assert!(
                backend
                    .state()
                    .tutorial
                    .as_ref()
                    .unwrap()
                    .setup_choice
                    .is_none()
            );
            assert_eq!(
                backend.state().config.pane.border_mode,
                PaneBorderMode::Separate
            );

            // Move to Titlebar… (Row 2), open sub-picker, pick Border (Enter commits).
            backend.render();
            backend
                .send_key(KeyEvent::new(KeyCode::Down, KeyMods::NONE))
                .unwrap();
            backend
                .send_key(KeyEvent::new(KeyCode::Enter, KeyMods::NONE))
                .unwrap();
            backend.render();
            backend
                .send_key(KeyEvent::new(KeyCode::Down, KeyMods::NONE))
                .unwrap();
            backend
                .send_key(KeyEvent::new(KeyCode::Enter, KeyMods::NONE))
                .unwrap();
            assert!(
                backend
                    .state()
                    .tutorial
                    .as_ref()
                    .unwrap()
                    .setup_choice
                    .is_none()
            );
            assert_eq!(
                backend.state().config.pane.titlebar,
                PaneTitlebarMode::Border
            );

            // Pressing Esc in Quick setup must NOT close silently — it opens confirmation.
            backend.render();
            backend
                .send_key(KeyEvent::new(KeyCode::Esc, KeyMods::NONE))
                .unwrap();
            assert!(backend.state().tutorial_active());
            assert!(backend.state().tutorial.as_ref().unwrap().confirm_close);
            let confirm_frame = frame(&mut backend);
            assert!(
                confirm_frame.contains("Leave quick setup?"),
                "{confirm_frame}"
            );
            assert!(confirm_frame.contains("Keep going"), "{confirm_frame}");
            assert!(confirm_frame.contains("Leave tour"), "{confirm_frame}");

            // Esc on confirmation returns to Quick setup without leaving.
            backend
                .send_key(KeyEvent::new(KeyCode::Esc, KeyMods::NONE))
                .unwrap();
            assert!(backend.state().tutorial_active());
            assert!(!backend.state().tutorial.as_ref().unwrap().confirm_close);

            // Esc again, then Enter confirms Leave tour and closes cleanly.
            backend.render();
            backend
                .send_key(KeyEvent::new(KeyCode::Esc, KeyMods::NONE))
                .unwrap();
            backend.render();
            backend
                .send_key(KeyEvent::new(KeyCode::Enter, KeyMods::NONE))
                .unwrap();
            assert!(!backend.state().tutorial_active());
            assert!(backend.state().tutorial_preview.is_none());
        });
    }

    #[test]
    fn practice_hud_is_non_modal_and_tracks_real_pane_actions() {
        crate::test_support::on_large_stack(|| {
            let _pending = pending_welcome();
            let mut backend = backend();
            {
                let state = backend.state_mut();
                state.current_mut().session_attached = true;
                state.current_mut().workspaces[0].panes.push(Pane::new(
                    1,
                    100,
                    tui_lipan::FloatRect::default(),
                ));
                state.current_mut().focused_pane = Some(1);
            }
            backend.dispatch(Msg::RefreshPaintLayers).unwrap();
            backend
                .dispatch(Msg::Tutorial(TutorialMsg::StartPractice))
                .unwrap();

            // Practice HUD is non-modal: commands stay active and the HUD renders in the corner.
            assert_eq!(backend.state().modal_overlay(), None);
            assert!(crate::commands::commands_active(backend.state()));
            let hud = frame(&mut backend);
            assert!(hud.contains("rozi tour"), "{hud}");
            assert!(hud.contains("Open a second pane"), "{hud}");
            assert!(hud.contains("Ctrl+RMB → Split right / down"), "{hud}");
            // Detach the async timer link so this 5-step flow advances synchronously without sleeping;
            // the timed celebration hold is covered by `practice_holds_completed_step_for_celebration_plays_sound_and_advances_on_epoch`.
            backend.state_mut().command_link = None;

            // Task 1: Spawning a second pane (and focusing it) checks off SpawnPane only, NOT SwitchFocus.
            {
                let state = backend.state_mut();
                state.current_mut().workspaces[0].panes.push(Pane::new(
                    2,
                    100,
                    tui_lipan::FloatRect::default(),
                ));
                state.current_mut().workspaces[0].tile_tree = Some(DwindleTree::Split {
                    axis: SplitAxis::Horizontal,
                    ratio: 0.5,
                    first: Box::new(DwindleTree::Leaf(1)),
                    second: Box::new(DwindleTree::Leaf(2)),
                });
                state.current_mut().focused_pane = Some(2);
            }
            backend.dispatch(Msg::RefreshPaintLayers).unwrap();
            let tutorial = backend.state().tutorial.as_ref().unwrap();
            assert_eq!(
                tutorial.tasks[TutorialTask::SpawnPane.index()],
                TutorialTaskStatus::Done
            );
            assert_eq!(
                tutorial.tasks[TutorialTask::SwitchFocus.index()],
                TutorialTaskStatus::Pending,
                "auto-focusing a newly spawned pane must not falsely complete SwitchFocus"
            );
            assert_eq!(tutorial.current_task(), TutorialTask::SwitchFocus);

            // Task 2: SwitchFocus requires BOTH mouse (click/hover) and keyboard focus sub-checks.
            backend.dispatch(Msg::FocusPane(1)).unwrap();
            let tutorial = backend.state().tutorial.as_ref().unwrap();
            assert!(tutorial.switch_focus.mouse);
            assert!(!tutorial.switch_focus.key);
            assert_eq!(
                tutorial.tasks[TutorialTask::SwitchFocus.index()],
                TutorialTaskStatus::Pending,
                "mouse alone only completes the Mouse sub-check"
            );
            let partial_switch_hud = frame(&mut backend);
            assert!(
                partial_switch_hud.contains("✓ Mouse") && partial_switch_hud.contains("○ Key"),
                "{partial_switch_hud}"
            );

            backend
                .dispatch(Msg::RunAction(Action::CycleFocus(true)))
                .unwrap();
            let tutorial = backend.state().tutorial.as_ref().unwrap();
            assert!(tutorial.switch_focus.both_done());
            assert_eq!(
                tutorial.tasks[TutorialTask::SwitchFocus.index()],
                TutorialTaskStatus::Done
            );
            assert_eq!(tutorial.current_task(), TutorialTask::RearrangePane);

            // Task 3: RearrangePane requires BOTH keyboard (swap/move/flip) and mouse (drag/resize).
            backend.dispatch(Msg::RunAction(Action::FlipSplit)).unwrap();
            let tutorial = backend.state().tutorial.as_ref().unwrap();
            assert!(tutorial.rearrange.key);
            assert!(!tutorial.rearrange.mouse);
            assert_eq!(
                tutorial.tasks[TutorialTask::RearrangePane.index()],
                TutorialTaskStatus::Pending,
                "keyboard alone only completes the Key sub-check"
            );
            let partial_rearrange_hud = frame(&mut backend);
            assert!(
                partial_rearrange_hud.contains("✓ Key")
                    && partial_rearrange_hud.contains("○ Mouse")
                    && partial_rearrange_hud.contains("Shift"),
                "{partial_rearrange_hud}"
            );

            // FlipSplit flipped the Horizontal split into Vertical (horizontal = false).
            backend
                .dispatch(Msg::BeginResizeSplit(1, false, 40, 10))
                .unwrap();
            backend.dispatch(Msg::EndResizeSplit).unwrap();
            let tutorial = backend.state().tutorial.as_ref().unwrap();
            assert!(tutorial.rearrange.both_done());
            assert_eq!(
                tutorial.tasks[TutorialTask::RearrangePane.index()],
                TutorialTaskStatus::Done
            );
            assert_eq!(tutorial.current_task(), TutorialTask::ClosePane);

            // Task 4: Closing pane 2 completes ClosePane.
            {
                let state = backend.state_mut();
                state.current_mut().workspaces[0]
                    .panes
                    .retain(|pane| pane.id != 2);
                state.current_mut().focused_pane = Some(1);
            }
            backend.dispatch(Msg::RefreshPaintLayers).unwrap();
            let tutorial = backend.state().tutorial.as_ref().unwrap();
            assert_eq!(
                tutorial.tasks[TutorialTask::ClosePane.index()],
                TutorialTaskStatus::Done
            );
            assert_eq!(tutorial.current_task(), TutorialTask::OpenPalette);

            // Task 5: OpenPalette requires BOTH Command Palette and Keybindings sub-checks.
            backend
                .dispatch(Msg::RunAction(Action::TogglePalette))
                .unwrap();
            assert!(backend.state().show_palette);
            let tutorial = backend.state().tutorial.as_ref().unwrap();
            assert!(tutorial.discovery.palette);
            assert!(!tutorial.discovery.keybindings);
            assert_eq!(
                tutorial.tasks[TutorialTask::OpenPalette.index()],
                TutorialTaskStatus::Pending,
                "opening Command Palette alone only completes the Palette sub-check"
            );
            backend.dispatch(Msg::ClosePalette).unwrap();
            let partial_discovery_hud = frame(&mut backend);
            assert!(
                partial_discovery_hud.contains("✓ Palette")
                    && partial_discovery_hud.contains("○ Keys")
                    && partial_discovery_hud.contains("customized"),
                "{partial_discovery_hud}"
            );

            // Opening Keybindings completes the second sub-check and holds Complete while open.
            backend
                .dispatch(Msg::RunAction(Action::ToggleHelp))
                .unwrap();
            assert!(backend.state().keybindings.is_some());
            let tutorial = backend.state().tutorial.as_ref().unwrap();
            assert!(tutorial.discovery.both_done());
            assert_eq!(
                tutorial.tasks[TutorialTask::OpenPalette.index()],
                TutorialTaskStatus::Done
            );
            assert_eq!(tutorial.stage, TutorialStage::Practice);
            assert!(tutorial.pending_complete);

            // Closing Keybindings transitions smoothly into the Complete summary modal.
            backend.dispatch(Msg::CloseHelp).unwrap();
            assert_eq!(
                backend.state().tutorial.as_ref().map(|t| t.stage),
                Some(TutorialStage::Complete)
            );
            let done_frame = frame(&mut backend);
            assert!(done_frame.contains("Part 1 of 2 done"), "{done_frame}");
            assert!(done_frame.contains("all 5 tried live"), "{done_frame}");

            // `Enter` goes on to part 2, and the other answer gets to work.
            press(&mut backend, KeyCode::Enter);
            assert_eq!(
                backend.state().tutorial.as_ref().map(|t| t.track),
                Some(TutorialTrack::Power)
            );
            backend
                .dispatch(Msg::Tutorial(TutorialMsg::StartPractice))
                .unwrap();
            backend
                .dispatch(Msg::Tutorial(TutorialMsg::FinishPractice))
                .unwrap();
            press(&mut backend, KeyCode::Left);
            press(&mut backend, KeyCode::Enter);
            assert!(!backend.state().tutorial_active());
        });
    }

    #[test]
    fn practice_hud_skip_corner_compact_and_reopen_via_action() {
        crate::test_support::on_large_stack(|| {
            let _pending = pending_welcome();
            let mut backend = backend();
            backend.state_mut().welcome_due = false;
            backend.state_mut().current_mut().session_attached = true;

            // Can be re-opened anytime via Action::OpenTutorial.
            backend
                .dispatch(Msg::RunAction(Action::OpenTutorial))
                .unwrap();
            assert_eq!(
                backend.state().tutorial.as_ref().map(|t| t.stage),
                Some(TutorialStage::Welcome)
            );

            // Jump straight to practice and cycle corners cleanly.
            backend
                .dispatch(Msg::Tutorial(TutorialMsg::StartPractice))
                .unwrap();
            assert_eq!(
                backend.state().tutorial.as_ref().map(|t| t.corner),
                Some(TutorialCorner::BottomRight)
            );
            backend
                .dispatch(Msg::Tutorial(TutorialMsg::CycleCorner))
                .unwrap();
            assert_eq!(
                backend.state().tutorial.as_ref().map(|t| t.corner),
                Some(TutorialCorner::TopRight)
            );

            // Compact viewport renders cleanly without panicking.
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 52,
                h: 15,
            });
            let compact = frame(&mut backend);
            assert!(compact.contains("rozi tour"), "{compact}");

            // Skipping all 5 tasks advances cleanly to Complete.
            for _ in 0..TutorialTask::ALL.len() {
                backend
                    .dispatch(Msg::Tutorial(TutorialMsg::SkipTask))
                    .unwrap();
            }
            assert_eq!(
                backend.state().tutorial.as_ref().map(|t| t.stage),
                Some(TutorialStage::Complete)
            );
        });
    }

    #[test]
    fn practice_holds_completed_step_for_celebration_plays_sound_and_advances_on_epoch() {
        crate::test_support::on_large_stack(|| {
            let _pending = pending_welcome();
            let recorder = crate::platform::sound::record_for_test();
            let mut backend = backend();
            {
                let state = backend.state_mut();
                state.current_mut().session_attached = true;
                state.config.animations.enabled = false;
                state.config.sounds.enabled = true;
                state.config.sounds.done = true;
                state.current_mut().workspaces[0].panes.push(Pane::new(
                    1,
                    100,
                    tui_lipan::FloatRect::default(),
                ));
                state.current_mut().focused_pane = Some(1);
            }
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while backend.state().command_link.is_none() {
                assert!(
                    std::time::Instant::now() < deadline,
                    "the mount never delivered the command link"
                );
                backend.pump().expect("settle the mount");
                std::thread::yield_now();
            }
            backend
                .dispatch(Msg::Tutorial(TutorialMsg::StartPractice))
                .unwrap();

            // Completing Task 1 with a command link holds on Task 1 for celebration and plays Cue::Done.
            {
                let state = backend.state_mut();
                state.current_mut().workspaces[0].panes.push(Pane::new(
                    2,
                    100,
                    tui_lipan::FloatRect::default(),
                ));
                state.current_mut().focused_pane = Some(2);
            }
            backend.dispatch(Msg::RefreshPaintLayers).unwrap();

            let tutorial = backend.state().tutorial.as_ref().unwrap();
            assert_eq!(tutorial.active_task, TutorialTask::SpawnPane.index());
            assert_eq!(
                tutorial.celebrating_step,
                Some(TutorialTask::SpawnPane.index())
            );
            let epoch = tutorial.advance_epoch;

            let cues = recorder.take();
            assert_eq!(cues.len(), 1);
            assert_eq!(cues[0].cue, crate::platform::sound::Cue::Done);

            let celebrating_frame = frame(&mut backend);
            assert!(
                celebrating_frame.contains(TutorialTask::SpawnPane.feedback()),
                "{celebrating_frame}"
            );

            // Stale epoch does nothing.
            backend
                .dispatch(Msg::Tutorial(TutorialMsg::AdvanceCompletedStep {
                    epoch: epoch.wrapping_sub(1),
                }))
                .unwrap();
            assert_eq!(
                backend.state().tutorial.as_ref().unwrap().active_task,
                TutorialTask::SpawnPane.index()
            );

            // Matching epoch advances smoothly to Task 2.
            backend
                .dispatch(Msg::Tutorial(TutorialMsg::AdvanceCompletedStep { epoch }))
                .unwrap();
            let tutorial = backend.state().tutorial.as_ref().unwrap();
            assert_eq!(tutorial.celebrating_step, None);
            assert_eq!(tutorial.active_task, TutorialTask::SwitchFocus.index());

            // Skip Steps 2..=4 so Step 5 (OpenPalette) is the final remaining task, then open
            // Keybindings first and Command Palette second: the HUD stays celebrating in place
            // (never collapsing) while the palette is open, and opens Complete once it closes.
            for _ in 0..3 {
                backend
                    .dispatch(Msg::Tutorial(TutorialMsg::SkipTask))
                    .unwrap();
            }
            assert_eq!(
                backend.state().tutorial.as_ref().unwrap().current_task(),
                TutorialTask::OpenPalette
            );
            backend
                .dispatch(Msg::RunAction(Action::ToggleHelp))
                .unwrap();
            backend.dispatch(Msg::CloseHelp).unwrap();
            backend
                .dispatch(Msg::RunAction(Action::TogglePalette))
                .unwrap();
            let tutorial = backend.state().tutorial.as_ref().unwrap();
            assert_eq!(tutorial.stage, TutorialStage::Practice);
            assert!(tutorial.pending_complete);
            assert_eq!(
                tutorial.celebrating_step,
                Some(TutorialTask::OpenPalette.index()),
                "final task must stay expanded and celebrating while Command Palette is open"
            );
            let final_epoch = tutorial.advance_epoch;
            let waiting_frame = frame(&mut backend);
            assert!(waiting_frame.contains("Esc"), "{waiting_frame}");

            // Even if a stale or matching advance tick arrives while Command Palette is still open,
            // it keeps celebrating instead of collapsing the HUD.
            backend
                .dispatch(Msg::Tutorial(TutorialMsg::AdvanceCompletedStep {
                    epoch: final_epoch,
                }))
                .unwrap();
            let tutorial = backend.state().tutorial.as_ref().unwrap();
            assert_eq!(tutorial.stage, TutorialStage::Practice);
            assert_eq!(
                tutorial.celebrating_step,
                Some(TutorialTask::OpenPalette.index())
            );

            // Closing Command Palette immediately transitions cleanly into Complete.
            backend.dispatch(Msg::ClosePalette).unwrap();
            assert_eq!(
                backend.state().tutorial.as_ref().map(|t| t.stage),
                Some(TutorialStage::Complete)
            );
        });
    }

    /// The palette lists one tutorial, so its first card is where the Power tour starts.
    #[test]
    fn the_welcome_starts_the_power_tour_with_n() {
        crate::test_support::on_large_stack(|| {
            let _pending = pending_welcome();
            let mut backend = backend();
            backend.state_mut().current_mut().session_attached = true;
            backend
                .dispatch(Msg::RunAction(Action::OpenTutorial))
                .unwrap();
            assert_eq!(
                backend.state().tutorial.as_ref().unwrap().stage,
                TutorialStage::Welcome
            );
            backend.render();
            backend
                .send_key(KeyEvent::new(KeyCode::Char('n'), KeyMods::NONE))
                .unwrap();
            let tutorial = backend.state().tutorial.as_ref().unwrap();
            assert_eq!(tutorial.stage, TutorialStage::Practice);
            assert_eq!(tutorial.track, TutorialTrack::Power);
        });
    }

    #[test]
    fn power_tour_tracks_all_six_steps_and_completes_after_modal_closes() {
        crate::test_support::on_large_stack(|| {
            let _pending = pending_welcome();
            let mut backend = backend();
            {
                let state = backend.state_mut();
                state.current_mut().session_attached = true;
                state.config.animations.enabled = false;
                let ws = &mut state.current_mut().workspaces[0];
                ws.panes.clear();
                ws.panes
                    .push(Pane::new(1, 100, tui_lipan::FloatRect::default()));
                ws.tile_tree = Some(crate::layout::tiling::DwindleTree::Leaf(1));
                ws.focused_pane = Some(1);
                state.current_mut().focused_pane = Some(1);
            }
            backend.dispatch(Msg::RefreshPaintLayers).unwrap();
            // Detach async timer link so steps advance synchronously.
            backend.state_mut().command_link = None;

            // Launch the Level-2 Power tour via its palette action.
            backend
                .dispatch(Msg::RunAction(Action::OpenPowerTutorial))
                .unwrap();
            let tutorial = backend.state().tutorial.as_ref().unwrap();
            assert_eq!(tutorial.stage, TutorialStage::Practice);
            assert_eq!(tutorial.track, TutorialTrack::Power);
            assert_eq!(tutorial.current_task(), TutorialTask::SwitchWorkspace);
            let hud = frame(&mut backend);
            assert!(hud.contains("power tour"), "{hud}");
            assert!(hud.contains("Switch workspaces"), "{hud}");

            // Step 1: Switch away from workspace 1, then return.
            backend
                .dispatch(Msg::RunAction(Action::SwitchWorkspace(1)))
                .unwrap();
            assert!(backend.state().tutorial.as_ref().unwrap().power.left_home);
            assert_eq!(
                backend.state().tutorial.as_ref().unwrap().current_task(),
                TutorialTask::SwitchWorkspace
            );
            backend
                .dispatch(Msg::RunAction(Action::SwitchWorkspace(0)))
                .unwrap();
            assert_eq!(
                backend.state().tutorial.as_ref().unwrap().current_task(),
                TutorialTask::ResizeAndLayouts
            );

            // Step 2: Entering Resize mode alone does NOT check off Resize — user must actually resize.
            backend
                .dispatch(Msg::RunAction(Action::EnterResizeMode))
                .unwrap();
            assert!(
                !backend.state().tutorial.as_ref().unwrap().power.resized,
                "entering Resize mode alone must not complete the Resize sub-check"
            );
            backend
                .send_key(KeyEvent::new(KeyCode::Char('l'), KeyMods::NONE))
                .unwrap();
            assert!(backend.state().tutorial.as_ref().unwrap().power.resized);
            backend
                .send_key(KeyEvent::new(KeyCode::Esc, KeyMods::NONE))
                .unwrap();
            assert_eq!(backend.state().mode, Mode::Normal);
            backend
                .dispatch(Msg::RunAction(Action::ToggleLayout))
                .unwrap();
            assert_eq!(
                backend.state().tutorial.as_ref().unwrap().current_task(),
                TutorialTask::FloatingPanes
            );

            // Step 3: Floating panes requires Float + Key move (with Shift-held repeat) + Mouse move
            // + Pin + Minimize.
            backend
                .dispatch(Msg::RunAction(Action::ToggleFloat))
                .unwrap();
            assert!(backend.state().tutorial.as_ref().unwrap().power.floated);
            assert!(
                backend.state().current().workspaces[0].panes[0].floating,
                "pane 1 should be floating after ToggleFloat (focused={:?}, active_ws={}, fullscreen={})",
                backend.state().focused_pane(),
                backend.state().current().active_workspace,
                backend.state().current().workspaces[0].panes[0].fullscreen,
            );
            let float_start = backend.state().current().workspaces[0].panes[0].floating_rect;
            backend.set_held_modifiers(KeyMods::SHIFT).unwrap();
            backend
                .dispatch(Msg::RunAction(Action::Swap(
                    crate::layout::model::Direction::Right,
                )))
                .unwrap();
            assert!(backend.state().shift_move_repeat);
            let repeat_frame = frame(&mut backend);
            assert!(
                repeat_frame.contains("PREFIX"),
                "workbar should keep PREFIX badge lit during Shift-held move repeat:\n{repeat_frame}"
            );
            assert!(
                !repeat_frame.contains("Focus pane"),
                "which-key strip must stay dismissed during Shift-held move repeat:\n{repeat_frame}"
            );
            assert!(
                backend
                    .state()
                    .tutorial
                    .as_ref()
                    .unwrap()
                    .power
                    .float_move_key
            );
            let after_first = backend.state().current().workspaces[0].panes[0].floating_rect;
            assert!(after_first.x > float_start.x);
            // Keeping Shift held lets the user press Right again without re-pressing the prefix!
            backend
                .send_key(KeyEvent::new(KeyCode::Right, KeyMods::SHIFT))
                .unwrap();
            let after_second = backend.state().current().workspaces[0].panes[0].floating_rect;
            assert!(
                after_second.x > after_first.x,
                "holding Shift must repeat floating move without re-pressing prefix"
            );
            // Releasing Shift exits repeat mode cleanly and clears the PREFIX badge.
            backend.set_held_modifiers(KeyMods::NONE).unwrap();
            assert!(!backend.state().shift_move_repeat);
            let released_frame = frame(&mut backend);
            assert!(
                !released_frame.contains("PREFIX"),
                "releasing Shift should clear the PREFIX badge:\n{released_frame}"
            );

            // Mouse drag on floating pane checks off Mouse move.
            backend
                .dispatch(Msg::BeginMove(1, after_second, 20, 10, 40, 14, true))
                .unwrap();
            backend.dispatch(Msg::EndMove(1, 25, 12, false)).unwrap();
            assert!(
                backend
                    .state()
                    .tutorial
                    .as_ref()
                    .unwrap()
                    .power
                    .float_move_mouse
            );

            // Pin checks off Pin, and Minimize checks off Hide -> advances to Scratchpad & sidebar.
            backend.dispatch(Msg::RunAction(Action::TogglePin)).unwrap();
            assert!(backend.state().tutorial.as_ref().unwrap().power.pinned);
            assert_eq!(
                backend.state().tutorial.as_ref().unwrap().current_task(),
                TutorialTask::FloatingPanes
            );
            backend
                .dispatch(Msg::RunAction(Action::MinimizePane))
                .unwrap();
            assert_eq!(
                backend.state().tutorial.as_ref().unwrap().current_task(),
                TutorialTask::ScratchpadAndSidebar
            );
            backend
                .dispatch(Msg::RunAction(Action::RestoreMinimized))
                .unwrap();

            // Step 4: Scratchpad & sidebar requires scratchpad, sidebar toggle, AND dragging a tab
            // to create a new sidebar panel.
            backend.state_mut().scratch_visible = true;
            backend.dispatch(Msg::RefreshPaintLayers).unwrap();
            backend.state_mut().scratch_visible = false;
            assert!(backend.state().tutorial.as_ref().unwrap().power.scratchpad);
            assert_eq!(
                backend.state().tutorial.as_ref().unwrap().current_task(),
                TutorialTask::ScratchpadAndSidebar
            );
            backend.state_mut().sidebar.shown[0] = !backend.state().sidebar.shown[0];
            backend.dispatch(Msg::RefreshPaintLayers).unwrap();
            assert!(
                backend
                    .state()
                    .tutorial
                    .as_ref()
                    .unwrap()
                    .power
                    .sidebar_toggled
            );
            assert_eq!(
                backend.state().tutorial.as_ref().unwrap().current_task(),
                TutorialTask::ScratchpadAndSidebar
            );
            let panel = &backend.state().sidebar.panels[0];
            let bar_id = format!("rozi-sidebar-panel-{}-{}", panel.dock.id(), panel.home);
            backend
                .dispatch(Msg::SidebarDropZoneDropped {
                    side: crate::config::SidebarPosition::Left,
                    bar_id: Some(bar_id),
                    index: 1,
                })
                .unwrap();
            assert!(
                backend
                    .state()
                    .tutorial
                    .as_ref()
                    .unwrap()
                    .power
                    .sidebar_panel
            );
            assert_eq!(
                backend.state().tutorial.as_ref().unwrap().current_task(),
                TutorialTask::CopyAndHints
            );

            // Step 5: Enter Copy mode (or Hint mode).
            backend
                .dispatch(Msg::RunAction(Action::EnterCopyMode))
                .unwrap();
            backend.state_mut().copy_mode = None;
            backend.state_mut().mode = Mode::Normal;
            assert_eq!(
                backend.state().tutorial.as_ref().unwrap().current_task(),
                TutorialTask::SessionsAndExtensions
            );

            // Step 6: Open Sessions and Extensions; Complete waits until the open modal closes.
            backend.state_mut().show_session_picker = true;
            backend.dispatch(Msg::RefreshPaintLayers).unwrap();
            assert!(backend.state().tutorial.as_ref().unwrap().power.sessions);
            backend.state_mut().show_session_picker = false;
            backend
                .dispatch(Msg::RunAction(Action::OpenExtensions))
                .unwrap();
            assert!(backend.state().extensions.is_some());
            let tutorial = backend.state().tutorial.as_ref().unwrap();
            assert_eq!(tutorial.stage, TutorialStage::Practice);
            assert!(tutorial.pending_complete);

            backend.state_mut().extensions = None;
            backend.dispatch(Msg::RefreshPaintLayers).unwrap();
            assert_eq!(
                backend.state().tutorial.as_ref().map(|t| t.stage),
                Some(TutorialStage::Complete)
            );
            let done_frame = frame(&mut backend);
            assert!(done_frame.contains("Power tour complete"), "{done_frame}");
            assert!(done_frame.contains("all 6 tried live"), "{done_frame}");
        });
    }

    #[test]
    fn tutorial_chime_plays_by_default_and_respects_setup_mute_and_dnd() {
        crate::test_support::on_large_stack(|| {
            let _pending = pending_welcome();
            let recorder = crate::platform::sound::record_for_test();
            let mut backend = backend();
            {
                let state = backend.state_mut();
                state.current_mut().session_attached = true;
                state.config.animations.enabled = false;
                // Default config has background alert sounds disabled, yet tutorial chimes still play.
                assert!(!state.config.sounds.enabled);
                state.current_mut().workspaces[0].panes.push(Pane::new(
                    1,
                    100,
                    tui_lipan::FloatRect::default(),
                ));
                state.current_mut().focused_pane = Some(1);
            }
            backend.dispatch(Msg::RefreshPaintLayers).unwrap();
            backend.state_mut().command_link = None;
            backend
                .dispatch(Msg::Tutorial(TutorialMsg::StartPractice))
                .unwrap();

            // Completing Step 1 plays Cue::Done even though `[sounds].enabled` is still false.
            backend.state_mut().current_mut().workspaces[0]
                .panes
                .push(Pane::new(2, 100, tui_lipan::FloatRect::default()));
            backend.dispatch(Msg::RefreshPaintLayers).unwrap();
            assert_eq!(recorder.take().len(), 1);

            // Toggling Sounds on then off in Quick setup sets `sounds_muted_in_setup` and silences chimes.
            backend
                .dispatch(Msg::Tutorial(TutorialMsg::BackToSetup))
                .unwrap();
            backend
                .dispatch(Msg::Tutorial(TutorialMsg::SetupActivate(
                    TutorialSetupRow::Sounds,
                )))
                .unwrap();
            assert!(backend.state().config.sounds.enabled);
            backend
                .dispatch(Msg::Tutorial(TutorialMsg::SetupActivate(
                    TutorialSetupRow::Sounds,
                )))
                .unwrap();
            assert!(!backend.state().config.sounds.enabled);
            assert!(
                backend
                    .state()
                    .tutorial
                    .as_ref()
                    .unwrap()
                    .sounds_muted_in_setup
            );

            backend
                .dispatch(Msg::Tutorial(TutorialMsg::StartPractice))
                .unwrap();
            backend.state_mut().current_mut().workspaces[0]
                .panes
                .retain(|pane| pane.id != 2);
            backend.dispatch(Msg::RefreshPaintLayers).unwrap();
            assert!(
                recorder.take().is_empty(),
                "explicitly disabling Sounds in Quick setup must silence tutorial chimes"
            );
        });
    }

    #[test]
    fn practice_hud_borders_do_not_merge_with_floating_pane_borders() {
        crate::test_support::on_large_stack(|| {
            let _pending = pending_welcome();
            let mut backend = backend();
            {
                let state = backend.state_mut();
                state.current_mut().session_attached = true;
                state.config.animations.enabled = false;
                let ws = &mut state.current_mut().workspaces[0];
                ws.panes.clear();
                // Place a double-bordered floating pane so its right and bottom edges cross the
                // bottom-right Practice HUD card.
                let mut float = Pane::new(
                    1,
                    100,
                    tui_lipan::FloatRect {
                        x: 45.0,
                        y: 12.0,
                        w: 44.0,
                        h: 18.0,
                    },
                );
                float.floating = true;
                float.floating_rect_initialized = true;
                float.opening = false;
                ws.panes.push(float);
                ws.focused_pane = Some(1);
                state.current_mut().focused_pane = Some(1);
            }
            backend.dispatch(Msg::RefreshPaintLayers).unwrap();
            backend
                .dispatch(Msg::Tutorial(TutorialMsg::StartPractice))
                .unwrap();

            let rendered = frame(&mut backend);
            assert!(rendered.contains("rozi tour"), "{rendered}");
            for junction in ['╫', '╪', '╞', '╡', '╤', '╧', '╥', '╨'] {
                assert!(
                    !rendered.contains(junction),
                    "tour card border must overwrite (BorderMergeMode::Replace) rather than form junction {junction:?}:\n{rendered}"
                );
            }
        });
    }

    #[test]
    fn complete_panel_hero_morphs_from_practice_hud_to_center_and_accepts_keys() {
        crate::test_support::on_large_stack(|| {
            let _pending = pending_welcome();
            let mut backend = backend();
            {
                let state = backend.state_mut();
                state.current_mut().session_attached = true;
                state.config.animations.enabled = true;
            }
            backend.dispatch(Msg::RefreshPaintLayers).unwrap();
            backend
                .dispatch(Msg::Tutorial(TutorialMsg::StartPractice))
                .unwrap();
            // Let the Practice HUD finish gliding into the bottom-right corner.
            let _ = frame(&mut backend);
            backend.advance(std::time::Duration::from_millis(450));
            let practice_frame = frame(&mut backend);
            let hud_left_col = practice_frame
                .lines()
                .find_map(|line| line.find("╭").map(|b| line[..b].chars().count()))
                .expect("practice HUD top-left corner");

            // Transition to the Complete ("Part 1 of 2 done") panel.
            backend
                .dispatch(Msg::Tutorial(TutorialMsg::FinishPractice))
                .unwrap();
            assert_eq!(
                backend.state().tutorial.as_ref().map(|t| t.stage),
                Some(TutorialStage::Complete)
            );
            // Frame 0 starts the hero morph at the corner HUD's position.
            let start_frame = frame(&mut backend);
            let start_col = start_frame
                .lines()
                .find_map(|line| line.find("╭").map(|b| line[..b].chars().count()))
                .expect("complete card top-left corner at morph start");
            assert_eq!(
                start_col, hud_left_col,
                "Complete panel must start its morph at the corner HUD x"
            );

            // Mid-morph it is gliding leftward toward the viewport center.
            backend.advance(std::time::Duration::from_millis(160));
            let mid_frame = frame(&mut backend);
            let mid_col = mid_frame
                .lines()
                .find_map(|line| line.find("╭").map(|b| line[..b].chars().count()))
                .expect("complete card top-left corner mid-morph");

            // Settled at center with all lines visible and unclipped.
            backend.advance(std::time::Duration::from_millis(300));
            let settled = frame(&mut backend);
            let settled_col = settled
                .lines()
                .find_map(|line| line.find("╭").map(|b| line[..b].chars().count()))
                .expect("complete card top-left corner when settled");
            assert!(
                mid_col < start_col && settled_col < mid_col,
                "expected smooth leftward glide from corner to center (start={start_col}, mid={mid_col}, settled={settled_col})"
            );
            assert!(settled.contains("Part 1 of 2 done"), "{settled}");
            assert!(settled.contains("You've got the basics!"), "{settled}");

            // Closing it without going on still says that there is a second part.
            press(&mut backend, KeyCode::Esc);
            assert!(!backend.state().tutorial_active());
            let reminder = tour_reminder(&backend).expect("the second part is pointed at");
            assert!(reminder.contains("Part 2"), "{reminder}");

            // `Enter` goes on to it.
            backend
                .dispatch(Msg::Tutorial(TutorialMsg::StartPractice))
                .unwrap();
            backend
                .dispatch(Msg::Tutorial(TutorialMsg::FinishPractice))
                .unwrap();
            press(&mut backend, KeyCode::Enter);
            assert!(tour_reminder(&backend).is_none());
            let tutorial = backend.state().tutorial.as_ref().unwrap();
            assert_eq!(tutorial.stage, TutorialStage::Practice);
            assert_eq!(tutorial.track, TutorialTrack::Power);
        });
    }
}
