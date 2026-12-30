//! Linked panes are normal workspace placements owned by the UI. Only the source
//! attachment owns terminal state. Adding or removing a tile never starts or kills a PTY.
use tui_lipan::prelude::*;

use crate::AppRoot;
use crate::control::{LinkedPaneRef, MAX_LINKED_PANES};
use crate::layout::anim::GeometryAnimation;
use crate::msg::LinkedMsg;
use crate::pane::id::PaneId;
use crate::pane::pty_events::notify_info;
use crate::state::{LinkedWorkspace, Mode, Pane, State};

pub(crate) const PICKER: &str = "rozi-link-pane";

pub(crate) fn request_focus(ctx: &mut Context<AppRoot>) {
    super::focus::focus_key(ctx, PICKER);
}

pub(crate) fn can_open(state: &State) -> bool {
    state.mode == Mode::Normal
        && !state.scratch_visible
        && !state.popup_is_present()
        && !state.has_modal_overlay()
        && state.current().session_attached
}

pub(crate) fn open(ctx: &mut Context<AppRoot>) -> Update {
    if !can_open(&ctx.state) {
        return Update::none();
    }
    super::linked_store::restore_links(ctx);
    ctx.state.linked.picking = true;
    request_focus(ctx);
    Update::full()
}

pub(crate) fn dismiss(ctx: &mut Context<AppRoot>) {
    ctx.state.linked.picking = false;
}

pub(crate) fn tile_here(state: &State, link: &LinkedPaneRef) -> Option<PaneId> {
    state
        .current()
        .active_workspace_ref()
        .panes
        .iter()
        .find(|pane| !pane.closing && pane.linked.as_ref() == Some(link))
        .map(|pane| pane.id)
}

/// Do not display a second copy beside its own source.
pub(crate) fn native_here(state: &State, link: &LinkedPaneRef) -> bool {
    let source = state.current();
    source.session_instance.as_ref() == Some(&link.session_instance)
        && source.active_workspace_ref().panes.iter().any(|pane| {
            !pane.closing && pane.linked.is_none() && LinkedWorkspace::matches_pane(link, pane)
        })
}

fn place(ctx: &mut Context<AppRoot>, link: &LinkedPaneRef) -> Option<PaneId> {
    if native_here(&ctx.state, link) || tile_here(&ctx.state, link).is_some() {
        return None;
    }
    let label = ctx
        .state
        .linked_screen(link)
        .ok()
        .map(|(_, source, _)| ctx.state.linked_session_label(source))
        .unwrap_or_else(|| format!("Pane {}", link.pane_id));
    let viewport = ctx.viewport();
    let state = &mut ctx.state;
    let next = state.current().next_pane_id;
    let id = state.linked.allocate_id(next)?;
    let bounds = state.canvas_bounds_from_terminal_viewport(viewport);
    let top_gap = state.workspace_top_gap();
    let tile_gap = state.tile_gap();
    let split = crate::layout::SplitRule::LongerSide(state.config.layout.split_width_multiplier);
    let mut tile = Pane::new(
        id,
        0,
        crate::layout::geometry::default_floating_rect(bounds, id),
    );
    tile.linked = Some(link.clone());
    tile.identity.custom_title = Some(label);
    tile.opening = false;
    tile.terminal_active = true;
    tile.pty_generation = link.launch;
    tile.terminal.bind_session(id, link.launch);
    tile.terminal.cols = 0;
    tile.terminal.rows = 0;
    let workspace = state.current_mut().active_workspace_mut();
    let previous = workspace.focused_pane;
    for other in &mut workspace.panes {
        other.fullscreen = false;
    }
    workspace.panes.push(tile);
    crate::layout::place_spawned_pane(workspace, id, previous, bounds, top_gap, tile_gap, split);
    state.begin_pane_event(GeometryAnimation::Spawn);
    super::focus::focus_pane(state, id);
    super::focus::request_pane_focus(ctx, id);
    Some(id)
}

pub(super) fn add(
    ctx: &mut Context<AppRoot>,
    link: LinkedPaneRef,
) -> std::result::Result<(), &'static str> {
    if !ctx.state.linked.links.contains(&link) {
        if ctx.state.linked.links.len() >= MAX_LINKED_PANES {
            return Err("Remove a link before adding another (64 links maximum)");
        }
        ctx.state.linked.links.push(link.clone());
        super::linked_store::remember(ctx);
    }
    place(ctx, &link);
    Ok(())
}

pub(crate) fn show(ctx: &mut Context<AppRoot>) -> Update {
    if !can_open(&ctx.state) {
        return Update::none();
    }
    super::linked_store::restore_links(ctx);
    if ctx.state.linked.links.is_empty() {
        return open(ctx);
    }
    for link in ctx.state.linked.links.clone() {
        place(ctx, &link);
    }
    Update::full()
}

/// Hide only the placements in this workspace. The remembered set is reusable.
pub(super) fn hide(ctx: &mut Context<AppRoot>, only: Option<&LinkedPaneRef>) {
    let ids: Vec<_> = ctx
        .state
        .current()
        .active_workspace_ref()
        .panes
        .iter()
        .filter(|p| {
            !p.closing
                && p.linked
                    .as_ref()
                    .is_some_and(|l| only.is_none_or(|o| o == l))
        })
        .map(|p| p.id)
        .collect();
    for id in ids {
        // The usual close path sets this before picking the next focus. Without it
        // the last tile in an otherwise empty workspace can select itself.
        if let Some(tile) = crate::pane::lifecycle::find_pane_mut(&mut ctx.state, id) {
            tile.closing = true;
        }
        crate::pane::lifecycle::namespace::remove_pane(&mut ctx.state, id);
    }
    super::focus::request_current_pane_focus(ctx);
}

pub(crate) fn forget(ctx: &mut Context<AppRoot>, link: &LinkedPaneRef) {
    ctx.state.linked.links.retain(|l| l != link);
    super::linked_store::remember(ctx);
}

pub(crate) fn handle(ctx: &mut Context<AppRoot>, msg: LinkedMsg) -> Update {
    if ctx.state.modal_overlay() != Some("link-pane") {
        return Update::none();
    }
    dismiss(ctx);
    if let LinkedMsg::Pick {
        epoch,
        workspace,
        link,
        unlink,
    } = msg
        && ctx.state.runtime_epoch == epoch
        && ctx.state.current().active_workspace == workspace
        && tile_here(&ctx.state, &link) == unlink
    {
        if let Some(id) = unlink {
            // The source may have gone away. Only the exact placement shown on the row
            // has to survive for the normal tile-close path to forget it.
            return crate::pane::lifecycle::close_pane(ctx, id);
        }
        if !native_here(&ctx.state, &link)
            && let Err(why) = ctx
                .state
                .linked_screen(&link)
                .map(|_| ())
                .and_then(|_| add(ctx, link))
        {
            notify_info(ctx, why);
        }
    }
    super::focus::request_current_pane_focus(ctx);
    Update::full()
}

pub(crate) fn jump(ctx: &mut Context<AppRoot>) -> Update {
    let Some(link) = ctx.state.focused_link().cloned() else {
        return Update::none();
    };
    let Ok((epoch, _, _)) = ctx.state.linked_screen(&link) else {
        notify_info(ctx, "The linked pane is no longer available");
        return Update::full();
    };
    let mut update = Update::full();
    if epoch != ctx.state.runtime_epoch {
        update = update.merge(super::session::switch_to_parked(ctx, epoch));
    }
    if epoch == ctx.state.runtime_epoch && ctx.state.linked_screen(&link).is_ok() {
        super::focus::focus_pane_anywhere(ctx, link.pane_id);
    }
    update
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Msg;
    use crate::session::client::{ClientOutbound, SessionClient};
    use crate::session::protocol::{ClientMessage, SessionInstanceId};
    use crate::state::{Attachment, ConnectionState, Pane, SharedSessionState};
    use tui_lipan::{FloatRect, TestBackend};

    fn attach(source: &mut Attachment, name: &str) -> std::sync::mpsc::Receiver<ClientOutbound> {
        let (client, messages) = SessionClient::test_channel();
        source.session_name = Some(name.into());
        source.session_instance = Some(SessionInstanceId::for_test(name));
        source.connection = ConnectionState::Connected;
        source.session_attached = true;
        source.session_client = Some(client);
        source.shared = Some(SharedSessionState::new(1));
        let mut pane = Pane::new(1, 100, FloatRect::default());
        pane.opening = false;
        pane.terminal_active = true;
        pane.pty_generation = 3;
        pane.link_launch = Some(17);
        pane.terminal.bind_session(1, 3);
        pane.terminal
            .process_server_output(format!("{name} prompt").as_bytes());
        source.workspaces[0].panes.push(pane);
        source.workspaces[0].focused_pane = Some(1);
        source.focused_pane = Some(1);
        crate::layout::tiling::append_tiled_window(&mut source.workspaces[0], 1);
        messages
    }

    fn is_input(message: ClientOutbound) -> bool {
        matches!(
            message,
            ClientOutbound::Control(ClientMessage::LinkedInput { .. })
                | ClientOutbound::PaneInput { .. }
        )
    }

    fn key(ui: &mut TestBackend<AppRoot>, code: KeyCode) {
        ui.send_key(KeyEvent::new(code, KeyMods::NONE)).unwrap();
        ui.render();
    }

    fn with_sessions(
        test: impl FnOnce(
            &mut TestBackend<AppRoot>,
            std::sync::mpsc::Receiver<ClientOutbound>,
            std::sync::mpsc::Receiver<ClientOutbound>,
        ) + Send
        + 'static,
    ) {
        crate::test_support::on_deeper_stack(move || {
            crate::test_support::isolate_user_dirs();
            let _guard = crate::test_support::lock_persisted_state();
            let _saved = crate::test_support::preserve_persisted_state();
            let mut ui = TestBackend::new(AppRoot::default());
            ui.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 100,
                h: 30,
            });
            let state = ui.state_mut();
            state.linked.restored = true;
            state.config.animations.enabled = false;
            *state.current_mut() = Attachment::new();
            let here = attach(state.current_mut(), "local");
            let mut source = Attachment::new();
            source.epoch = 42;
            source.remote_target = Some(crate::session::remote::RemoteTarget::Alias(
                "workbox".into(),
            ));
            let away = attach(&mut source, "remote");
            state.background.insert(42, source);
            ui.dispatch(Msg::RunAction(crate::input::Action::LinkPane))
                .unwrap();
            ui.render();
            key(&mut ui, KeyCode::Enter);
            let frame = ui.capture_frame().to_fixed_grid_lines().join("\n");
            assert!(
                frame.contains("local prompt")
                    && frame.contains("remote prompt")
                    && frame.contains("remote@workbox"),
                "{frame}"
            );
            assert_eq!(ui.state().linked.links.len(), 1);
            assert!(ui.state().focused_link().is_some());
            assert!(ui.state().modal_overlay().is_none());
            test(&mut ui, here, away);
        });
    }

    #[test]
    fn closing_a_link_source_warns_while_the_picker_or_sidebar_is_armed() {
        use crate::session::discovery::{DiscoveredSession, DiscoveredSessionStatus};
        use crate::state::SessionPickerState;

        with_sessions(|ui, _, _| {
            let mut entry = DiscoveredSession {
                name: "remote".into(),
                origin: Default::default(),
                ephemeral: false,
                host: Some("workbox".into()),
                remote_target: ui.state().background[&42].remote_target.clone(),
                status: DiscoveredSessionStatus::Running {
                    terminal_engine: None,
                    panes: 1,
                    has_layout: true,
                    clients: 1,
                    effective_protocol: None,
                    rozi_version: None,
                },
            };
            let state = ui.state_mut();
            state.show_session_picker = true;
            state.session_picker = Some(
                SessionPickerState::new(vec![entry.clone()]).on_tab(entry.remote_target.clone()),
            );
            ui.render();
            for (msg, verb) in [
                (Msg::SessionPickerKillSelected, "Killing"),
                (Msg::SessionPickerRestartSelected, "Restarting"),
            ] {
                ui.dispatch(msg).unwrap();
                ui.render();
                let frame = ui.capture_frame().to_fixed_grid_lines().join("\n");
                assert!(
                    frame.contains(verb) && frame.contains("disconnect 1 linked pane"),
                    "{frame}"
                );
                let epoch = ui.state().confirm_epoch;
                ui.dispatch(Msg::ConfirmationExpired(epoch)).unwrap();
                ui.render();
                let frame = ui.capture_frame().to_fixed_grid_lines().join("\n");
                assert!(!frame.contains("disconnect 1 linked pane"), "{frame}");
            }

            // The local Sessions group starts with its heading. Keep discovery
            // from changing the fixture between the first click and the check.
            let state = ui.state_mut();
            state.show_session_picker = false;
            state.session_picker = None;
            state.command_link = None;
            state.background.get_mut(&42).unwrap().remote_target = None;
            entry.remote_target = None;
            entry.host = None;
            state.sidebar.shown = [true, false];
            state.sidebar.panels[0].active_tab = Some(crate::config::SidebarTabId::new("sessions"));
            state.sidebar.sessions = vec![entry];
            let previous = state.newest_toast;
            ui.dispatch(Msg::SidebarRowClose { panel: 0, index: 1 })
                .unwrap();
            assert!(ui.state().sidebar.pending_row_close.is_some());
            assert_ne!(ui.state().newest_toast, previous);
            assert!(ui.state().background.contains_key(&42));
        });
    }

    #[test]
    fn copy_search_keeps_tile_focus_and_scrolls_the_source_history() {
        with_sessions(|ui, _, _| {
            let tile = ui.state().focused_pane().unwrap();
            let source = ui
                .state_mut()
                .background
                .get_mut(&42)
                .unwrap()
                .find_pane_mut(1)
                .unwrap();
            source
                .terminal
                .process_server_output("feeder\r\n".repeat(60).as_bytes());
            source.terminal.set_scrollback(4);
            ui.dispatch(Msg::RunAction(crate::input::Action::EnterCopyMode))
                .unwrap();
            let copy = ui.state().copy_mode.as_ref().unwrap();
            assert_eq!(copy.target, tile);
            assert_eq!(copy.navigation.scrollback_offset(), 4);
            key(ui, KeyCode::Char('/'));
            ui.dispatch(Msg::SearchQueryChanged("remote prompt".into()))
                .unwrap();
            let epoch = ui.state().search_scan_epoch;
            crate::ops::search::advance_search_scan(ui.state_mut(), epoch, 512);
            let search = ui.state().search.as_ref().unwrap();
            assert_eq!(search.matches.len(), 1);
            let matched = &search.matches[0];
            assert_eq!(matched.pane, tile);
            let offset = matched.offset;
            assert!(offset > 4);
            ui.dispatch(Msg::SearchActivate(0)).unwrap();
            assert_eq!(ui.state().focused_pane(), Some(tile));
            assert_eq!(
                ui.state()
                    .copy_mode
                    .as_ref()
                    .unwrap()
                    .navigation
                    .scrollback_offset(),
                offset
            );
            let pane = &ui.state().background[&42].workspaces[0].panes[0];
            assert_eq!(pane.terminal.scrollback_offset(), offset);
            assert_eq!(
                crate::pane::lifecycle::find_pane(ui.state(), tile)
                    .unwrap()
                    .terminal
                    .scrollback_offset(),
                0
            );
        });
    }

    #[test]
    fn typing_fitting_and_live_output_follow_the_selected_server_even_when_pane_ids_repeat() {
        with_sessions(|ui, here, away| {
            let tile = ui.state().focused_pane().unwrap();
            ui.dispatch(Msg::PaneResize(tile, 47, 24)).unwrap();
            let traffic: Vec<_> = away.try_iter().collect();
            assert!(traffic.iter().any(|m| matches!(m, ClientOutbound::PresentationInterest(v) if v.iter().any(|i| i.visible && i.pane_id == 1))));
            assert!(traffic.iter().any(|m| matches!(
                m,
                ClientOutbound::Control(ClientMessage::FitPane {
                    pane_id: 1,
                    generation: 3,
                    ..
                })
            )));
            assert_eq!(
                ui.update_level(Msg::SessionOutput {
                    epoch: 42,
                    pane_id: 1,
                    generation: 3,
                    local: false,
                    media: None,
                    metadata: crate::session::protocol::OutputMetadata {
                        sequence: 11,
                        ..Default::default()
                    },
                    bytes: b" ready".to_vec(),
                })
                .unwrap(),
                tui_lipan::UpdateLevel::TerminalPaint
            );
            ui.render();
            let frame = ui.capture_frame().to_fixed_grid_lines().join("\n");
            assert!(frame.contains("remote prompt ready"), "{frame}");
            ui.dispatch(Msg::SessionResized {
                epoch: 42,
                pane_id: 1,
                generation: 3,
                cols: 47,
                rows: 24,
                cell: None,
                local: false,
            })
            .unwrap();
            ui.render();

            key(ui, KeyCode::Char('x'));
            assert!(away.try_iter().any(|m| matches!(
                m,
                ClientOutbound::Control(ClientMessage::LinkedInput {
                    pane_id: 1, generation: 3, launch: 17, bytes, latency_sensitive: true
                }) if bytes == b"x"
            )));
            assert!(!here.try_iter().any(is_input));

            ui.state_mut()
                .current_mut()
                .shared
                .as_mut()
                .unwrap()
                .controller = Some(1);
            for full in [true, false] {
                ui.dispatch(Msg::RunAction(crate::input::Action::ToggleFullscreen))
                    .unwrap();
                ui.render();
                assert_eq!(ui.state().current().workspaces[0].panes[1].fullscreen, full);
            }
            // Followers may remove a private tile without taking the layout lease.
            ui.state_mut()
                .current_mut()
                .shared
                .as_mut()
                .unwrap()
                .controller = Some(2);
            ui.dispatch(Msg::RunAction(crate::input::Action::Close))
                .unwrap();
            assert!(ui.state().linked.links.is_empty());
            assert!(!ui.state().has_linked_panes());
            assert_eq!(ui.state().focused_pane(), Some(1));
            assert_eq!(ui.state().background[&42].workspaces[0].panes.len(), 1);
            assert!(away.try_iter().any(|m| matches!(
                m,
                ClientOutbound::Control(ClientMessage::ReleasePaneFit {
                    pane_id: 1,
                    generation: 3
                })
            )));
        });
    }

    #[test]
    fn picker_unlinks_the_tile_without_closing_either_session_pane() {
        with_sessions(|ui, here, away| {
            let link = ui.state().focused_link().unwrap().clone();
            ui.dispatch(Msg::RunAction(crate::input::Action::LinkPane))
                .unwrap();
            ui.render();
            let frame = ui.capture_frame().to_fixed_grid_lines().join("\n");
            assert!(
                frame.contains("✓ Linked") && frame.contains("Enter to unlink"),
                "{frame}"
            );
            key(ui, KeyCode::Enter);
            assert!(ui.state().linked.links.is_empty());
            assert!(!ui.state().has_linked_panes());
            assert_eq!(ui.state().focused_pane(), Some(1));
            assert!(ui.state().linked_screen(&link).is_ok());
            assert!(
                !here
                    .try_iter()
                    .chain(away.try_iter())
                    .any(|message| matches!(
                        message,
                        ClientOutbound::Control(ClientMessage::Kill { .. })
                    ))
            );
        });
    }

    #[test]
    fn picker_can_forget_a_placement_after_its_source_disconnected() {
        with_sessions(|ui, _, _| {
            ui.state_mut().background.remove(&42);
            ui.dispatch(Msg::RunAction(crate::input::Action::LinkPane))
                .unwrap();
            ui.render();
            let frame = ui.capture_frame().to_fixed_grid_lines().join("\n");
            assert!(
                frame.contains("Unavailable") && frame.contains("Enter to unlink"),
                "{frame}"
            );
            key(ui, KeyCode::Enter);
            assert!(ui.state().linked.links.is_empty());
            assert!(!ui.state().has_linked_panes());
            assert_eq!(ui.state().focused_pane(), Some(1));
        });
    }

    #[test]
    fn queued_picker_choice_cannot_toggle_a_new_placement() {
        with_sessions(|ui, _, _| {
            let link = ui.state().focused_link().unwrap().clone();
            let id = ui.state().focused_pane().unwrap();
            let epoch = ui.state().runtime_epoch;
            let workspace = ui.state().current().active_workspace;
            // The row was rendered either before linking or for a different tile.
            for unlink in [None, Some(id - 1)] {
                ui.dispatch(Msg::RunAction(crate::input::Action::LinkPane))
                    .unwrap();
                ui.dispatch(Msg::Linked(LinkedMsg::Pick {
                    epoch,
                    workspace,
                    link: link.clone(),
                    unlink,
                }))
                .unwrap();
                assert_eq!(tile_here(ui.state(), &link), Some(id));
                assert!(ui.state().linked.links.contains(&link));
            }
        });
    }

    #[test]
    fn jump_focuses_the_original_pane_and_keeps_the_tile() {
        with_sessions(|ui, _, _| {
            let original = ui.state().runtime_epoch;
            ui.dispatch(Msg::RunAction(crate::input::Action::GoToLinkedSource))
                .unwrap();
            assert_eq!(ui.state().runtime_epoch, 42);
            assert_eq!(ui.state().focused_pane(), Some(1));
            assert_eq!(
                ui.state().background[&original].workspaces[0].panes.len(),
                2
            );
        });
    }

    #[test]
    fn neither_locked_nor_replaced_sources_receive_input() {
        with_sessions(|ui, here, away| {
            let link = ui.state().focused_link().unwrap().clone();
            ui.state_mut()
                .background
                .get_mut(&42)
                .unwrap()
                .shared
                .as_mut()
                .unwrap()
                .input_locked = true;
            key(ui, KeyCode::Char('x'));
            let source = ui.state_mut().background.get_mut(&42).unwrap();
            source.shared.as_mut().unwrap().input_locked = false;
            source.workspaces[0].panes[0].link_launch = Some(18);
            key(ui, KeyCode::Char('y'));
            assert!(ui.state().linked_screen(&link).is_err());
            assert!(!ui.state().background_visible(42, 1, 3));
            assert!(!away.try_iter().any(is_input));
            assert!(!here.try_iter().any(is_input));
        });
    }

    #[test]
    fn session_rows_track_placements_in_each_direction_and_never_reuse_a_launch() {
        use crate::ops::session::discovery::attachment_session_row;
        use crate::view::vocabulary::SessionLinkRows;
        with_sessions(|ui, _, _| {
            let state = ui.state();
            let local = attachment_session_row(state.current()).unwrap();
            let mut remote = attachment_session_row(&state.background[&42]).unwrap();
            let rows = SessionLinkRows::new(state);
            assert!(matches!(
                local.status,
                crate::session::discovery::DiscoveredSessionStatus::Running { panes: 1, .. }
            ));
            assert_eq!(rows.get(&local).description(), "1 linked");
            assert_eq!(rows.get(&remote).description(), "1 shown here");
            assert_eq!(rows.get(&remote).badge(false), "1 linked");
            assert_eq!(
                state
                    .linked_kill_warning("remote", remote.remote_target.as_ref(), false)
                    .as_deref(),
                Some("Killing remote@workbox will disconnect 1 linked pane in local.")
            );
            assert!(state.linked_kill_warning("local", None, false).is_none());
            let host = remote.remote_target.take();
            assert!(rows.get(&remote).description().is_empty());
            assert!(state.linked_kill_warning("remote", None, false).is_none());
            remote.remote_target = host;
            let source_epoch = state.runtime_epoch;
            let mut other = Pane::new(700, 0, FloatRect::default());
            other.linked = state.focused_link().cloned();
            ui.state_mut().current_mut().workspaces[1].panes.push(other);
            ui.dispatch(Msg::RunAction(crate::input::Action::GoToLinkedSource))
                .unwrap();
            let state = ui.state();
            assert_eq!(
                SessionLinkRows::new(state).get(&local).description(),
                "2 from here"
            );
            assert_eq!(
                state
                    .linked_kill_warning("remote", remote.remote_target.as_ref(), true)
                    .as_deref(),
                Some("Restarting remote@workbox will disconnect 2 linked panes in local.")
            );
            ui.state_mut()
                .background
                .get_mut(&source_epoch)
                .unwrap()
                .workspaces[1]
                .panes[0]
                .closing = true;
            assert_eq!(
                SessionLinkRows::new(ui.state()).get(&local).description(),
                "1 from here"
            );
            ui.state_mut().current_mut().workspaces[0].panes[0].link_launch = Some(18);
            assert!(
                SessionLinkRows::new(ui.state())
                    .get(&local)
                    .description()
                    .is_empty()
            );
            assert!(
                ui.state()
                    .linked_kill_warning("remote", remote.remote_target.as_ref(), false)
                    .is_none()
            );
        });
    }
}
