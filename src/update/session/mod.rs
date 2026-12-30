use tui_lipan::prelude::*;

pub(crate) mod control_replies;
pub(crate) mod lease;
pub(crate) mod lifecycle;
pub(crate) mod pane_events;
pub(crate) mod presentation;
pub(crate) mod runtime_events;
pub(crate) mod status;

pub(crate) use control_replies::{
    agent_report_result, drag_changed, flush_layout_commit, layout_committed, layout_rejected,
    ping, replay_input_deadline, send_mouse_result, spawn_reply_deadline, spawn_result,
};
pub(crate) use lease::{
    clients_changed, control_declined, control_requested, controller_changed, evicted,
};
pub(crate) use lifecycle::{
    attach_failed, attached, connected, disconnected, error, lost, origin_set, renamed,
    transport_failed,
};
pub(crate) use pane_events::{
    exited, flush_pane_resizes, history_hydration_tick, output, pane_fit_changed,
    pane_history_fallback, pane_history_snapshot, pane_logging_changed, pane_reset, resized,
};
pub(crate) use status::{apply_pane_runtime_state, pane_runtime_changed};

pub(crate) fn session_event(
    ctx: &mut Context<crate::app::AppRoot>,
    epoch: u64,
    event: crate::session::protocol::SessionEvent,
) -> Update {
    let Some(attachment) = ctx.state.attachment_for_epoch(epoch) else {
        return Update::none();
    };
    if attachment
        .session_instance
        .as_ref()
        .is_some_and(|instance| instance != &event.session_instance)
    {
        return Update::none();
    }
    let is_controller = attachment.is_controller();
    let client_id = attachment
        .shared
        .as_ref()
        .map(|shared| shared.client_id.to_string());
    let scope = crate::events::EventScope {
        host: crate::state::HostKey::of(attachment.remote_target.as_ref()),
        session: attachment.session_instance.clone(),
    };
    let remote_host = attachment.remote_host.clone();
    let mut fields: std::collections::BTreeMap<String, String> = event.data;
    if matches!(
        event.kind,
        crate::events::EventKind::PaneExited
            | crate::events::EventKind::PaneStatusChanged
            | crate::events::EventKind::PaneTitleChanged
            | crate::events::EventKind::PaneCwdChanged
            | crate::events::EventKind::AgentStateChanged
            | crate::events::EventKind::ForegroundChanged
            | crate::events::EventKind::Bell
    ) {
        let pane = fields.get("pane").and_then(|pane| pane.parse().ok());
        let is_focused = pane.is_some_and(|id| {
            attachment.exited_while_focused.contains(&id)
                || (epoch == ctx.state.runtime_epoch
                    && ctx.state.focused_pane_target() == Some((id, false)))
        });
        fields.insert("focused".to_string(), is_focused.to_string());
        // Its exit is the last thing said about a pane, so nothing further needs the memory.
        if event.kind == crate::events::EventKind::PaneExited
            && let Some(id) = pane
            && let Some(attachment) = ctx.state.attachment_for_epoch_mut(epoch)
        {
            attachment.exited_while_focused.retain(|pane| *pane != id);
        }
    }
    if event.kind == crate::events::EventKind::ControllerChanged {
        let is_self = client_id.as_deref().is_some_and(|id| {
            fields
                .get("controller")
                .is_some_and(|c| !c.is_empty() && c == id)
        });
        fields.insert("self_controller".to_string(), is_self.to_string());
    }
    if event.kind == crate::events::EventKind::LayoutChanged
        && let Some(author_client) = fields.remove("author_client")
        && author_client != "0"
        && client_id.as_deref() == Some(&author_client)
    {
        fields.insert("author".to_string(), "self".to_string());
    }

    let presentation = if event.kind == crate::events::EventKind::SessionNotification
        && let Some(notification) = notification_from_fields(&fields, event.seq)
    {
        session_notifications(
            ctx,
            epoch,
            event.session_instance.clone(),
            fields.get("session").cloned().unwrap_or_default(),
            vec![notification],
        )
    } else {
        Update::none()
    };
    let client_event = crate::events::Event::from_map(event.kind, fields);

    ctx.state
        .event_hub
        .publish_scoped(&client_event, Some(&scope));

    if is_controller {
        crate::events::run_hooks_for_scope(&ctx.state, &client_event, remote_host.as_deref());
    }

    presentation
}

#[cfg(test)]
mod tests;

fn notification_from_fields(
    fields: &std::collections::BTreeMap<String, String>,
    seq: u64,
) -> Option<crate::control::SessionNotification> {
    Some(crate::control::SessionNotification {
        id: fields.get("id")?.clone(),
        seq,
        level: crate::control::NotifyLevel::parse_cli(fields.get("level")?).ok()?,
        title: fields
            .get("title")
            .filter(|title| !title.is_empty())
            .cloned(),
        message: fields.get("message")?.clone(),
    })
}

pub(crate) fn session_actions(
    ctx: &mut Context<crate::app::AppRoot>,
    epoch: u64,
    actions: Vec<crate::control::PaletteAction>,
) -> Update {
    let Some(attachment) = ctx.state.attachment_for_epoch_mut(epoch) else {
        return Update::none();
    };
    attachment.session_actions = actions;
    ctx.state.commands_dirty = true;
    Update::full()
}

pub(crate) fn agent_requests_changed(
    ctx: &mut Context<crate::app::AppRoot>,
    epoch: u64,
    requests: Vec<crate::control::AgentRequestSummary>,
    server_now_unix_ms: u64,
) -> Update {
    let Some(attachment) = ctx.state.attachment_for_epoch_mut(epoch) else {
        return Update::none();
    };
    attachment.agent_requests_clock = Some((server_now_unix_ms, std::time::Instant::now()));
    let previous = std::mem::replace(&mut attachment.agent_requests, requests);
    if epoch == ctx.state.runtime_epoch {
        crate::ops::agent_conversations::requests_changed(ctx);
    }
    // Only the session on screen draws marks, so only its handoffs light them.
    if epoch != ctx.state.runtime_epoch
        || !(ctx.state.config.animations.enabled && ctx.state.config.animations.agent_handoff)
    {
        return Update::full();
    }
    use crate::state::HandoffDirection::{Receive, Send};
    let mut panes = Vec::new();
    for handoff in
        crate::view::agent_requests::handoffs(&previous, &ctx.state.attachment.agent_requests)
    {
        let pane = |agent| {
            let pane = crate::view::agent_requests::pane_of(&ctx.state, agent)?;
            let pty_generation = crate::view::agent_requests::pty_generation(&ctx.state, pane)?;
            Some(crate::state::HandoffTarget {
                attachment: epoch,
                pane,
                pty_generation,
            })
        };
        let sender = handoff.sender.and_then(pane);
        let receiver = pane(handoff.receiver);
        // With both panes on screen the light travels: the receiver's ripple starts shortly after
        // the sender's, so the exchange reads as one flow from one pane to the other.
        let both_visible = sender.zip(receiver).is_some_and(|(sender, receiver)| {
            [sender.pane, receiver.pane]
                .into_iter()
                .all(|pane| crate::ops::context_menu::visible_pane(&ctx.state, pane).is_some())
        });
        let delay = if both_visible {
            HANDOFF_STAGGER_TICKS
        } else {
            0
        };
        // Senders first, so a pane that sends and receives in one change shows the receiving.
        panes.extend(sender.map(|pane| (pane, Send, 0)));
        panes.extend(receiver.map(|pane| (pane, Receive, delay)));
    }
    panes.sort_by_key(|(_, direction, _)| *direction == Receive);
    if panes.is_empty() {
        return Update::full();
    }
    let start_tick = ctx.effect_phase();
    let ends: Vec<_> = panes
        .into_iter()
        .map(|(target, direction, delay)| {
            let revision =
                ctx.state
                    .agent_handoff
                    .start(target, start_tick + u64::from(delay), direction);
            (target, revision, agent_handoff_end(delay))
        })
        .collect();
    Update::full().merge(Update::full_with_command(ctx.link().command(
        move |link: CommandLink<crate::Msg>| {
            for (target, revision, end) in ends {
                link.send_after(end, crate::Msg::AgentHandoffEnded { target, revision });
            }
        },
    )))
}

use crate::view::pane_particles::{HANDOFF_RIPPLE_TICKS, HANDOFF_STAGGER_TICKS};

/// When a handoff ripple that waits `delay` effect ticks of 16 ms has played, with a frame to
/// spare.
fn agent_handoff_end(delay: u32) -> std::time::Duration {
    std::time::Duration::from_millis(u64::from(delay + HANDOFF_RIPPLE_TICKS) * 16 + 50)
}

/// The ripple has played: drop it, so its pane stops asking for effect ticks.
pub(crate) fn agent_handoff_ended(
    ctx: &mut Context<crate::app::AppRoot>,
    target: crate::state::HandoffTarget,
    revision: u64,
) -> Update {
    if ctx.state.agent_handoff.end(target, revision) {
        Update::full()
    } else {
        Update::none()
    }
}

pub(crate) fn session_notifications(
    ctx: &mut Context<crate::app::AppRoot>,
    epoch: u64,
    instance: crate::session::protocol::SessionInstanceId,
    session: String,
    notifications: Vec<crate::control::SessionNotification>,
) -> Update {
    if ctx
        .state
        .attachment_for_epoch(epoch)
        .is_none_or(|attachment| attachment.session_instance.as_ref() != Some(&instance))
    {
        return Update::none();
    }
    let mut shown = false;
    for notification in notifications {
        let cursor = ctx
            .state
            .session_notification_cursors
            .entry(instance.clone())
            .or_default();
        if notification.seq <= *cursor {
            continue;
        }
        *cursor = notification.seq;
        shown = true;
        let message = format!("{session}: {}", notification.message);
        match notification.level {
            crate::control::NotifyLevel::Info => crate::pane::pty_events::notify_info(ctx, message),
            crate::control::NotifyLevel::Error => crate::pane::pty_events::notify_error(
                ctx,
                notification
                    .title
                    .unwrap_or_else(|| "Session notification".into()),
                message,
            ),
        };
    }
    if shown {
        Update::full()
    } else {
        Update::none()
    }
}
