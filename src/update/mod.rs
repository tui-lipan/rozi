mod attach;
pub(crate) mod drag_and_drop;
pub(crate) mod host_title;
pub(crate) mod hosts;
mod local_agents;
pub(crate) use attach::spawn_state_panes_on_session;
pub(crate) mod keybindings;
mod overlays;
pub(crate) use overlays::discard_settings_choice;
mod panes;
pub(crate) mod phone_pairing;
mod ports;
mod prompts;
pub(crate) use prompts::{
    askpass_prompt, cancel_attach_askpass, cancel_connect_askpass, focus_beneath_ssh_prompts,
};
mod services;
pub(crate) mod session;
pub(crate) mod sharing;
pub(crate) mod sidebar;
pub(crate) mod transfer;
pub(crate) mod workbar;

use tui_lipan::UpdateLevel;
use tui_lipan::prelude::*;

use crate::{AppRoot, Msg};

const INBOUND_DRAIN_MAX_ENTRIES: usize = 64;
const INBOUND_DRAIN_MAX_BYTES: usize = 256 * 1024;
const INBOUND_DRAIN_MAX_TIME: std::time::Duration = std::time::Duration::from_millis(1);
/// How long Commands waits on a handed-off extension command before saying it is running. Short
/// enough to read as an answer to the selection, long enough that a command opening its picker at
/// once goes straight from Commands to the picker.
pub(crate) const COMMAND_PALETTE_HANDOFF_QUIET: std::time::Duration =
    std::time::Duration::from_millis(300);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PostUpdateKind {
    Full,
    SessionOutputOnly,
    /// A UI recording's own traffic: a painted frame, or one of its timers. Unless it ended the
    /// recording it changes nothing on screen, and the epilogue's timers and syncs would make every
    /// recorded frame schedule work that paints the next one.
    Passive,
}

struct HandledUpdate {
    update: Update,
    post_update: PostUpdateKind,
}

pub(crate) fn handle_msg(_app: &mut AppRoot, msg: Msg, ctx: &mut Context<AppRoot>) -> Update {
    let is_layout_flush = matches!(&msg, Msg::FlushLayoutCommit { .. });
    let handled = match msg {
        Msg::DrainSessionFrames { epoch, mailbox } => {
            drain_session_frames(_app, ctx, epoch, mailbox)
        }
        msg => HandledUpdate {
            post_update: post_update_kind(&msg),
            update: handle_msg_inner(_app, msg, ctx),
        },
    };
    post_update_sync(ctx, handled.update, is_layout_flush, handled.post_update)
}

fn post_update_kind(msg: &Msg) -> PostUpdateKind {
    #[cfg(all(unix, feature = "native-pane"))]
    match msg {
        Msg::NativePaneUpdated => return PostUpdateKind::SessionOutputOnly,
        Msg::NativePaneActivity(..) => return PostUpdateKind::Passive,
        _ => {}
    }
    if matches!(msg, Msg::SessionOutput { .. }) {
        PostUpdateKind::SessionOutputOnly
    } else if matches!(
        msg,
        Msg::TerminalPresented(_)
            | Msg::PersonActed
            | Msg::SessionIgnored
            | Msg::SessionRuntimeMetrics { .. }
            | Msg::SessionPaneHistorySnapshot { .. }
            | Msg::SessionPaneHistoryFallback { .. }
            | Msg::HistoryHydrationTick { .. }
            | Msg::PredictiveEchoTimeout(_)
            | Msg::DevtoolsMetricsTick
            | Msg::UiRecordingFrame(_)
            | Msg::UiRecordingFlush { .. }
            | Msg::UiRecordingPoll { .. }
            | Msg::ContextMenu(crate::ops::context_menu::ContextMenuMsg::PaneSelection(..))
    ) {
        PostUpdateKind::Passive
    } else {
        PostUpdateKind::Full
    }
}

fn handle_msg_inner(_app: &mut AppRoot, msg: Msg, ctx: &mut Context<AppRoot>) -> Update {
    match msg {
        Msg::TerminalPresented(reports) => session::presentation::presented(ctx, reports),
        Msg::HostMetadata {
            target,
            generation,
            rows,
            agents,
            projects,
        } => hosts::apply(ctx, target, generation, rows, agents, projects),
        Msg::Ports(msg) => ports::handle(ctx, msg),
        Msg::Peers(msg) => crate::ops::peers::handle(ctx, msg),
        Msg::ContextMenu(msg) => crate::ops::context_menu::handle(ctx, msg),
        Msg::Sharing(msg) => sharing::handle(ctx, msg),
        Msg::Transfer(msg) => transfer::handle(ctx, msg),
        Msg::PhonePairing(msg) => phone_pairing::handle(ctx, msg),
        Msg::LocalAgentMetadata(snapshot) => local_agents::apply(ctx, snapshot),
        Msg::PullRequests {
            target,
            generation,
            repositories,
        } => crate::ops::pull_requests::apply(ctx, target, generation, repositories),
        Msg::PullRequestTick => crate::ops::pull_requests::tick(ctx),
        Msg::ClosePopup => panes::close_popup(ctx),
        Msg::FrameworkFocusEnteredPane(pane) => {
            crate::input::routing::framework_focus_entered_pane(ctx, pane)
        }
        Msg::UserCommandFailed { message } => {
            crate::pane::pty_events::notify_error(ctx, "Command failed", message);
            Update::full()
        }
        Msg::RefreshPaintLayers => Update::full(),
        Msg::SchedulePaintRefresh(delay) => Update::command_only(
            ctx.link()
                .command_after(delay, |link| link.send(Msg::RefreshPaintLayers)),
        ),
        Msg::UiScreenshotFrameReady => {
            crate::ops::control::request_pending_ui_frame(ctx);
            Update::full()
        }
        Msg::ScreenshotSaved { target, path } => {
            crate::ops::screenshot::screenshot_saved(ctx, target, path)
        }
        Msg::OpenScreenshot(path) => crate::ops::screenshot::open_screenshot(ctx, path),
        Msg::RemoteFileFetched(result) => crate::ops::links::remote_file_fetched(ctx, result),
        Msg::ScreenshotFailed { error } => crate::ops::screenshot::screenshot_failed(ctx, error),
        Msg::CloseRecordingMark => crate::ops::recording::close_mark_prompt(ctx),
        Msg::RecordingMarkChanged(event) => crate::ops::recording::mark_prompt_changed(ctx, event),
        Msg::SubmitRecordingMark => crate::ops::recording::submit_mark_prompt(ctx),
        Msg::RecordingMarkBlinkEnded { revision } => {
            crate::ops::recording::blink_ended(ctx, revision)
        }
        Msg::UiRecordingFrame(painted) => crate::ops::ui_recording::frame(ctx, painted),
        Msg::UiRecordingFlush { id, revision } => {
            crate::ops::ui_recording::flush(ctx, id, revision)
        }
        Msg::UiRecordingPoll { id } => crate::ops::ui_recording::poll(ctx, id),
        Msg::UiRecordingFinished { stopped, notify } => {
            crate::ops::ui_recording::finished(ctx, stopped, notify)
        }
        #[cfg(all(unix, feature = "native-pane"))]
        Msg::NativePaneUpdated => ctx.state.native_panes.drain(),
        #[cfg(all(unix, feature = "native-pane"))]
        Msg::NativePaneActivity(key, activity) => {
            crate::ops::native_panes::activity(ctx, key, activity)
        }
        Msg::CommandLinkReady(link) => overlays::command_link_ready(ctx, link),
        Msg::UpdateAvailable { update, announce } => {
            overlays::update_available(ctx, update, announce)
        }
        Msg::UpdateCheckTick => overlays::update_check_tick(ctx),
        Msg::UsageCountNotice => {
            ctx.state.usage_count_notice_due = true;
            Update::none()
        }
        Msg::DesktopActivate(token) => {
            let _ = ctx.host().activate(token, Callback::new(|_| {}));
            Update::none()
        }
        Msg::Hangup => overlays::hangup(ctx),
        Msg::RunAction(action) => overlays::run_action(ctx, action),
        Msg::RestoreMinimizedPane(id) => {
            // Gated like the restore action, so a follower is nudged to take control instead.
            if let Err(update) =
                crate::actions::admit_action(ctx, crate::input::Action::RestoreMinimized)
            {
                return update;
            }
            crate::ops::minimize::restore(ctx, id);
            Update::full()
        }
        Msg::DesktopFontApplied(result) => crate::ops::config::report_desktop_font(ctx, result),
        Msg::RevealFromWindow(what) => crate::ops::window_registry::revealed(ctx, what),
        Msg::WorkspaceTabOutside(slot) => {
            crate::ops::workspace_drag::start(ctx, slot);
            Update::none()
        }
        Msg::WorkspaceTabDragEnded => {
            crate::ops::workspace_drag::tab_drag_ended(&mut ctx.state);
            Update::none()
        }
        Msg::WindowPlaced(title) => {
            ctx.state.placing_window = false;
            if ctx.state.config.window_title.is_empty() {
                let _ = ctx.host().for_pane().set_title(&title);
            } else {
                host_title::sync(ctx);
            }
            Update::none()
        }
        Msg::WindowOpened(result) => match result {
            Ok(_) => Update::none(),
            Err(error) => crate::pane::pty_events::notify_error(
                ctx,
                "Could not open window",
                error.to_string(),
            )
            .update(),
        },
        Msg::ClosePalette => overlays::close_palette(ctx),
        Msg::CommandPaletteHandoffFinished { epoch } => {
            overlays::command_palette_handoff_finished(ctx, epoch)
        }
        Msg::CommandPaletteHandoffRunning { epoch } => {
            overlays::command_palette_handoff_running(ctx, epoch)
        }
        Msg::CommandPaletteQueryChanged(query) => {
            overlays::command_palette_query_changed(ctx, query)
        }
        Msg::CloseHelp => overlays::close_help(ctx),
        Msg::HelpQueryChanged(event) => overlays::help_query_changed(ctx, event),
        Msg::HelpTabSelected(index) => overlays::help_tab_selected(ctx, index),
        Msg::KeybindingSelect(id) => keybindings::keybinding_select(ctx, id),
        Msg::KeybindingCapture(id) => keybindings::keybinding_capture(ctx, id),
        Msg::KeybindingCapturePrefix => keybindings::keybinding_capture_prefix(ctx),
        Msg::KeybindingCaptured(binding) => keybindings::keybinding_captured(ctx, binding),
        Msg::KeybindingSaveCaptured => keybindings::keybinding_save_captured(ctx),
        Msg::KeybindingRetryCapture => keybindings::keybinding_retry_capture(ctx),
        Msg::KeybindingCancelCapture => keybindings::keybinding_cancel_capture(ctx),
        Msg::KeybindingToggleConversion => keybindings::keybinding_toggle_conversion(ctx),
        Msg::KeybindingUnbind(id) => keybindings::keybinding_unbind(ctx, id),
        Msg::KeybindingReset(id) => keybindings::keybinding_reset(ctx, id),
        Msg::KeybindingResetPrefix => keybindings::keybinding_reset_prefix(ctx),
        Msg::KeybindingResetModifier => keybindings::keybinding_reset_modifier(ctx),
        Msg::KeybindingResetAll => keybindings::keybinding_reset_all(ctx),
        Msg::KeybindingResolveConflict(replace) => {
            keybindings::keybinding_resolve_conflict(ctx, replace)
        }
        Msg::KeybindingConfirmResetAll(reset) => {
            keybindings::keybinding_confirm_reset_all(ctx, reset)
        }
        Msg::KeybindingEditModifier => keybindings::keybinding_edit_modifier(ctx),
        Msg::KeybindingStepModifier(steps) => keybindings::keybinding_step_modifier(ctx, steps),
        Msg::KeybindingSaveModifier => keybindings::keybinding_save_modifier(ctx),
        Msg::SettingsEscape => overlays::settings_escape(ctx),
        Msg::SettingsQueryChanged(event) => overlays::settings_query_changed(ctx, event),
        Msg::SettingsTabSelected(tab) => overlays::settings_tab_selected(ctx, tab),
        Msg::CloseSettings => overlays::close_settings(ctx),
        Msg::SettingsSelect(action) => overlays::settings_select(ctx, action),
        Msg::SettingsActivate(action) => overlays::settings_activate(ctx, action),
        Msg::SettingsCycleChoice(action) => overlays::settings_cycle_choice(ctx, action),
        Msg::SettingsChoiceSelect(index) => overlays::settings_choice_select(ctx, index),
        Msg::SettingsChoicePick(index) => overlays::settings_choice_pick(ctx, index),
        Msg::SettingsChoiceClearPreview => overlays::settings_choice_clear_preview(ctx),
        Msg::SettingsChoiceSave => overlays::settings_choice_save(ctx),
        Msg::SettingsChoiceCancel => overlays::settings_choice_cancel(ctx),
        Msg::CloseExtensions => crate::ops::extensions_manager::close(ctx),
        Msg::ExtensionsQueryChanged(query) => {
            crate::ops::extensions_manager::query_changed(ctx, query)
        }
        Msg::ExtensionsTabSelected(index) => {
            crate::ops::extensions_manager::tab_selected(ctx, index)
        }
        Msg::ExtensionsSelect(row) => crate::ops::extensions_manager::select(ctx, row),
        Msg::ExtensionsToggleSelected => crate::ops::extensions_manager::toggle_selected(ctx),
        Msg::ExtensionsOpenDetail => crate::ops::extensions_manager::open_detail(ctx),
        Msg::ExtensionsReload => crate::ops::extensions_manager::reload(ctx),
        Msg::ExtensionsOpenManifest => crate::ops::extensions_manager::open_manifest(ctx),
        Msg::ExtensionsCopyReport => crate::ops::extensions_manager::copy_report(ctx),
        Msg::ExtensionsOpenLink => crate::ops::extensions_manager::open_link(ctx),
        Msg::ExtensionsRemoveSelected => crate::ops::extensions_manager::remove_selected(ctx),
        Msg::ExtensionsOpenInstall => crate::ops::extensions_manager::open_install(ctx),
        Msg::ExtensionsInstallSourceChanged(event) => {
            crate::ops::extensions_manager::install_source_changed(ctx, event)
        }
        Msg::ExtensionsInstallErrorScrollBy(delta) => {
            crate::ops::extensions_manager::scroll_install_error_by(ctx, delta)
        }
        Msg::ExtensionsInstallErrorScrolled { offset, max_offset } => {
            crate::ops::extensions_manager::install_error_scrolled(ctx, offset, max_offset)
        }
        Msg::ExtensionsCloseInstall => crate::ops::extensions_manager::close_install(ctx),
        Msg::ExtensionsSubmitInstall => crate::ops::extensions_manager::submit_install(ctx),
        Msg::ExtensionsInstallFinished(result) => {
            crate::ops::extensions_manager::install_finished(ctx, result)
        }
        Msg::ExtensionsCatalogLoaded { epoch, result } => {
            crate::ops::extensions_manager::catalog_loaded(ctx, epoch, result)
        }
        Msg::ExtensionsOpenReport(id) => crate::ops::extensions_manager::open_report(ctx, id),
        Msg::ExtensionsSubmitCatalogInstall => {
            crate::ops::extensions_manager::submit_catalog_install(ctx)
        }
        Msg::ExtensionsManageCatalogEntry => {
            crate::ops::extensions_manager::manage_catalog_entry(ctx)
        }
        Msg::ExtensionsCatalogInstallFinished { repository, result } => {
            crate::ops::extensions_manager::catalog_install_finished(ctx, repository, result)
        }
        Msg::ExtensionsUpdateSelected => crate::ops::extensions_manager::update_selected(ctx),
        Msg::ExtensionsUpdateAll => crate::ops::extensions_manager::update_all(ctx),
        Msg::ExtensionsUpdatesFinished { run, results } => {
            crate::ops::extensions_manager::updates_finished(ctx, run, results)
        }
        Msg::ExtensionsUpdateFinished { run, id, result } => {
            crate::ops::extensions_manager::update_finished(ctx, run, id, result)
        }
        Msg::ExtensionUpdateChecked { epoch, id, check } => {
            crate::ops::extensions_manager::update_checked(ctx, epoch, id, check)
        }
        Msg::CloseExtensionDetail => crate::ops::extensions_manager::close_detail(ctx),
        Msg::CloseWelcome => crate::ops::welcome::close(ctx),
        Msg::OpenWelcomeGuide => crate::ops::welcome::open_guide(ctx),
        Msg::Tutorial(msg) => crate::ops::welcome::handle(ctx, msg),
        Msg::CloseReleaseNotes => crate::ops::release_notes::close(ctx),
        Msg::OpenReleaseNotesPage => crate::ops::release_notes::open_page(ctx),
        Msg::ReleaseNotesTab(index) => crate::ops::release_notes::select_tab(ctx, index),
        Msg::CloseSettingsNumberEditor => overlays::close_settings_number_editor(ctx),
        Msg::DesktopSettingsSaved => crate::ops::config::reload_config_quiet(ctx),
        Msg::FontSizeRested(changed) => crate::ops::font_size::rested(ctx, changed),
        Msg::FontSizePreviewRested(changed) => crate::ops::font_size::preview_rested(ctx, changed),
        Msg::SettingsNumberChanged(field, event) => {
            overlays::settings_number_changed(ctx, field, event)
        }
        Msg::SettingsNumberStep {
            field,
            direction,
            select_value,
        } => overlays::settings_number_step(ctx, field, direction, select_value),
        Msg::SettingsNumberFocus(index) => overlays::settings_number_focus(ctx, index),
        Msg::SettingsPercentChanged(value) => overlays::settings_percent_changed(ctx, value),
        Msg::SettingsPercentType(digit) => overlays::settings_percent_type(ctx, digit),
        Msg::SettingsNumberApply => overlays::settings_number_apply(ctx),
        Msg::CloseThemePicker => overlays::close_theme_picker(ctx),
        Msg::PreviewTheme(index) => overlays::preview_theme(ctx, index),
        Msg::SelectTheme(index) => overlays::select_theme(ctx, index),
        Msg::ThemeTick => overlays::theme_tick(ctx),
        Msg::ConfigFileChanged => overlays::config_file_changed(ctx),
        Msg::ExtensionStoreChanged => crate::ops::config::extension_store_changed(ctx),
        Msg::WorkbarTick => overlays::workbar_tick(ctx),
        Msg::AgentTick => sidebar::agent_tick(ctx),
        Msg::AlertPulseTick => panes::alert_pulse_tick(ctx),
        Msg::DragEdgeScrollTick => crate::ops::resize_move::drag_edge_scroll_tick(ctx),
        Msg::PointerFlowTick(id) => crate::pane::pty_events::input::pointer_flow_tick(ctx, id),
        Msg::PredictiveEchoTimeout(seq) => session::pane_events::predictive_echo_timeout(ctx, seq),
        Msg::WorkbarCommandPoll { epoch, command } => workbar::poll_command(ctx, epoch, command),
        Msg::WorkbarCommandOutput {
            epoch,
            command,
            output,
        } => workbar::command_output(ctx, epoch, command, output),
        Msg::SidebarTabSelected { panel, index } => sidebar::tab_selected(ctx, panel, index),
        Msg::SidebarTabReordered { panel, event } => sidebar::tab_reordered(ctx, panel, event),
        Msg::SidebarTabTransferred(event) => sidebar::tab_transferred(ctx, event),
        Msg::SidebarTabDragStarted(event) => sidebar::tab_drag_started(ctx, event),
        Msg::SidebarTabDragEnded(event) => sidebar::tab_drag_ended(ctx, event),
        Msg::SidebarDropZoneHover { side, hovered } => {
            sidebar::tab_drop_zone_hover(ctx, side, hovered)
        }
        Msg::SidebarDropZoneDropped {
            side,
            bar_id,
            index,
        } => sidebar::tab_drop_zone_dropped(ctx, side, bar_id.as_deref(), index),
        Msg::SidebarUiEvent { epoch, event } => {
            if epoch != ctx.state.sidebar.layout_epoch {
                Update::none()
            } else {
                handle_msg_inner(_app, *event, ctx)
            }
        }
        Msg::SidebarManagerBack => sidebar::manager_back(ctx),
        Msg::SidebarManagerActivate(value) => sidebar::manager_activate(ctx, value),
        Msg::SidebarManagerQueryChanged(query) => sidebar::manager_query_changed(ctx, query),
        Msg::SidebarManagerSelect(id) => sidebar::manager_select(ctx, id),
        Msg::SidebarManagerSettings => sidebar::manager_settings(ctx),
        Msg::TabSettingsBack => crate::ops::tab_settings::back(ctx),
        Msg::TabSettingsQueryChanged(query) => crate::ops::tab_settings::query_changed(ctx, query),
        Msg::TabSettingsSelect(key) => crate::ops::tab_settings::select(ctx, key),
        Msg::TabSettingsActivate(key) => crate::ops::tab_settings::activate(ctx, key),
        Msg::TabSettingsReset => crate::ops::tab_settings::reset(ctx),
        Msg::TabSettingsChoose(value) => crate::ops::tab_settings::choose(ctx, value),
        Msg::TabSettingsChoiceSelect(value) => crate::ops::tab_settings::choice_select(ctx, value),
        Msg::TabSettingPromptChanged(event) => crate::ops::tab_settings::prompt_changed(ctx, event),
        Msg::TabSettingPromptClose => crate::ops::tab_settings::prompt_close(ctx),
        Msg::TabSettingPromptSubmit => crate::ops::tab_settings::prompt_submit(ctx),
        Msg::SidebarDockPanelsResized { side, event } => {
            sidebar::dock_panels_resized(ctx, side, event)
        }
        Msg::SidebarPanelsResized(event) => sidebar::panels_resized(ctx, event),
        Msg::SidebarWidthResizing(event) => sidebar::width_resizing(ctx, event),
        Msg::SidebarWidthResized(event) => sidebar::width_resized(ctx, event),
        Msg::SidebarPointerMoved(panel) => sidebar::pointer_moved(ctx, panel),
        Msg::SidebarRowActivate { panel, index } => sidebar::row_activate(ctx, panel, index),
        Msg::SidebarRowCtrlActivate { panel, index } => {
            sidebar::row_ctrl_activate(ctx, panel, index)
        }
        Msg::SidebarRowHover {
            panel,
            index,
            hovered,
        } => sidebar::row_hover(ctx, panel, index, hovered),
        Msg::SidebarCloseHover {
            panel,
            index,
            hovered,
        } => sidebar::close_hover(ctx, panel, index, hovered),
        Msg::SidebarRowClose { panel, index } => sidebar::row_close(ctx, panel, index),
        Msg::SidebarRowExpanded {
            panel,
            index,
            expanded,
        } => sidebar::row_expanded(ctx, panel, index, expanded),
        Msg::SidebarRowSelected { panel, index } => sidebar::row_selected(ctx, panel, index),
        Msg::ConfirmationExpired(epoch) => crate::ops::confirm::expired(ctx, epoch),
        Msg::SidebarBlur => sidebar::blur_body(ctx),
        Msg::SidebarTreeFocused => sidebar::tree_focused(ctx),
        Msg::SidebarTreeRefresh { epoch } => sidebar::tree_refresh(ctx, epoch),
        Msg::SidebarExplorerFocus(origin) => sidebar::explorer_focus(ctx, origin),
        Msg::SidebarCycleTab(forward) => sidebar::cycle_tab(ctx, forward),
        Msg::SidebarFocusPane(id) => sidebar::focus_pane(ctx, id),
        Msg::SidebarLauncherActivate {
            config_epoch,
            tab_id,
            entry_index,
        } => sidebar::launcher_activate(ctx, config_epoch, tab_id, entry_index),
        Msg::SidebarTreeActivate {
            config_epoch,
            tab_id,
            path,
            is_dir,
        } => sidebar::tree_activate(ctx, config_epoch, tab_id, path, is_dir),
        Msg::SidebarTreeInsertPath {
            config_epoch,
            tab_id,
            path,
        } => sidebar::tree_insert_path(ctx, config_epoch, tab_id, path),
        Msg::SidebarTreeToggle {
            tab_id,
            path,
            expanded,
        } => sidebar::tree_toggle(ctx, tab_id, path, expanded),
        Msg::SidebarTreeEntryRequest { epoch, path } => {
            sidebar::tree_entry_request(ctx, epoch, path)
        }
        Msg::SessionDirectoryListing {
            epoch,
            path,
            entries,
            error,
        } => sidebar::tree_directory_listed(ctx, epoch, path, entries, error),
        Msg::SessionChangeListing {
            epoch,
            root,
            changes,
            error,
        } => sidebar::tree_changes_listed(ctx, epoch, root, changes, error),
        Msg::SessionWorktreeResult {
            epoch,
            request_id,
            result,
        } => crate::ops::worktrees::apply_result(ctx, epoch, request_id, result),
        Msg::SidebarCommandPoll { epoch, tab_id } => sidebar::poll_command(ctx, epoch, tab_id),
        Msg::SidebarCommandOutput {
            epoch,
            tree,
            tab_id,
            rows,
        } => sidebar::command_output(ctx, epoch, tab_id, rows, tree),
        Msg::SidebarCommandRowActivate {
            config_epoch,
            tab_id,
            output_epoch,
            line,
        } => sidebar::command_row_activate(ctx, config_epoch, tab_id, output_epoch, line),
        Msg::SidebarSessionsRefresh { epoch } => sidebar::refresh_sessions(ctx, epoch),
        Msg::SidebarSessionsDiscovered {
            epoch,
            rows,
            host_status,
        } => sidebar::sessions_discovered(ctx, epoch, rows, host_status),
        Msg::SidebarSessionActivate(entry) => sidebar::activate_session(ctx, entry),
        Msg::ThemeError(message) => overlays::theme_error(ctx, message),
        Msg::BackgroundError { title, message } => overlays::background_error(ctx, title, message),
        Msg::CloseSearch => prompts::close_search(ctx),
        Msg::SearchQueryChanged(query) => prompts::search_query_changed(ctx, query),
        Msg::SearchScanChunk { epoch } => crate::ops::search::search_scan_chunk(ctx, epoch),
        Msg::SearchNext(backward) => prompts::search_next(ctx, backward),
        Msg::SearchSelect(index) => prompts::search_select(ctx, index),
        Msg::SearchActivate(index) => prompts::search_activate(ctx, index),
        Msg::SearchCycleScope => prompts::search_cycle_scope(ctx),
        Msg::CloseRenamePane => prompts::close_rename_pane(ctx),
        Msg::RenamePaneChanged(event) => prompts::rename_pane_changed(ctx, event),
        Msg::SubmitRenamePane => prompts::submit_rename_pane(ctx),
        Msg::CloseRenameSession => prompts::close_rename_session(ctx),
        Msg::RenameSessionChanged(event) => prompts::rename_session_changed(ctx, event),
        Msg::SubmitRenameSession => prompts::submit_rename_session(ctx),
        Msg::CloseSaveProfile => prompts::close_save_profile(ctx),
        Msg::SaveProfileNameChanged(event) => prompts::save_profile_name_changed(ctx, event),
        Msg::SubmitSaveProfile => prompts::submit_save_profile(ctx),
        Msg::CloseProfilePicker => prompts::close_profile_picker(ctx),
        Msg::ProfilePickerQueryChanged(query) => prompts::profile_picker_query_changed(ctx, query),
        Msg::ProfilePickerSelect(index) => prompts::profile_picker_select(ctx, index),
        Msg::ProfilePickerSetDefault => prompts::profile_picker_set_default(ctx),
        Msg::ProfilePickerDelete => prompts::profile_picker_delete(ctx),
        Msg::ProfilePickerApply => prompts::profile_picker_apply(ctx),
        Msg::ProfilePickerOpenAs => prompts::profile_picker_open_as(ctx),
        Msg::ProfilePickerNew => prompts::profile_picker_new(ctx),
        Msg::SelectProfile(index) => prompts::select_profile(ctx, index),
        Msg::GitDiff(message) => crate::ops::git_diff::handle(ctx, message),
        Msg::CloseWorktrees => crate::ops::worktrees::close(ctx),
        Msg::WorktreeQueryChanged(query) => crate::ops::worktrees::query_changed(ctx, query),
        Msg::WorktreeSelect(index) => crate::ops::worktrees::select(ctx, index),
        Msg::WorktreeActivate(index) => crate::ops::worktrees::activate(ctx, index),
        Msg::WorktreeOpenSelected => crate::ops::worktrees::open_selected(ctx),
        Msg::WorktreeOpenPane => crate::ops::worktrees::open_pane(ctx),
        Msg::WorktreeOpenLauncher => crate::ops::worktrees::open_launcher(ctx),
        Msg::WorktreeTick => crate::ops::worktrees::tick(ctx),
        Msg::WorktreeRefresh => crate::ops::worktrees::refresh(ctx),
        Msg::WorktreeCopyPath => crate::ops::worktrees::copy_path(ctx),
        Msg::WorktreeNew => crate::ops::worktrees::open_form(ctx),
        Msg::WorktreeRemoveSelected => crate::ops::worktrees::remove_selected(ctx),
        Msg::WorktreeUnlockSelected => crate::ops::worktrees::unlock_selected(ctx),
        Msg::WorktreeFormClicked(field) => {
            if let Some(form) = ctx
                .state
                .worktree_picker
                .as_mut()
                .and_then(|overlay| overlay.form.as_mut())
            {
                form.focus = field;
            }
            Update::full()
        }
        Msg::WorktreeFormChanged(field, event) => {
            crate::ops::worktrees::form_changed(ctx, field, event)
        }
        Msg::WorktreeFormCycle(forward) => crate::ops::worktrees::form_cycle(ctx, forward),
        Msg::WorktreeFormClose => crate::ops::worktrees::close_form(ctx),
        Msg::WorktreeBranchesOpen => crate::ops::worktrees::branches_open(ctx),
        Msg::WorktreeBranchesClose => crate::ops::worktrees::branches_close(ctx),
        Msg::WorktreeBranchQuery(query) => crate::ops::worktrees::branch_query(ctx, query),
        Msg::WorktreeBranchSelect(index) => crate::ops::worktrees::branch_select(ctx, index),
        Msg::WorktreeBranchActivate(index) => crate::ops::worktrees::branch_activate(ctx, index),
        Msg::WorktreeFormSubmit => crate::ops::worktrees::submit_form(ctx),
        Msg::WorktreeExclude => crate::ops::worktrees::exclude_from_form(ctx),
        Msg::WorktreePreviewTick { epoch, revision } => {
            crate::ops::worktrees::preview_tick(ctx, epoch, revision)
        }
        Msg::SpatialMapClick(id, target, center) => {
            crate::ops::spatial::map_click(ctx, id, target, center)
        }
        Msg::Saved(msg) => crate::ops::saved::handle(ctx, msg),
        Msg::CloseLayoutPicker => crate::ops::layout_picker::cancel_layout_picker(ctx),
        Msg::LayoutPickerSelect(index) => {
            crate::ops::layout_picker::layout_picker_selection_changed(ctx, index)
        }
        Msg::SelectLayout(index) => crate::ops::layout_picker::select_layout(ctx, index),
        Msg::LayoutPickerSetDefault => crate::ops::layout_picker::layout_picker_set_default(ctx),
        Msg::ProfileSessionsDiscovered { epoch, rows } => {
            prompts::profile_sessions_discovered(ctx, epoch, rows)
        }
        Msg::CloseSessionPicker => prompts::close_session_picker(ctx),
        Msg::SessionsDiscovered {
            epoch,
            rows,
            host_status,
        } => prompts::sessions_discovered(ctx, epoch, rows, host_status),
        Msg::SessionPickerQueryChanged(query) => prompts::session_picker_query_changed(ctx, query),
        Msg::SessionPickerSelect(index) => prompts::session_picker_select(ctx, index),
        Msg::SessionPickerActivate(index) => prompts::session_picker_activate(ctx, index),
        Msg::SessionPickerActivateInNewWindow(index) => {
            crate::ops::session::activate_selected_session_in(
                ctx,
                index,
                crate::ops::session::SessionDestination::NewWindow,
            )
        }
        Msg::SessionPickerTab(index) => crate::ops::session::select_session_picker_tab(ctx, index),
        Msg::SessionPickerEphemeral => crate::ops::session::open_ephemeral_session(ctx),
        Msg::SessionPickerCreateFromQuery => prompts::session_picker_create_from_query(ctx),
        Msg::RemoteSessionKilled { entry, result } => {
            crate::ops::session::lifecycle::remote_session_killed(ctx, entry, result)
        }
        Msg::SessionPickerKillSelected => prompts::session_picker_kill_selected(ctx),
        Msg::SessionPickerRestartSelected => prompts::session_picker_restart_selected(ctx),
        Msg::SessionPickerDisconnectAttachment => {
            prompts::session_picker_disconnect_attachment(ctx)
        }
        Msg::Host(msg) => crate::ops::session::remotes::handle(ctx, msg),
        Msg::SessionPickerNameCurrent => prompts::session_picker_name_current(ctx),
        Msg::AgentPickerCycleFilter => crate::ops::agents::cycle_filter(ctx),
        Msg::AgentPickerTab(index) => crate::ops::agents::select_tab(ctx, index),
        Msg::PreviewPane(location) => crate::ops::pane_preview::open(ctx, location),
        Msg::Linked(msg) => crate::ops::linked::handle(ctx, msg),
        Msg::ClosePanePreview => crate::ops::pane_preview::close(ctx),
        Msg::CloseAgentPicker => crate::ops::agents::close_agent_picker(ctx),
        Msg::CloseAgentConversations => crate::ops::agent_conversations::close(ctx),
        Msg::AgentConversationsQueryChanged(query) => {
            crate::ops::agent_conversations::query_changed(ctx, query)
        }
        Msg::AgentConversationsSelect(id) => crate::ops::agent_conversations::select(ctx, id),
        Msg::AgentConversationsOpen(id) => {
            crate::ops::agent_conversations::open_conversation(ctx, id)
        }
        Msg::AgentConversationsMessage(message) => {
            crate::ops::agent_conversations::highlight(ctx, message)
        }
        Msg::AgentConversationsToggle(message) => {
            crate::ops::agent_conversations::toggle(ctx, message)
        }
        Msg::AgentConversationsBack => crate::ops::agent_conversations::back(ctx),
        Msg::AgentConversationsGoTo(pane) => crate::ops::agent_conversations::go_to(ctx, pane),
        Msg::AgentPickerQueryChanged(query) => crate::ops::agents::query_changed(ctx, query),
        Msg::AgentPickerSelect(location) => crate::ops::agents::select(ctx, location),
        Msg::AgentPickerActivate(location) => crate::ops::agents::activate(ctx, location, false),
        Msg::NotificationClicked { session, pane } => {
            // Pane ids are the session's own: another session may have one by the same number.
            if ctx.state.current().session_instance != session {
                return Update::none();
            }
            if ctx
                .state
                .scratch
                .panes
                .iter()
                .any(|p| p.id == pane && !p.closing)
            {
                if !ctx.state.scratch_visible {
                    let _ = crate::scratchpad::toggle(ctx);
                }
                crate::ops::focus::focus_pane(&mut ctx.state, pane);
                crate::ops::focus::request_pane_focus(ctx, pane);
                Update::full()
            } else if crate::ops::focus::focus_pane_anywhere(ctx, pane) {
                Update::full()
            } else {
                Update::none()
            }
        }
        Msg::AgentPickerActivateOther(location) => {
            crate::ops::agents::activate(ctx, location, true)
        }
        Msg::RemoteInstallProgress { target, installing } => {
            ctx.state.remote.hosts.set_installing(&target, installing);
            Update::full()
        }
        Msg::CloseCollaboration => prompts::close_collaboration(ctx),
        Msg::CollaborationQueryChanged(query) => prompts::collaboration_query_changed(ctx, query),
        Msg::CollaborationSelect(index) => prompts::collaboration_select(ctx, index),
        Msg::CollaborationGrant(index) => prompts::collaboration_grant(ctx, index),
        Msg::CollaborationDecline(index) => prompts::collaboration_decline(ctx, index),
        Msg::CollaborationKick(index) => prompts::collaboration_kick(ctx, index),
        Msg::RemoteAskpassPrompt {
            id,
            session,
            attach_epoch,
            connect_epoch,
            kind,
            prompt,
        } => prompts::askpass_prompt(
            ctx,
            crate::state::AskpassPrompt {
                id,
                session,
                attach_epoch,
                connect_epoch,
                kind,
                prompt,
                error: None,
            },
        ),
        Msg::RemoteAskpassExpired { id } => prompts::askpass_expired(ctx, id),
        Msg::RemoteAskpassChanged(event) => prompts::askpass_changed(ctx, event),
        Msg::SubmitRemoteAskpass => prompts::submit_askpass(ctx),
        Msg::AnswerRemoteAskpass(affirmative) => prompts::answer_askpass(ctx, affirmative),
        Msg::NeverOfferKeyLogin => prompts::never_offer_key_login(ctx),
        Msg::CancelRemoteAskpass => prompts::cancel_askpass(ctx),
        Msg::FollowPromptSelect(index) => prompts::follow_prompt_select(ctx, index),
        Msg::FollowPromptChoose(index) => prompts::follow_prompt_choose(ctx, index),
        Msg::PanSpatial(dx, dy) => crate::ops::spatial::pan(ctx, dx, dy),
        Msg::EndPanSpatial => crate::ops::spatial::end_pan(ctx),
        Msg::FocusPane(id) => panes::focus_pane(ctx, id),
        Msg::HoverPane(id, mods) => panes::hover_pane(ctx, id, mods),
        Msg::PersonActed => {
            crate::ops::presence::acted(&mut ctx.state);
            Update::none()
        }
        Msg::BeginMove(id, rect, x, y, width, height, modified) => {
            panes::begin_move(ctx, id, rect, x, y, width, height, modified)
        }
        Msg::MovePane(id, dx, dy, outside) => panes::move_pane(ctx, id, dx, dy, outside),
        Msg::EndMove(id, x, y, outside) => panes::end_move(ctx, id, x, y, outside),
        Msg::BeginResize(id, corner, x, y, modified) => {
            panes::begin_resize(ctx, id, corner, x, y, modified)
        }
        Msg::ResizePane(id, corner, from_x, from_y, x, y) => {
            panes::resize_pane(ctx, id, corner, from_x, from_y, x, y)
        }
        Msg::EndResize(id) => panes::end_resize(ctx, id),
        Msg::BeginResizeSplit(id, horizontal, x, y) => {
            panes::begin_resize_split(ctx, id, horizontal, x, y)
        }
        // The drag's begin message fixed its target; a move carries only where the pointer is.
        Msg::ResizeSplit(_, _, from_x, from_y, x, y)
        | Msg::ResizeSplitJunction(from_x, from_y, x, y) => {
            panes::resize_split(ctx, from_x, from_y, x, y)
        }
        Msg::BeginResizeSplitJunction(horizontal, vertical, x, y) => {
            panes::begin_resize_split_junction(ctx, horizontal, vertical, x, y)
        }
        Msg::EndResizeSplit => panes::end_resize_split(ctx),
        Msg::BeginScratchResize(from_y) => panes::begin_scratch_resize(ctx, from_y),
        Msg::ScratchResize(from_y, y) => panes::scratch_resize(ctx, from_y, y),
        Msg::EndScratchResize => panes::end_scratch_resize(ctx),
        Msg::FinishOpen(epoch, id, generation) => panes::finish_open(ctx, epoch, id, generation),
        Msg::PruneClosed(epoch, id, generation) => {
            crate::pane::lifecycle::prune_closed_pane(ctx, epoch, id, generation)
        }
        Msg::ActivatePane(epoch, id, generation) => {
            panes::activate_pane(ctx, epoch, id, generation)
        }
        Msg::CopyFeedbackExpired(attachment, id, epoch) => {
            panes::copy_feedback_expired(ctx, attachment, id, epoch)
        }
        Msg::PanePaste(id, event) => crate::ops::attachments::paste(ctx, id, event),
        Msg::MouseCopyFinished(result) => {
            crate::pane::pty_events::notifications::mouse_copy_finished(ctx, result)
        }
        Msg::PaneClipboardRead {
            id,
            local,
            generation,
            epoch,
            ticket,
            content,
        } => crate::actions::paste_clipboard_answer(
            ctx, id, local, generation, epoch, ticket, content,
        ),
        Msg::PaneUrlOpened(result) => crate::ops::links::url_opened(ctx, result),
        Msg::AttachmentUploadFinished(result) => {
            if let Err(error) = result {
                crate::pane::pty_events::notify_error(ctx, "Paste failed", error);
            }
            Update::full()
        }
        Msg::PaneInput(id, input) => panes::pane_input(ctx, id, input),
        Msg::PaneKey(id, key) => panes::pane_key(ctx, id, key),
        Msg::PaneLinkActivate(id, kind, link) => panes::pane_link_activate(ctx, id, kind, link),
        Msg::PaneLinkHover(id, link) => panes::pane_link_hover(ctx, id, link),
        Msg::OpenAgentRequest(id) => crate::ops::agent_conversations::open_request(ctx, id),
        Msg::ForwardPrefix(key) => panes::forward_prefix(ctx, key),
        Msg::PaneMouse(id, event) => panes::pane_mouse(ctx, id, event),
        Msg::PaneSelection(id, event) => crate::input::copy_mode::handle_selection(ctx, id, &event),
        Msg::PaneResize(id, cols, rows) => panes::pane_resize(ctx, id, cols, rows),
        Msg::PaneScroll(id, offset) => panes::pane_scroll(ctx, id, offset),
        Msg::AuthorizeExtensionControl {
            provenance,
            credential,
            origin,
            reply,
        } => {
            let _ = reply.send(crate::ops::extension_workers::authorize(
                &ctx.state, provenance, credential, origin,
            ));
            Update::none()
        }
        Msg::ExtensionSubscriptionOpen {
            id,
            provenance,
            worker,
            cancel,
            reply,
        } => {
            crate::ops::extensions::subscription_opened(ctx, id, provenance, worker, cancel, reply)
        }
        Msg::ExtensionRuntime { host, epoch, event } => {
            crate::ops::placement::runtime_event(ctx, host, epoch, event)
        }
        Msg::PlacementTick => crate::ops::placement::tick(ctx),
        Msg::ExtensionSubscriptionClosed { id } => {
            crate::ops::extensions::subscription_closed(ctx, id)
        }
        Msg::ControlRequest(envelope) => panes::control_request(ctx, envelope),
        Msg::MenuStream(msg) => crate::ops::menu_streams::handle(ctx, msg),
        Msg::SidebarStreamOpen { open, sender, ack } => {
            crate::ops::sidebar_streams::open(ctx, *open, sender, ack)
        }
        Msg::SidebarStreamSnapshot {
            stream_id,
            tab,
            producer,
            snapshot,
        } => crate::ops::sidebar_streams::snapshot(ctx, stream_id, tab, producer, snapshot),
        Msg::SidebarStreamClosed {
            stream_id,
            tab,
            producer,
        } => crate::ops::sidebar_streams::closed(ctx, stream_id, tab, producer),
        Msg::PublishStreamOpen {
            stream_id,
            requested_pane,
            source_session,
            kind,
            name,
            extension,
            worker,
            sender,
            ack,
        } => crate::ops::published_rows::stream_opened(
            ctx,
            crate::ops::published_rows::PublishOpen {
                stream_id,
                requested_pane,
                source_session,
                kind,
                name,
                extension,
                worker,
            },
            sender,
            ack,
        ),
        Msg::PublishedRowsReported {
            responses,
            stream_id,
            pane_id,
            rows,
        } => crate::ops::published_rows::rows_reported(ctx, stream_id, pane_id, rows, responses),
        Msg::PublishStreamClosed { stream_id, pane_id } => {
            crate::ops::published_rows::stream_closed(ctx, stream_id, pane_id)
        }
        Msg::PickStreamOpen {
            id,
            title,
            placeholder,
            empty,
            width,
            actions,
            tabs,
            tab,
            report_query,
            preview,
            multi,
            extension,
            worker,
            sender,
            ack,
        } => {
            let title = match crate::ops::pick::worker_title(ctx, worker, title, "Pick") {
                Ok(title) => title,
                Err(response) => {
                    let _ = ack.send(response);
                    return Update::none();
                }
            };
            crate::ops::pick::open_pick_stream(
                ctx,
                crate::ops::pick::PickOpen {
                    id,
                    title,
                    placeholder,
                    empty,
                    width,
                    actions,
                    tabs,
                    tab,
                    report_query,
                    preview,
                    multi,
                    extension,
                },
                sender,
                ack,
            )
        }
        Msg::PromptStreamOpen {
            id,
            mut prompt,
            extension,
            worker,
            sender,
            ack,
        } => {
            match crate::ops::pick::worker_title(ctx, worker, Some(prompt.title), "Input") {
                Ok(title) => prompt.title = title.unwrap_or_default(),
                Err(response) => {
                    let _ = ack.send(response);
                    return Update::none();
                }
            }
            crate::ops::pick::open_prompt_stream(ctx, id, prompt, extension, sender, ack)
        }
        Msg::PickQueryChanged(query) => crate::ops::pick::query_changed(ctx, query),
        Msg::PickActionKey(index) => crate::ops::pick::invoke_action(ctx, index),
        Msg::PickPromptChanged(event) => crate::ops::pick::prompt_changed(ctx, event),
        Msg::PickPromptSubmit => crate::ops::pick::prompt_submit(ctx),
        Msg::PickPromptCancel => crate::ops::pick::prompt_cancel(ctx),
        Msg::PickRowsReported {
            id,
            tab,
            rows,
            query_seq,
        } => crate::ops::pick::rows_reported(ctx, id, tab, rows, query_seq),
        Msg::PickPreviewReported { id, tab, preview } => {
            crate::ops::pick::preview_reported(ctx, id, tab, preview)
        }
        Msg::PickPreviewDue(id, revision) => crate::ops::pick::preview_due(ctx, id, revision),
        Msg::PickPreviewScroll(offset) => crate::ops::pick::scroll_preview(ctx, offset),
        Msg::PickTabSelected(index) => crate::ops::pick::tab_selected(ctx, index),
        Msg::PickStreamClosed { id } => crate::ops::pick::stream_closed(ctx, id),
        Msg::ClosePick => crate::ops::pick::close_pick(ctx),
        Msg::PickSelect(index) => crate::ops::pick::pick_select(ctx, index),
        Msg::PickMark(next) => crate::ops::pick::toggle_mark(ctx, next),
        Msg::PickSubmitMarks => crate::ops::pick::pick_activate(ctx, None),
        Msg::PickActivate(index) => crate::ops::pick::pick_activate(ctx, Some(index)),
        Msg::ServicesTick { epoch } => services::handle_tick(ctx, epoch),
        Msg::ServiceRestartDue { .. } => Update::none(),
        Msg::SessionConnected {
            epoch,
            name,
            client,
        } => session::connected(ctx, epoch, name, client),
        Msg::SessionHandoffPrepared {
            epoch,
            request_id,
            token,
            hold,
            error,
        } => crate::ops::relaunch::handoff_prepared(ctx, epoch, request_id, token, hold, error),
        Msg::SessionHandoffAborted { epoch, request_id } => {
            crate::ops::relaunch::handoff_aborted(ctx, epoch, request_id)
        }
        Msg::SessionHandoffCommitted {
            epoch,
            request_id,
            error,
        } => crate::ops::relaunch::handoff_committed(ctx, epoch, request_id, error),
        Msg::ScratchRuntimeFailed(message) => crate::scratchpad::runtime::failed(ctx, message),
        Msg::SessionDisconnected { epoch, name } => session::disconnected(ctx, epoch, name),
        Msg::RetrySessionReconnect => {
            if ctx.state.current().connection == crate::state::ConnectionState::Unreachable
                && !ctx.state.current().remote_session_lost
            {
                crate::ops::session::reconnect_current_session(ctx)
            } else {
                Update::none()
            }
        }
        Msg::RecreateLostRemoteSession => crate::ops::session::recreate_lost_remote_session(ctx),
        Msg::AbandonSessionReconnect => crate::ops::session::abandon_session_reconnect(ctx),
        Msg::DrainSessionFrames { epoch, mailbox } => {
            drain_session_frames(_app, ctx, epoch, mailbox).update
        }
        Msg::SessionAttachFailed { epoch, message } => {
            let failure = message.clone();
            session::attach_failed(ctx, epoch, message).merge(crate::ops::relaunch::attach_settled(
                ctx,
                epoch,
                crate::ops::relaunch::Settled::Failed(&failure),
            ))
        }
        Msg::ConnectHoldElapsed(epoch) => crate::ops::session::connect_hold_elapsed(ctx, epoch),
        Msg::SessionLost { epoch, message } => {
            let failure = message.clone();
            session::lost(ctx, epoch, message).merge(crate::ops::relaunch::attach_settled(
                ctx,
                epoch,
                crate::ops::relaunch::Settled::Failed(&failure),
            ))
        }
        Msg::SessionAttached {
            epoch,
            session_instance,
            session: name,
            client_id,
            panes,
            layout_rev,
            layout,
            controller,
            clients,
            input_locked,
            allow_takeover,
            read_only,
            origin,
            handoff_claimed,
        } => session::attached(
            ctx,
            epoch,
            session_instance,
            name,
            client_id,
            panes,
            layout_rev,
            layout,
            controller,
            clients,
            input_locked,
            allow_takeover,
            read_only,
            origin,
        )
        .merge(crate::ops::relaunch::attach_settled(
            ctx,
            epoch,
            crate::ops::relaunch::Settled::Landed { handoff_claimed },
        )),
        Msg::RelaunchCandidate { generation, result } => {
            crate::ops::relaunch::candidate_found(ctx, generation, result)
        }
        Msg::SelfUpdateProgress { generation, event } => {
            crate::ops::self_update::progress(ctx, generation, event)
        }
        Msg::SelfUpdateFinished { generation, result } => {
            crate::ops::self_update::finished(ctx, generation, result)
        }
        Msg::SelfUpdateSettled { generation } => crate::ops::self_update::settled(ctx, generation),
        Msg::SelfUpdateHide => crate::ops::self_update::hide(ctx),
        Msg::SelfUpdateRestart { version, note } => {
            crate::ops::self_update::restart_installed(ctx, version, note)
        }
        Msg::SelfUpdateRetry => crate::ops::self_update::retry(ctx),
        Msg::RelaunchConfirm => crate::ops::relaunch::confirm(ctx),
        Msg::RelaunchCancel => crate::ops::relaunch::close(ctx),
        Msg::RelaunchAnswerTimeout { attempt } => {
            crate::ops::relaunch::answer_timeout(ctx, attempt)
        }
        Msg::RelaunchRestoreNext => crate::ops::relaunch::restore_next(ctx),
        Msg::RelaunchUpgraded { attempt, result } => {
            crate::ops::relaunch::upgraded(ctx, attempt, result)
        }
        Msg::SessionOriginSet { epoch, origin } => session::origin_set(ctx, epoch, origin),
        Msg::SessionPaneMetadata {
            epoch,
            local,
            meta,
            cell_width,
            cell_height,
        } => session::control_replies::pane_metadata(
            ctx,
            epoch,
            local,
            meta,
            cell_width,
            cell_height,
        ),
        Msg::SessionLayoutCommitted {
            epoch,
            rev,
            author,
            layout,
            live,
        } => session::layout_committed(ctx, epoch, rev, author, layout, live),
        Msg::SessionLayoutRejected {
            epoch,
            current_rev,
            layout,
        } => session::layout_rejected(ctx, epoch, current_rev, layout),
        Msg::SessionDragChanged {
            epoch,
            author,
            drag,
        } => session::drag_changed(ctx, epoch, author, drag),
        Msg::SessionControllerChanged {
            epoch,
            controller,
            reason,
        } => session::controller_changed(ctx, epoch, controller, reason),
        Msg::SessionClientsChanged {
            epoch,
            clients,
            input_locked,
            allow_takeover,
        } => session::clients_changed(ctx, epoch, clients, input_locked, allow_takeover),
        Msg::SessionPaneFitChanged {
            epoch,
            pane_id,
            generation,
            fit,
        } => session::pane_fit_changed(ctx, epoch, pane_id, generation, fit),
        Msg::SessionControlRequested { epoch, from } => {
            session::control_requested(ctx, epoch, from)
        }
        Msg::SessionControlDeclined { epoch } => session::control_declined(ctx, epoch),
        Msg::SessionPing { epoch, seq } => session::ping(ctx, epoch, seq),
        Msg::SessionNotifications {
            epoch,
            session_instance,
            session: name,
            notifications,
        } => session::session_notifications(ctx, epoch, session_instance, name, notifications),
        Msg::SessionEvent { epoch, event } => session::session_event(ctx, epoch, event),
        Msg::SessionActions { epoch, actions } => session::session_actions(ctx, epoch, actions),
        Msg::AgentRequestsChanged {
            epoch,
            requests,
            server_now_unix_ms,
        } => session::agent_requests_changed(ctx, epoch, requests, server_now_unix_ms),
        Msg::AgentHandoffEnded { target, revision } => {
            session::agent_handoff_ended(ctx, target, revision)
        }
        Msg::ControlCallerGone { caller } => crate::ops::attached_control::caller_gone(ctx, caller),
        Msg::RunPaletteAction(id) => crate::ops::attached_control::run_palette_action(ctx, id),
        Msg::SessionInputMarked { epoch: _, token } => {
            crate::ops::capture_wait::input_marked(ctx, token)
        }
        Msg::CaptureWaitTick => crate::ops::capture_wait::tick(ctx),
        Msg::SessionIgnored => Update::none(),
        Msg::SessionRuntimeMetrics { epoch } => {
            if publishes_runtime_metrics(epoch, ctx.state.runtime_epoch, ctx.devtools_visible()) {
                publish_devtools_metrics(ctx);
            }
            Update::none()
        }
        Msg::DevtoolsMetricsTick => devtools_metrics_tick(_app, ctx),
        Msg::FlushPaneResizes { epoch, generation } => {
            session::flush_pane_resizes(ctx, epoch, generation)
        }
        Msg::FlushLayoutCommit { epoch } => session::flush_layout_commit(ctx, epoch),
        Msg::SessionOutput {
            media,
            metadata,
            epoch,
            pane_id,
            local,
            generation,
            bytes,
        } => session::output(
            ctx, epoch, pane_id, local, generation, metadata, bytes, media,
        ),
        Msg::SessionResized {
            epoch,
            pane_id,
            local,
            generation,
            cols,
            rows,
            cell,
        } => session::resized(ctx, epoch, pane_id, local, generation, cols, rows, cell),
        Msg::SessionPaneReset {
            epoch,
            pane_id,
            generation,
            cols,
            rows,
            cell,
            history_pending,
        } => session::pane_reset(
            ctx,
            epoch,
            pane_id,
            generation,
            cols,
            rows,
            cell,
            history_pending,
        ),
        Msg::SessionPaneHistorySnapshot {
            epoch,
            pane_id,
            generation,
            snapshot,
        } => session::pane_history_snapshot(ctx, epoch, pane_id, generation, snapshot),
        Msg::SessionPaneHistoryFallback {
            epoch,
            pane_id,
            generation,
        } => session::pane_history_fallback(ctx, epoch, pane_id, generation),
        Msg::HistoryHydrationTick { epoch } => session::history_hydration_tick(ctx, epoch),
        Msg::SessionExited {
            epoch,
            pane_id,
            local,
            generation,
            code,
        } => session::exited(ctx, epoch, pane_id, local, generation, code),
        Msg::SessionPaneLoggingChanged {
            epoch,
            pane_id,
            local,
            generation,
            enabled,
            path,
            error,
        } => session::pane_logging_changed(
            ctx, epoch, pane_id, local, generation, enabled, path, error,
        ),
        Msg::DragAndDrop(msg) => drag_and_drop::handle(ctx, msg),
        Msg::SessionProgramStatusChanged {
            epoch,
            pane_id,
            local,
            generation,
            initial,
            snapshot,
        } => session::status::program_status_changed(
            ctx, epoch, pane_id, local, generation, initial, snapshot,
        ),
        Msg::SessionPaneRuntimeChanged {
            epoch,
            pane_id,
            local,
            generation,
            agents,
            state,
        } => session::pane_runtime_changed(ctx, epoch, pane_id, local, generation, agents, state),
        Msg::SessionAgentReportResult {
            epoch,
            request_id,
            response,
        } => session::agent_report_result(ctx, epoch, request_id, response),
        Msg::SessionSendMouseResult {
            epoch,
            request_id,
            response,
        } => session::send_mouse_result(ctx, epoch, request_id, response),
        Msg::SessionAttachedControlResult {
            epoch,
            request_id,
            response,
        } => crate::ops::attached_control::result(ctx, epoch, request_id, response),
        Msg::SessionRelayedControl {
            epoch,
            relay_id,
            request,
        } => crate::ops::controller_relay::run(ctx, epoch, relay_id, request),
        Msg::RelayedControlAnswered {
            epoch,
            relay_id,
            response,
        } => {
            crate::ops::controller_relay::answer(ctx, epoch, relay_id, response);
            Update::none()
        }
        Msg::SessionSpawnResult {
            epoch,
            pane_id,
            local,
            generation,
            pid,
            ok,
            error,
        } => session::spawn_result(ctx, epoch, pane_id, local, generation, pid, ok, error),
        Msg::ReplayInputDeadline {
            epoch,
            pane_id,
            generation,
        } => session::replay_input_deadline(ctx, epoch, pane_id, generation),
        Msg::SpawnReplyDeadline {
            epoch,
            pane_id,
            local,
            generation,
        } => session::spawn_reply_deadline(ctx, epoch, pane_id, local, generation),
        Msg::SessionError { epoch, message } => session::error(ctx, epoch, message),
        Msg::SessionEvicted { epoch, message } => session::evicted(ctx, epoch, message),
        Msg::SessionRenamed {
            epoch,
            session: name,
        } => session::renamed(ctx, epoch, name),
        Msg::SessionRecordingEnded { epoch, stopped } => {
            crate::ops::recording::ended(ctx, epoch, stopped)
        }
    }
}

fn drain_session_frames(
    app: &mut AppRoot,
    ctx: &mut Context<AppRoot>,
    epoch: u64,
    mailbox: std::sync::Arc<crate::session::client::InboundMailbox>,
) -> HandledUpdate {
    let Some((event, event_bytes, has_more)) = mailbox.pop() else {
        mailbox.finish_drain();
        return HandledUpdate {
            update: Update::none(),
            post_update: PostUpdateKind::Full,
        };
    };
    if !has_more {
        let handled = inbound_event_update(app, ctx, epoch, &mailbox, event);
        mailbox.finish_drain();
        return handled;
    }

    let started = std::time::Instant::now();
    drain_inbound_events_from_first(
        &mailbox,
        (event, event_bytes),
        || started.elapsed(),
        |event| inbound_event_update(app, ctx, epoch, &mailbox, event),
    )
}

#[cfg(test)]
fn drain_inbound_events(
    mailbox: &std::sync::Arc<crate::session::client::InboundMailbox>,
    elapsed: impl FnMut() -> std::time::Duration,
    handle: impl FnMut(crate::session::client::InboundEvent) -> HandledUpdate,
) -> HandledUpdate {
    let Some((event, event_bytes, _)) = mailbox.pop() else {
        mailbox.finish_drain();
        return HandledUpdate {
            update: Update::none(),
            post_update: PostUpdateKind::Full,
        };
    };
    drain_inbound_events_from_first(mailbox, (event, event_bytes), elapsed, handle)
}

fn drain_inbound_events_from_first(
    mailbox: &std::sync::Arc<crate::session::client::InboundMailbox>,
    first: (crate::session::client::InboundEvent, usize),
    mut elapsed: impl FnMut() -> std::time::Duration,
    mut handle: impl FnMut(crate::session::client::InboundEvent) -> HandledUpdate,
) -> HandledUpdate {
    let (event, event_bytes) = first;
    let mut entries = 1usize;
    let mut bytes = event_bytes;
    let mut aggregate = handle(event);
    if aggregate.update.has_command() {
        mailbox.finish_drain();
        return aggregate;
    }

    while inbound_drain_has_capacity(entries, bytes, elapsed()) {
        let Some((event, event_bytes, _)) = mailbox.pop() else {
            break;
        };
        bytes = bytes.saturating_add(event_bytes);
        entries += 1;

        let next = handle(event);
        let has_command = next.update.has_command();
        aggregate = merge_handled_updates(aggregate, next);
        // Yield at the first command so subsequent inbound events are not coalesced across
        // an asynchronous-work boundary.
        if has_command {
            break;
        }
    }

    mailbox.finish_drain();
    aggregate
}

fn inbound_drain_has_capacity(entries: usize, bytes: usize, elapsed: std::time::Duration) -> bool {
    // The byte and time budgets are deliberately soft: they are checked between entries, and the
    // first entry always runs. One already-coalesced output entry can therefore exceed either
    // budget, which guarantees progress without making the previous one-entry behavior worse.
    entries < INBOUND_DRAIN_MAX_ENTRIES
        && bytes < INBOUND_DRAIN_MAX_BYTES
        && (entries == 0 || elapsed < INBOUND_DRAIN_MAX_TIME)
}

fn inbound_event_update(
    app: &mut AppRoot,
    ctx: &mut Context<AppRoot>,
    epoch: u64,
    mailbox: &crate::session::client::InboundMailbox,
    event: crate::session::client::InboundEvent,
) -> HandledUpdate {
    if epoch == crate::scratchpad::runtime::SCRATCH_RUNTIME_EPOCH {
        return match event {
            crate::session::client::InboundEvent::Frame(frame) => {
                match crate::scratchpad::runtime::message_for_frame(ctx.state.runtime_epoch, *frame)
                {
                    Some(message) => HandledUpdate {
                        post_update: post_update_kind(&message),
                        update: handle_msg_inner(app, message, ctx),
                    },
                    None => HandledUpdate {
                        update: Update::none(),
                        post_update: PostUpdateKind::Full,
                    },
                }
            }
            crate::session::client::InboundEvent::HistorySnapshot { .. }
            | crate::session::client::InboundEvent::HistorySnapshotFallback { .. } => {
                HandledUpdate {
                    update: Update::none(),
                    post_update: PostUpdateKind::Passive,
                }
            }
            crate::session::client::InboundEvent::Disconnected => HandledUpdate {
                update: crate::scratchpad::runtime::failed(
                    ctx,
                    "private PTY host disconnected".to_string(),
                ),
                post_update: PostUpdateKind::Full,
            },
            crate::session::client::InboundEvent::Failed(message) => HandledUpdate {
                update: crate::scratchpad::runtime::failed(ctx, message),
                post_update: PostUpdateKind::Full,
            },
        };
    }

    match event {
        crate::session::client::InboundEvent::Frame(frame) => {
            let message = crate::session::bootstrap::server_message_to_msg(epoch, *frame);
            if let Msg::SessionRenamed { session, .. } = &message {
                mailbox.renamed(session);
            }
            HandledUpdate {
                post_update: post_update_kind(&message),
                update: handle_msg_inner(app, message, ctx),
            }
        }
        crate::session::client::InboundEvent::HistorySnapshot {
            pane_id,
            generation,
            snapshot,
        } => {
            let message = Msg::SessionPaneHistorySnapshot {
                epoch,
                pane_id,
                generation,
                snapshot: std::sync::Arc::new(std::sync::Mutex::new(Some(*snapshot))),
            };
            HandledUpdate {
                post_update: post_update_kind(&message),
                update: handle_msg_inner(app, message, ctx),
            }
        }
        crate::session::client::InboundEvent::HistorySnapshotFallback {
            pane_id,
            generation,
        } => {
            let message = Msg::SessionPaneHistoryFallback {
                epoch,
                pane_id,
                generation,
            };
            HandledUpdate {
                post_update: post_update_kind(&message),
                update: handle_msg_inner(app, message, ctx),
            }
        }
        crate::session::client::InboundEvent::Disconnected => HandledUpdate {
            update: session::disconnected(ctx, epoch, mailbox.session_name()),
            post_update: PostUpdateKind::Full,
        },
        crate::session::client::InboundEvent::Failed(message) => HandledUpdate {
            update: session::transport_failed(ctx, epoch, mailbox.session_name(), message),
            post_update: PostUpdateKind::Full,
        },
    }
}

fn merge_handled_updates(left: HandledUpdate, right: HandledUpdate) -> HandledUpdate {
    HandledUpdate {
        update: left.update.merge(right.update),
        post_update: if left.post_update == PostUpdateKind::SessionOutputOnly
            && right.post_update == PostUpdateKind::SessionOutputOnly
        {
            PostUpdateKind::SessionOutputOnly
        } else {
            PostUpdateKind::Full
        },
    }
}

/// Physical modifier reports drive desktop selection pointers, picker navigation and shortcut recording.
/// Derived after every message and key so closing an overlay always restores normal reporting.
pub(crate) fn sync_modifier_key_reporting(ctx: &mut Context<AppRoot>) {
    let capturing = ctx
        .state
        .keybindings
        .as_ref()
        .is_some_and(crate::state::KeybindingsState::is_capturing);
    let picker = matches!(
        ctx.state.modal_overlay(),
        Some(
            "collaboration"
                | "sharing"
                | "transfer"
                | "agent-picker"
                | "remote-picker"
                | "session-picker"
                | "worktree-picker"
                | "profile-picker"
                | "search"
                | "pick"
                | "layout-picker"
                | "theme-picker"
                | "help"
                | "extensions"
                | "settings"
                | "palette"
        )
    );
    let editing_binding = ctx
        .state
        .keybindings
        .as_ref()
        .is_some_and(|state| !matches!(state.stage, crate::state::KeybindingEditorStage::List));
    let shift_repeat = ctx.state.shift_move_repeat
        && ctx.state.mode == crate::state::Mode::Normal
        && !ctx.state.has_modal_overlay();
    if ctx.state.shift_move_repeat && !shift_repeat {
        ctx.state.shift_move_repeat = false;
    }
    let worktree_preview = sidebar::ctrl_preview_active(&ctx.state);
    let desktop = ctx.state.config.input.frontend != crate::config::InputFrontend::Terminal;
    ctx.set_modifier_key_reporting(
        desktop || capturing || shift_repeat || (picker && !editing_binding) || worktree_preview,
    );
    // Only the terminal frontend needs to pause reporting for the outer terminal's Shift+drag.
    ctx.set_modifier_key_reporting_keeps_shift(desktop || capturing || shift_repeat);
}

/// The epilogue every handled message runs through, so state that several messages can disturb is
/// repaired in one place rather than by each of them.
///
/// The full reconciliation sequence runs after every ordinary state-changing message, so a message
/// does not have to know which derived state it touched. Two classes return early instead:
/// `PostUpdateKind::SessionOutputOnly` (hot-path PTY output) runs only the command-dirty guard, and
/// `PostUpdateKind::Passive` messages that leave the update at `UpdateLevel::None` (such as
/// `TerminalPresented`) run nothing. A step added to the full sequence must therefore be cheap and
/// idempotent (safe to run repeatedly), and must not rely on seeing those skipped messages. Each step is annotated with what it
/// repairs.
fn post_update_sync(
    ctx: &mut Context<AppRoot>,
    mut update: Update,
    is_layout_flush: bool,
    post_update: PostUpdateKind,
) -> Update {
    // PTY bytes cannot change pane topology, focus, sidebar visibility/configuration, the session
    // refresh epoch, terminal-palette inputs, help focus, or shared layout. Keep their hot-path
    // epilogue to the cheap command-dirty guard, preserving that chokepoint if output-side behavior
    // grows later. Alert pulses are armed at the point where output first raises an unseen-output
    // or bell marker, so ordinary chunks do not have to scan every pane for alerts.
    if post_update == PostUpdateKind::SessionOutputOnly {
        crate::commands::sync_if_needed(ctx);
        return update;
    }
    if post_update == PostUpdateKind::Passive && update.level() == UpdateLevel::None {
        return update;
    }

    // Repairs: which panes the session is told this client is showing, after focus, workspace,
    // layout or attachment changes.
    if ctx.state.has_linked_panes() || !ctx.state.linked.fits.is_empty() {
        crate::ops::linked_fit::sync(ctx);
    }
    session::presentation::sync_interest(ctx);
    #[cfg(all(unix, feature = "native-pane"))]
    {
        update = update.merge(crate::ops::native_panes::sync(ctx));
    }
    // Repairs: a desktop window's workbar, after its workspaces or their panes change.
    if ctx.state.sync_window_workbar() {
        update = update.merge(Update::full());
    }
    // Repairs: what this desktop window tells the others it shows.
    crate::ops::window_registry::sync(ctx);
    // Repairs: a previewed font size, after its editor closed without applying it.
    crate::ops::font_size::sync_preview(ctx);
    // Repairs: closed panes whose retention window has ended.
    ctx.state.current_mut().retired_panes.expire();
    for attachment in ctx.state.background.values_mut() {
        attachment.retired_panes.expire();
    }
    // Repairs: a scrollback search left pointing at a pane that has since closed.
    let stale_search = ctx.state.search.as_ref().is_some_and(|search| {
        crate::pane::lifecycle::find_pane(&ctx.state, search.target).is_none()
    });
    if stale_search {
        ctx.state.search = None;
        ctx.state.commands_dirty = true;
        update = update.merge(Update::full());
    }
    // Repairs: a context menu whose target closed, respawned, moved off screen, or left its picker,
    // or that `[mouse] context_menus` has since turned off.
    if crate::ops::context_menu::sync(&mut ctx.state) {
        update = update.merge(Update::full());
    }
    if crate::ops::git_diff::sync(&mut ctx.state) {
        update = update.merge(Update::full());
    }
    // Repairs: the alert pulse chain, armed when a pane or tab gains an alert and left to cancel
    // itself when none remain.
    panes::arm_alert_pulse(ctx);
    // Repairs: sidebar tree roots after cwd/project/session changes.
    sidebar::sync_tree_roots(ctx);
    // Repairs: the Worktrees tab's repository after focus moves to a pane in another checkout.
    if sidebar::sync_worktrees_tab(ctx) {
        update = update.merge(Update::full());
    }
    // Repairs: the worktree refresh tick, kept alive while something needs it.
    crate::ops::worktrees::ensure_tick(ctx);
    // Repairs: the pull request tick, kept alive while an agent view that shows them is open.
    crate::ops::pull_requests::ensure_tick(ctx);
    // Repairs: the directory command-backed sidebar tabs poll, after the focused pane's cwd moves.
    sidebar::sync_command_cwd(ctx);
    // Menu producers follow their authorization: dropped when a reload or a revoked worker ends it.
    crate::ops::menu_streams::reap(&mut ctx.state);
    // Stream producers follow their tab: dropped when a reload removes it, told when it is shown.
    crate::ops::sidebar_streams::reconcile(&mut ctx.state);
    crate::ops::sidebar_streams::sync_visibility(&mut ctx.state);
    // Repairs: the repository refresh chain, so exactly one runs while a Files, Git or Worktrees
    // tab is visible.
    sidebar::ensure_tree_refresh_armed(ctx);
    // Keep the Sessions tab's auto-refresh loop alive across session switches, creates, and reopens,
    // which bump the sessions epoch and would otherwise leave the tab frozen until it is reopened.
    sidebar::ensure_sessions_refresh_armed(ctx);
    // Repairs: host metadata workers, after connection intent changes.
    hosts::sync(ctx);
    // Repairs: placed extension processes, after attachments or generations change or a restart
    // falls due.
    crate::ops::placement::sync(ctx);
    // Repairs: the runtime cursor trail and pointer feedback, after config or theme changes.
    crate::app::sync_cursor_trail(ctx);
    ctx.set_pointer_mode(ctx.state.config.cursor.pointer.runtime());
    // Repairs: the workspace slide, after a workspace or session switch.
    crate::view::animation::sync_workspace_slide(ctx);
    // Repairs: the agents picker's cursor, kept on a matching row as snapshots arrive.
    if crate::ops::agents::sync_picker_selection(&mut ctx.state) {
        update = update.merge(Update::full());
    }

    // Repairs: the theme's terminal palette inputs, after the host reports a new palette.
    if crate::ops::theme::apply_terminal_palette_to_state(&mut ctx.state) {
        update = update.merge(Update::full());
    }

    // Repairs: live tutorial task observer, before dialog checks so finishing the final task once
    // a modal closes transitions smoothly to the Complete card.
    if crate::ops::welcome::observe_practice(ctx) {
        update = update.merge(Update::full());
    }

    // Repairs: dialogs held back until a session is on screen (the welcome card, release notes),
    // then the usage count notice and the agent extension hint they would otherwise cover.
    if crate::ops::welcome::show_if_due(ctx)
        || crate::ops::release_notes::show_if_due(ctx)
        || overlays::usage_count_notice_if_due(ctx)
        || crate::ops::agent_extension_hint::show_if_due(ctx)
    {
        update = update.merge(Update::full());
    }

    // Repairs: the command registry, after anything it renders from moves.
    crate::commands::sync_if_needed(ctx);
    // Repairs: the hold that keeps the previous picture up while a new attach connects.
    crate::ops::session::arm_connect_hold(ctx);

    // The Keybindings search field owns every key while the list is showing; only its capture and
    // reset dialogs take focus away.
    if ctx
        .state
        .keybindings
        .as_ref()
        .is_some_and(|keybindings| keybindings.stage == crate::state::KeybindingEditorStage::List)
        && !ctx.has_focus_within_key(crate::view::help_filter_key())
    {
        ctx.request_focus(crate::view::help_filter_key());
    }
    // Repairs: modifier-key reporting, after a capture, picker or sidebar preview opens or closes.
    sync_modifier_key_reporting(ctx);
    // Repairs: the host terminal's window title, after the focused pane or session changes.
    host_title::sync(ctx);
    // Repairs: the framework's app-wide theme and translucent backdrop passthrough, after a theme
    // or cursor-blink change.
    crate::ops::theme::sync_app_theme(ctx);
    // Repairs: drag-and-drop registration with the host, and drags over panes that have gone.
    crate::ops::drag_and_drop::sync(ctx);
    // Repairs: foreground predictive echo state after focus, mode, session, or config changes.
    if crate::pane::predictive_echo::sync_state(&mut ctx.state) {
        update = update.merge(Update::full());
    }

    // Before the layout diff below, so a pinned pane gathered onto this client's workspace (after a
    // takeover, an attach, or a scripted move) is published with everything else.
    if crate::ops::focus::keep_pinned_panes_on_active_workspace(&mut ctx.state) {
        crate::ops::focus::request_current_pane_focus(ctx);
    }
    // Repairs: focus never rests on a pane a script or another client minimized.
    if crate::ops::minimize::leave_minimized_focus(&mut ctx.state) {
        crate::ops::focus::request_current_pane_focus(ctx);
    }
    // Repairs: each workspace's own remembered focus, which a pinned pane must not overwrite.
    crate::ops::focus::note_unpinned_focus(&mut ctx.state);

    // Repairs: a torn-off desktop window left without panes closes, and windows that went away
    // without closing open again.
    crate::ops::window::close_if_emptied(ctx);
    crate::ops::window::reopen_windows(ctx);
    crate::ops::workspace_drag::follow_workspaces(ctx);
    // Record the final focus, including any fallback after a close or a switch.
    ctx.state.sync_jump_history();

    // Layout commit chokepoint: after every message, schedule a bounded trailing-edge diff. The
    // flush message itself is excluded so an idle client does not perpetually re-arm the timer.
    if !is_layout_flush {
        crate::ops::session::schedule_layout_commit(ctx);
    }

    update
}

/// A parked attachment's server answers too; only the one on screen feeds DevTools.
fn publishes_runtime_metrics(epoch: u64, current_epoch: u64, devtools_visible: bool) -> bool {
    epoch == current_epoch && devtools_visible
}

/// How often an open DevTools App tab is republished, and the server asked for fresh numbers.
const DEVTOOLS_METRICS_INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);

/// Publishing never draws an app frame: DevTools rebuilds only its own panel to show the rows.
fn publish_devtools_metrics(ctx: &mut Context<AppRoot>) {
    let rows = ctx.state.current().runtime_metrics().devtools_rows();
    ctx.set_devtools_metrics(|| rows);
}

fn devtools_metrics_tick(app: &AppRoot, ctx: &mut Context<AppRoot>) -> Update {
    if !ctx.devtools_visible() {
        app.devtools_metrics_ticking.set(false);
        return Update::none();
    }
    publish_devtools_metrics(ctx);
    if let Some(client) = &ctx.state.current().session_client {
        client.request_runtime_metrics();
    }
    Update::command_only(ctx.link().command_after(DEVTOOLS_METRICS_INTERVAL, |link| {
        link.send(Msg::DevtoolsMetricsTick)
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::protocol::{Frame, ServerMessage};
    use tui_lipan::{TestBackend, UpdateLevel};

    fn classified(update: Update, post_update: PostUpdateKind) -> HandledUpdate {
        HandledUpdate {
            update,
            post_update,
        }
    }

    fn seed_stale_search(backend: &mut TestBackend<AppRoot>) {
        backend.state_mut().search = Some(crate::state::ScrollbackSearchState::new(
            crate::pane::id::PaneId::MAX,
        ));
    }

    fn mailbox_with_frames(
        count: usize,
    ) -> (
        TestBackend<AppRoot>,
        std::sync::Arc<crate::session::client::InboundMailbox>,
    ) {
        let mut backend = TestBackend::new(AppRoot::default());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while backend.state().command_link.is_none() {
            assert!(
                std::time::Instant::now() < deadline,
                "the test backend never delivered its command link"
            );
            backend.pump().expect("settle test mount");
            std::thread::yield_now();
        }
        let mailbox = crate::session::client::InboundMailbox::new(
            backend.state().runtime_epoch,
            "batch-test".to_string(),
            backend
                .state()
                .command_link
                .clone()
                .expect("command link settled above"),
        );
        for index in 0..count {
            // Distinct generations keep these as separate queue entries. These tests exercise the
            // drain budget and command yielding, not mailbox coalescing.
            mailbox
                .push(Frame::PaneOutput {
                    media: None,
                    metadata: crate::session::protocol::OutputMetadata::default(),
                    pane_id: (index % 2) as crate::pane::id::PaneId + 1,
                    local: false,
                    generation: index as u64 + 1,
                    bytes: vec![index as u8],
                })
                .expect("test frame must fit in the inbound mailbox");
        }
        (backend, mailbox)
    }

    fn run_drain_test(test: impl FnOnce() + Send + 'static) {
        // Full-app test setup and update dispatch can exceed the harness's default 2 MiB stack.
        crate::test_support::on_large_stack(test);
    }

    #[test]
    fn runtime_metrics_publish_for_current_but_not_parked_visible_attachment() {
        let current_epoch = 7;
        let parked_epoch = 6;
        assert!(publishes_runtime_metrics(
            current_epoch,
            current_epoch,
            true
        ));
        assert!(!publishes_runtime_metrics(
            parked_epoch,
            current_epoch,
            true
        ));
        assert!(!publishes_runtime_metrics(
            current_epoch,
            current_epoch,
            false
        ));
    }

    #[test]
    fn inbound_drain_budget_always_allows_one_entry_then_enforces_every_limit() {
        assert!(inbound_drain_has_capacity(0, 0, INBOUND_DRAIN_MAX_TIME));
        assert!(!inbound_drain_has_capacity(
            INBOUND_DRAIN_MAX_ENTRIES,
            0,
            std::time::Duration::ZERO,
        ));
        assert!(!inbound_drain_has_capacity(
            1,
            INBOUND_DRAIN_MAX_BYTES,
            std::time::Duration::ZERO,
        ));
        assert!(!inbound_drain_has_capacity(1, 0, INBOUND_DRAIN_MAX_TIME,));
    }

    #[test]
    fn inbound_drain_consumes_64_entries_and_reschedules_the_65th() {
        run_drain_test(|| {
            let (_backend, mailbox) = mailbox_with_frames(INBOUND_DRAIN_MAX_ENTRIES + 1);
            mailbox.activate();
            let mut handled = 0usize;

            let handled_update = drain_inbound_events(
                &mailbox,
                || std::time::Duration::ZERO,
                |_| {
                    handled += 1;
                    classified(Update::none(), PostUpdateKind::SessionOutputOnly)
                },
            );

            assert_eq!(handled, INBOUND_DRAIN_MAX_ENTRIES);
            assert_eq!(handled_update.update.level(), UpdateLevel::None);
            assert_eq!(
                handled_update.post_update,
                PostUpdateKind::SessionOutputOnly
            );
            assert!(mailbox.drain_is_scheduled());
            assert!(mailbox.pop().is_some(), "the 65th entry must remain queued");
            assert!(mailbox.pop().is_none());
        });
    }

    #[test]
    fn drain_session_frames_handles_multiple_real_mailbox_entries_in_one_dispatch() {
        run_drain_test(|| {
            let (mut backend, mailbox) = mailbox_with_frames(3);
            let epoch = backend.state().runtime_epoch;
            seed_stale_search(&mut backend);

            backend
                .update_level(Msg::DrainSessionFrames {
                    epoch,
                    mailbox: std::sync::Arc::clone(&mailbox),
                })
                .expect("dispatch real mailbox drain");

            assert!(mailbox.is_empty());
            assert!(
                backend.state().search.is_some(),
                "an output-only batch must skip full post-update bookkeeping"
            );
        });
    }

    #[test]
    fn drain_session_frames_runs_full_bookkeeping_for_a_mixed_batch() {
        run_drain_test(|| {
            let (mut backend, mailbox) = mailbox_with_frames(1);
            let epoch = backend.state().runtime_epoch;
            mailbox
                .push(Frame::Control(ServerMessage::Resized {
                    pane_id: 1,
                    local: false,
                    generation: 1,
                    cols: 80,
                    rows: 24,
                    cell_width: 0,
                    cell_height: 0,
                }))
                .expect("test control frame must fit in the inbound mailbox");
            seed_stale_search(&mut backend);

            backend
                .update_level(Msg::DrainSessionFrames {
                    epoch,
                    mailbox: std::sync::Arc::clone(&mailbox),
                })
                .expect("dispatch mixed mailbox drain");

            assert!(mailbox.is_empty());
            assert!(
                backend.state().search.is_none(),
                "a control frame must retain full post-update bookkeeping"
            );
        });
    }

    #[test]
    fn drain_session_frames_runs_full_bookkeeping_for_an_empty_batch() {
        run_drain_test(|| {
            let (mut backend, mailbox) = mailbox_with_frames(0);
            let epoch = backend.state().runtime_epoch;
            seed_stale_search(&mut backend);

            backend
                .update_level(Msg::DrainSessionFrames {
                    epoch,
                    mailbox: std::sync::Arc::clone(&mailbox),
                })
                .expect("dispatch empty mailbox drain");

            assert!(backend.state().search.is_none());
        });
    }

    #[test]
    fn drain_session_frames_handles_single_mailbox_entry() {
        run_drain_test(|| {
            let (mut backend, mailbox) = mailbox_with_frames(1);
            let epoch = backend.state().runtime_epoch;

            backend
                .update_level(Msg::DrainSessionFrames {
                    epoch,
                    mailbox: std::sync::Arc::clone(&mailbox),
                })
                .expect("dispatch single mailbox entry");

            assert!(mailbox.is_empty());
        });
    }

    #[test]
    fn a_lost_connection_is_noticed_after_its_session_was_renamed() {
        run_drain_test(|| {
            let (mut backend, mailbox) = mailbox_with_frames(0);
            let epoch = backend.state().runtime_epoch;
            let mut parked = crate::state::Attachment::new();
            parked.session_name = Some("batch-test".to_string());
            parked.session_attached = true;
            parked.connection = crate::state::ConnectionState::Connected;
            let state = backend.state_mut();
            state.background.insert(epoch, parked);
            state.runtime_epoch = epoch + 1;

            mailbox
                .push(Frame::Control(
                    crate::session::protocol::ServerMessage::Renamed {
                        session: "dev".to_string(),
                    },
                ))
                .expect("queue rename");
            mailbox.fail("connection lost".to_string());
            while !mailbox.is_empty() {
                backend
                    .update_level(Msg::DrainSessionFrames {
                        epoch,
                        mailbox: std::sync::Arc::clone(&mailbox),
                    })
                    .expect("drain mailbox");
            }

            let parked = &backend.state().background[&epoch];
            assert_eq!(parked.session_name.as_deref(), Some("dev"));
            assert!(!parked.session_attached);
        });
    }

    #[test]
    fn inbound_drain_stops_after_command_and_keeps_earlier_stronger_level() {
        run_drain_test(|| {
            for (first_update, expected_level) in [
                (Update::render(), UpdateLevel::Render),
                (Update::terminal_paint(), UpdateLevel::Paint),
            ] {
                let mut first_update = Some(first_update);
                let (_backend, mailbox) = mailbox_with_frames(3);
                let mut handled = 0usize;

                let handled_update = drain_inbound_events(
                    &mailbox,
                    || std::time::Duration::ZERO,
                    |_| {
                        handled += 1;
                        match handled {
                            1 => classified(first_update.take().unwrap(), PostUpdateKind::Full),
                            2 => classified(
                                Update::command_only(Command::on_ui_thread(|| {})),
                                PostUpdateKind::SessionOutputOnly,
                            ),
                            _ => panic!("the event after a command must not be consumed"),
                        }
                    },
                );

                assert_eq!(handled, 2);
                assert_eq!(handled_update.update.level(), expected_level);
                assert!(handled_update.update.has_command());
                assert_eq!(handled_update.post_update, PostUpdateKind::Full);
                assert!(
                    mailbox.pop().is_some(),
                    "the following event must remain queued"
                );
                assert!(mailbox.pop().is_none());
            }
        });
    }
}
