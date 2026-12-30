use tui_lipan::prelude::*;

use crate::AppRoot;
use crate::ops::session::discovery::immediate_picker_rows;

/// Release the currently attached session before switching away from it. The single rule used
/// everywhere a transition leaves the current session: a solely attached controller tears down
/// its ephemeral server, while followers, viewers, shared ephemeral clients, and named-session
/// clients detach so they cannot destroy another client's session.
pub(crate) fn release_current_session(ctx: &mut Context<AppRoot>) {
    ctx.state.sidebar.invalidate_sessions();
    crate::ops::popup::kill_if_open(ctx);
    crate::scratchpad::hide_for_session_switch(ctx);
    crate::ops::session::flush_layout_commit(ctx);
    let Some(client) = ctx.state.current().session_client.clone() else {
        return;
    };
    let shutdown_ephemeral = may_shutdown_ephemeral(&ctx.state);
    crate::ops::exit::mark_session_detached(ctx, None);
    if shutdown_ephemeral {
        client.shutdown();
    } else {
        client.detach();
    }
}

/// Retain the current attached session in the background instead of tearing it down, so switching
/// back to it is instant and its screens stay live. The current attachment (client + screens) is
/// moved into `State::background` under its epoch, and a fresh empty attachment takes its place for
/// the session being switched to. Named and ephemeral sessions are both retained; parked sessions
/// are only torn down on quit (see [`crate::ops::exit`]).
pub(crate) fn park_current_session(ctx: &mut Context<AppRoot>) {
    park_current_session_with(ctx, ParkLease::Release);
}

/// What parking does with the layout-control lease the session on screen may hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ParkLease {
    /// Tell the server the session is in the background, which hands the lease on. Every switch.
    Release,
    /// Say nothing to the server, so the session keeps its lease while another one attaches. Only a
    /// relaunched client restoring its sessions does this, for the session that was on screen,
    /// which it returns to before it is done; see [`crate::ops::relaunch`].
    Keep,
}

pub(crate) fn park_current_session_with(ctx: &mut Context<AppRoot>, lease: ParkLease) {
    ctx.state.sidebar.invalidate_sessions();
    // The popup is bound to the current server and cannot cross the switch. The client-owned
    // scratchpad only hides while the attachment under it changes.
    crate::ops::popup::kill_if_open(ctx);
    crate::scratchpad::hide_for_session_switch(ctx);
    crate::ops::session::flush_layout_commit(ctx);
    let disposition = current_disposition(ctx);
    if lease == ParkLease::Release {
        mark_current_parked(ctx, true);
    }
    let old_epoch = ctx.state.runtime_epoch;
    ctx.state
        .park_current(old_epoch, crate::state::Attachment::new());
    discard_parked_if_disposable(ctx, old_epoch, disposition);
}

/// Tell the server the current session is going into (or coming out of) the background, so the
/// layout-control lease follows what the client is actually doing. A parked connection is not an
/// occupant: it must not hold the lease, or the next client to attach joins as a follower of a
/// session nobody is looking at.
pub(crate) fn mark_current_parked(ctx: &mut Context<AppRoot>, parked: bool) {
    if let Some(client) = ctx.state.current().session_client.as_ref() {
        client.set_parked(parked);
    }
    if parked && let Some(shared) = ctx.state.current_mut().shared.as_mut() {
        shared.left_in_control = shared.controller == Some(shared.client_id);
        // The server releases a held lease as part of this request. Drop cached authority now so a
        // resize timer racing the reply cannot send geometry that the server will reject. A
        // follower's controller is unchanged, and the server sends no controller change to say so.
        if shared.left_in_control {
            shared.controller = None;
        }
    }
}

/// Whether the session on screen is worth keeping once it leaves the foreground.
///
/// Read before parking, and only there: parking clears this client's cached controller authority,
/// which is one of the things [`crate::state::Attachment::disposition`] weighs.
pub(crate) fn current_disposition(ctx: &Context<AppRoot>) -> crate::state::SessionDisposition {
    ctx.state.current().disposition()
}

/// Tear down a just-parked attachment that is not worth keeping: an ephemeral this client created
/// on the user's behalf and that they never worked in. Without this, every launch that ends in a
/// switch leaves its startup ephemeral running in the background, where it clutters the picker and
/// later asks to be confirmed away on quit — a session the user never asked for and never used.
///
/// A session the user asked for, worked in, or shares with another client is always kept.
///
/// The verdict is taken by the caller rather than read here, because it cannot be read at this
/// point: parking releases the layout-control lease, and [`crate::state::Attachment::disposition`]
/// only calls a session ours to close while this client leads it. Asked after parking it answers
/// `Keep` for everything. See [`current_disposition`].
pub(crate) fn discard_parked_if_disposable(
    ctx: &mut Context<AppRoot>,
    epoch: crate::state::AttachmentId,
    disposition: crate::state::SessionDisposition,
) {
    if disposition != crate::state::SessionDisposition::Discard {
        return;
    }
    let Some(attachment) = ctx.state.background.remove(&epoch) else {
        return;
    };
    if let Some(name) = attachment.session_name.clone() {
        crate::events::emit(
            &ctx.state,
            crate::events::Event::new(
                crate::events::EventKind::SessionDetached,
                vec![("session", name)],
            ),
        );
    }
    if let Some(client) = attachment.session_client.as_ref() {
        client.shutdown();
    }
}

/// Go to the next or previous session this client has open.
pub(crate) fn switch_to_neighbour(ctx: &mut Context<AppRoot>, forward: bool) -> Update {
    match ctx.state.neighbour_session(forward) {
        Some(parked) => switch_to_parked(ctx, parked),
        None => {
            crate::pane::pty_events::notify_info(ctx, "No other session is open");
            Update::full()
        }
    }
}

/// Switch to a session already retained in the background: park the current one and bring the parked
/// attachment (id `parked`) to the foreground. Its client and screens are already live, so no
/// reconnect is needed - only the view is re-seeded.
pub(crate) fn switch_to_parked(
    ctx: &mut Context<AppRoot>,
    parked: crate::state::AttachmentId,
) -> Update {
    ctx.state.sidebar.invalidate_sessions();
    crate::ops::popup::kill_if_open(ctx);
    crate::scratchpad::hide_for_session_switch(ctx);
    crate::ops::session::flush_layout_commit(ctx);
    let disposition = current_disposition(ctx);
    let from_launcher = ctx.state.is_launcher();
    mark_current_parked(ctx, true);
    let old_epoch = ctx.state.runtime_epoch;
    let Some(restored_epoch) = ctx.state.unpark(parked, old_epoch) else {
        // The switch did not take: this session is still the one on screen, so undo the parking.
        mark_current_parked(ctx, false);
        if let Some(shared) = ctx.state.current_mut().shared.as_mut() {
            shared.left_in_control = false;
        }
        return Update::none();
    };
    if from_launcher {
        // No session was on screen, so there is none to keep or to go back to.
        ctx.state.background.remove(&old_epoch);
    }
    discard_parked_if_disposable(ctx, old_epoch, disposition);
    ctx.state.runtime_epoch = restored_epoch;
    ctx.state.session_view_revision += 1;
    // Coming back to a session uses it as much as attaching to it does. A disconnected one is
    // recorded once its reconnect lands.
    if ctx.state.current().session_attached
        && let Some(name) = ctx.state.named_session()
    {
        crate::session::record_last_session(ctx.state.current().remote_target.as_ref(), name);
    }
    // Back in the foreground: reclaim the lease, which the server grants outright when nobody took
    // it meanwhile — parking leaves it free. The cached controller is current: a parked attachment
    // still follows controller changes.
    mark_current_parked(ctx, false);
    crate::ops::session::control_lease::notify_control_lost_while_away(ctx);
    dismiss_session_pickers(ctx);
    ctx.state.commands_dirty = true;
    // Snap to the restored session's geometry rather than interpolating from the previous view.
    ctx.state.animation = crate::layout::anim::GeometryAnimation::None;
    // A transition still under way when this session was parked lost any timer that fired while it
    // was. One that had not fired yet stays valid alongside its replacement; every stage is a no-op
    // the second time. Taken before the missed layout is applied: panes it adds come with timers of
    // their own.
    let rearmed = crate::pane::lifecycle::rearm_pane_transitions(ctx.link(), &ctx.state);
    // The layout carries the open timers of panes added while parked; without them those panes
    // never finish opening, so they stay hidden and cannot take focus.
    let mut update = Update::full();
    if let Some((rev, layout)) = ctx.state.current_mut().pending_background_layout.take() {
        update = update.merge(crate::layout::shared::apply_shared_layout(
            ctx, &layout, rev,
        ));
        ctx.state.animation = crate::layout::anim::GeometryAnimation::None;
    }
    // A disconnected session closes them once its reconnect lands, under the new epoch.
    if ctx.state.current().session_attached {
        apply_pending_background_closes(ctx);
    }
    // The whole screen just became the other session and the workbar badge carries its name; a
    // toast saying so would be the third copy.
    let focused = ctx.state.current().focused_pane;
    if let Some(id) = focused {
        crate::ops::focus::request_pane_focus(ctx, id);
    }
    if !ctx.state.current().session_attached {
        if ctx.state.current().remote_session_lost {
            return update.merge(rearmed);
        }
        // One may be under way from the background. This one replaces it, because the user is here
        // now to answer a prompt.
        cancel_pending_reconnect(ctx);
        // The reconnect arms them again under the epoch it starts.
        return update.merge(reconnect_current_session(ctx));
    }
    update.merge(rearmed)
}

/// Go back to the session this client left most recently. The one on screen takes its place, so
/// doing it again returns.
pub(crate) fn switch_to_previous(ctx: &mut Context<AppRoot>) -> Update {
    match ctx.state.previous_session() {
        Some(parked) => switch_to_parked(ctx, parked),
        None => {
            crate::pane::pty_events::notify_info(ctx, "No previous session to go back to");
            Update::full()
        }
    }
}

/// How long a fresh attach may keep the previous session's picture before the Connecting scene
/// is shown. Long enough to cover a local attach, short enough that a slow one is admitted at
/// once.
pub(crate) const CONNECT_HOLD: std::time::Duration = std::time::Duration::from_millis(250);

/// Start the grace period for a fresh attach that has just begun. Runs after every message, so
/// every path that begins an attach is covered without each one having to remember it.
///
/// Only when something is on screen to hold (a first frame has nothing to keep) and when the
/// expiry can be scheduled: a hold that could not end would hide Connecting for good.
pub(crate) fn arm_connect_hold(ctx: &mut Context<AppRoot>) {
    let Some(pending) = ctx.state.current().pending_session_attach.as_ref() else {
        return;
    };
    if pending.request.is_reconnect() {
        return;
    }
    let epoch = pending.epoch;
    if ctx
        .state
        .connect_hold
        .is_some_and(|hold| hold.epoch == epoch)
    {
        return;
    }
    let active = ctx.state.session_reveal_seen.get().is_some()
        && ctx.state.command_link.as_ref().is_some_and(|link| {
            link.send_after(CONNECT_HOLD, crate::Msg::ConnectHoldElapsed(epoch));
            true
        });
    ctx.state.connect_hold = Some(crate::state::ConnectHold { epoch, active });
}

pub(crate) fn connect_hold_elapsed(ctx: &mut Context<AppRoot>, epoch: u64) -> Update {
    match ctx.state.connect_hold.as_mut() {
        Some(hold) if hold.epoch == epoch && hold.active => {
            hold.active = false;
            Update::full()
        }
        _ => Update::none(),
    }
}

/// Whether the view should still show the previous session instead of the Connecting scene.
pub(crate) fn holding_previous_view(state: &crate::state::State) -> bool {
    state.connect_hold.is_some_and(|hold| hold.active)
        && state
            .current()
            .pending_session_attach
            .as_ref()
            .is_some_and(|pending| {
                !pending.request.is_reconnect()
                    && state
                        .connect_hold
                        .is_some_and(|hold| hold.epoch == pending.epoch)
            })
}

pub(crate) fn apply_pending_background_closes(ctx: &mut Context<AppRoot>) {
    if !ctx.state.is_controller() {
        return;
    }
    let pending = std::mem::take(&mut ctx.state.current_mut().pending_background_closes);
    for crate::state::DeferredClose {
        pane_id,
        generation,
        ..
    } in pending
    {
        if ctx
            .state
            .current_mut()
            .find_pane_mut(pane_id)
            // A running pane is not the one whose exit or failed spawn was deferred.
            .is_some_and(|pane| pane.pty_generation == generation && !pane.terminal.is_running())
        {
            crate::pane::lifecycle::remove_pane_after_exit(ctx, pane_id, false);
            // The pane disappeared off screen. Run normal focus/viewport teardown above, then
            // prune before revealing this attachment rather than retaining an unseen exit effect.
            // Sending the lifecycle message also preserves the retired-screen expiry command.
            ctx.link().send(crate::Msg::PruneClosed(
                ctx.state.runtime_epoch,
                pane_id,
                generation,
            ));
        }
    }
}

/// Keys the reconnecting / offline overlay advertises while a remote session has no live
/// transport. During automatic reconnect, `Esc` cancels the in-flight attempt, leaves the
/// session offline, and opens Sessions. Once offline, `Enter` retries in place and `Esc` opens
/// Sessions. Returns `None` when this is not that state, so callers keep routing the key as usual.
pub(crate) fn handle_offline_session_key(
    ctx: &mut Context<AppRoot>,
    key: KeyEvent,
) -> Option<Update> {
    if ctx.state.has_modal_overlay() || !key.mods.is_empty() {
        return None;
    }
    ctx.state.current().session_name.as_ref()?;
    match ctx.state.current().connection {
        crate::state::ConnectionState::Unreachable
            if ctx.state.current().pending_session_attach.is_none() =>
        {
            match key.code {
                KeyCode::Enter => Some(if ctx.state.current().remote_session_lost {
                    recreate_lost_remote_session(ctx)
                } else {
                    reconnect_current_session(ctx)
                }),
                KeyCode::Esc => Some(crate::ops::session::open_session_picker(ctx)),
                _ => None,
            }
        }
        crate::state::ConnectionState::Reconnecting
            if ctx
                .state
                .current()
                .pending_session_attach
                .as_ref()
                .is_some_and(|pending| pending.request.is_reconnect()) =>
        {
            match key.code {
                KeyCode::Esc => Some(abandon_session_reconnect(ctx)),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Stop the worker and any ssh prompt of an in-flight remote reconnect. The caller replaces the
/// attachment or its epoch, which makes a late result stale.
pub(crate) fn cancel_pending_reconnect(ctx: &mut Context<AppRoot>) {
    if let Some(epoch) = pending_remote_reconnect(ctx.state.current()) {
        stop_remote_attach(ctx, epoch);
    }
}

fn pending_remote_reconnect(attachment: &crate::state::Attachment) -> Option<u64> {
    attachment
        .pending_session_attach
        .as_ref()
        .filter(|pending| pending.request.is_reconnect() && pending.request.remote.is_some())
        .map(|pending| pending.epoch)
}

fn stop_remote_attach(ctx: &mut Context<AppRoot>, epoch: u64) {
    crate::session::bootstrap::cancel_remote_attach(epoch);
    crate::update::cancel_attach_askpass(ctx, epoch);
}

/// Drop an in-flight reconnect so the overlay cannot trap the user. A new attachment epoch
/// makes the pending SSH/preamble result stale; remote sessions stay on screen as offline, local
/// ones leave the same way a failed reconnect does.
pub(crate) fn abandon_session_reconnect(ctx: &mut Context<AppRoot>) -> Update {
    let reconnecting = ctx.state.current().connection
        == crate::state::ConnectionState::Reconnecting
        && ctx
            .state
            .current()
            .pending_session_attach
            .as_ref()
            .is_some_and(|pending| pending.request.is_reconnect());
    if !reconnecting {
        return Update::none();
    }
    let was_remote = ctx.state.current().remote_target.is_some();
    cancel_pending_reconnect(ctx);
    let epoch = ctx.state.mint_attachment_id();
    ctx.state.runtime_epoch = epoch;
    ctx.state.current_mut().epoch = epoch;
    ctx.state.current_mut().pending_session_attach = None;
    ctx.state.commands_dirty = true;
    let rearmed = crate::pane::lifecycle::rearm_pane_transitions(ctx.link(), &ctx.state);
    if was_remote {
        let current = ctx.state.current_mut();
        current.connection = crate::state::ConnectionState::Unreachable;
        current.reconnect_stopped = true;
        if let Some(target) = ctx.state.current().remote_target.clone() {
            ctx.state.settle_lost_sessions(&target);
        }
        crate::ops::session::open_session_picker(ctx).merge(rearmed)
    } else {
        land_on_surviving_session(ctx).merge(rearmed)
    }
}

/// Make `pending` the attachment's attach attempt, pointed at the request's host. The caller
/// starts the attempt; [`start_attach`] does both for the current attachment.
pub(crate) fn install_pending_attach(
    attachment: &mut crate::state::Attachment,
    pending: crate::state::PendingSessionAttach,
) {
    attachment.connection = if pending.request.is_reconnect() {
        crate::state::ConnectionState::Reconnecting
    } else {
        crate::state::ConnectionState::Connecting
    };
    attachment.remote_host = pending.request.remote_label();
    attachment.remote_target = pending.request.remote.clone();
    attachment.pending_session_attach = Some(pending);
}

/// Install `pending` on the current attachment and start its attempt on a worker thread.
pub(crate) fn start_attach(
    ctx: &mut Context<AppRoot>,
    pending: crate::state::PendingSessionAttach,
) -> Update {
    let mut pending = pending;
    pending.request.window = ctx.state.desktop_window;
    let command = attach_command(ctx, &pending);
    install_pending_attach(ctx.state.current_mut(), pending);
    command
}

/// Carry out `pending` on a worker thread.
fn attach_command(ctx: &Context<AppRoot>, pending: &crate::state::PendingSessionAttach) -> Update {
    let epoch = pending.epoch;
    let request = pending.request.clone();
    let remote_config = ctx.state.config.remote.clone();
    Update::full_with_command(ctx.link().command(move |link| {
        std::thread::spawn(move || {
            crate::session::bootstrap::run_attach(epoch, request, &remote_config, link)
        });
    }))
}

/// Bring back the sessions on `target` whose connection dropped, now that the host answers. The
/// one on screen reconnects in place under its overlay. Those in the background stay there, and
/// only their rows change.
///
/// Nobody asked, so ssh never prompts: a host that needs an answer leaves its sessions offline
/// until the user reconnects them.
pub(crate) fn reconnect_dropped_sessions(
    ctx: &mut Context<AppRoot>,
    target: &crate::session::remote::RemoteTarget,
) -> Update {
    let mut update = Update::none();
    if ctx.state.current().remote_target.as_ref() == Some(target)
        && ctx.state.current_is_due_for_reconnect()
    {
        update = reconnect_after_transport_loss(ctx);
        ctx.state.current_mut().auto_reconnect_at = Some(std::time::Instant::now());
        ctx.state.sidebar.invalidate_sessions();
    }
    for id in ctx.state.parked_sessions_to_reconnect(target) {
        update = update.merge(reconnect_parked_session(ctx, id));
    }
    update
}

fn reconnect_parked_session(ctx: &mut Context<AppRoot>, id: crate::state::AttachmentId) -> Update {
    let window = ctx.state.desktop_window;
    let Some(epoch) = ctx.state.renumber_parked(id) else {
        return Update::none();
    };
    let Some(attachment) = ctx.state.background.get_mut(&epoch) else {
        return Update::none();
    };
    let Some(mut request) = reconnect_request(
        attachment,
        crate::state::AttachMode::Reconnect,
        crate::state::AttachPrompting::Forbidden,
    ) else {
        return Update::none();
    };
    request.window = window;
    attachment.auto_reconnect_at = Some(std::time::Instant::now());
    attachment.resize_flush_scheduled = false;
    let pending = crate::state::PendingSessionAttach::new(epoch, request);
    let command = attach_command(ctx, &pending);
    if let Some(attachment) = ctx.state.background.get_mut(&epoch) {
        install_pending_attach(attachment, pending);
    }
    ctx.state.sidebar.invalidate_sessions();
    command
}

/// The request that brings `attachment`'s session back with the access it had.
fn reconnect_request(
    attachment: &crate::state::Attachment,
    mode: crate::state::AttachMode,
    prompting: crate::state::AttachPrompting,
) -> Option<crate::state::AttachRequest> {
    let access = if attachment.reconnect_read_only {
        crate::state::AttachAccess::ReadOnly
    } else {
        crate::state::AttachAccess::WRITABLE
    };
    Some(
        crate::state::AttachRequest::new(attachment.session_name.clone()?, mode)
            .on_host(attachment.remote_target.clone())
            .with_access(access)
            .with_prompting(prompting),
    )
}

/// Take the attachment `id` out of the background for good, giving up a reconnect it has under way.
/// The caller decides what becomes of its server.
pub(crate) fn remove_parked(
    ctx: &mut Context<AppRoot>,
    id: crate::state::AttachmentId,
) -> Option<crate::state::Attachment> {
    let attachment = ctx.state.background.remove(&id)?;
    if let Some(epoch) = pending_remote_reconnect(&attachment) {
        stop_remote_attach(ctx, epoch);
    }
    Some(attachment)
}

/// Run `action` with the background attachment `id` in the place of the one on screen, then put
/// both back. For work written against the current attachment that must not show: what it does to
/// the gesture and the motion on screen is undone.
pub(crate) fn with_parked_in_front<R>(
    ctx: &mut Context<AppRoot>,
    id: crate::state::AttachmentId,
    action: impl FnOnce(&mut Context<AppRoot>) -> R,
) -> Option<R> {
    let parked = ctx.state.background.remove(&id)?;
    let shown = std::mem::replace(&mut ctx.state.attachment, parked);
    let shown_epoch = std::mem::replace(&mut ctx.state.runtime_epoch, id);
    let moving_pane = ctx.state.moving_pane.take();
    let resizing_pane = ctx.state.resizing_pane.take();
    let split_drag = ctx.state.split_drag.take();
    let animation = ctx.state.animation;
    let pane_event_animation = ctx.state.pane_event_animation;
    let pane_canvas_epoch = ctx.state.pane_canvas_epoch;

    let result = action(ctx);

    ctx.state.moving_pane = moving_pane;
    ctx.state.resizing_pane = resizing_pane;
    ctx.state.split_drag = split_drag;
    ctx.state.animation = animation;
    ctx.state.pane_event_animation = pane_event_animation;
    ctx.state.pane_canvas_epoch = pane_canvas_epoch;
    ctx.state.runtime_epoch = shown_epoch;
    let parked = std::mem::replace(&mut ctx.state.attachment, shown);
    ctx.state.background.insert(id, parked);
    Some(result)
}

/// Reconnect the current attachment without replacing its retained screens or window-manager state.
/// The new id invalidates frames from the dead transport while preserving the attachment identity.
///
/// For a reconnect the user asked for (Enter or Retry on the offline overlay, switching back to a
/// detached session), so ssh may raise its password or host-key dialog.
pub(crate) fn reconnect_current_session(ctx: &mut Context<AppRoot>) -> Update {
    begin_current_session_reconnect(
        ctx,
        crate::state::AttachMode::Reconnect,
        crate::state::AttachPrompting::Allowed,
    )
}

/// Reconnect after the transport dropped on its own, at once or when the host answers again. Nobody
/// is waiting on this attempt, so it must not open a dialog over the session: an attempt that would
/// need one fails and leaves the session offline, where Enter retries with prompts allowed.
pub(crate) fn reconnect_after_transport_loss(ctx: &mut Context<AppRoot>) -> Update {
    begin_current_session_reconnect(
        ctx,
        crate::state::AttachMode::Reconnect,
        crate::state::AttachPrompting::Forbidden,
    )
}

/// Explicitly adopt a replacement after the reconnect path proved the original remote server is
/// gone. This is the one path allowed to seed a new server from retained panes.
pub(crate) fn recreate_lost_remote_session(ctx: &mut Context<AppRoot>) -> Update {
    if !ctx.state.current().remote_session_lost || ctx.state.current().remote_target.is_none() {
        return Update::none();
    }
    begin_current_session_reconnect(
        ctx,
        crate::state::AttachMode::Recreate,
        crate::state::AttachPrompting::Allowed,
    )
}

fn begin_current_session_reconnect(
    ctx: &mut Context<AppRoot>,
    mode: crate::state::AttachMode,
    prompting: crate::state::AttachPrompting,
) -> Update {
    let Some(request) = reconnect_request(ctx.state.current(), mode, prompting) else {
        return Update::none();
    };
    // The launcher list and any pending lookup belong to the old connection.
    if ctx.state.launcher_picker.is_some() || ctx.state.launcher_editor.is_some() {
        ctx.state.launcher_picker = None;
        ctx.state.launcher_editor = None;
        ctx.state.worktree_picker = None;
        crate::ops::focus::request_current_pane_focus(ctx);
    }
    // The popup ran on the server as a pane of the client that just went, and went with it. Nothing
    // brings it back, so do not leave it on screen taking input.
    if ctx.state.popup_is_present() {
        crate::ops::popup::kill_if_open(ctx);
        crate::ops::focus::request_current_pane_focus(ctx);
    }
    let epoch = ctx.state.mint_attachment_id();
    ctx.state.runtime_epoch = epoch;
    ctx.state.current_mut().epoch = epoch;
    // A timer from the dead transport carries the previous epoch and will now be ignored. Disarm
    // it so a geometry change during reconnect can schedule a replacement; retained sizes remain
    // queued and are force-flushed when the new client is installed.
    let current = ctx.state.current_mut();
    current.resize_flush_scheduled = false;
    current.auto_reconnect_at = None;
    current.reconnect_stopped = false;
    ctx.state.commands_dirty = true;
    // The same holds for a pane's open or close transition: arm it again under the new epoch.
    let rearmed = crate::pane::lifecycle::rearm_pane_transitions(ctx.link(), &ctx.state);
    start_attach(ctx, crate::state::PendingSessionAttach::new(epoch, request)).merge(rearmed)
}

pub(crate) fn may_shutdown_ephemeral(state: &crate::state::State) -> bool {
    may_shutdown_attachment(state.current())
}

/// Whether this client alone owns the attachment's disposable server, which is what makes closing
/// it this client's call at all. Whether it *should* be closed is
/// [`crate::state::Attachment::disposition`] — prefer that wherever the question is "what happens
/// to this session now", so the switch and exit paths keep answering it the same way.
pub(crate) fn may_shutdown_attachment(attachment: &crate::state::Attachment) -> bool {
    attachment.solely_owns_temporary_server()
}

/// Let go of every retained background attachment when leaving the client, applying the same
/// per-session rule the current session gets (see [`crate::ops::exit::shutdown_on_exit`]): close
/// what nobody could come back to, detach everything else and leave its server running.
pub(crate) fn release_background_for_exit(ctx: &mut Context<AppRoot>, close_temporary: bool) {
    for (_epoch, attachment) in std::mem::take(&mut ctx.state.background) {
        let Some(client) = attachment.session_client.as_ref() else {
            continue;
        };
        if crate::ops::exit::shutdown_on_exit(&attachment, close_temporary) {
            client.shutdown();
        } else {
            client.detach_and_wait();
        }
    }
}

/// Drop the session and profile pickers that led into a session switch or attach.
pub(crate) fn dismiss_session_pickers(ctx: &mut Context<AppRoot>) {
    ctx.state.show_session_picker = false;
    ctx.state.session_picker = None;
    ctx.state.worktree_picker = None;
    ctx.state.launcher_picker = None;
    ctx.state.launcher_editor = None;
    ctx.state.agent_picker = None;
    crate::ops::linked::dismiss(ctx);
    ctx.state.pane_preview = None;
    ctx.state.agent_conversations = None;
    ctx.state.sharing = None;
    ctx.state.saved_picker = None;
    ctx.state.phone_pairing = None;
    ctx.state.show_profile_picker = false;
    ctx.state.profile_picker = None;
}

/// Shared cleanup when a new current session is installed: close the outgoing session's popup,
/// hide the client-owned scratchpad, close the selection overlays that led here, and mark the
/// Sessions tab stale so the post-update chokepoint re-sweeps for the new current.
pub(crate) fn prepare_session_install(ctx: &mut Context<AppRoot>) {
    crate::ops::popup::kill_if_open(ctx);
    crate::scratchpad::hide_for_session_switch(ctx);
    dismiss_session_pickers(ctx);
    ctx.state.sidebar.invalidate_sessions();
}

/// Shared tail after a new current attachment is in place: snap geometry, resync commands and the
/// terminal palette.
pub(crate) fn finish_session_install(ctx: &mut Context<AppRoot>) {
    // Snap to the new session's geometry rather than interpolating from the previous layout.
    ctx.state.animation = crate::layout::anim::GeometryAnimation::None;
    // The launcher reuses `runtime_epoch` when it starts an ephemeral session. Without this the
    // workspace-slide keys treat that as a switch away from workspace 0 (the launcher panel).
    ctx.state.workspace_slide = None;
    ctx.state.workspace_shown.set(None);
    // Resetting slide history bypasses the screen-switch check in `sync_workspace_slide`. The
    // incoming session's cursor must still arrive without a trail from the outgoing pane or picker.
    ctx.skip_cursor_trail();
    ctx.state.commands_dirty = true;
    crate::ops::theme::apply_terminal_palette_to_state(&mut ctx.state);
    let animations = ctx.state.config.animations;
    for workspace in &mut ctx.state.current_mut().workspaces {
        for pane in workspace.panes.iter_mut() {
            if pane.opening && pane.opening_animation.is_none() {
                pane.begin_open_animation(animations);
            }
        }
    }
}

/// Install `attachment` as the current session, dropping the outgoing one. Used only where the
/// outgoing session has *already* been torn down by the caller (kill / disconnect → sessionless, or
/// restart → replacement attach), so there is nothing to retain.
///
/// Only the *current attachment* changes: everything else on [`State`] is client-global (theme,
/// sidebar, background attachments, workbar scheduling, control socket, event hub) and is left
/// exactly as it was, so this no longer rebuilds — and silently loses — that state.
pub(crate) fn install_fresh_attachment(
    ctx: &mut Context<AppRoot>,
    attachment: crate::state::Attachment,
) {
    prepare_session_install(ctx);
    ctx.state.attachment = attachment;
    finish_session_install(ctx);
}

/// Park the current session and install `attachment` in its place. The outgoing session is kept
/// exactly the way a switch keeps it — **parked**, live in the background so returning to it is
/// instant — when it is attached; it is released only when there is nothing live to keep (a session
/// that was never attached: mid-connect, failed). This is what makes creating a session consistent
/// with switching to one and with creating on a remote host.
///
/// Returns `(parked_epoch, left)` for the pending attach: `parked_epoch` is the parked session's id,
/// so a failed attach restores it instead of stranding the user on a broken empty session; `left`
/// names a *released* session for the confirmation toast (`None` when parked, since parking is not a
/// detach). `new_epoch` becomes the runtime epoch.
pub(crate) fn park_current_and_install(
    ctx: &mut Context<AppRoot>,
    attachment: crate::state::Attachment,
    new_epoch: crate::state::AttachmentId,
) -> (
    Option<crate::state::AttachmentId>,
    Option<crate::state::LeftSession>,
) {
    prepare_session_install(ctx);
    crate::ops::session::flush_layout_commit(ctx);
    let outcome = if ctx.state.current().session_attached {
        let disposition = current_disposition(ctx);
        mark_current_parked(ctx, true);
        let old_epoch = ctx.state.runtime_epoch;
        ctx.state.park_current(old_epoch, attachment);
        discard_parked_if_disposable(ctx, old_epoch, disposition);
        // A discarded session is gone, so there is nothing for a failed attach to fall back to.
        (
            ctx.state
                .background
                .contains_key(&old_epoch)
                .then_some(old_epoch),
            None,
        )
    } else {
        let left = ctx
            .state
            .current()
            .session_name
            .clone()
            .map(|name| crate::state::LeftSession {
                name,
                was_ephemeral_shutdown: may_shutdown_ephemeral(&ctx.state),
            });
        release_current_session(ctx);
        ctx.state.attachment = attachment;
        (None, left)
    };
    ctx.state.runtime_epoch = new_epoch;
    finish_session_install(ctx);
    outcome
}

/// Kill the current session's server (its PTYs die with it) but keep the UI alive. Does not quit
/// and does not auto-attach elsewhere: the client lands on the session picker when another choice
/// remains, otherwise the sessionless launcher.
pub(crate) fn kill_current_session(ctx: &mut Context<AppRoot>) -> Update {
    if ctx.state.current().is_guest_session() {
        crate::pane::pty_events::notify_error(
            ctx,
            "Kill failed",
            "Only the session owner can kill this session",
        );
        return Update::full();
    }
    let killed_identity = ctx
        .state
        .current()
        .session_name
        .clone()
        .zip(ctx.state.current().remote_target.clone());
    let picker_was_open = ctx.state.show_session_picker;
    crate::ops::session::flush_layout_commit(ctx);
    crate::ops::exit::mark_session_detached(ctx, None);
    if let Some(client) = ctx.state.current().session_client.clone() {
        client.shutdown();
    }
    enter_sessionless(ctx);
    if let Some((session_name, target)) = killed_identity {
        crate::ops::session::lifecycle::remove_killed_remote_session(ctx, &session_name, &target);
    }
    if picker_was_open {
        return crate::ops::session::lifecycle::refresh_session_picker(ctx);
    }
    offer_session_picker_or_launcher(ctx)
}

/// Restart and upgrade retire the current attachment. Give the next attach a clean slate so
/// it cannot park the old client after its final write or restore it if the new attach fails.
fn leave_for_replacement(
    ctx: &mut Context<AppRoot>,
) -> Option<crate::session::client::SessionClient> {
    crate::ops::session::flush_layout_commit(ctx);
    crate::ops::exit::mark_session_detached(ctx, None);
    let client = ctx.state.current().session_client.clone();
    install_fresh_attachment(ctx, crate::state::Attachment::new());
    client
}

/// A named session comes back under its name, with its deployments. A temporary session is replaced
/// under a new name, so it really does end.
fn end_server_for_restart(client: &crate::session::client::SessionClient, ephemeral: bool) {
    if ephemeral {
        client.shutdown();
    } else {
        client.shutdown_for_restart();
    }
}

/// Shut the current session's server down and immediately recreate it, keeping the client attached
/// to the replacement. Distinct from kill (which leaves the client sessionless).
pub(crate) fn restart_current_session(ctx: &mut Context<AppRoot>) -> Update {
    if ctx.state.current().is_guest_session() {
        crate::pane::pty_events::notify_error(
            ctx,
            "Restart failed",
            "Only the session owner can restart this session",
        );
        return Update::full();
    }
    let Some(name) = ctx.state.current().session_name.clone() else {
        crate::pane::pty_events::notify_info(ctx, "Not attached to a session");
        return Update::full();
    };
    let remote_host = ctx.state.current().remote_host.clone();
    let remote_target = ctx.state.current().remote_target.clone();
    let ephemeral = ctx.state.is_ephemeral_session();
    if let Some(client) = leave_for_replacement(ctx) {
        end_server_for_restart(&client, ephemeral);
    }
    if let Some(target) = remote_target.as_ref() {
        crate::ops::session::lifecycle::remove_cached_remote_session(ctx, &name, target);
    }
    if ephemeral && remote_target.is_none() {
        return swap_to_fresh_ephemeral(ctx);
    }
    if ephemeral {
        let restart_name = crate::session::naming::remote_ephemeral_session_name();
        return attach_ephemeral_by_name(ctx, restart_name, remote_host, remote_target);
    }
    attach_session_by_name(ctx, name, remote_host, remote_target, true)
}

/// Stop an older attached session so it saves its snapshot, then recreate it on this binary and
/// re-attach to the restored session.
pub(crate) fn upgrade_current_session(ctx: &mut Context<AppRoot>) -> Update {
    if !crate::commands::can_upgrade_attached_session(&ctx.state) {
        return Update::full();
    }
    if ctx.state.current().is_guest_session() {
        crate::pane::pty_events::notify_error(
            ctx,
            "Upgrade failed",
            "Only the session owner can upgrade this session",
        );
        return Update::full();
    }
    let Some(name) = ctx.state.current().session_name.clone() else {
        crate::pane::pty_events::notify_info(ctx, "Not attached to a session");
        return Update::full();
    };
    let remote_host = ctx.state.current().remote_host.clone();
    let remote_target = ctx.state.current().remote_target.clone();
    if let Some(client) = leave_for_replacement(ctx) {
        client.detach();
    }
    let failure = if let Some(target) = remote_target.as_ref() {
        let config = ctx.state.config.remote.clone();
        match crate::session::remote::upgrade_remote_session(target, &name, &config) {
            Ok(_) => {
                crate::ops::session::lifecycle::remove_cached_remote_session(ctx, &name, target);
                None
            }
            Err(err) => Some(err),
        }
    } else {
        crate::session::server::stop_named_session_for_upgrade(&name)
            .err()
            .map(|err| err.to_string())
    };
    if let Some(err) = failure {
        // The session may well still be running - a refused upgrade, a dropped ssh connection -
        // so go back to it rather than leave this client detached. Never start it afresh here.
        crate::pane::pty_events::notify_error(ctx, "Upgrade failed", err);
        return attach_session_by_name(ctx, name, remote_host, remote_target, false);
    }
    attach_session_by_name(ctx, name, remote_host, remote_target, true)
}

/// Land after the active session is taken away rather than left — killed, disconnected, or
/// evicted. Never auto-attaches: open the session picker when another meaningful choice exists,
/// otherwise the sessionless launcher. The caller has already torn the outgoing session down.
pub(crate) fn land_on_surviving_session(ctx: &mut Context<AppRoot>) -> Update {
    let picker_was_open = ctx.state.show_session_picker;
    enter_sessionless(ctx);
    if picker_was_open {
        return crate::ops::session::lifecycle::refresh_session_picker(ctx);
    }
    offer_session_picker_or_launcher(ctx)
}

/// Drop into the sessionless launcher. Raises the session picker only when another local, remote,
/// running, parked, or restorable session remains to choose from.
pub(crate) fn enter_launcher(ctx: &mut Context<AppRoot>) -> Update {
    enter_sessionless(ctx);
    offer_session_picker_or_launcher(ctx)
}

pub(crate) fn enter_sessionless(ctx: &mut Context<AppRoot>) {
    crate::ops::popup::kill_if_open(ctx);
    crate::scratchpad::hide_for_session_switch(ctx);
    ctx.state.show_profile_picker = false;
    ctx.state.profile_picker = None;
    clear_pending_session_action(ctx, None);
    // Leave the session picker alone: kill-from-picker refreshes it in place, and
    // `offer_session_picker_or_launcher` opens or closes it deliberately.
    ctx.state.sidebar.invalidate_sessions();
    ctx.state.attachment = crate::state::Attachment::new();
    ctx.state.runtime_epoch = ctx.state.mint_attachment_id();
    ctx.state.current_mut().epoch = ctx.state.runtime_epoch;
    ctx.state.session_view_revision += 1;
    finish_session_install(ctx);
}

pub(crate) fn has_meaningful_session_choices(ctx: &mut Context<AppRoot>) -> bool {
    !immediate_picker_rows(ctx).is_empty() || crate::session::bootstrap::has_session_candidates()
}

pub(crate) fn offer_session_picker_or_launcher(ctx: &mut Context<AppRoot>) -> Update {
    if has_meaningful_session_choices(ctx) {
        crate::ops::session::lifecycle::open_session_picker(ctx)
    } else {
        ctx.state.show_session_picker = false;
        ctx.state.session_picker = None;
        ctx.state.commands_dirty = true;
        Update::full()
    }
}

/// Install a brand-new ephemeral session as current and spawn its attach, after the outgoing
/// session has already been shut down or detached by the caller.
pub(crate) fn swap_to_fresh_ephemeral(ctx: &mut Context<AppRoot>) -> Update {
    let epoch = ctx.state.mint_attachment_id();
    let name = crate::session::naming::fresh_ephemeral_session_name(epoch);
    // A fresh ephemeral is a session with no recipe named for it, so it seeds from
    // `[profile] default` exactly as the launch that started rozi did.
    let (attachment, intent) = crate::profiles::default_session_seed(&ctx.state.config);
    install_fresh_attachment(ctx, attachment);
    let request = crate::state::AttachRequest::new(name, crate::state::AttachMode::JoinOrStart)
        .with_intent(intent);
    start_attach(ctx, crate::state::PendingSessionAttach::new(epoch, request))
}

fn parse_attach_remote(
    ctx: &mut Context<AppRoot>,
    discovered_target: Option<crate::session::remote::RemoteTarget>,
    remote_host: Option<&str>,
) -> std::result::Result<Option<crate::session::remote::RemoteTarget>, Update> {
    match (discovered_target, remote_host) {
        (Some(target), _) => Ok(Some(target)),
        (None, Some(host)) => match crate::session::remote::parse_remote_target(host) {
            Ok(target) => Ok(Some(target)),
            Err(err) => {
                crate::pane::pty_events::notify_error(
                    ctx,
                    "Invalid remote host",
                    format!("`{host}`: {err}"),
                );
                Err(Update::full())
            }
        },
        (None, None) => Ok(None),
    }
}

pub(crate) fn begin_named_attach(
    ctx: &mut Context<AppRoot>,
    request: crate::state::AttachRequest,
    seed: Option<crate::state::Attachment>,
) -> Update {
    begin_named_attach_parking(ctx, request, seed, ParkLease::Release)
}

/// [`begin_named_attach`], parking the session on screen with `lease`.
pub(crate) fn begin_named_attach_parking(
    ctx: &mut Context<AppRoot>,
    request: crate::state::AttachRequest,
    seed: Option<crate::state::Attachment>,
    lease: ParkLease,
) -> Update {
    ctx.state.remote.startup_resume = None;
    // A detached desktop window leaves its session rather than keeping it in the background: the
    // session's workspaces go back to its main window and this window becomes the new session's.
    let separate = crate::ops::window::leave_window_workspaces(ctx);
    // Attach-elsewhere. Retain both live and offline sessions in the background so their screens
    // stay scoped to their own identity. Reusing an offline attachment here would seed its panes
    // into the new target's empty server. Only a session still mid-connect is released.
    let epoch = ctx.state.mint_attachment_id();
    let mut parked_epoch = None;
    let retain_current = !separate
        && (ctx.state.current().session_attached
            || (ctx.state.current().session_name.is_some()
                && ctx.state.current().pending_session_attach.is_none()));
    let left =
        if retain_current {
            parked_epoch = Some(ctx.state.runtime_epoch);
            park_current_session_with(ctx, lease);
            None
        } else {
            let left = ctx.state.current().session_name.clone().map(|left_name| {
                crate::state::LeftSession {
                    name: left_name,
                    was_ephemeral_shutdown: may_shutdown_ephemeral(&ctx.state),
                }
            });
            release_current_session(ctx);
            left
        };
    // An empty server is seeded from the panes the client holds, so a session this attach creates
    // gets its panes here. Without a seed the server is joined as it is.
    if let Some(attachment) = seed.or_else(|| separate.then(crate::state::Attachment::new)) {
        ctx.state.attachment = attachment;
        finish_session_install(ctx);
    }
    ctx.state.runtime_epoch = epoch;
    dismiss_session_pickers(ctx);
    ctx.state.commands_dirty = true;
    start_attach(
        ctx,
        crate::state::PendingSessionAttach::new(epoch, request).leaving(left, parked_epoch),
    )
}

/// Resume a remembered live session after its launch monitor answered.
///
/// A first attach for this client, so a `Join`: it seeds its layout as a new view, and a session
/// that vanished after the snapshot fails back to Sessions rather than reading as a session lost.
/// `Forbidden` is what keeps it from prompting or installing, since nobody asked for this attempt.
pub(crate) fn resume_remote_session(
    ctx: &mut Context<AppRoot>,
    target: crate::session::remote::RemoteTarget,
    name: String,
) -> Update {
    let request = crate::state::AttachRequest::new(name, crate::state::AttachMode::Join)
        .on_host(Some(target))
        .with_prompting(crate::state::AttachPrompting::Forbidden);
    begin_named_attach(ctx, request, None)
}

pub(crate) fn attach_session_by_name(
    ctx: &mut Context<AppRoot>,
    name: String,
    remote_host: Option<String>,
    discovered_target: Option<crate::session::remote::RemoteTarget>,
    autostart: bool,
) -> Update {
    attach_session_by_name_in(
        ctx,
        name,
        remote_host,
        discovered_target,
        autostart,
        SessionDestination::Here,
    )
}

/// Where a session the user opens is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SessionDestination {
    /// In this window, in place of the session it shows.
    Here,
    /// In a new desktop window, leaving this one as it is.
    NewWindow,
}

/// [`attach_session_by_name`] shown at `destination`.
pub(crate) fn attach_session_by_name_in(
    ctx: &mut Context<AppRoot>,
    name: String,
    remote_host: Option<String>,
    discovered_target: Option<crate::session::remote::RemoteTarget>,
    autostart: bool,
    destination: SessionDestination,
) -> Update {
    if destination == SessionDestination::NewWindow {
        let remote_target =
            match parse_attach_remote(ctx, discovered_target, remote_host.as_deref()) {
                Ok(target) => target,
                Err(update) => return update,
            };
        let mode = if autostart {
            crate::state::AttachMode::JoinOrStart
        } else {
            crate::state::AttachMode::Join
        };
        let request = crate::state::AttachRequest::new(name, mode).on_host(remote_target);
        dismiss_session_pickers(ctx);
        return crate::ops::window::open_session_in_new_window(ctx, request);
    }
    attach_or_create_by_name(ctx, name, remote_host, discovered_target, autostart, false)
}

/// Attach this client's ephemeral session `name`, starting it when it is not running. A session
/// started here opens from `[profile] default`, the same seed a fresh named session gets; one this
/// client already holds is switched to as it is.
pub(crate) fn attach_ephemeral_by_name(
    ctx: &mut Context<AppRoot>,
    name: String,
    remote_host: Option<String>,
    discovered_target: Option<crate::session::remote::RemoteTarget>,
) -> Update {
    attach_or_create_by_name(ctx, name, remote_host, discovered_target, true, true)
}

fn attach_or_create_by_name(
    ctx: &mut Context<AppRoot>,
    name: String,
    remote_host: Option<String>,
    discovered_target: Option<crate::session::remote::RemoteTarget>,
    autostart: bool,
    seed_default: bool,
) -> Update {
    let Some(address) = crate::session::naming::SessionAddress::parse(&name) else {
        crate::pane::pty_events::notify_error(
            ctx,
            "Invalid session name",
            "Use letters, numbers, _ or -",
        );
        return Update::full();
    };
    if address.is_shared() && (autostart || seed_default) {
        crate::pane::pty_events::notify_error(
            ctx,
            "Attach failed",
            format!("Cannot start another user's session `{name}`"),
        );
        return Update::full();
    }
    let remote_target = match parse_attach_remote(ctx, discovered_target, remote_host.as_deref()) {
        Ok(target) => target,
        Err(update) => return update,
    };
    if ctx.state.is_attached_to(&name, remote_target.as_ref()) {
        return Update::none();
    }
    // An attach already running for *this same* target is the double-click case: stay silent and
    // let it finish. Aiming somewhere else is the user changing their mind, and must go through —
    // refusing it would make a pending attach a trap, with no way off a session that never finishes
    // connecting. The mid-connect attachment is released rather than parked by the install below
    // (it has no live client to keep), and the abandoned attach thread's reply is discarded by the
    // epoch check in `attach_failed`/`connected`.
    if let Some(pending) = ctx.state.current().pending_session_attach.as_ref()
        && pending.request.name == name
        && ctx.state.current().remote_target == remote_target
    {
        return Update::none();
    }
    // Fast path: the target session is already retained in the background - switch to it instantly
    // (its client and screens are live) instead of reconnecting.
    if let Some(parked) = ctx
        .state
        .parked_attachment_id(&name, remote_target.as_ref())
    {
        return switch_to_parked(ctx, parked);
    }
    let mode = if autostart {
        crate::state::AttachMode::JoinOrStart
    } else {
        crate::state::AttachMode::Join
    };
    let mut request = crate::state::AttachRequest::new(name, mode).on_host(remote_target);
    let seed = seed_default.then(|| {
        let (attachment, intent) = crate::profiles::default_session_seed(&ctx.state.config);
        request.intent = intent;
        attachment
    });
    begin_named_attach(ctx, request, seed)
}

/// The launcher's one offer: start this client's ephemeral session now, in the launcher's own
/// scope. Reached by `Enter` on the launcher panel, so a launcher scoped to `workbox` starts the
/// shell *there* — that scope is the whole content of the `REMOTE · workbox` badge above it.
///
/// It also drops any deferred PTY action: asking for a plain shell replaces whatever spawn was
/// queued against a session that never arrived.
pub(crate) fn start_launcher_shell(ctx: &mut Context<AppRoot>) -> Update {
    clear_pending_session_action(ctx, None);
    let scope = ctx.state.active_launcher_scope().cloned();
    attach_startup_ephemeral(ctx, scope)
}

/// [`start_launcher_shell`] on `scope`, for the Sessions picker's `Ctrl+T` on its active tab.
pub(crate) fn start_launcher_shell_in(
    ctx: &mut Context<AppRoot>,
    scope: Option<crate::session::remote::RemoteTarget>,
) -> Update {
    clear_pending_session_action(ctx, None);
    attach_startup_ephemeral(ctx, scope)
}

/// This client's own scratch session on `scope`, when it already has one: the ephemeral it holds in
/// the foreground or parked in the background, on that exact host (or locally for `None`).
///
/// The name is read back off the attachment rather than recomputed from the pid, because a
/// restarted ephemeral is salted (`eph-<id>-<salt>`) and would not be found by name. Other
/// clients' ephemerals are deliberately not counted — they are somebody else's scratch session, and
/// the picker already lists them as rows.
///
/// Scoped because this client may hold one scratch session per workplace: the local one it launched
/// with and one on each host it has opened a shell on. Answering with whichever came first would
/// make the global picker's `Ctrl+T` land on a remote shell.
pub(crate) fn held_ephemeral_session_in<'a>(
    state: &'a crate::state::State,
    scope: Option<&crate::session::remote::RemoteTarget>,
) -> Option<&'a crate::state::Attachment> {
    std::iter::once(state.current())
        .chain(state.background.values())
        .find(|attachment| {
            attachment.remote_target.as_ref() == scope
                && attachment
                    .session_name
                    .as_deref()
                    .is_some_and(crate::session::naming::is_ephemeral_session_name)
        })
}

/// Attach this process's ephemeral session, seeded with the panes the launch had prepared (its
/// initial shell, or a restored profile/autosave layout). Used when the user explicitly starts a
/// shell from the launcher, so the layout the launch intended is still what they get.
///
/// A launcher reached by killing a session has no seed; it falls back to a single default pane.
/// When a [`PendingSessionAction`] is waiting, the seed is empty so the deferred action creates the
/// only pane after attach — avoiding a blank local pane and a leftover shell.
///
/// `scope` is the host the shell starts on, `None` for this machine. It is passed in rather than
/// read off the current attachment because the two callers disagree on purpose: the launcher starts
/// its shell where the launcher is scoped, and the global Sessions picker starts one locally
/// whatever host happens to be behind the overlay.
pub(crate) fn attach_startup_ephemeral(
    ctx: &mut Context<AppRoot>,
    scope: Option<crate::session::remote::RemoteTarget>,
) -> Update {
    ctx.state.show_session_picker = false;
    ctx.state.session_picker = None;
    ctx.state.commands_dirty = true;
    // Set when this session had to be seeded here rather than from the parked launcher seed, which
    // already carries the launch's own `deferred_profile_seed`.
    let mut seeded_intent = None;
    if ctx.state.needs_session_for_pty() {
        let mut seed_from_default = |ctx: &mut Context<AppRoot>| {
            let (attachment, intent) = crate::profiles::default_session_seed(&ctx.state.config);
            seeded_intent = Some(intent);
            attachment
        };
        let seed = if ctx.state.pending_session_action.is_some() {
            let mut empty = crate::state::Attachment::new();
            empty.auto_created = true;
            empty
        } else if ctx.state.is_launcher() {
            // The shell is a new view, not the launcher gaining panes: a new id replaces the
            // launcher's layer, which is retained beneath the shell for the switch animation.
            ctx.state.runtime_epoch = ctx.state.mint_attachment_id();
            // A launcher reached by killing a session has no parked seed, so it opens the same way
            // a fresh ephemeral does: from `[profile] default` when one is configured.
            match ctx.state.launcher_seed.take() {
                Some(seed) => seed,
                None => seed_from_default(ctx),
            }
        } else {
            // Stuck no-client panes (e.g. a pre-fix blank spawn): replace with a working shell.
            seed_from_default(ctx)
        };
        let epoch = ctx.state.runtime_epoch;
        ctx.state.attachment = seed;
        ctx.state.current_mut().epoch = epoch;
        ctx.state.current_mut().auto_created = true;
        finish_session_install(ctx);
    }
    let epoch = ctx.state.runtime_epoch;
    // A remote scratch session lives on the far host, among the sessions of every machine that
    // connects there; the host-qualified name says which one it came from.
    let name = if scope.is_some() {
        crate::session::naming::remote_ephemeral_session_name()
    } else {
        crate::session::naming::ephemeral_session_name()
    };
    let intent = match ctx.state.current_mut().deferred_profile_seed.take() {
        Some((profile, path)) => crate::state::AttachIntent::ProfileSeed { profile, path },
        None => seeded_intent.unwrap_or(crate::state::AttachIntent::Plain),
    };
    // The scope is authoritative in both directions: it installs the host a scoped launcher starts
    // on, and clears any target left over from a failed `--remote` attach so a local shell resolves
    // its shell/cwd locally and the sidebar stops probing a dead host.
    let request = crate::state::AttachRequest::new(name, crate::state::AttachMode::JoinOrStart)
        .on_host(scope)
        .with_intent(intent);
    start_attach(ctx, crate::state::PendingSessionAttach::new(epoch, request))
}

/// True when a PTY spawn would hang with no client and no attach in flight.
pub(crate) fn needs_session_for_pty(state: &crate::state::State) -> bool {
    state.needs_session_for_pty()
}

/// If no session can run a PTY yet, stash `action` and start an ephemeral attach. Returns
/// `Some(update)` when the caller must stop — the action runs from [`run_pending_session_action`]
/// after `SessionAttached`. Returns `None` when the caller should proceed immediately.
pub(crate) fn ensure_session_for_pty(
    ctx: &mut Context<AppRoot>,
    action: crate::state::PendingSessionAction,
) -> Option<Update> {
    if !needs_session_for_pty(&ctx.state) {
        return None;
    }
    ctx.state.pending_session_action = Some(action);
    // A deferred PTY runs wherever the launcher is pointed: a scratchpad opened from a launcher
    // scoped to `workbox` belongs on `workbox`, not silently on this machine.
    let scope = ctx.state.active_launcher_scope().cloned();
    Some(attach_startup_ephemeral(ctx, scope))
}

/// Drop a deferred PTY action (and any held control reply) without running it — attach failed, or
/// the user started a plain shell instead.
pub(crate) fn clear_pending_session_action(ctx: &mut Context<AppRoot>, error: Option<&str>) {
    ctx.state.pending_session_action = None;
    if let Some(reply) = ctx.state.pending_control_reply.take() {
        let _ = reply.send(match error {
            Some(message) => crate::control::ControlResponse::error(message),
            None => crate::control::ControlResponse::error("session attach cancelled"),
        });
    }
}

/// Replay a deferred PTY action now that a session client is installed.
pub(crate) fn run_pending_session_action(ctx: &mut Context<AppRoot>) -> Update {
    let Some(action) = ctx.state.pending_session_action.take() else {
        return Update::none();
    };
    match action {
        crate::state::PendingSessionAction::OpenConfigFile => {
            crate::ops::config::open_config_file(ctx)
        }
        crate::state::PendingSessionAction::OpenFile(path) => {
            crate::ops::config::open_file_in_editor(
                ctx,
                path.clone(),
                crate::state::PendingSessionAction::OpenFile(path),
            )
        }
        crate::state::PendingSessionAction::UserCommand { action, env } => {
            crate::ops::user_command::execute_with_env(ctx, &action, env)
        }
        crate::state::PendingSessionAction::NewPane {
            source,
            launch,
            cwd,
            title,
            keep_open,
            focus,
            workspace,
            size,
        } => {
            let (id, update) = crate::ops::control::new_pane_after_session(
                ctx, source, launch, cwd, title, keep_open, focus, workspace, size,
            );
            if let Some(reply) = ctx.state.pending_control_reply.take() {
                crate::ops::control::hold_spawn_reply(ctx, id, reply);
            }
            update
        }
        crate::state::PendingSessionAction::Popup {
            command,
            cwd,
            width,
            height,
            title,
            keep_open,
        } => {
            let result = crate::ops::popup::open(
                ctx,
                command,
                cwd,
                width,
                height,
                title,
                keep_open,
                Vec::new(),
            );
            match result {
                Ok(update) => {
                    if let Some(reply) = ctx.state.pending_control_reply.take() {
                        let _ = reply.send(crate::control::ControlResponse::empty());
                    }
                    update
                }
                Err(error) => {
                    if let Some(reply) = ctx.state.pending_control_reply.take() {
                        let _ = reply.send(crate::control::ControlResponse::error(error.clone()));
                    }
                    crate::pane::pty_events::notify_error(ctx, "Popup failed", error);
                    Update::full()
                }
            }
        }
    }
}

/// Disconnect this client from a remote host: close every attachment to it — current and retained —
/// leaving the remote servers running for reattach. If the current session lives on that host, the
/// UI lands on the session picker when other choices remain, otherwise the sessionless launcher.
///
/// Host-wide, and deliberately not destructive to anything the user could come back to. A named
/// remote session keeps running whichever client started it; only `Ctrl+K` kills a session. The one
/// thing torn down is a scratch session this client created on the user's behalf and that they
/// never worked in — nothing can reattach to it by name, so leaving it behind on a host we are
/// walking away from would only litter the far machine.
///
/// The shared SSH master remains available to other clients. Only this client's metadata channel
/// and session attachments close.
///
/// The returned [`Update`] carries any picker-watch command that follows. Callers must return it;
/// dropping it strands the client without a way to rediscover sessions.
pub(crate) fn disconnect_host(
    ctx: &mut Context<AppRoot>,
    target: &crate::session::remote::RemoteTarget,
) -> Update {
    super::remotes::cancel_host_connection(ctx, target);
    super::remotes::forget_reconnect_host(ctx, target);
    crate::ops::ports::close_target(&mut ctx.state, target);
    ctx.state.remote.agents.remove(target);
    ctx.state.remote.projects.remove(target);
    ctx.state
        .remote
        .monitors
        .retain(|monitor| &monitor.target != target);
    ctx.state
        .remote
        .live_sessions
        .retain(|row| row.remote_target.as_ref() != Some(target));
    // Back to `Idle`, which is what stops the sweep probing it — done here rather than at each call
    // site so disconnecting from the picker stops the ssh traffic the same way the sidebar does.
    if let Some(entry) = ctx.state.remote.hosts.get_mut(target) {
        entry.probe = crate::state::HostProbe::Idle;
    }
    // The launcher's scope is a place to work, and this host is no longer one.
    if ctx.state.launcher_scope.as_ref() == Some(target) {
        ctx.state.launcher_scope = None;
    }
    // A sessionless picker's active tab is also the launcher's scope. Move both to Local in the
    // disconnect transition so the badge and the picker's create/scratch actions still agree.
    if ctx.state.is_launcher()
        && let Some(picker) = ctx.state.session_picker.as_mut()
        && picker.tab.remote_target() == Some(target)
    {
        picker.tab = crate::state::SessionPickerTab::Host(None);
        picker.keep_selection_in_tab();
    }
    // Close every retained background attachment on this host; their servers keep running, except
    // for a disposable scratch session that nothing could reattach to.
    let ids: Vec<crate::state::AttachmentId> = ctx
        .state
        .background
        .iter()
        .filter(|(_, attachment)| attachment.remote_target.as_ref() == Some(target))
        .map(|(id, _)| *id)
        .collect();
    for id in ids {
        if let Some(attachment) = remove_parked(ctx, id)
            && let Some(client) = attachment.session_client.as_ref()
        {
            if attachment.disposition() == crate::state::SessionDisposition::Discard {
                client.shutdown();
            } else {
                client.detach();
            }
        }
    }
    let current_on_host = ctx.state.current().session_attached
        && ctx.state.current().remote_target.as_ref() == Some(target);
    if current_on_host {
        let discard =
            ctx.state.current().disposition() == crate::state::SessionDisposition::Discard;
        if let Some(client) = ctx.state.current().session_client.clone() {
            crate::ops::exit::mark_session_detached(ctx, None);
            if discard {
                client.shutdown();
            } else {
                client.detach();
            }
        }
        // The session on screen is being taken away rather than left, so land somewhere the user
        // recognizes. Attachments on this host are already gone from the background above, so the
        // candidates are exactly the sessions that survive the disconnect.
        let update = land_on_surviving_session(ctx);
        ctx.state.prune_agent_attention();
        return update;
    }
    // Nothing on this host reports its agents any more, so reconnecting starts from a baseline.
    ctx.state.prune_agent_attention();
    Update::full()
}

#[cfg(test)]
mod tests {
    use crate::config::RemoteConfig;
    use crate::session::client::{ClientOutbound, SessionClient};
    use crate::session::protocol::ClientMessage;
    use crate::state::AttachPrompting;

    /// A named session's restart must not delete what is deployed to it.
    #[test]
    fn restarting_keeps_a_named_session_and_ends_a_temporary_one() {
        let (client, sent) = SessionClient::test_channel();
        super::end_server_for_restart(&client, false);
        assert!(matches!(
            sent.try_recv(),
            Ok(ClientOutbound::Control(ClientMessage::ShutdownForRestart))
        ));

        let (client, sent) = SessionClient::test_channel();
        super::end_server_for_restart(&client, true);
        assert!(matches!(
            sent.try_recv(),
            Ok(ClientOutbound::Control(ClientMessage::Shutdown))
        ));
    }

    /// A reconnect nobody asked for must not open an SSH dialog over the session, even with
    /// `batch_mode = false`; one the user asked for keeps the configured choice.
    #[test]
    fn only_requested_reconnects_may_prompt() {
        let config = RemoteConfig::default();
        assert!(!config.batch_mode);
        assert!(AttachPrompting::Forbidden.remote_config(&config).batch_mode);
        assert!(!AttachPrompting::Allowed.remote_config(&config).batch_mode);

        let refused = config.unattended();
        assert!(AttachPrompting::Allowed.remote_config(&refused).batch_mode);
    }
}
