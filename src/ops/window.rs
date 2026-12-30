use tui_lipan::host::WindowRequest;
use tui_lipan::prelude::*;

use crate::pane::id::PaneId;
use crate::state::{AttachMode, AttachRequest, State};
use crate::{AppRoot, Msg};

/// Whether `id` in the active workspace can be torn off into a detached desktop window.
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
        .any(|pane| pane.id == id && !pane.closing && pane.linked.is_none())
    {
        return false;
    }
    let live_in_active = active.visible_count();
    if live_in_active >= 2 {
        return true;
    }
    // Tearing off the last pane this window shows would leave it empty.
    let populated_workspaces = state
        .current()
        .workspaces
        .iter()
        .enumerate()
        .filter(|&(index, ws)| ws.visible_count() > 0 && state.shows_workspace(index))
        .count();
    populated_workspaces >= 2
}

/// The workspace a torn-off pane moves to: an empty one of the main view, which the new window
/// takes as its own. A window never shares a workspace, so there is no fallback to a populated one.
fn tear_off_target_workspace(state: &State, source_index: usize) -> Option<usize> {
    state
        .current()
        .workspaces
        .iter()
        .enumerate()
        .find(|&(index, ws)| {
            index != source_index
                && ws.window.is_none()
                && ws.visible_count() == 0
                && ws.panes.is_empty()
        })
        .map(|(index, _)| index)
}

/// A fresh token naming a desktop window in the shared layout.
fn new_window_token() -> crate::layout::shared::WindowToken {
    let mut bytes = [0u8; 8];
    if getrandom::fill(&mut bytes).is_err() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        bytes = (now.as_nanos() as u64 ^ u64::from(std::process::id())).to_le_bytes();
    }
    u64::from_le_bytes(bytes).max(1)
}

/// Close this desktop window once it shows no pane: its last one went to another window, or
/// exited. A window that has shown none yet is still opening.
pub(crate) fn close_if_emptied(ctx: &mut Context<AppRoot>) {
    let state = &ctx.state;
    if state.desktop_window.is_none() || !state.current().session_attached {
        return;
    }
    let shows_panes = state
        .current()
        .workspaces
        .iter()
        .enumerate()
        .any(|(index, workspace)| workspace.visible_count() > 0 && state.shows_workspace(index));
    if shows_panes {
        ctx.state.window_showed_panes = true;
    } else if std::mem::take(&mut ctx.state.window_showed_panes) {
        crate::ops::window_registry::forget(ctx);
        let _ = crate::ops::exit::detach_window(ctx);
    }
}

fn detached_request(
    app: tui_lipan::App,
    mut root: AppRoot,
    title: String,
    at_pointer: bool,
) -> WindowRequest {
    if !at_pointer {
        return WindowRequest::component(app, root, ()).title(title);
    }
    let title = if let Some(placement) = crate::platform::desktop_drop::Placement::new() {
        let initial = placement.title();
        root.drop_placement = Some((placement, title));
        initial
    } else {
        title
    };
    WindowRequest::component(app, root, ())
        .title(title)
        .at_pointer()
}

/// Tear pane `id` off into a window of its own: the pane moves to an empty workspace that the new
/// window owns, keeping its live PTY and scrollback. That workspace leaves this window's workbar
/// and shows in the new window alone, which arranges it at its own size. Closing the window gives
/// the workspace back. With `at_pointer`, the window opens at the pointer.
pub(crate) fn tear_off_pane_to_new_window(
    ctx: &mut Context<AppRoot>,
    id: PaneId,
    at_pointer: bool,
) -> Update {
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
    let capability = crate::session::protocol::Capability::WindowWorkspaces;
    if !ctx
        .state
        .current()
        .session_client
        .as_ref()
        .is_some_and(|client| client.supports(capability))
    {
        return crate::pane::pty_events::notify_error(
            ctx,
            "Cannot open the pane in its own window",
            format!(
                "This needs session `{session_name}` on rozi {} or later. Upgrade the session to use it.",
                capability.introduced_in()
            ),
        )
        .update();
    }
    let remote = ctx.state.current().remote_target.clone();
    let source_index = ctx.state.current().active_workspace;
    let Some(target_index) = tear_off_target_workspace(&ctx.state, source_index) else {
        return crate::pane::pty_events::notify_error(
            ctx,
            "Cannot open the pane in its own window",
            "Every workspace is in use. Close one to tear a pane off.",
        )
        .update();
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
    let window = new_window_token();
    let target = &mut ctx.state.current_mut().workspaces[target_index];
    target.focused_pane = Some(id);
    target.window = Some(window);
    // Keep this window focused on one of its remaining panes (or another workspace it shows if
    // this one is now empty).
    if ctx.state.current().workspaces[source_index].visible_count() == 0 {
        let fallback = (0..ctx.state.current().workspaces.len()).find(|&index| {
            index != source_index
                && ctx.state.shows_workspace(index)
                && ctx.state.current().workspaces[index].visible_count() > 0
        });
        if let Some(fallback_ws) = fallback {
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
    // Commit the hand-over to the session server before the new window attaches.
    crate::ops::session::finish_published_drag(ctx);

    let mut request = AttachRequest::new(session_name.to_string(), AttachMode::Join);
    request.remote = remote;
    request.window = Some(window);
    let app = crate::app::desktop_client_app(&ctx.state.config);
    let root = AppRoot::secondary_desktop_window(
        ctx.state.configured(),
        ctx.state.desktop_font_families.clone(),
        crate::app::SecondaryWindowStart::Attach {
            request,
            initial_target: Some((target_index, Some(id))),
        },
    );
    let win_req = detached_request(app, root, window_title, at_pointer);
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

/// Whether this window can give workspace `index` a window of its own: it shows panes there, and
/// keeps others to show.
pub(crate) fn can_tear_off_workspace(state: &State, index: usize) -> bool {
    let attachment = state.current();
    let supported = attachment.session_client.as_ref().is_some_and(|client| {
        client.supports(crate::session::protocol::Capability::WindowWorkspaces)
    });
    let populated = |slot: usize| {
        state.shows_workspace(slot) && attachment.workspaces[slot].visible_count() > 0
    };
    supported
        && attachment.session_attached
        && state.is_controller()
        && !state.scratch_visible
        && index < attachment.workspaces.len()
        && populated(index)
        && !attachment.workspaces[index].has_linked_panes()
        && (0..attachment.workspaces.len()).any(|slot| slot != index && populated(slot))
}

/// Move workspace `index`, with its panes, layout and name, to a new window of its own, opened at
/// the pointer with `at_pointer`.
pub(crate) fn tear_off_workspace(
    ctx: &mut Context<AppRoot>,
    index: usize,
    at_pointer: bool,
) -> Update {
    if !ctx.host().supports_windows() {
        return crate::pane::pty_events::notify_error(
            ctx,
            "Multiple windows unavailable",
            "Run rozi-desktop to open workspaces in separate windows.",
        )
        .update();
    }
    if !can_tear_off_workspace(&ctx.state, index) {
        return Update::none();
    }
    let Some(session_name) = ctx.state.current().session_name.clone() else {
        return Update::none();
    };
    if ctx.state.current().active_workspace == index {
        let stays = (0..ctx.state.current().workspaces.len()).find(|&slot| {
            slot != index
                && ctx.state.shows_workspace(slot)
                && ctx.state.current().workspaces[slot].visible_count() > 0
        });
        if let Some(slot) = stays {
            crate::ops::focus::switch_workspace(&mut ctx.state, slot);
            crate::ops::focus::request_current_pane_focus(ctx);
        }
    }
    open_window_holding(ctx, &session_name, &[index], at_pointer)
}

/// Open a window of its own for workspaces `indices` of the main view, the first shown first, at
/// the pointer with `at_pointer`.
fn open_window_holding(
    ctx: &mut Context<AppRoot>,
    session_name: &str,
    indices: &[usize],
    at_pointer: bool,
) -> Update {
    let Some(&index) = indices.first() else {
        return Update::none();
    };
    let window = new_window_token();
    for &slot in indices {
        ctx.state.current_mut().workspaces[slot].window = Some(window);
    }
    let workspace = &ctx.state.current().workspaces[index];
    let focused = workspace.focused_pane;
    let title = workspace
        .name
        .as_deref()
        .filter(|name| !name.is_empty())
        .map_or_else(
            || format!("rozi — {session_name}"),
            |name| format!("{name} — {session_name}"),
        );
    // The workspaces are the new window's before it attaches.
    crate::ops::session::flush_layout_commit(ctx);

    let mut request = AttachRequest::new(session_name, AttachMode::Join);
    request.remote = ctx.state.current().remote_target.clone();
    request.window = Some(window);
    let app = crate::app::desktop_client_app(&ctx.state.config);
    let root = AppRoot::secondary_desktop_window(
        ctx.state.configured(),
        ctx.state.desktop_font_families.clone(),
        crate::app::SecondaryWindowStart::Attach {
            request,
            initial_target: Some((index, focused)),
        },
    );
    let win_req = detached_request(app, root, title, at_pointer);
    if let Err(err) = ctx
        .host()
        .open_window(win_req, ctx.link().callback(Msg::WindowOpened))
    {
        // Nobody will draw the workspaces: they stay here.
        for &slot in indices {
            ctx.state.current_mut().workspaces[slot].window = None;
        }
        return crate::pane::pty_events::notify_error(
            ctx,
            "Could not open window",
            err.to_string(),
        )
        .update();
    }
    Update::full()
}

/// Open again the windows the session's workspaces were in when those windows went away without
/// being closed (see [`crate::layout::shared::SharedWorkspace::reopen`]), each holding its
/// workspaces again. Only the desktop main window, while it arranges the main view, reopens them.
pub(crate) fn reopen_windows(ctx: &mut Context<AppRoot>) {
    let state = &ctx.state;
    let attachment = state.current();
    if state.desktop_window.is_some()
        || state.scratch_visible
        || !attachment.session_attached
        || !state.is_controller()
        || !attachment
            .workspaces
            .iter()
            .any(|workspace| workspace.reopen.is_some())
        || !ctx.host().supports_windows()
    {
        return;
    }
    let supported = attachment.session_client.as_ref().is_some_and(|client| {
        client.supports(crate::session::protocol::Capability::WindowWorkspaces)
    });
    let Some(session_name) = attachment.session_name.clone().filter(|_| supported) else {
        return;
    };
    let mut groups: Vec<(crate::layout::shared::WindowToken, Vec<usize>)> = Vec::new();
    for (index, workspace) in ctx.state.current_mut().workspaces.iter_mut().enumerate() {
        let Some(token) = workspace.reopen.take() else {
            continue;
        };
        if workspace.window.is_some() || workspace.visible_count() == 0 {
            continue;
        }
        match groups.iter_mut().find(|(group, _)| *group == token) {
            Some((_, indices)) => indices.push(index),
            None => groups.push((token, vec![index])),
        }
    }
    let active = ctx.state.current().active_workspace;
    if groups.iter().any(|(_, indices)| indices.contains(&active)) {
        let reopened = |slot: &usize| groups.iter().any(|(_, indices)| indices.contains(slot));
        let stays = (0..ctx.state.current().workspaces.len()).find(|slot| {
            !reopened(slot)
                && ctx.state.shows_workspace(*slot)
                && ctx.state.current().workspaces[*slot].visible_count() > 0
        });
        if let Some(slot) = stays {
            crate::ops::focus::switch_workspace(&mut ctx.state, slot);
            crate::ops::focus::request_current_pane_focus(ctx);
        }
    }
    for (_, indices) in groups {
        let _ = open_window_holding(ctx, &session_name, &indices, false);
    }
}

/// Whether workspace `index` is one this detached window shows, which it can give to the main
/// window.
pub(crate) fn can_return_workspace(state: &State, index: usize) -> bool {
    state.desktop_window.is_some()
        && state.current().session_attached
        && !state.scratch_visible
        && state.shows_workspace(index)
        && !state.current().workspaces[index].has_linked_panes()
}

/// Give workspace `index` of this detached window, with its panes, to the main window. A window
/// left with no panes closes.
pub(crate) fn return_workspace_to_main(ctx: &mut Context<AppRoot>, index: usize) -> Update {
    if !can_return_workspace(&ctx.state, index) {
        return Update::none();
    }
    ctx.state.current_mut().workspaces[index].window = None;
    if ctx.state.current().active_workspace == index {
        let count = ctx.state.current().workspaces.len();
        let populated =
            |state: &State, slot: usize| state.current().workspaces[slot].visible_count() > 0;
        let stays = (0..count)
            .filter(|&slot| ctx.state.shows_workspace(slot))
            .max_by_key(|&slot| populated(&ctx.state, slot));
        if let Some(slot) = stays {
            crate::ops::focus::switch_workspace(&mut ctx.state, slot);
            crate::ops::focus::request_current_pane_focus(ctx);
        }
    }
    crate::ops::session::flush_layout_commit(ctx);
    Update::full()
}

/// Open a new OS window inside the same `rozi-desktop` process (sharing GPU device and font atlas).
///
/// On a session that gives windows workspaces of their own, the window takes an empty workspace and
/// opens a shell in it. Otherwise it starts with the session picker.
pub(crate) fn open_new_window(ctx: &mut Context<AppRoot>) -> Update {
    if !ctx.host().supports_windows() {
        return crate::pane::pty_events::notify_error(
            ctx,
            "Multiple windows unavailable",
            "Run rozi-desktop to open additional windows.",
        )
        .update();
    }
    if let Some(update) = open_window_on_this_session(ctx) {
        return update;
    }
    let app = crate::app::desktop_client_app(&ctx.state.config);
    let root = AppRoot::secondary_desktop_window(
        ctx.state.configured(),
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

/// Give back the workspaces this detached window holds before it leaves its session, which shows
/// them in the session's main window again, and make this window a main view. Returns whether it
/// was a detached window.
pub(crate) fn leave_window_workspaces(ctx: &mut Context<AppRoot>) -> bool {
    let Some(window) = ctx.state.desktop_window.take() else {
        return false;
    };
    ctx.state.window_showed_panes = false;
    if std::mem::take(&mut ctx.state.window_workbar_hidden) {
        ctx.state.config.pane.show_workbar = true;
    }
    // Detaching gives the workspaces back on the server: the session's own layout says so.
    let returned: Vec<String> = ctx
        .state
        .current()
        .workspaces
        .iter()
        .enumerate()
        .filter(|(_, workspace)| workspace.window == Some(window) && workspace.visible_count() > 0)
        .map(|(slot, _)| (slot + 1).to_string())
        .collect();
    if !returned.is_empty() && ctx.state.current().session_attached {
        let what = match &returned[..] {
            [one] => format!("Workspace {one} is"),
            many => format!("Workspaces {} are", many.join(", ")),
        };
        crate::pane::pty_events::notify_info(ctx, format!("{what} back in the main window"));
    }
    true
}

/// Open session `request` names in a new window, as that window's main view.
pub(crate) fn open_session_in_new_window(
    ctx: &mut Context<AppRoot>,
    mut request: AttachRequest,
) -> Update {
    request.window = None;
    let title = format!("rozi — {}", request.name);
    let app = crate::app::desktop_client_app(&ctx.state.config);
    let root = AppRoot::secondary_desktop_window(
        ctx.state.configured(),
        ctx.state.desktop_font_families.clone(),
        crate::app::SecondaryWindowStart::Attach {
            request,
            initial_target: None,
        },
    );
    let win_req = WindowRequest::component(app, root, ()).title(title);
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

/// Open a window that owns an empty workspace of this session, with a shell in it. `None` when
/// this session cannot give a window workspaces of its own.
fn open_window_on_this_session(ctx: &mut Context<AppRoot>) -> Option<Update> {
    let attachment = ctx.state.current();
    let session_name = attachment.session_name.clone()?;
    let supported = attachment.session_client.as_ref().is_some_and(|client| {
        client.supports(crate::session::protocol::Capability::WindowWorkspaces)
    });
    if !attachment.session_attached || !supported || !ctx.state.is_controller() {
        return None;
    }
    let remote = attachment.remote_target.clone();
    let active = attachment.active_workspace;
    let Some(target_index) = tear_off_target_workspace(&ctx.state, active) else {
        return Some(
            crate::pane::pty_events::notify_error(
                ctx,
                "Cannot open a new window",
                "Every workspace is in use. Close one to open another window.",
            )
            .update(),
        );
    };
    let window = new_window_token();
    ctx.state.current_mut().workspaces[target_index].window = Some(window);
    // The workspace is the new window's before it attaches.
    crate::ops::session::flush_layout_commit(ctx);

    let mut request = AttachRequest::new(session_name.clone(), AttachMode::Join);
    request.remote = remote;
    request.window = Some(window);
    let app = crate::app::desktop_client_app(&ctx.state.config);
    let root = AppRoot::secondary_desktop_window(
        ctx.state.configured(),
        ctx.state.desktop_font_families.clone(),
        crate::app::SecondaryWindowStart::Attach {
            request,
            initial_target: Some((target_index, None)),
        },
    );
    let win_req = WindowRequest::component(app, root, ()).title(format!("rozi — {session_name}"));
    if let Err(err) = ctx
        .host()
        .open_window(win_req, ctx.link().callback(Msg::WindowOpened))
    {
        // Nobody will draw the workspace: it stays with the main view.
        ctx.state.current_mut().workspaces[target_index].window = None;
        return Some(
            crate::pane::pty_events::notify_error(ctx, "Could not open window", err.to_string())
                .update(),
        );
    }
    Some(Update::full())
}

#[cfg(test)]
mod tests {
    use tui_lipan::FloatRect;

    use super::*;
    use crate::state::Pane;

    #[test]
    fn only_native_panes_can_leave_a_window_that_has_links() {
        let mut state = State::new(crate::config::Config::default(), Theme::default());
        let (client, _messages) = crate::session::client::SessionClient::test_channel();
        let session = state.current_mut();
        session.session_name = Some("demo".into());
        session.session_attached = true;
        session.session_client = Some(client);
        session.workspaces[0]
            .panes
            .push(Pane::new(2, 100, FloatRect::default()));
        session.workspaces[1]
            .panes
            .push(Pane::new(3, 100, FloatRect::default()));
        assert!(can_tear_off_workspace(&state, 0));
        state.current_mut().workspaces[0].panes[1].linked = Some(crate::control::LinkedPaneRef {
            session_instance: crate::session::protocol::SessionInstanceId::for_test("source"),
            pane_id: 1,
            generation: 1,
            launch: 7,
        });
        assert!(!can_tear_off_workspace(&state, 0));
        assert!(!can_tear_off_pane(&state, 2));
        assert!(can_tear_off_pane(&state, 1));
        assert!(can_tear_off_workspace(&state, 1));
        state.desktop_window = Some(8);
        state.current_mut().workspaces[0].window = Some(8);
        assert!(!can_return_workspace(&state, 0));
    }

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
        // A workspace another window owns is never the target, even while it is empty.
        state.current_mut().workspaces[1].window = Some(9);
        assert_eq!(tear_off_target_workspace(&state, 0), Some(2));

        // A follower without layout authority cannot tear off.
        let mut shared = crate::state::SharedSessionState::new(2);
        shared.controller = Some(1);
        state.current_mut().shared = Some(shared);
        assert!(!can_tear_off_pane(&state, 1));
    }

    /// A desktop window shows the workspaces it owns and no others, takes an empty one of the main
    /// view when the user goes to it, and keeps its workbar away while it holds a single workspace
    /// with a single pane.
    #[test]
    fn a_window_shows_only_its_own_workspaces_and_hides_its_workbar_while_it_holds_one_pane() {
        let mut state = State::new(crate::config::Config::default(), Theme::default());
        for workspace in &mut state.current_mut().workspaces {
            workspace.panes.clear();
        }
        state.current_mut().workspaces[0]
            .panes
            .push(Pane::new(1, 100, FloatRect::default()));
        state.current_mut().workspaces[1]
            .panes
            .push(Pane::new(2, 100, FloatRect::default()));
        state.current_mut().workspaces[1].window = Some(7);

        // The main view: workspace 1 is the window's.
        assert!(state.shows_workspace(0) && !state.shows_workspace(1));
        assert!(
            !state.take_workspace(1),
            "the main view cannot open a window's workspace"
        );
        assert!(
            !state.sync_window_workbar(),
            "the main view keeps its workbar"
        );

        state.desktop_window = Some(7);
        assert!(!state.shows_workspace(0) && state.shows_workspace(1));
        assert!(state.sync_window_workbar());
        assert!(
            !state.config.pane.show_workbar,
            "one workspace, one pane: no workbar"
        );
        assert!(
            state.configured().pane.show_workbar,
            "a window opened from this one starts with the workbar the user set"
        );

        assert!(
            !state.take_workspace(0),
            "a populated main workspace stays in the main view"
        );
        assert!(state.take_workspace(2), "an empty one becomes the window's");
        assert_eq!(state.current().workspaces[2].window, Some(7));
        assert!(state.sync_window_workbar());
        assert!(
            state.config.pane.show_workbar,
            "two workspaces bring the workbar back"
        );

        // Leaving an empty workspace gives it back, so the main view can use it again.
        crate::ops::focus::switch_workspace(&mut state, 2);
        crate::ops::focus::switch_workspace(&mut state, 1);
        assert_eq!(state.current().workspaces[2].window, None);
        assert_eq!(state.current().workspaces[1].window, Some(7));
    }

    /// Moving the workspace on screen to a new window must leave this window on another of its
    /// workspaces, and giving it back must hand it to the main window and leave it.
    #[test]
    fn workspaces_of_a_window_that_went_away_open_in_a_window_again() {
        crate::test_support::on_large_stack(|| {
            let mut backend = tui_lipan::TestBackend::new(AppRoot::default());
            let (client, _rx) = crate::session::client::SessionClient::test_channel();
            backend.state_mut().config.input.frontend = crate::config::InputFrontend::Desktop;
            let attachment = backend.state_mut().current_mut();
            attachment.session_name = Some("demo".into());
            attachment.session_attached = true;
            attachment.session_client = Some(client);
            for (slot, pane) in [(0, 2), (1, 3), (2, 4)] {
                attachment.workspaces[slot]
                    .panes
                    .push(Pane::new(pane, 100, FloatRect::default()));
                attachment.workspaces[slot].focused_pane = Some(pane);
            }
            attachment.workspaces[1].reopen = Some(5);
            attachment.workspaces[2].reopen = Some(5);
            crate::ops::focus::switch_workspace(backend.state_mut(), 1);
            let _ = backend.take_host_calls();

            backend
                .dispatch(Msg::RunAction(crate::input::Action::SwitchWorkspace(1)))
                .expect("update");

            let attachment = backend.state().current();
            let window = attachment.workspaces[1].window;
            assert!(window.is_some(), "the workspace has a window again");
            assert_eq!(
                attachment.workspaces[2].window, window,
                "in one window, as before"
            );
            assert!(
                attachment
                    .workspaces
                    .iter()
                    .all(|workspace| workspace.reopen.is_none())
            );
            assert_eq!(attachment.active_workspace, 0);
            let opened = backend
                .take_host_calls()
                .iter()
                .filter(|call| matches!(call, tui_lipan::host::HostCall::OpenWindow { .. }))
                .count();
            assert_eq!(opened, 1);
        });
    }

    /// A detached window holding a workspace of session `demo`, with the Sessions picker open on
    /// session `other`.
    fn detached_window_picking_a_session() -> (
        tui_lipan::TestBackend<AppRoot>,
        std::sync::mpsc::Receiver<crate::session::client::ClientOutbound>,
    ) {
        let mut backend = tui_lipan::TestBackend::new(AppRoot::default());
        let (client, rx) = crate::session::client::SessionClient::test_channel();
        backend.state_mut().desktop_window = Some(7);
        let attachment = backend.state_mut().current_mut();
        attachment.session_name = Some("demo".into());
        attachment.session_attached = true;
        attachment.session_client = Some(client);
        attachment.pending_session_attach = None;
        attachment.workspaces[1]
            .panes
            .push(Pane::new(3, 100, FloatRect::default()));
        attachment.workspaces[1].window = Some(7);
        let row = crate::session::discovery::DiscoveredSession {
            name: "other".into(),
            origin: Default::default(),
            ephemeral: false,
            host: None,
            remote_target: None,
            status: crate::session::discovery::DiscoveredSessionStatus::Running {
                terminal_engine: None,
                panes: 1,
                has_layout: true,
                clients: 0,
                effective_protocol: None,
                rozi_version: None,
            },
        };
        backend.state_mut().session_picker = Some(crate::state::SessionPickerState::new(vec![row]));
        backend.state_mut().show_session_picker = true;
        let _ = backend.take_host_calls();
        (backend, rx)
    }

    fn opened_windows(backend: &mut tui_lipan::TestBackend<AppRoot>) -> usize {
        backend
            .take_host_calls()
            .iter()
            .filter(|call| matches!(call, tui_lipan::host::HostCall::OpenWindow { .. }))
            .count()
    }

    /// A detached window switches to a session picked there: it leaves its own session, whose
    /// server gives the workspaces back to the main window, and becomes the new session's window.
    #[test]
    fn a_detached_window_switches_to_a_session_picked_there() {
        crate::test_support::on_large_stack(|| {
            let (mut backend, rx) = detached_window_picking_a_session();

            assert!(backend.state_mut().sync_window_workbar());
            // Without running the attach, which would fail here at once and leave nothing pending.
            backend
                .update_level(Msg::SessionPickerActivate(0))
                .expect("pick a session");

            assert!(
                rx.try_iter().any(|message| matches!(
                    message,
                    crate::session::client::ClientOutbound::Control(
                        crate::session::protocol::ClientMessage::Detach
                    )
                )),
                "the window leaves its session instead of keeping it in the background"
            );
            let state = backend.state();
            assert_eq!(state.desktop_window, None, "the window is now a main view");
            assert!(state.background.is_empty());
            assert!(state.config.pane.show_workbar);
            assert!(
                state
                    .current()
                    .workspaces
                    .iter()
                    .all(|ws| ws.panes.is_empty())
            );
            let pending = state.current().pending_session_attach.as_ref().unwrap();
            assert_eq!(pending.request.name, "other");
            assert_eq!(pending.request.window, None);
            assert_eq!(opened_windows(&mut backend), 0);
        });
    }

    /// `Ctrl+Enter` in the Sessions picker opens the session in a new window and leaves this one.
    #[test]
    fn a_session_opens_in_a_new_window_on_request() {
        crate::test_support::on_large_stack(|| {
            let (mut backend, _rx) = detached_window_picking_a_session();

            backend
                .dispatch(Msg::SessionPickerActivateInNewWindow(0))
                .expect("pick a session");

            let state = backend.state();
            assert_eq!(state.desktop_window, Some(7));
            assert_eq!(state.current().session_name.as_deref(), Some("demo"));
            assert!(state.current().session_attached);
            assert!(state.current().pending_session_attach.is_none());
            assert_eq!(opened_windows(&mut backend), 1);
        });
    }

    #[test]
    fn a_workspace_moves_to_a_new_window_and_back() {
        crate::test_support::on_large_stack(|| {
            let mut backend = tui_lipan::TestBackend::new(AppRoot::default());
            let (client, _rx) = crate::session::client::SessionClient::test_channel();
            backend.state_mut().config.input.frontend = crate::config::InputFrontend::Desktop;
            let attachment = backend.state_mut().current_mut();
            attachment.session_name = Some("demo".into());
            attachment.session_attached = true;
            attachment.session_client = Some(client);
            attachment.workspaces[1]
                .panes
                .push(Pane::new(3, 100, FloatRect::default()));
            attachment.workspaces[1].focused_pane = Some(3);
            crate::ops::focus::switch_workspace(backend.state_mut(), 1);
            let _ = backend.take_host_calls();

            backend
                .dispatch(Msg::RunAction(crate::input::Action::TearOffWorkspace))
                .expect("tear off");

            let window = backend.state().current().workspaces[1].window;
            assert!(window.is_some(), "the workspace is the new window's");
            assert_eq!(backend.state().current().active_workspace, 0);
            assert!(
                crate::view::workbar::workspace_tab_slots(backend.state()).contains(&1),
                "the main window keeps the workspace's tab, so the numbers stay put"
            );
            assert!(
                backend
                    .take_host_calls()
                    .iter()
                    .any(|call| matches!(call, tui_lipan::host::HostCall::OpenWindow { .. }))
            );

            // The new window gives it back.
            backend.state_mut().desktop_window = window;
            backend.state_mut().current_mut().active_workspace = 1;
            backend
                .dispatch(Msg::RunAction(crate::input::Action::ReturnWorkspace))
                .expect("return");
            let attachment = backend.state().current();
            assert_eq!(attachment.workspaces[1].window, None);
            assert_eq!(attachment.workspaces[1].panes.len(), 1);
            assert!(!backend.state().shows_workspace(attachment.active_workspace));
        });
    }
}
