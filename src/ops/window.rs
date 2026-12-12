use tui_lipan::host::WindowRequest;
use tui_lipan::prelude::*;

use crate::pane::id::PaneId;
use crate::state::{AttachMode, AttachRequest, State};
use crate::{AppRoot, Msg};

/// Whether `id` in the active workspace can be torn off into a separate desktop OS window.
///
/// Matches browser tab tear-off: tearing off requires an attached session, controller authority
/// (so the pane can move to a dedicated workspace in the shared layout), and at least one other
/// pane or populated workspace so the source window is not left empty of the sole pane.
pub(crate) fn can_tear_off_pane(state: &State, id: PaneId) -> bool {
    if state.current().session_name.is_none() || !state.is_controller() {
        return false;
    }
    let active = state.current().active_workspace_ref();
    if !active
        .panes
        .iter()
        .any(|pane| pane.id == id && !pane.closing)
    {
        return false;
    }
    let live_in_active = active.visible_count();
    if live_in_active >= 2 {
        return true;
    }
    let populated_workspaces = state
        .current()
        .workspaces
        .iter()
        .filter(|ws| ws.visible_count() > 0)
        .count();
    populated_workspaces >= 2
}

/// Choose a workspace to host a torn-off pane: prefer an empty workspace so the new window opens
/// with just that pane, falling back to the next workspace when all slots already have panes.
fn tear_off_target_workspace(state: &State, source_index: usize) -> Option<usize> {
    let workspaces = &state.current().workspaces;
    if workspaces.len() < 2 {
        return None;
    }
    workspaces
        .iter()
        .enumerate()
        .find(|&(index, ws)| index != source_index && ws.visible_count() == 0)
        .map(|(index, _)| index)
        .or_else(|| Some((source_index + 1) % workspaces.len()))
}

/// Move pane `id` to a dedicated workspace in the active session and open a new OS window attached
/// to that session focused on the torn-off pane (keeping its live PTY and scrollback intact).
pub(crate) fn tear_off_pane_to_new_window(ctx: &mut Context<AppRoot>, id: PaneId) -> Update {
    if !ctx.host().supports_windows() {
        return crate::pane::pty_events::notify_error(
            ctx,
            "Multiple windows unavailable",
            "Run rozi-desktop to open panes in separate windows.",
        )
        .update();
    }
    if !can_tear_off_pane(&ctx.state, id) {
        return Update::none();
    }
    let Some(session_name) = ctx.state.current().session_name.clone() else {
        return Update::none();
    };
    let remote = ctx.state.current().remote_target.clone();
    let source_index = ctx.state.current().active_workspace;
    let Some(target_index) = tear_off_target_workspace(&ctx.state, source_index) else {
        return Update::none();
    };

    let window_title = ctx.state.current().workspaces[source_index]
        .panes
        .iter()
        .find(|pane| pane.id == id)
        .and_then(|pane| (!pane.title.is_empty()).then_some(pane.title.as_str()))
        .map_or_else(
            || format!("rozi — {session_name}"),
            |title| format!("{title} — rozi"),
        );

    // Unpin before relocating so the source window's pinned-pane invariant does not pull it back.
    crate::layout::shared::edit_live_workspace(
        &mut ctx.state.current_mut().workspaces[source_index],
        |layout| layout.set_pinned(id, false),
    );
    if !crate::ops::focus::transfer_pane(&mut ctx.state, id, source_index, target_index) {
        return Update::none();
    }
    ctx.state.current_mut().workspaces[target_index].focused_pane = Some(id);
    // Keep the source window focused on one of its remaining panes (or another populated workspace
    // if this workspace is now empty).
    if ctx.state.current().workspaces[source_index].visible_count() == 0 {
        if let Some(fallback_ws) = ctx
            .state
            .current()
            .workspaces
            .iter()
            .enumerate()
            .find(|&(idx, ws)| idx != source_index && idx != target_index && ws.visible_count() > 0)
            .map(|(idx, _)| idx)
        {
            crate::ops::focus::switch_workspace(&mut ctx.state, fallback_ws);
        } else {
            crate::ops::focus::choose_fallback_focus(&mut ctx.state);
        }
    } else {
        crate::ops::focus::choose_fallback_focus(&mut ctx.state);
    }
    if let Some(focused) = ctx.state.focused_pane() {
        crate::ops::focus::request_pane_focus(ctx, focused);
    }
    // Commit the updated layout to the session server immediately before the new window attaches.
    crate::ops::session::finish_published_drag(ctx);

    let mut request = AttachRequest::new(session_name, AttachMode::Join);
    request.remote = remote;
    let app = crate::app::desktop_client_app(&ctx.state.config);
    let root = AppRoot::secondary_desktop_window(
        ctx.state.config.clone(),
        ctx.state.desktop_font_families.clone(),
        crate::app::SecondaryWindowStart::Attach {
            request,
            initial_target: Some((target_index, id)),
        },
    );
    let win_req = WindowRequest::component(app, root, ()).title(window_title);
    if let Err(err) = ctx
        .host()
        .open_window(win_req, ctx.link().callback(Msg::WindowOpened))
    {
        return crate::pane::pty_events::notify_error(
            ctx,
            "Could not open window",
            err.to_string(),
        )
        .update();
    }
    Update::full()
}

/// Open a new OS window inside the same `rozi-desktop` process (sharing GPU device and font atlas).
pub(crate) fn open_new_window(ctx: &mut Context<AppRoot>) -> Update {
    if !ctx.host().supports_windows() {
        return crate::pane::pty_events::notify_error(
            ctx,
            "Multiple windows unavailable",
            "Run rozi-desktop to open additional windows.",
        )
        .update();
    }
    let app = crate::app::desktop_client_app(&ctx.state.config);
    let root = AppRoot::secondary_desktop_window(
        ctx.state.config.clone(),
        ctx.state.desktop_font_families.clone(),
        crate::app::SecondaryWindowStart::Picker {
            last_session: ctx.state.current().session_name.clone(),
        },
    );
    let win_req = WindowRequest::component(app, root, ()).title("rozi");
    if let Err(err) = ctx
        .host()
        .open_window(win_req, ctx.link().callback(Msg::WindowOpened))
    {
        return crate::pane::pty_events::notify_error(
            ctx,
            "Could not open window",
            err.to_string(),
        )
        .update();
    }
    Update::none()
}

#[cfg(test)]
mod tests {
    use tui_lipan::FloatRect;

    use super::*;
    use crate::state::Pane;

    #[test]
    fn can_tear_off_requires_attached_controller_and_remaining_pane() {
        let mut state = State::new(crate::config::Config::default(), Theme::default());
        state.current_mut().workspaces[0].panes.clear();
        state.current_mut().workspaces[0]
            .panes
            .push(Pane::new(1, 100, FloatRect::default()));
        // Unattached session cannot tear off.
        assert!(!can_tear_off_pane(&state, 1));

        state.current_mut().session_name = Some("demo".to_string());
        // Single pane in a single populated workspace cannot tear off.
        assert!(!can_tear_off_pane(&state, 1));

        // Adding a second pane enables tearing off.
        state.current_mut().workspaces[0]
            .panes
            .push(Pane::new(2, 100, FloatRect::default()));
        assert!(can_tear_off_pane(&state, 1));
        assert_eq!(tear_off_target_workspace(&state, 0), Some(1));

        // A follower without layout authority cannot tear off.
        let mut shared = crate::state::SharedSessionState::new(2);
        shared.controller = Some(1);
        state.current_mut().shared = Some(shared);
        assert!(!can_tear_off_pane(&state, 1));
    }
}
