//! Navigation is local. Only a deliberate typing or fit request reaches a pane's server.
use tui_lipan::prelude::*;

use crate::AppRoot;
use crate::control::LinkedPaneRef;
use crate::msg::{LinkedInput, LinkedMsg};
use crate::state::{LinkedGrid, LinkedWorkspace, Mode, State};

pub(crate) const GRID_KEYS: &str = "rozi-linked-keys";
pub(crate) const INPUT: &str = "rozi-linked-input";
pub(crate) const PICKER: &str = "rozi-link-pane";

pub(crate) fn request_focus(ctx: &mut Context<AppRoot>) {
    let linked = &ctx.state.linked;
    let key = if linked.picking {
        PICKER
    } else if linked.typing.is_some() {
        INPUT
    } else {
        GRID_KEYS
    };
    super::focus::focus_key(ctx, key);
}

pub(crate) fn can_open(state: &State) -> bool {
    state.mode == Mode::Normal
        && !state.scratch_visible
        && !state.popup_is_present()
        && !state.has_modal_overlay()
}

pub(crate) fn open(ctx: &mut Context<AppRoot>) -> Update {
    if !can_open(&ctx.state) {
        return Update::none();
    }
    super::linked_store::restore_links(ctx);
    let linked = &mut ctx.state.linked;
    linked.visible = true;
    linked.selected = linked.selected.min(linked.links.len().saturating_sub(1));
    linked.picking = linked.links.is_empty();
    request_focus(ctx);
    Update::full()
}

pub(crate) fn dismiss(ctx: &mut Context<AppRoot>) {
    release_fit(&mut ctx.state);
    stop_typing(&mut ctx.state);
    ctx.state.linked.visible = false;
    ctx.state.linked.picking = false;
}

pub(crate) fn close(ctx: &mut Context<AppRoot>) -> Update {
    if !ctx.state.linked.visible {
        return Update::none();
    }
    dismiss(ctx);
    super::focus::request_current_pane_focus(ctx);
    Update::full()
}

fn stop_typing(state: &mut State) {
    if let Some(epoch) = state.linked.typing.take()
        && let Some(link) = state.linked.selected().cloned()
        && let Some(source) = state.attachment_for_epoch_mut(epoch)
        && source.session_instance.as_ref() == Some(&link.session_instance)
        && let Some(pane) = source.find_pane_mut(link.pane_id)
        && LinkedWorkspace::matches_pane(&link, pane)
    {
        pane.terminal.clear_held_keys();
    }
}

fn release_fit(state: &mut State) {
    if let Some((epoch, link)) = state.linked.fit.take()
        && let Ok((id, source, _)) = state.linked_screen(&link)
        && id == epoch
        && let Some(client) = &source.session_client
    {
        client.release_pane_fit(link.pane_id, link.generation);
    }
}

/// A permission loss or disconnect must not leave the UI in an armed state.
pub(crate) fn sync(ctx: &mut Context<AppRoot>) -> bool {
    if let Some((epoch, link)) = &ctx.state.linked.fit
        && !ctx
            .state
            .linked_screen(link)
            .is_ok_and(|(id, source, pane)| id == *epoch && LinkedWorkspace::can_fit(source, pane))
    {
        // The server ends a fit on disconnect, revocation and exit.
        ctx.state.linked.fit = None;
    }
    let state = &ctx.state;
    let Some(epoch) = state.linked.typing else {
        return false;
    };
    if state
        .linked
        .selected()
        .and_then(|link| state.linked_screen(link).ok())
        .is_some_and(|(id, source, pane)| id == epoch && LinkedWorkspace::can_type(source, pane))
        && state.modal_overlay() == Some("linked-workspace")
    {
        return false;
    }
    stop_typing(&mut ctx.state);
    if ctx.state.modal_overlay() == Some("linked-workspace") {
        request_focus(ctx);
    }
    true
}

fn toggle_fit(ctx: &mut Context<AppRoot>) {
    if ctx.state.linked.fit.is_some() {
        release_fit(&mut ctx.state);
        return;
    }
    let linked = &ctx.state.linked;
    let Some(link) = linked.selected() else {
        return;
    };
    let Ok((epoch, source, pane)) = ctx.state.linked_screen(link) else {
        return;
    };
    let viewport = ctx.viewport();
    let (cols, rows) = LinkedGrid::new(linked, viewport.w, viewport.h).inner();
    if cols < 20 || rows < 5 {
        crate::pane::pty_events::notify_info(ctx, "Fit needs a tile at least 20 columns by 5 rows");
        return;
    }
    if LinkedWorkspace::can_fit(source, pane)
        && pane.terminal.borrowed.is_none()
        && let Some(client) = &source.session_client
        && client.fit_pane(link.pane_id, link.generation, cols.min(500), rows.min(200))
    {
        ctx.state.linked.fit = Some((epoch, link.clone()));
    }
}

pub(crate) fn handle(ctx: &mut Context<AppRoot>, msg: LinkedMsg) -> Update {
    use LinkedMsg::*;
    if !matches!(
        ctx.state.modal_overlay(),
        Some("linked-workspace" | "link-pane")
    ) {
        return Update::none();
    }
    if ctx.state.linked.picking {
        match msg {
            CancelPick if ctx.state.linked.links.is_empty() => return close(ctx),
            CancelPick => {}
            Add(link)
                if ctx.state.linked.links.len() < crate::control::MAX_LINKED_PANES
                    && !ctx.state.linked.links.contains(&link)
                    && ctx.state.linked_screen(&link).is_ok() =>
            {
                let linked = &mut ctx.state.linked;
                linked.selected = linked.links.len();
                linked.links.push(link);
                super::linked_store::remember(ctx);
            }
            _ => return Update::none(),
        }
        ctx.state.linked.picking = false;
        request_focus(ctx);
        return Update::full();
    }
    match msg {
        Close => return close(ctx),
        CancelPick | Add(_) => return Update::none(),
        Input(link, event) => return input(ctx, link, event),
        Browse => stop_typing(&mut ctx.state),
        _ if ctx.state.linked.typing.is_some() => return Update::none(),
        Pick => {
            release_fit(&mut ctx.state);
            ctx.state.linked.picking = true;
        }
        Select(link) => {
            let Some(index) = ctx.state.linked.links.iter().position(|l| *l == link) else {
                return Update::none();
            };
            if index != ctx.state.linked.selected {
                release_fit(&mut ctx.state);
                ctx.state.linked.selected = index;
            }
        }
        Unlink => {
            release_fit(&mut ctx.state);
            let linked = &mut ctx.state.linked;
            if linked.selected().is_some() {
                linked.links.remove(linked.selected);
                linked.selected = linked.selected.min(linked.links.len().saturating_sub(1));
                super::linked_store::remember(ctx);
            }
        }
        Jump => return jump(ctx),
        Type => {
            if let Some(link) = ctx.state.linked.selected()
                && let Ok((epoch, source, pane)) = ctx.state.linked_screen(link)
                && LinkedWorkspace::can_type(source, pane)
            {
                ctx.state.linked.typing = Some(epoch);
            }
        }
        Fit => toggle_fit(ctx),
    }
    request_focus(ctx);
    Update::full()
}

fn jump(ctx: &mut Context<AppRoot>) -> Update {
    let Some(link) = ctx.state.linked.selected().cloned() else {
        return Update::none();
    };
    let Ok((epoch, _, _)) = ctx.state.linked_screen(&link) else {
        return Update::none();
    };
    dismiss(ctx);
    let mut update = Update::full();
    if epoch != ctx.state.runtime_epoch {
        update = update.merge(super::session::switch_to_parked(ctx, epoch));
    }
    // Bringing a parked session back reconciles its pending layout first.
    if epoch == ctx.state.runtime_epoch && ctx.state.linked_screen(&link).is_ok() {
        super::focus::focus_pane_anywhere(ctx, link.pane_id);
    }
    update
}

fn input(ctx: &mut Context<AppRoot>, link: LinkedPaneRef, msg: LinkedInput) -> Update {
    let state = &mut ctx.state;
    if state.linked.selected() != Some(&link) {
        return Update::none();
    }
    let Ok((epoch, source, pane)) = state.linked_screen(&link) else {
        return Update::none();
    };
    if Some(epoch) != state.linked.typing || !LinkedWorkspace::can_type(source, pane) {
        return Update::none();
    }
    let Some(source) = state.attachment_for_epoch_mut(epoch) else {
        return Update::none();
    };
    let Some(client) = source.session_client.clone() else {
        return Update::none();
    };
    source.engaged = true;
    let Some(pane) = source.find_pane_mut(link.pane_id) else {
        return Update::none();
    };
    let bytes = match msg {
        LinkedInput::Key(key) => pane.terminal.encode_key(link.generation, key),
        LinkedInput::Text(input) => Some(input.bytes.to_vec()),
        LinkedInput::Mouse(bytes) => {
            client.send_linked_input(link.pane_id, link.generation, link.launch, bytes, false);
            return Update::none();
        }
        LinkedInput::Scroll(offset) => {
            pane.terminal.set_scrollback(offset);
            return Update::terminal_paint();
        }
    };
    if let Some(bytes) = bytes {
        client.send_linked_input(link.pane_id, link.generation, link.launch, bytes, true);
        if pane.terminal.set_scrollback(0) {
            return Update::terminal_paint();
        }
    }
    Update::none()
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
            *state.current_mut() = Attachment::new();
            let here = attach(state.current_mut(), "local");
            let mut source = Attachment::new();
            source.epoch = 42;
            source.remote_target = Some(crate::session::remote::RemoteTarget::Alias(
                "workbox".into(),
            ));
            let away = attach(&mut source, "remote");
            state.background.insert(42, source);
            ui.dispatch(Msg::RunAction(crate::input::Action::OpenLinkedWorkspace))
                .unwrap();
            ui.render();
            key(&mut ui, KeyCode::Enter);
            key(&mut ui, KeyCode::Char('a'));
            key(&mut ui, KeyCode::Enter);
            let frame = ui.capture_frame().to_fixed_grid_lines().join("\n");
            assert!(
                frame.contains("local prompt")
                    && frame.contains("remote prompt")
                    && frame.contains("remote@workbox"),
                "{frame}"
            );
            assert_eq!(ui.state().linked.links.len(), 2);
            test(&mut ui, here, away);
        });
    }

    #[test]
    fn typing_fitting_and_live_output_follow_the_selected_server_even_when_pane_ids_repeat() {
        with_sessions(|ui, here, away| {
            assert!(away.try_iter().any(|m| matches!(m, ClientOutbound::PresentationInterest(v) if v.iter().any(|i| i.visible && i.pane_id == 1))));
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
            key(ui, KeyCode::Char('f'));
            assert!(away.try_iter().any(|m| matches!(
                m,
                ClientOutbound::Control(ClientMessage::FitPane {
                    pane_id: 1,
                    generation: 3,
                    ..
                })
            )));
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
            key(ui, KeyCode::Char('i'));
            key(ui, KeyCode::Char('x'));
            assert!(away.try_iter().any(|m| matches!(
                m,
                ClientOutbound::Control(ClientMessage::LinkedInput {
                    pane_id: 1, generation: 3, launch: 17, bytes, latency_sensitive: true
                }) if bytes == b"x"
            )));
            assert!(!here.try_iter().any(is_input));
            ui.send_key(KeyEvent::new(KeyCode::Char('g'), KeyMods::CTRL))
                .unwrap();
            ui.render();
            assert!(ui.state().linked.typing.is_none());
            key(ui, KeyCode::Char('u'));
            assert!(away.try_iter().any(|m| matches!(
                m,
                ClientOutbound::Control(ClientMessage::ReleasePaneFit {
                    pane_id: 1,
                    generation: 3
                })
            )));
            assert_eq!(ui.state().linked.links.len(), 1);
            assert_eq!(ui.state().background[&42].workspaces[0].panes.len(), 1);
            key(ui, KeyCode::Esc);
            assert!(!ui.state().linked.visible);
        });
    }

    #[test]
    fn jumping_to_a_parked_source_preserves_the_grid_and_selection() {
        with_sessions(|ui, _, _| {
            key(ui, KeyCode::Enter);
            assert!(!ui.state().linked.visible);
            assert_eq!(ui.state().runtime_epoch, 42);
            assert_eq!(ui.state().focused_pane(), Some(1));
            ui.dispatch(Msg::RunAction(crate::input::Action::OpenLinkedWorkspace))
                .unwrap();
            ui.render();
            assert!(ui.state().linked.visible);
            assert_eq!(ui.state().linked.selected, 1);
            key(ui, KeyCode::Left);
            key(ui, KeyCode::Enter);
            assert_eq!(ui.state().current().session_name.as_deref(), Some("local"));
        });
    }

    #[test]
    fn reusing_a_pane_id_and_generation_requires_a_new_link() {
        with_sessions(|ui, _, away| {
            key(ui, KeyCode::Char('i'));
            assert_eq!(ui.state().linked.typing, Some(42));
            let original = ui.state().linked.selected().unwrap().clone();
            let other = ui.state_mut().background.get_mut(&42).unwrap();
            other.workspaces[0].panes[0].link_launch = Some(18);
            ui.dispatch(Msg::Linked(LinkedMsg::Input(
                original.clone(),
                LinkedInput::Key(KeyEvent::new(KeyCode::Char('x'), KeyMods::NONE)),
            )))
            .unwrap();
            assert!(ui.state().linked_screen(&original).is_err());
            assert!(!ui.state().background_visible(42, 1, 3));
            assert!(ui.state().linked.typing.is_none());
            assert!(!away.try_iter().any(is_input));
            ui.render();
            key(ui, KeyCode::Char('i'));
            assert!(ui.state().linked.typing.is_none());
            key(ui, KeyCode::Char('a'));
            key(ui, KeyCode::Enter);
            assert_eq!(ui.state().linked.selected().unwrap().launch, 18);
            assert!(ui.state().background_visible(42, 1, 3));
        });
    }

    #[test]
    fn locking_or_restarting_a_linked_pane_revokes_input_and_never_targets_its_replacement() {
        with_sessions(|ui, _, away| {
            key(ui, KeyCode::Char('i'));
            assert_eq!(ui.state().linked.typing, Some(42));
            key(ui, KeyCode::Char('y'));
            assert!(away.try_iter().any(|m| matches!(
                m,
                ClientOutbound::Control(ClientMessage::LinkedInput {
                    pane_id: 1, generation: 3, launch: 17, bytes, latency_sensitive: true
                }) if bytes == b"y"
            )));
            let original = ui.state().linked.selected().unwrap().clone();
            ui.state_mut()
                .background
                .get_mut(&42)
                .unwrap()
                .shared
                .as_mut()
                .unwrap()
                .input_locked = true;
            ui.dispatch(Msg::Linked(LinkedMsg::Input(
                original.clone(),
                LinkedInput::Key(KeyEvent::new(KeyCode::Char('x'), KeyMods::NONE)),
            )))
            .unwrap();
            assert!(ui.state().linked.typing.is_none());
            let other = ui.state_mut().background.get_mut(&42).unwrap();
            other.shared.as_mut().unwrap().input_locked = false;
            other.workspaces[0].panes[0].pty_generation = 4;
            assert!(ui.state().linked_screen(&original).is_err());
            ui.render();
            key(ui, KeyCode::Char('i'));
            assert!(ui.state().linked.typing.is_none());
            assert!(!away.try_iter().any(is_input));
        });
    }
}
