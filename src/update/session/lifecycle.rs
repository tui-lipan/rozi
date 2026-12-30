use tui_lipan::prelude::*;

use crate::AppRoot;
use crate::layout::anim::GeometryAnimation;
use crate::layout::shared::{ClientId, SharedLayout};
use crate::session::client::SessionClient;
use crate::session::protocol::{ClientInfo, PaneMeta};
use crate::update::attach::{
    bind_attached_pane_backends, flush_pending_spawns, open_arriving_panes,
    reset_state_for_shared_seed, spawn_state_panes_on_session,
};

pub(crate) fn connected(
    ctx: &mut Context<AppRoot>,
    epoch: u64,
    name: String,
    client: SessionClient,
) -> Update {
    let Some(pending) = ctx
        .state
        .attachment_awaiting_mut(epoch)
        .and_then(|attachment| attachment.pending_session_attach.as_mut())
    else {
        return Update::none();
    };
    if pending.request.name != name {
        return Update::none();
    }
    pending.client = Some(client);
    Update::full()
}

/// How long a connection rozi brought back by itself has to last before losing it counts as
/// a new outage, with a reconnect of its own. A session that drops every connection it accepts is
/// left offline instead of being dialled without end.
const AUTO_RECONNECT_HELD: std::time::Duration = std::time::Duration::from_secs(60);

pub(crate) fn disconnected(ctx: &mut Context<AppRoot>, epoch: u64, name: String) -> Update {
    let pending = ctx
        .state
        .pending_agent_report_replies
        .iter()
        .filter_map(|(&request_id, pending)| {
            (pending.origin_epoch == Some(epoch)).then_some(request_id)
        })
        .collect::<Vec<_>>();
    for request_id in pending {
        if let Some(pending) = ctx.state.pending_agent_report_replies.remove(&request_id) {
            let _ = pending
                .reply
                .send(crate::control::ControlResponse::error_with(
                    crate::control::ControlErrorCode::SessionNotConnected,
                    "session disconnected before acknowledging agent report",
                ));
        }
    }
    let pending_mouse = ctx
        .state
        .pending_send_mouse_replies
        .iter()
        .filter_map(|(&request_id, pending)| {
            (pending.origin_epoch == Some(epoch)).then_some(request_id)
        })
        .collect::<Vec<_>>();
    for request_id in pending_mouse {
        if let Some(pending) = ctx.state.pending_send_mouse_replies.remove(&request_id) {
            let _ = pending
                .reply
                .send(crate::control::ControlResponse::error_with(
                    crate::control::ControlErrorCode::SessionNotConnected,
                    "session disconnected before answering send-mouse",
                ));
        }
    }
    crate::ops::capture_wait::fail_send_mouse(
        &mut ctx.state,
        Some(epoch),
        "session disconnected before answering send-mouse",
    );
    crate::ops::attached_control::fail_epoch(
        &mut ctx.state,
        epoch,
        "session disconnected before answering",
    );
    if epoch != ctx.state.runtime_epoch {
        let disconnected = ctx
            .state
            .background
            .get_mut(&epoch)
            .filter(|attachment| attachment.session_name.as_deref() == Some(name.as_str()))
            .filter(|attachment| attachment.pending_session_attach.is_none());
        if let Some(attachment) = disconnected {
            attachment.mark_disconnected();
            if attachment
                .auto_reconnect_at
                .is_some_and(|at| at.elapsed() >= AUTO_RECONNECT_HELD)
            {
                attachment.auto_reconnect_at = None;
            }
            let target = attachment.remote_target.clone();
            ctx.state.sidebar.invalidate_sessions();
            // The host may have dropped the session from its list before this hang-up arrived, and
            // it reports only changes. For the same reason a reconnect does not wait for its next
            // report.
            if let Some(target) = target {
                ctx.state.settle_lost_sessions(&target);
                let update = crate::ops::session::reconnect_dropped_sessions(ctx, &target);
                return if ctx.state.has_linked_panes() {
                    update.merge(Update::full())
                } else {
                    update
                };
            }
            if ctx.state.has_linked_panes() {
                return Update::full();
            }
        }
        return Update::none();
    }
    // Only the current session's unexpected disconnect matters; an attach-elsewhere has already
    // bumped the epoch, so its stale disconnect is filtered out above.
    if ctx.state.current().session_name.as_deref() != Some(name.as_str()) {
        return Update::none();
    }
    if ctx.state.current().pending_session_attach.is_some() {
        return Update::full();
    }
    // Leaving, killing, or restarting marks the session detached before closing its client, and
    // keeps the epoch. The server's hang-up that follows is the answer to that, not a lost link:
    // reconnecting here would flash a reconnect overlay while the client quits.
    if !ctx.state.current().session_attached {
        return Update::none();
    }
    ctx.state.sidebar.invalidate_sessions();
    ctx.state.sharing = None;
    cancel_current_pointer_layout_sessions(&mut ctx.state);
    ctx.state.current_mut().mark_disconnected();
    crate::ops::session::reconnect_after_transport_loss(ctx)
}

fn cancel_current_pointer_layout_sessions(state: &mut crate::state::State) {
    state.moving_pane = None;
    state.resizing_pane = None;
    state.split_drag = None;
}

pub(crate) fn transport_failed(
    ctx: &mut Context<AppRoot>,
    epoch: u64,
    name: String,
    message: String,
) -> Update {
    crate::pane::pty_events::notify_error(ctx, "Session connection lost", message);
    disconnected(ctx, epoch, name)
}

/// A background session's reconnect did not land. Its row says so; nobody is looking at the session
/// and nobody asked for the attempt, so there is nothing to announce.
fn parked_reconnect_failed(
    ctx: &mut Context<AppRoot>,
    id: crate::state::AttachmentId,
    epoch: u64,
    session_lost: bool,
) -> Update {
    crate::update::cancel_attach_askpass(ctx, epoch);
    let Some(attachment) = ctx.state.background.get_mut(&id) else {
        return Update::none();
    };
    attachment.pending_session_attach = None;
    attachment.connection = crate::state::ConnectionState::Unreachable;
    attachment.remote_session_lost |= session_lost;
    ctx.state.sidebar.invalidate_sessions();
    Update::full()
}

pub(crate) fn attach_failed(ctx: &mut Context<AppRoot>, epoch: u64, message: String) -> Update {
    if let Some(id) = ctx.state.parked_reconnect(epoch) {
        let target = ctx.state.background[&id].remote_target.clone();
        let update = parked_reconnect_failed(ctx, id, epoch, false);
        // As for the session on screen below: the host may have come back in the meantime.
        return match target {
            Some(target) if crate::session::discovery::ssh_connect_found_host_offline(&message) => {
                update.merge(crate::ops::session::reconnect_dropped_sessions(
                    ctx, &target,
                ))
            }
            _ => update,
        };
    }
    let Some(pending) = ctx.state.current().pending_session_attach.as_ref() else {
        return Update::none();
    };
    if pending.epoch != epoch {
        return Update::none();
    }
    let was_remote = pending.request.remote.is_some();
    let was_reconnect = pending.request.is_reconnect();
    let parked_epoch = pending.parked_epoch;
    let unreached = pending
        .request
        .remote
        .clone()
        .filter(|_| crate::session::discovery::ssh_connect_found_host_offline(&message));
    crate::update::cancel_attach_askpass(ctx, epoch);
    ctx.state.current_mut().pending_session_attach = None;
    crate::ops::session::clear_pending_session_action(ctx, Some(&message));
    // The session this was aiming at never arrived, so the pane inside it never will either.
    ctx.state.pending_agent_jump = None;
    ctx.state.current_mut().connection = if was_remote {
        crate::state::ConnectionState::Unreachable
    } else {
        crate::state::ConnectionState::Disconnected
    };
    ctx.state.commands_dirty = true;
    if was_reconnect && !was_remote {
        // A local server that cannot take this client back leaves nothing to show but dead panes.
        // Leave the session visibly instead of rendering it as though still inside; a remote link
        // stays offline in place because its host can come back and reconnect it.
        let update = crate::ops::session::land_on_surviving_session(ctx);
        crate::pane::pty_events::notify_on(
            ctx,
            crate::state::ToastChannel::SessionLifecycle,
            Some("Reconnect failed".to_string()),
            message,
        );
        return update;
    }
    if was_reconnect
        && let Some(target) = ctx.state.current().remote_target.clone()
        && ctx.state.host_list_is_current(&target)
    {
        // The host came back while this attempt was running out, and it reports only changes, so
        // nothing else would start the next one.
        if unreached.is_some() && ctx.state.current_is_due_for_reconnect() {
            return crate::ops::session::reconnect_dropped_sessions(ctx, &target);
        }
        // It answers and refused. Asking again on each change it reports would not help.
        ctx.state.current_mut().auto_reconnect_at = Some(std::time::Instant::now());
    }
    if let Some(target) = unreached {
        // The host is down, not the session: say so in the host's words, and let the sidebar and
        // the picker's tab know without waiting for their next probe.
        let label = ctx.state.remote_target_label(&target);
        let reason = crate::session::discovery::probe_failure_reason(&message);
        if let Some(host) = ctx.state.remote.hosts.get_mut(&target) {
            host.probe = crate::state::HostProbe::Failed(message);
        }
        crate::pane::pty_events::notify_on(
            ctx,
            crate::state::ToastChannel::SessionLifecycle,
            Some(format!("Could not connect to {label}")),
            reason,
        );
    } else {
        crate::pane::pty_events::notify_on(
            ctx,
            crate::state::ToastChannel::SessionLifecycle,
            Some("Attach failed".to_string()),
            message,
        );
    }
    if !was_reconnect {
        // Creating/switching parked a live session to move away from it. If the new attach failed,
        // restore that session rather than strand the user on the broken empty attachment — for a
        // remote connect this also avoids the ephemeral fallback re-attaching to this process's own
        // `eph-<id>` server (still controlled by the parked client) and joining as a follower.
        if let Some(parked_id) = parked_epoch
            && ctx.state.background.contains_key(&parked_id)
        {
            let failed_epoch = ctx.state.runtime_epoch;
            let update = crate::ops::session::switch_to_parked(ctx, parked_id);
            // Drop the dead empty attachment the failed attach left behind; it never attached, so it
            // holds no client to detach.
            ctx.state.background.remove(&failed_epoch);
            return update;
        }
        // Nothing to restore (a bare `--remote` launch, say). The user asked for a session on a
        // host that is not answering; inventing a *local* ephemeral in its place is not what they
        // asked for, so drop into the launcher with the picker up and let them choose. Remote-only:
        // a local attach failing here has already reported itself, and the launcher is where a
        // dismissed picker leaves the client anyway.
        if was_remote
            && !ctx.state.current().session_attached
            && ctx.state.current().session_client.is_none()
        {
            return crate::ops::session::enter_launcher(ctx);
        }
    }
    Update::full()
}

pub(crate) fn lost(ctx: &mut Context<AppRoot>, epoch: u64, message: String) -> Update {
    if let Some(id) = ctx.state.parked_reconnect(epoch) {
        return parked_reconnect_failed(ctx, id, epoch, true);
    }
    let current_lost = ctx
        .state
        .current()
        .pending_session_attach
        .as_ref()
        .is_some_and(|pending| {
            pending.epoch == epoch
                && pending.request.is_reconnect()
                && pending.request.remote.is_some()
        });
    if !current_lost {
        return Update::none();
    }
    crate::update::cancel_attach_askpass(ctx, epoch);
    ctx.state.current_mut().pending_session_attach = None;
    crate::ops::session::clear_pending_session_action(ctx, Some(&message));
    ctx.state.pending_agent_jump = None;
    ctx.state.current_mut().connection = crate::state::ConnectionState::Unreachable;
    ctx.state.current_mut().remote_session_lost = true;
    ctx.state.commands_dirty = true;
    crate::pane::pty_events::notify_on(
        ctx,
        crate::state::ToastChannel::SessionLifecycle,
        Some("Session lost".to_string()),
        message,
    );
    Update::full()
}

/// What the server said about the session and this client's place in it when an attach landed.
struct AttachReply {
    session_instance: crate::session::protocol::SessionInstanceId,
    session: String,
    client_id: ClientId,
    layout_rev: u64,
    controller: Option<ClientId>,
    clients: Vec<ClientInfo>,
    input_locked: bool,
    allow_takeover: bool,
    read_only: bool,
    origin: crate::session::origin::SessionOrigin,
}

/// Make the current attachment the one `client` just attached. Only the attachment changes: what a
/// session arriving does to the rest of the client is the caller's.
fn adopt_client(
    ctx: &mut Context<AppRoot>,
    client: SessionClient,
    requested_read_only: bool,
    panes: &[PaneMeta],
    reply: AttachReply,
) {
    let window = ctx.state.desktop_window;
    let mut shared = crate::state::SharedSessionState::new(reply.client_id);
    shared.layout_rev = reply.layout_rev;
    shared.assumed_rev = reply.layout_rev;
    shared.controller = reply.controller;
    shared.window = window;
    shared.read_only = reply.read_only;
    shared.sync_roster(reply.clients, reply.input_locked, reply.allow_takeover);
    shared.pane_scrollback = panes
        .iter()
        .map(|pane| ((pane.pane_id, pane.generation), pane.scrollback))
        .collect();

    let attachment = ctx.state.current_mut();
    attachment.path_family = client.path_family;
    attachment.ssh_connection = client.ssh_connection.clone();
    attachment.session_client = Some(client);
    attachment.session_name = Some(reply.session);
    attachment.session_instance = Some(reply.session_instance);
    attachment.origin = reply.origin;
    attachment.connection = crate::state::ConnectionState::Connected;
    attachment.remote_session_lost = false;
    attachment.reconnect_read_only = requested_read_only;
    attachment.session_attached = true;
    attachment.deferred_profile_seed = None;
    attachment.shared = Some(shared);
}

/// A background session is back. Bring its panes up to date where they are, so switching to it
/// shows it at once, and leave the session on screen alone.
fn reattached_in_background(
    ctx: &mut Context<AppRoot>,
    id: crate::state::AttachmentId,
    panes: Vec<PaneMeta>,
    layout: Option<SharedLayout>,
    reply: AttachReply,
) -> Update {
    let Some(attachment) = ctx.state.background.get_mut(&id) else {
        return Update::none();
    };
    let Some(pending) = attachment
        .pending_session_attach
        .take_if(|pending| pending.request.name == reply.session)
    else {
        return Update::none();
    };
    let (Some(client), Some(layout)) = (pending.client.as_ref(), layout) else {
        // The server holds no panes. Starting them again from the ones kept here takes layout
        // control and a size, which come with being on screen: opening the session does it.
        if let Some(client) = pending.client {
            client.detach();
        }
        attachment.mark_disconnected();
        ctx.state.sidebar.invalidate_sessions();
        return Update::full();
    };
    let client = client.clone();
    ctx.state.sidebar.invalidate_sessions();
    let requested_read_only = pending.request.access.is_read_only();
    crate::ops::session::with_parked_in_front(ctx, id, |ctx| {
        let layout_rev = reply.layout_rev;
        adopt_client(ctx, client, requested_read_only, &panes, reply);
        ctx.state.current_mut().drop_overtaken_closes(&layout);
        // Transitions this starts are armed when the session comes to the front.
        let _ = crate::layout::shared::apply_shared_layout(ctx, &layout, layout_rev);
        bind_attached_pane_backends(ctx, panes);
        // The server gives a free lease to whoever attaches. Nobody is looking at this session
        // here, so it goes back at once.
        crate::ops::session::mark_current_parked(ctx, true);
    });
    ctx.state.commands_dirty = true;
    crate::ops::published_rows::resend_rows(&mut ctx.state);
    Update::full()
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn attached(
    ctx: &mut Context<AppRoot>,
    epoch: u64,
    session_instance: crate::session::protocol::SessionInstanceId,
    session: String,
    client_id: ClientId,
    panes: Vec<PaneMeta>,
    layout_rev: u64,
    layout: Option<SharedLayout>,
    controller: Option<ClientId>,
    clients: Vec<ClientInfo>,
    input_locked: bool,
    allow_takeover: bool,
    read_only: bool,
    origin: crate::session::origin::SessionOrigin,
) -> Update {
    let reply = AttachReply {
        session_instance,
        session: session.clone(),
        client_id,
        layout_rev,
        controller,
        clients,
        input_locked,
        allow_takeover,
        read_only,
        origin,
    };
    if let Some(id) = ctx.state.parked_reconnect(epoch) {
        return reattached_in_background(ctx, id, panes, layout, reply);
    }
    let Some(pending) = ctx.state.current().pending_session_attach.as_ref() else {
        return Update::none();
    };
    if pending.epoch != epoch || pending.request.name != session {
        return Update::none();
    }
    let pending = ctx
        .state
        .current_mut()
        .pending_session_attach
        .take()
        .expect("pending attach checked above");
    let reconnect = pending.request.is_reconnect();
    let requested_read_only = pending.request.access.is_read_only();
    let Some(client) = pending.client else {
        return Update::none();
    };
    if !reconnect && let Some(target) = ctx.state.current().remote_target.as_ref() {
        crate::session::record_recent_remote(target);
    }
    ctx.state.runtime_epoch = epoch;
    // The Connecting scene gives way to the session itself. A reconnect lands on the session that
    // was already on screen, so it is not a new view to reveal.
    if !reconnect {
        ctx.state.session_view_revision += 1;
        // A delayed attach can land after the picker has closed and the Connecting scene drew.
        ctx.skip_cursor_trail();
    }
    adopt_client(ctx, client, requested_read_only, &panes, reply);
    ctx.state.predictive_echo.reset();
    let effective_read_only = ctx
        .state
        .current()
        .shared
        .as_ref()
        .is_some_and(|shared| shared.read_only);
    // Working somewhere sets the scope you come back to: killing this session leaves the launcher
    // pointed at the same machine rather than silently back on this one.
    ctx.state.launcher_scope = ctx.state.current().remote_target.clone();
    ctx.state.sidebar.invalidate_sessions();
    ctx.state.show_profile_picker = false;
    ctx.state.profile_picker = None;
    if !crate::session::naming::is_ephemeral_session_name(&session) {
        // Remembered per scope: the last session on `workbox` is what `--remote workbox` reopens,
        // and it must not become what a bare launch reaches for.
        crate::session::record_last_session(ctx.state.current().remote_target.as_ref(), &session);
    }

    crate::ops::context_menu::agents::refresh(ctx);

    crate::events::emit(
        &ctx.state,
        crate::events::Event::new(
            crate::events::EventKind::SessionAttached,
            vec![
                ("session", session.clone()),
                ("client_id", client_id.to_string()),
                (
                    "controller",
                    controller.map(|id| id.to_string()).unwrap_or_default(),
                ),
                ("read_only", effective_read_only.to_string()),
            ],
        ),
    );

    // The session identity just changed (ephemeral vs named), which the "Name/Rename session"
    // palette label reflects; the lease state affects command labels too.
    ctx.state.commands_dirty = true;

    // Layout membership decides which panes remain visible. Metadata must also bind retained
    // exited panes so a fresh attachment preserves their capacity and exit status.
    let had_panes = panes.iter().any(|pane| pane.exited.is_none());

    let populated = layout.is_some() || had_panes;
    let mut update = if let Some(layout) = layout {
        // Shared attach: seed the whole window-manager structure from the authoritative layout via
        // the one reconciler code path, then bind server backends and sizes from the pane metadata
        // before the replay seed frames arrive.
        if !reconnect {
            reset_state_for_shared_seed(&mut ctx.state);
        }
        ctx.state.current_mut().drop_overtaken_closes(&layout);
        crate::layout::shared::apply_shared_layout(ctx, &layout, layout_rev);
        let mut open_pane_in = None;
        if let Some((workspace_index, pane_id)) = ctx.state.pending_initial_window_target.take()
            && workspace_index < ctx.state.current().workspaces.len()
        {
            ctx.state.current_mut().active_workspace = workspace_index;
            let has_pane = pane_id.filter(|&pane_id| {
                ctx.state.current().workspaces[workspace_index]
                    .panes
                    .iter()
                    .any(|pane| pane.id == pane_id && !pane.closing)
            });
            if pane_id.is_none()
                && ctx.state.shows_workspace(workspace_index)
                && ctx.state.current().workspaces[workspace_index].visible_count() == 0
            {
                open_pane_in = Some(workspace_index);
            }
            if let Some(pane_id) = has_pane {
                ctx.state.current_mut().focused_pane = Some(pane_id);
                ctx.state.current_mut().workspaces[workspace_index].focused_pane = Some(pane_id);
                crate::ops::focus::request_pane_focus(ctx, pane_id);
            } else {
                crate::ops::focus::choose_fallback_focus(&mut ctx.state);
            }
        }
        // Attaching reveals an already-running session, so snap to its authoritative geometry
        // instead of interpolating from the previous session's pane rectangles.
        ctx.state.animation = GeometryAnimation::None;
        bind_attached_pane_backends(ctx, panes);
        // Panes that exited while this session was parked and disconnected are still placed.
        crate::ops::session::apply_pending_background_closes(ctx);
        flush_pending_spawns(ctx);
        // Attaching in control of panes another client sized: publish this client's cells.
        crate::pane::pty_events::resize::publish_controller_geometry(ctx);
        let generation = ctx.state.current().resize_flush_generation;
        crate::pane::pty_events::flush_pending_resizes(ctx, generation);
        // A new window starts with a shell in the workspace it was given.
        match open_pane_in {
            Some(index) => crate::update::sidebar::spawn_new_pane(ctx, index).merge(Update::full()),
            None => Update::full(),
        }
    } else if had_panes {
        // Current peers cannot create this state. Refuse it rather than invent placements.
        if let Some(client) = ctx.state.current().session_client.as_ref() {
            client.detach();
        }
        ctx.state.current_mut().mark_disconnected();
        crate::pane::pty_events::notify_error(
            ctx,
            "Invalid session layout",
            crate::pane::pty_events::ToastBody::new(
                "The server has panes without an authoritative layout",
            )
            .hint("Restore a valid session snapshot"),
        );
        return Update::full();
    } else {
        // An empty server (fresh ephemeral, autostarted named session, or one whose panes all
        // exited): seed it with the panes the client already holds in state; the first attacher
        // (controller) commits rev 1 on the tail chokepoint pass. A pane that exited while this
        // session was away closes first, so a replacement server does not start it again.
        crate::ops::session::apply_pending_background_closes(ctx);
        let spawned = spawn_state_panes_on_session(ctx);
        flush_pending_spawns(ctx);
        let generation = ctx.state.current().resize_flush_generation;
        crate::pane::pty_events::flush_pending_resizes(ctx, generation);
        if spawned.is_empty() {
            Update::full()
        } else if !reconnect {
            // A new session view: its first panes arrive with it under the session reveal, rather
            // than each playing a pane-open effect on top of it.
            open_arriving_panes(ctx, &spawned);
            Update::full()
        } else {
            ctx.state
                .begin_pane_event(crate::layout::anim::GeometryAnimation::Spawn);
            let open_delay = crate::layout::anim::open_delay(ctx.state.config.animations);
            let activate_delay = crate::layout::anim::activation_delay(ctx.state.config.animations);
            Update::full_with_command(crate::pane::lifecycle::open_timers_batch_command(
                ctx.link(),
                epoch,
                spawned,
                open_delay,
                activate_delay,
            ))
        }
    };

    // Adopted panes are born activated, so no open/activate timer ever runs to hand them the
    // keyboard - and the framework's `OnDemand` policy has no first-widget fallback. Without this
    // the attached session draws its focused pane as focused while nothing holds framework focus,
    // and typing goes nowhere until the pane is clicked. Requested before the follow prompt, which
    // takes the keyboard for itself and restores it to the pane on dismissal.
    crate::ops::focus::request_current_pane_focus(ctx);
    // A reconnect is a new client to the server, which withdrew the rows this client's publish
    // streams had reported under its old identity.
    crate::ops::published_rows::resend_rows(&mut ctx.state);

    let named = !crate::session::naming::is_ephemeral_session_name(&session);
    if !populated {
        match &pending.request.intent {
            crate::state::AttachIntent::ProfileSeed { profile, path } => {
                if let Some(client) = ctx.state.current().session_client.as_ref() {
                    client.set_session_origin(crate::session::origin::SessionOrigin {
                        profile: Some(profile.clone()),
                        ..Default::default()
                    });
                }
                ctx.state.current_mut().pending_profile_loaded =
                    Some((profile.clone(), path.clone(), session.clone()));
            }
            crate::state::AttachIntent::WorktreeSeed { path, profile } => {
                if let Some(client) = ctx.state.current().session_client.as_ref() {
                    client.set_session_origin(crate::session::origin::SessionOrigin {
                        profile: profile.as_ref().map(|(name, _)| name.clone()),
                        worktree: Some(crate::session::origin::WorktreeOrigin {
                            path: path.clone(),
                        }),
                    });
                }
                if let Some((name, path)) = profile {
                    ctx.state.current_mut().pending_profile_loaded =
                        Some((name.clone(), path.clone(), session.clone()));
                }
            }
            crate::state::AttachIntent::Plain => {}
        }
    }
    if named
        && !populated
        && !matches!(
            pending.request.intent,
            crate::state::AttachIntent::ProfileSeed { .. }
                | crate::state::AttachIntent::WorktreeSeed {
                    profile: Some(_),
                    ..
                }
        )
    {
        crate::events::emit(
            &ctx.state,
            crate::events::Event::new(
                crate::events::EventKind::SessionCreated,
                vec![("session", session.clone())],
            ),
        );
    }
    // Where this client landed is already on screen in the workbar session badge, so announcing it
    // would just repeat the badge. What it *left* has no surface at all once it is off screen -
    // that is the half worth a toast.
    if let Some(left) = pending.left.as_ref() {
        let message = if left.was_ephemeral_shutdown {
            "Ended the temporary session".to_string()
        } else {
            format!("Detached from `{}`", left.name)
        };
        crate::pane::pty_events::notify_info(ctx, message);
    }
    if let Some(profile) = ctx.state.current().origin.profile.clone() {
        confirm_profile_origin(ctx, profile);
    }
    crate::update::sidebar::request_sessions_refresh(ctx);
    // The panes are installed by here, so a jump from the global Agents view can finally land on
    // the one it was aiming at. Before the follow prompt, which takes the keyboard for itself:
    // choosing to follow or not is the last word on where focus sits.
    crate::ops::agents::land_on_pending_agent(ctx);
    // Apply the occupied-session policy after the attach is fully installed, reading the setting
    // in effect now. Cancelling from the prompt leaves the session the same way switching away
    // from it would.
    if let Some(policy) = pending
        .request
        .occupied_policy(ctx.state.config.session.on_attach)
    {
        crate::ops::session::apply_attach_policy_if_occupied(ctx, policy);
    }
    if ctx.state.pending_session_action.is_some() {
        // Empty-seed deferred starts leave `update` as a command-less full refresh; keep it with
        // the deferred spawn's timers.
        update = update.merge(crate::ops::session::run_pending_session_action(ctx));
    }
    update
}

pub(crate) fn origin_set(
    ctx: &mut Context<AppRoot>,
    epoch: u64,
    origin: crate::session::origin::SessionOrigin,
) -> Update {
    if epoch != ctx.state.runtime_epoch {
        if let Some(attachment) = ctx.state.background.get_mut(&epoch) {
            attachment.origin = origin;
        }
        return Update::none();
    }
    ctx.state.current_mut().origin = origin;
    if let Some(profile) = ctx.state.current().origin.profile.clone() {
        confirm_profile_origin(ctx, profile);
    }
    Update::full()
}

pub(crate) fn confirm_profile_origin(ctx: &mut Context<AppRoot>, created_from_profile: String) {
    ctx.state.current_mut().origin.profile = Some(created_from_profile.clone());
    if let Some((profile, path, session)) = ctx.state.current_mut().pending_profile_loaded.take()
        && profile == created_from_profile
    {
        crate::events::emit(
            &ctx.state,
            crate::events::Event::new(
                crate::events::EventKind::ProfileLoaded,
                vec![
                    ("profile", profile),
                    ("path", path.display().to_string()),
                    ("session", session),
                ],
            ),
        );
    }
}

pub(crate) fn error(ctx: &mut Context<AppRoot>, epoch: u64, message: String) -> Update {
    if epoch != ctx.state.runtime_epoch {
        return Update::none();
    }
    if message.trim().is_empty() {
        return Update::none();
    }
    crate::pane::pty_events::notify_error(ctx, "Session error", message);
    Update::full()
}

pub(crate) fn renamed(ctx: &mut Context<AppRoot>, epoch: u64, session: String) -> Update {
    if epoch != ctx.state.runtime_epoch {
        if let Some(attachment) = ctx.state.background.get_mut(&epoch) {
            let qualified = attachment
                .session_name
                .as_deref()
                .map(|current| crate::session::naming::with_owner_of(current, &session))
                .unwrap_or(session);
            attachment.session_name = Some(qualified);
            ctx.state.sidebar.invalidate_sessions();
        }
        return Update::none();
    }
    let previous = ctx.state.current().session_name.clone().unwrap_or_default();
    let session = crate::session::naming::with_owner_of(&previous, &session);
    ctx.state.current_mut().session_name = Some(session.clone());
    // The picker a rename was raised from reopened before the server confirmed it, so its row still
    // carries the old name; relabel it now rather than on the next discovery sweep.
    if let Some(row) = crate::ops::session::discovery::attachment_session_row(ctx.state.current()) {
        crate::ops::session::discovery::relabel_listed_session(ctx, &previous, row);
    }
    crate::session::record_last_session(ctx.state.current().remote_target.as_ref(), &session);
    // An ephemeral session becoming named flips the "Name/Rename session" palette label.
    ctx.state.commands_dirty = true;
    // The new name is already rendered in the workbar session badge by the time this returns.
    Update::full()
}
