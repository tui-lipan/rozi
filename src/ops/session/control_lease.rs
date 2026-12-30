use tui_lipan::FloatRect;
use tui_lipan::prelude::*;

use crate::AppRoot;
use crate::ops::focus::request_current_pane_focus;

pub(crate) fn require_attached(ctx: &mut Context<AppRoot>) -> Option<()> {
    if ctx.state.current().session_attached {
        Some(())
    } else {
        crate::pane::pty_events::notify_info(ctx, "Not attached to a session");
        None
    }
}

pub(crate) fn require_writable(ctx: &mut Context<AppRoot>) -> Option<()> {
    require_attached(ctx)?;
    let Some(shared) = ctx.state.current().shared.as_ref() else {
        crate::pane::pty_events::notify_info(ctx, "Not attached to a session");
        return None;
    };
    if shared.read_only {
        crate::pane::pty_events::notify_info(ctx, "This session is read-only");
        return None;
    }
    Some(())
}

/// If this client is a follower (attached but not the controller), push the take-control nudge and
/// return `true` so the caller aborts a layout-mutating gesture. Controllers and local/unattached
/// sessions return `false`.
pub(crate) fn nudge_if_follower(ctx: &mut Context<AppRoot>) -> bool {
    if ctx.state.is_controller() {
        return false;
    }
    notify_follower(ctx);
    true
}

/// Tell a follower who holds layout control and how to get it.
fn notify_follower(ctx: &mut Context<AppRoot>) {
    let shared = ctx.state.current().shared.as_ref();
    let controller = shared.and_then(|shared| shared.controller);
    let how = if shared.is_some_and(|shared| shared.read_only) {
        "read-only".to_string()
    } else if shared.is_some_and(crate::state::SharedSessionState::is_editor) {
        "needs the controller role".to_string()
    } else {
        let allow_takeover =
            shared.is_some_and(crate::state::SharedSessionState::takes_control_outright);
        let verb = if allow_takeover { "take" } else { "request" };
        // Advertise the live request binding so the hint tracks any `[keys]` override.
        crate::commands::command_prefix_chord(ctx, "request-control")
            .map(|chord| format!("{chord} to {verb} control"))
            .unwrap_or_else(|| format!("Try to {verb} control"))
    };
    let title = match controller {
        Some(id) => format!("Layout controlled by `client {id}`"),
        // The controller stepped away to another session and left the lease free.
        None => "Nobody controls the layout".to_string(),
    };
    crate::pane::pty_events::notify_on(
        ctx,
        crate::state::ToastChannel::LayoutControl,
        None,
        crate::pane::pty_events::ToastBody::new(title).hint(how),
    );
}

/// Back on a session this client left in control, tell it when another client took control
/// meanwhile, so becoming a follower does not look like a fault.
///
/// Called on return and again on each controller change until the lease is settled: a free lease
/// is reclaimed by the server's answer, which another client's takeover can still beat.
pub(crate) fn notify_control_lost_while_away(ctx: &mut Context<AppRoot>) {
    let Some(shared) = ctx.state.current_mut().shared.as_mut() else {
        return;
    };
    let Some(controller) = shared.controller.filter(|_| shared.left_in_control) else {
        return;
    };
    shared.left_in_control = false;
    if controller != shared.client_id {
        notify_follower(ctx);
    }
}

/// Request the layout-control lease. A takeover-enabled server grants immediately; cooperative
/// sessions flag the request and notify the controller for a grant or decline.
pub(crate) fn request_control(ctx: &mut Context<AppRoot>) -> Update {
    let Some(()) = require_attached(ctx) else {
        return Update::full();
    };
    if ctx.state.is_controller() {
        return Update::none();
    }
    let Some(()) = require_writable(ctx) else {
        return Update::full();
    };
    let shared = ctx
        .state
        .current()
        .shared
        .as_ref()
        .expect("writable session checked");
    if shared.is_editor() {
        crate::pane::pty_events::notify_info(ctx, "Layout control needs the controller role");
        return Update::full();
    }
    let already_requested = shared
        .clients
        .iter()
        .any(|client| client.id == shared.client_id && client.requesting_control);
    let allow_takeover = shared.takes_control_outright();
    let controller_label = shared
        .controller
        .and_then(|id| shared.clients.iter().find(|client| client.id == id))
        .map(|client| format!("{} #{}", client.label, client.id));
    if let Some(client) = ctx.state.current().session_client.clone() {
        client.request_control();
    }
    let message = if allow_takeover {
        "Taking layout control".to_string()
    } else {
        match (already_requested, controller_label) {
            (true, Some(who)) => format!("Still waiting on {who} for layout control"),
            (true, None) => "Control request already pending".to_string(),
            (false, Some(who)) => format!("Requested layout control from {who}"),
            (false, None) => "Requested layout control".to_string(),
        }
    };
    crate::pane::pty_events::notify_on(
        ctx,
        crate::state::ToastChannel::LayoutControl,
        None,
        message,
    );
    Update::full()
}

/// Open the roster of everyone else on the session. The session-wide controls that go with it
/// (request control, input lock, takeover) are their own command-palette entries, not a menu here.
pub(crate) fn open_collaborators(ctx: &mut Context<AppRoot>) -> Update {
    let Some(()) = require_attached(ctx) else {
        return Update::full();
    };
    ctx.state.show_palette = false;
    ctx.state.show_session_picker = false;
    ctx.state.collaboration = Some(crate::state::CollaborationState::new());
    ctx.state.commands_dirty = true;
    ctx.request_focus(crate::view::collaboration_key());
    Update::full()
}

/// Controller-only: remove the client at `index` in the roster. Destructive to someone else's
/// attachment, so it goes through the shared arm-then-confirm window ([`crate::ops::confirm`]) the
/// session kill and pane close use: the first press arms, a second within the window sends it, and
/// an arming left alone lapses.
pub(crate) fn evict_client(ctx: &mut Context<AppRoot>, index: usize) -> Update {
    let Some(shared) = ctx.state.current().shared.as_ref() else {
        return Update::none();
    };
    let Some(target) = shared.clients.get(index) else {
        return Update::none();
    };
    if !ctx.state.is_controller() && !shared.can_remove(target) {
        nudge_if_follower(ctx);
        return Update::full();
    }
    if target.id == shared.client_id {
        return Update::full();
    }
    let target_id = target.id;
    let armed = ctx
        .state
        .collaboration
        .as_ref()
        .is_some_and(|collaboration| collaboration.pending_kick == Some(target_id));
    if !armed {
        // First press only arms, on the same clock every other destructive gesture uses: the row
        // renders its own struck-through "again to kill" cue, and the arming lapses on its own
        // if the second press never comes.
        if let Some(collaboration) = ctx.state.collaboration.as_mut() {
            collaboration.pending_kick = Some(target_id);
        }
        return crate::ops::confirm::arm(ctx);
    }
    if let Some(collaboration) = ctx.state.collaboration.as_mut() {
        collaboration.pending_kick = None;
    }
    if let Some(client) = ctx.state.current().session_client.as_ref() {
        client.evict_client(target_id);
    }
    Update::full()
}

/// Whether this client can remove others: the writable controller of a session whose server is new
/// enough to understand the message.
pub(crate) fn can_evict(state: &crate::state::State) -> bool {
    state.current().shared.as_ref().is_some_and(|shared| {
        !shared.read_only && shared.is_controller() && state.current().session_client.is_some()
    })
}

/// Apply `mode` when another client actively controls the writable attach that just landed.
pub(crate) fn apply_attach_policy_if_occupied(
    ctx: &mut Context<AppRoot>,
    mode: crate::config::SessionOnAttach,
) {
    let Some(shared) = ctx.state.current().shared.as_ref() else {
        return;
    };
    // A viewer or editor already cannot drive the layout.
    if !shared.can_request_control() || shared.is_controller() {
        return;
    }
    let Some(controller) = shared.controller else {
        return;
    };
    let controller_label = shared
        .clients
        .iter()
        .find(|client| client.id == controller)
        .map(|client| client.label.clone())
        .unwrap_or_else(|| format!("client {controller}"));
    let Some(session) = ctx.state.current().session_name.clone() else {
        return;
    };
    let allow_takeover = shared.allow_takeover;
    ctx.state.show_palette = false;
    ctx.state.show_session_picker = false;
    ctx.state.session_picker = None;
    ctx.state.collaboration = None;
    match mode {
        crate::config::SessionOnAttach::Ask => {}
        crate::config::SessionOnAttach::Follow => {
            let _ = resolve_follow_prompt(ctx, crate::state::FollowChoice::Follow);
            return;
        }
        crate::config::SessionOnAttach::Take => {
            let _ = resolve_follow_prompt(ctx, crate::state::FollowChoice::AskForControl);
            return;
        }
    }
    ctx.state.follow_prompt = Some(crate::state::FollowPromptState {
        session,
        controller_label,
        allow_takeover,
        selected: 0,
    });
    ctx.state.commands_dirty = true;
    if ctx.state.askpass.is_none() && ctx.state.task_card.is_none() && !ctx.state.show_release_notes
    {
        ctx.request_focus(crate::view::follow_prompt_key());
    }
}

/// Apply the user's answer to the follow prompt. Cancelling leaves the session the way switching
/// away from it would, landing on the session picker when other choices remain, otherwise the
/// launcher.
pub(crate) fn resolve_follow_prompt(
    ctx: &mut Context<AppRoot>,
    choice: crate::state::FollowChoice,
) -> Update {
    ctx.state.follow_prompt = None;
    ctx.state.commands_dirty = true;
    match choice {
        crate::state::FollowChoice::Follow => {
            request_current_pane_focus(ctx);
            Update::full()
        }
        crate::state::FollowChoice::AskForControl => {
            request_current_pane_focus(ctx);
            request_control(ctx)
        }
        crate::state::FollowChoice::Cancel => {
            let detached_epoch = ctx.state.runtime_epoch;
            flush_layout_commit(ctx);
            crate::ops::exit::mark_session_detached(ctx, None);
            if let Some(client) = ctx.state.current().session_client.clone() {
                client.detach();
            }
            let update = crate::ops::session::attach::land_on_surviving_session(ctx);
            // Switching back temporarily parks the cancelled attachment. It was intentionally
            // detached, so retaining it would make discovery render the still-live server offline.
            ctx.state.background.remove(&detached_epoch);
            update
        }
    }
}

pub(crate) fn toggle_input_lock(ctx: &mut Context<AppRoot>) -> Update {
    if nudge_if_follower(ctx) {
        return Update::full();
    }
    let Some(()) = require_writable(ctx) else {
        return Update::full();
    };
    let shared = ctx
        .state
        .current()
        .shared
        .as_ref()
        .expect("writable session checked");
    if let Some(client) = ctx.state.current().session_client.as_ref() {
        client.set_input_lock(!shared.input_locked);
    }
    Update::full()
}

/// Whether another client borrows this pane's size and this one may give it back.
pub(crate) fn can_restore_pane_size(
    state: &crate::state::State,
    id: crate::pane::id::PaneId,
) -> bool {
    !crate::pane::lifecycle::pane_is_local(state, id)
        && crate::pane::lifecycle::find_pane(state, id)
            .is_some_and(|pane| pane.linked.is_none() && pane.terminal.borrowed.is_some())
        && state
            .current()
            .shared
            .as_ref()
            .is_some_and(|shared| !shared.read_only && !shared.is_editor())
}

pub(crate) fn restore_pane_size(ctx: &mut Context<AppRoot>, id: crate::pane::id::PaneId) -> Update {
    if can_restore_pane_size(&ctx.state, id)
        && let Some(pane) = crate::pane::lifecycle::find_pane(&ctx.state, id)
        && let Some(client) = &ctx.state.current().session_client
    {
        client.release_pane_fit(id, pane.pty_generation);
    }
    Update::none()
}

pub(crate) fn toggle_control_takeover(ctx: &mut Context<AppRoot>) -> Update {
    if nudge_if_follower(ctx) {
        return Update::full();
    }
    let Some(()) = require_writable(ctx) else {
        return Update::full();
    };
    if ctx.state.current().session_client.is_none() {
        return Update::full();
    }
    let allowed = !ctx
        .state
        .current()
        .shared
        .as_ref()
        .expect("writable session checked")
        .allow_takeover;
    if let Some(client) = ctx.state.current().session_client.as_ref() {
        client.set_control_takeover(allowed);
    }
    Update::full()
}

pub(crate) fn grant_control(ctx: &mut Context<AppRoot>, index: usize) -> Update {
    let Some(shared) = ctx.state.current().shared.as_ref() else {
        return Update::none();
    };
    let Some(target) = shared.clients.get(index) else {
        return Update::none();
    };
    if !ctx.state.is_controller() {
        nudge_if_follower(ctx);
    } else if target.read_only {
        crate::pane::pty_events::notify_info(ctx, "Read-only clients cannot control the layout");
    } else if target
        .role
        .is_some_and(|role| role < crate::session::protocol::SessionRole::Controller)
    {
        crate::pane::pty_events::notify_info(ctx, "Editor clients cannot control the layout");
    } else if target.id != shared.client_id
        && let Some(client) = ctx.state.current().session_client.as_ref()
    {
        client.grant_control(target.id);
        ctx.state.collaboration = None;
    }
    Update::full()
}

/// Controller-only quick action: grant the lease to the client that requested it (the earliest
/// pending requester when several are waiting). Nudges a follower, and toasts when nothing is
/// pending, so the bound key always gives feedback.
pub(crate) fn grant_control_to_requester(ctx: &mut Context<AppRoot>) -> Update {
    let Some(shared) = ctx.state.current().shared.as_ref() else {
        return Update::none();
    };
    if !ctx.state.is_controller() {
        nudge_if_follower(ctx);
        return Update::full();
    }
    let target = shared
        .clients
        .iter()
        .filter(|client| {
            client.requesting_control
                && !client.read_only
                && client
                    .role
                    .is_none_or(|role| role >= crate::session::protocol::SessionRole::Controller)
                && client.id != shared.client_id
        })
        .min_by_key(|client| client.id)
        .map(|client| client.id);
    match target {
        Some(id) => {
            if let Some(client) = ctx.state.current().session_client.as_ref() {
                client.grant_control(id);
            }
            ctx.state.collaboration = None;
        }
        None => {
            crate::pane::pty_events::notify_info(ctx, "No pending control requests");
        }
    }
    Update::full()
}

/// Controller-only: decline the pending control request from the client at `index` in the roster.
/// A no-op (with a follower nudge) when this client is not the controller, or when the target has no
/// pending request.
pub(crate) fn decline_control(ctx: &mut Context<AppRoot>, index: usize) -> Update {
    let Some(shared) = ctx.state.current().shared.as_ref() else {
        return Update::none();
    };
    let Some(target) = shared.clients.get(index) else {
        return Update::none();
    };
    if !ctx.state.is_controller() {
        nudge_if_follower(ctx);
    } else if target.requesting_control
        && target.id != shared.client_id
        && let Some(client) = ctx.state.current().session_client.as_ref()
    {
        client.decline_control(target.id);
    }
    Update::full()
}

/// Tell the other clients where a lifted tiled pane is now.
///
/// Undebounced, unlike [`schedule_layout_commit`]: the intermediate positions *are* the message
/// here, and one pointer event carries one id and four floats. Sent only for a shared workspace
/// drag - the scratchpad is client-local, and a floating pane's rectangle already replicates
/// through the layout document.
pub(crate) fn publish_drag(
    ctx: &mut Context<AppRoot>,
    id: crate::pane::id::PaneId,
    rect: FloatRect,
) {
    if ctx.state.scratch_visible || !ctx.state.current().session_attached {
        return;
    }
    if !ctx.state.is_controller()
        || crate::pane::lifecycle::find_pane_in_namespace(&ctx.state, id, false)
            .is_none_or(|pane| pane.linked.is_some())
    {
        return;
    }
    let Some(client) = ctx.state.current().session_client.clone() else {
        return;
    };
    let bounds = ctx
        .state
        .canvas_bounds_from_terminal_viewport(ctx.viewport());
    let cols = bounds.w.round().max(1.0);
    let rows = bounds.h.round().max(1.0);
    client.drag_update(
        id,
        crate::layout::shared::FracRect {
            x: rect.x / cols,
            y: rect.y / rows,
            w: rect.w / cols,
            h: rect.h / rows,
        },
    );
}

/// Finish a published drag: commit the layout the drop produced, *then* stop lifting the pane.
///
/// The order is the whole point. Both messages ride one ordered stream, so committing first means
/// every follower has the tree holding the pane in its new slot before it is told to stop drawing
/// the lifted copy. Letting the debounce commit the layout after `DragEnd` would put the pane back
/// in its old slot for as long as the timer takes.
pub(crate) fn finish_published_drag(ctx: &mut Context<AppRoot>) {
    if ctx.state.scratch_visible || !ctx.state.current().session_attached {
        return;
    }
    if !ctx.state.is_controller() {
        return;
    }
    flush_layout_commit(ctx);
    if let Some(client) = ctx.state.current().session_client.as_ref() {
        client.drag_end();
    }
}

pub(crate) const LAYOUT_COMMIT_DEBOUNCE_MS: u64 = 16;

/// Whether the pointer is editing the shared layout in place: a split drag, a mouse resize, or a
/// floating pane move. Each step is a layout revision that followers should draw directly.
///
/// A lifted tiled pane is not one of these. It is mirrored through [`publish_drag`], and the tiles
/// it vacates and lands among reflow once each, which followers animate just as the controller does.
/// Neither is anything in the scratchpad, which is client-local.
fn layout_gesture_active(state: &crate::state::State) -> bool {
    if state.scratch_visible {
        return false;
    }
    state.split_drag.is_some()
        || state.resizing_pane.is_some()
        || state
            .moving_pane
            .is_some_and(|session| session.was_floating)
}

/// Publish the last step of a pointer gesture as a live revision before the gesture ends.
///
/// Call it while the session is still set. The debounced commit would otherwise carry that step
/// after the gesture has ended, marked ordinary, and possibly together with whatever discrete layout
/// change came next. Flushing here keeps every live revision inside its gesture, so liveness never
/// outlives it.
pub(crate) fn flush_live_layout_gesture(ctx: &mut Context<AppRoot>) {
    if layout_gesture_active(&ctx.state) {
        flush_layout_commit(ctx);
    }
}

pub(crate) fn schedule_layout_commit(ctx: &mut Context<AppRoot>) {
    crate::pane::lifecycle::pump_shared_spawns(&mut ctx.state);
    if ctx.state.scratch_visible {
        return;
    }
    if !ctx.state.current().session_attached || !ctx.state.is_controller() {
        return;
    }
    let epoch = ctx.state.runtime_epoch;
    let Some(shared) = ctx.state.current().shared.as_ref() else {
        flush_layout_commit(ctx);
        return;
    };
    if shared.layout_commit_scheduled {
        return;
    }
    let Some(link) = ctx.state.command_link.clone() else {
        flush_layout_commit(ctx);
        return;
    };
    ctx.state
        .current_mut()
        .shared
        .as_mut()
        .expect("shared session checked above")
        .layout_commit_scheduled = true;
    // Re-armed after every message, so during sustained output this fires ~60 times a second.
    // `send_after` parks it on the shared timer thread instead of spawning one per window.
    link.send_after(
        std::time::Duration::from_millis(LAYOUT_COMMIT_DEBOUNCE_MS),
        crate::Msg::FlushLayoutCommit { epoch },
    );
}

/// If this client controls a shared session and its layout differs from the last commit, publish a
/// new [`SharedLayout`] at the optimistic base revision. The canonical canvas is this controller's
/// own pane canvas (viewport minus workbar), which followers letterbox to.
pub(crate) fn flush_layout_commit(ctx: &mut Context<AppRoot>) {
    if !ctx.state.current().session_attached || !ctx.state.is_controller() {
        return;
    }
    let bounds = ctx
        .state
        .canvas_bounds_from_terminal_viewport(ctx.viewport());
    let canvas = (
        bounds.w.round().max(1.0) as u16,
        bounds.h.round().max(1.0) as u16,
    );
    let layout = crate::layout::shared::live_layout_from_state(&ctx.state, canvas);
    let live = layout_gesture_active(&ctx.state);
    commit_layout_document(&mut ctx.state, layout, live);
}

/// Publish the native part of an edit after its local reconciliation.
pub(crate) fn commit_layout_document(
    state: &mut crate::state::State,
    mut layout: crate::layout::shared::SharedLayout,
    live: bool,
) {
    if !state.current().session_attached || !state.is_controller() {
        return;
    }
    let Some(client) = state.current().session_client.clone() else {
        return;
    };
    if !state.current().pending_spawns.is_empty()
        || state
            .current()
            .shared
            .as_ref()
            .is_some_and(|shared| shared.spawn_in_flight.is_some())
    {
        return;
    }
    layout.strip_linked_tiles(state);
    let canvas = (layout.canvas_cols, layout.canvas_rows);
    let Some(shared) = state.current_mut().shared.as_mut() else {
        return;
    };
    // A desktop window arranges its own workspaces at its own size, but the document's canvas and
    // pane geometry are the main view's: the server keeps those whatever a window sends. Compare
    // and send them as the document has them, or every revision from another writer would look
    // like a change here and two windows would commit in answer to each other without end.
    if shared.window.is_some()
        && let Some(document) = shared.last_committed_layout.as_ref()
    {
        layout.canvas_cols = document.canvas_cols;
        layout.canvas_rows = document.canvas_rows;
        layout.pane_geometry = document.pane_geometry;
    }
    if shared.last_committed_layout.as_ref() == Some(&layout) {
        return;
    }
    let base_rev = shared.assumed_rev;
    client.commit_layout(base_rev, layout.clone(), live);
    // Optimistically advance so a rapid burst of edits pipelines onto sequential base revisions;
    // the server's echo confirms `layout_rev`, and a reject resets `assumed_rev`.
    shared.assumed_rev = shared.assumed_rev.saturating_add(1);
    shared.last_committed_layout = Some(layout);
    shared.canonical_canvas = Some(canvas);
}
