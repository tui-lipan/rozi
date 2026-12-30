//! Move through pane scrollback from the keyboard, or dump it to a private file and open it in
//! `$EDITOR`.

use tui_lipan::prelude::*;

use crate::AppRoot;
use crate::input::Action;
use crate::ops::config::{config_editor, editor_launch, missing_editor_command};
use crate::pane::pty_events::input::{input_screen, pane_screen};
use crate::platform::paths::{PlatformEnv, write_scrollback_dump};
use crate::state::PaneIdentity;

/// Whether the focused pane shows its alternate screen. Its program then owns the scrollback
/// keys, as it does in most terminals, since that screen keeps no history to scroll.
pub(crate) fn focused_pane_on_alternate_screen(state: &crate::state::State) -> bool {
    state
        .focused_pane_target()
        .and_then(|(id, local)| input_screen(state, id, local))
        .is_some_and(|pane| pane.terminal.is_alternate_screen())
}

/// Scroll the focused pane's scrollback for one of the `scroll-*` actions, the way the mouse wheel
/// does: the position is this client's own, and typing into the pane returns it to the bottom.
pub(crate) fn scroll_focused_pane(ctx: &mut Context<AppRoot>, action: Action) -> Update {
    let Some((id, local)) = ctx.state.focused_pane_target() else {
        return Update::none();
    };
    let Some(pane) = input_screen(&ctx.state, id, local) else {
        return Update::none();
    };
    let Some(offset) = scroll_target(
        action,
        pane.terminal.scrollback_offset(),
        usize::from(pane.terminal.rows).max(1),
        || pane.terminal.total_scrollback_rows(),
    ) else {
        return Update::none();
    };
    crate::pane::pty_events::scroll_pane_in_namespace(ctx, id, local, offset)
}

/// The scrollback offset a `scroll-*` action moves to, counted in rows above the live bottom.
/// `history` is read only when moving up, since it may first load restored history.
fn scroll_target(
    action: Action,
    offset: usize,
    page: usize,
    history: impl FnOnce() -> usize,
) -> Option<usize> {
    match action {
        Action::ScrollPageUp => Some(offset.saturating_add(page).min(history())),
        Action::ScrollPageDown => Some(offset.saturating_sub(page)),
        Action::ScrollToTop => Some(history()),
        Action::ScrollToBottom => Some(0),
        _ => None,
    }
}

/// Dump the focused pane's full scrollback to a private file and open it in `$EDITOR` as a tiled
/// pane (same pattern as [`crate::ops::config::open_config_file`]).
pub(crate) fn edit_scrollback(ctx: &mut Context<AppRoot>) -> Update {
    let Some(id) = ctx.state.focused_pane() else {
        return Update::none();
    };
    let Some(pane) = pane_screen(&ctx.state, id) else {
        return Update::none();
    };
    let text = pane.terminal.capture_scrollback_text(None);
    let path = match write_scrollback_dump(&PlatformEnv::from_process(), u64::from(id), &text) {
        Ok(path) => path,
        Err(err) => {
            crate::pane::pty_events::notify_error(ctx, "Scrollback dump failed", err.to_string());
            return Update::none();
        }
    };

    let editor = config_editor();
    if let Some(command) = missing_editor_command(&editor) {
        crate::pane::pty_events::notify_error(
            ctx,
            "Editor not found",
            crate::pane::pty_events::ToastBody::new(format!("`{command}` is not available"))
                .hint("Set `$EDITOR`"),
        );
        return Update::none();
    }
    let launch = match editor_launch(&editor, &path) {
        Ok(launch) => launch,
        Err(error) => {
            crate::pane::pty_events::notify_error(ctx, "Editor not found", error);
            return Update::none();
        }
    };
    let identity = PaneIdentity {
        launch: Some(launch),
        ..PaneIdentity::default()
    };
    crate::pane::lifecycle::spawn_interactive_pane(
        ctx,
        ctx.state.current().active_workspace,
        None,
        identity,
    )
    .1
}

#[cfg(test)]
mod tests {
    use tui_lipan::TestBackend;
    use tui_lipan::core::event::{KeyCode, KeyEvent, KeyMods};

    use super::*;
    use crate::pane::id::PaneId;
    use crate::pane::lifecycle::find_pane_mut;

    fn shifted(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyMods::SHIFT)
    }

    /// A client that routes keys the way the real one does: app commands before the terminal.
    fn backend_with_history() -> (TestBackend<AppRoot>, PaneId) {
        let app = tui_lipan::App::new()
            .key_dispatch_policy(tui_lipan::KeyDispatchPolicy::AppCommandsFirst)
            .terminal_key_policy(tui_lipan::TerminalKeyPolicy::AppCommandsThenTerminal);
        let mut backend = TestBackend::new_with_app(app, AppRoot::default(), ());
        let id = backend.state().focused_pane().expect("focused pane");
        let pane = find_pane_mut(backend.state_mut(), id).expect("pane");
        let output = (0..300)
            .map(|row| format!("line {row}\r\n"))
            .collect::<String>();
        pane.terminal.process_server_output(output.as_bytes());
        (backend, id)
    }

    fn offset(backend: &TestBackend<AppRoot>, id: PaneId) -> usize {
        crate::pane::lifecycle::find_pane(backend.state(), id)
            .expect("pane")
            .terminal
            .scrollback_offset()
    }

    #[test]
    fn shift_paging_keys_move_the_focused_pane_through_its_history() {
        crate::test_support::on_large_stack(|| {
            let (mut backend, id) = backend_with_history();
            let (page, history) = {
                let pane = crate::pane::lifecycle::find_pane(backend.state(), id).expect("pane");
                (
                    usize::from(pane.terminal.rows),
                    pane.terminal.total_scrollback_rows(),
                )
            };
            assert!(history > 2 * page, "{history} rows of history, page {page}");

            backend.send_key(shifted(KeyCode::PageUp)).expect("page up");
            assert_eq!(offset(&backend, id), page);
            backend.send_key(shifted(KeyCode::PageUp)).expect("page up");
            assert_eq!(offset(&backend, id), 2 * page);
            backend
                .send_key(shifted(KeyCode::PageDown))
                .expect("page down");
            assert_eq!(offset(&backend, id), page);

            backend
                .dispatch(crate::Msg::RunAction(Action::ScrollToTop))
                .expect("top");
            assert_eq!(offset(&backend, id), history);
            backend.send_key(shifted(KeyCode::PageUp)).expect("page up");
            assert_eq!(offset(&backend, id), history, "paging stops at the top");

            backend
                .dispatch(crate::Msg::RunAction(Action::ScrollToBottom))
                .expect("bottom");
            assert_eq!(offset(&backend, id), 0);
            backend
                .send_key(shifted(KeyCode::PageDown))
                .expect("page down");
            assert_eq!(offset(&backend, id), 0, "paging stops at the live bottom");
        });
    }

    #[test]
    fn the_alternate_screen_keeps_the_paging_keys_for_its_program() {
        use crate::session::client::{ClientOutbound, SessionClient};

        crate::test_support::on_large_stack(|| {
            let (mut backend, id) = backend_with_history();
            let (client, outbound) = SessionClient::test_channel();
            backend.state_mut().current_mut().session_client = Some(client);
            let terminal_key = {
                let pane = find_pane_mut(backend.state_mut(), id).expect("pane");
                pane.opening = false;
                pane.terminal_active = true;
                pane.keys.terminal.clone()
            };
            backend.render();
            assert!(backend.focus_key(&terminal_key));
            let sent = || {
                outbound
                    .try_iter()
                    .filter_map(|msg| match msg {
                        ClientOutbound::PaneInput { bytes, .. } => Some(bytes),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            };

            backend.send_key(shifted(KeyCode::PageUp)).expect("page up");
            assert!(offset(&backend, id) > 0);
            backend
                .send_key(KeyEvent::new(KeyCode::Char('x'), KeyMods::NONE))
                .expect("type");
            assert_eq!(offset(&backend, id), 0, "typing returns to the live bottom");
            assert_eq!(sent(), [b"x".to_vec()], "the scroll key stays in rozi");

            find_pane_mut(backend.state_mut(), id)
                .expect("pane")
                .terminal
                .process_server_output(b"\x1b[?1049h");
            // Session output reaches the pane through an update, and every update re-checks the
            // registry. Bytes fed straight in need one to stand in for it.
            backend
                .dispatch(crate::Msg::RefreshPaintLayers)
                .expect("update");
            assert!(focused_pane_on_alternate_screen(backend.state()));
            assert!(!crate::commands::command_available(
                Action::ScrollPageUp,
                backend.state()
            ));
            backend.send_key(shifted(KeyCode::PageUp)).expect("page up");
            assert_eq!(offset(&backend, id), 0);
            assert_eq!(sent(), [b"\x1b[5~".to_vec()], "the program gets the key");
        });
    }

    #[test]
    fn scroll_targets_stay_inside_the_history() {
        let target = |action, offset| scroll_target(action, offset, 10, || 25);
        assert_eq!(target(Action::ScrollPageUp, 0), Some(10));
        assert_eq!(target(Action::ScrollPageUp, 20), Some(25));
        assert_eq!(target(Action::ScrollPageDown, 4), Some(0));
        assert_eq!(target(Action::ScrollToTop, 3), Some(25));
        assert_eq!(target(Action::ScrollToBottom, 3), Some(0));
        assert_eq!(target(Action::EditScrollback, 3), None);
    }
}
