//! Control commands a UI cannot serve itself, forwarded to the session server that owns them.
//!
//! A recording lives in the session server, next to the pane's PTY, so `record-*` sent to a UI's
//! control socket has nothing to act on here. Rather than refuse and send the caller off to find
//! `--session <NAME>`, the UI passes the request down the attachment it is about as an
//! [`crate::session::protocol::ClientMessage::AttachedControl`] and relays the server's answer.
//! The server keeps the decision: what it accepts on this path is its allowlist
//! ([`crate::session::server::attached_control_refusal`]), not this module's.

use std::sync::mpsc::Sender;

use tui_lipan::prelude::*;

use crate::AppRoot;
use crate::control::{ControlCommand, ControlErrorCode, ControlRequest, ControlResponse};
use crate::state::{AttachedReply, PendingAttachedControl, State};

/// Forward a `record-*` request to the session it is about.
///
/// A request from a shared pane goes to that pane's own session, found by the
/// [`crate::session::protocol::SESSION_INSTANCE_ENV`] it carries, whether this UI shows that
/// session or holds it in the background. A request from outside rozi goes to the session on
/// screen. A pane that cannot say which session it runs in is refused rather than guessed at.
///
/// `record-start` is pinned to the explicit target, the calling pane, or the focused pane of
/// that session. `record-stop` and `record-mark` without an id or target use the calling pane.
/// The server never reads `source_pane`, so a resolved pane id travels as `target`.
pub(crate) fn forward_recording(
    ctx: &mut Context<AppRoot>,
    mut request: ControlRequest,
    reply: Sender<ControlResponse>,
) -> Update {
    let routed = if let Some(provenance) = &request.extension {
        Err(ControlResponse::error(format!(
            "a session server cannot check whether extension `{}` is still active, so it does not record on an extension's behalf",
            provenance.id
        )))
    } else {
        route(&ctx.state, &request)
            .and_then(|epoch| pin_recording_target(&ctx.state, epoch, &mut request).map(|()| epoch))
    };
    match routed {
        Ok(epoch) => {
            request.source_pane = None;
            request.source_session = None;
            send_to_epoch(ctx, epoch, request, AttachedReply::Control(reply));
        }
        Err(response) => {
            let _ = reply.send(response);
        }
    }
    Update::none()
}

/// Forward `agents wait`, `agents prompt`, and the other agent commands only a session server
/// answers to the one that sees the agent.
///
/// The server watches every state change as it happens, so a wait cannot miss one between a read
/// and a re-read, and a prompt is checked and typed in one step. A pane id names a pane in the
/// session on screen, as it does for `agents list` and `agents get` on this endpoint; an exact
/// agent reference names its own session, current or in the background.
pub(crate) fn forward_agent(
    ctx: &mut Context<AppRoot>,
    mut request: ControlRequest,
    reply: Sender<ControlResponse>,
) -> Update {
    // These end at once, so that the extension was active when it asked is enough.
    if matches!(
        request.command,
        ControlCommand::AgentsAvailable
            | ControlCommand::AgentQuestion { .. }
            | ControlCommand::AgentSeen { .. }
            | ControlCommand::AgentResponse { .. }
            | ControlCommand::AgentResponses { .. }
    ) {
        request.extension = None;
    }
    let routed = if let Some(provenance) = &request.extension {
        Err(ControlResponse::error(format!(
            "a session server cannot check whether extension `{}` is still active, so it does not wait for or prompt an agent on an extension's behalf",
            provenance.id
        )))
    } else {
        agent_epoch(&ctx.state, &request.command)
    };
    match routed {
        Ok(epoch) => {
            request.source_pane = None;
            request.source_session = None;
            send_to_epoch(ctx, epoch, request, AttachedReply::Control(reply));
        }
        Err(response) => {
            let _ = reply.send(response);
        }
    }
    Update::none()
}

/// Forward an action request to the session it belongs to: the calling pane's own, or the session
/// on screen for a caller outside rozi.
///
/// The call ends with its caller: `caller` names it in a later [`caller_gone`].
pub(crate) fn forward_action(
    ctx: &mut Context<AppRoot>,
    mut request: ControlRequest,
    reply: Sender<ControlResponse>,
    caller: Option<u64>,
) -> Update {
    let routed = if let Some(provenance) = &request.extension {
        Err(ControlResponse::error_with(
            ControlErrorCode::NotPermitted,
            format!(
                "a session server cannot check whether extension `{}` is still active, so it does not run actions on its behalf; deploy the caller as a session service",
                provenance.id
            ),
        ))
    } else {
        route(&ctx.state, &request)
    };
    match routed {
        Ok(epoch) => {
            request.source_pane = None;
            request.source_session = None;
            send_watched(ctx, epoch, request, AttachedReply::Control(reply), caller);
        }
        Err(response) => {
            let _ = reply.send(response);
        }
    }
    Update::none()
}

/// A caller watched by [`forward_action`] hung up, so stop the call it started.
pub(crate) fn caller_gone(ctx: &mut Context<AppRoot>, caller: u64) -> Update {
    let state = &ctx.state;
    let started = state
        .pending_attached_controls
        .iter()
        .find(|(_, pending)| pending.caller == Some(caller));
    if let Some((&request_id, pending)) = started
        && let Some(client) = state
            .attachment_for_epoch(pending.epoch)
            .and_then(|attachment| attachment.session_client.as_ref())
    {
        client.cancel_attached_control(request_id);
    }
    Update::none()
}

/// Run a deployed action a person chose from the palette and tell them how it went.
pub(crate) fn run_palette_action(ctx: &mut Context<AppRoot>, id: String) -> Update {
    let epoch = ctx.state.runtime_epoch;
    let request = ControlRequest {
        command: ControlCommand::Invoke {
            action: id.clone(),
            args: serde_json::json!({}),
            timeout_ms: None,
        },
        source_pane: None,
        source_session: None,
        extension: None,
        caller_context: None,
        credential: None,
    };
    send_to_epoch(ctx, epoch, request, AttachedReply::PaletteAction(id));
    Update::none()
}

fn agent_epoch(
    state: &State,
    command: &ControlCommand,
) -> std::result::Result<u64, ControlResponse> {
    let Some(target) = command.routed_agent_target() else {
        return Ok(state.runtime_epoch);
    };
    let unbounded = match command {
        ControlCommand::AgentWait { timeout_ms, .. } => timeout_ms.is_none(),
        ControlCommand::AgentPrompt {
            wait, timeout_ms, ..
        } => wait.is_some() && timeout_ms.is_none(),
        _ => false,
    };
    // The UI holds the caller's connection for as long as the server holds the wait, so a wait
    // through it has to end on its own.
    if unbounded {
        return Err(ControlResponse::error_with(
            ControlErrorCode::InvalidArgument,
            "an agent wait needs a timeout",
        ));
    }
    let crate::control::AgentTarget::Ref(reference) = target else {
        return Ok(state.runtime_epoch);
    };
    std::iter::once((state.runtime_epoch, state.current()))
        .chain(
            state
                .background
                .iter()
                .map(|(&epoch, attachment)| (epoch, attachment)),
        )
        .find(|(_, attachment)| {
            attachment.session_instance.as_ref() == Some(&reference.pane.session_instance)
        })
        .map(|(epoch, _)| epoch)
        .ok_or_else(|| {
            ControlResponse::error_with(
                ControlErrorCode::StaleReference,
                "agent reference belongs to a session this rozi is not attached to",
            )
        })
}

/// The epoch of the attachment `request` is about: the calling pane's session, current or in the
/// background, or the one on screen for a caller outside every session.
pub(crate) fn route(
    state: &State,
    request: &ControlRequest,
) -> std::result::Result<u64, ControlResponse> {
    match (&request.source_session, request.source_pane) {
        (Some(instance), _) => std::iter::once((state.runtime_epoch, state.current()))
            .chain(
                state
                    .background
                    .iter()
                    .map(|(&epoch, attachment)| (epoch, attachment)),
            )
            .find(|(_, attachment)| attachment.session_instance.as_ref() == Some(instance))
            .map(|(epoch, _)| epoch)
            .ok_or_else(|| {
                ControlResponse::error_with(
                    ControlErrorCode::SessionNotAttached,
                    "the calling pane's session is not attached to this rozi; name it with --session <NAME>",
                )
            }),
        // A bare id names a pane in *some* namespace. Which one is exactly what is missing, and
        // the session on screen is only a guess: the caller may be a scratch or popup pane, or a
        // pane of a session this UI has since switched away from.
        (None, Some(id)) => Err(ControlResponse::error_with(
            ControlErrorCode::Unsupported,
            format!(
                "pane {id} does not say which session it runs in (a scratch or popup pane runs outside every session); name the session with --session <NAME>"
            ),
        )),
        (None, None) => Ok(state.runtime_epoch),
    }
}

fn pin_recording_target(
    state: &State,
    epoch: u64,
    request: &mut ControlRequest,
) -> std::result::Result<(), ControlResponse> {
    let source = request.source_pane;
    match &mut request.command {
        ControlCommand::RecordStart { target, follow, .. } => {
            if *follow {
                return Err(ControlResponse::error_with(
                    ControlErrorCode::InvalidArgument,
                    "foreground recording needs --session <NAME>; a UI cannot hold its caller open until the recording ends",
                ));
            }
            let Some(attachment) = state.attachment_for_epoch(epoch) else {
                return Err(ControlResponse::error_with(
                    ControlErrorCode::SessionNotAttached,
                    "this rozi is not attached to a session",
                ));
            };
            let id = match target.or(source) {
                Some(id) => id,
                // A caller outside every session uses the pane focused in this attachment.
                None if state.scratch_visible => {
                    return Err(ControlResponse::error_with(
                        ControlErrorCode::Unsupported,
                        "the focused pane is a scratch pane, which runs outside the session and cannot be recorded",
                    ));
                }
                None => attachment.focused_pane.ok_or_else(|| {
                    ControlResponse::error_with(
                        ControlErrorCode::TargetRequired,
                        "no target pane and no focused pane",
                    )
                })?,
            };
            // A session pane can share its number with a scratch or popup pane.
            let pane = attachment
                .workspaces
                .iter()
                .flat_map(|workspace| workspace.panes.iter())
                .find(|pane| pane.id == id);
            if pane.is_none_or(|pane| pane.closing) {
                return Err(ControlResponse::error_with(
                    ControlErrorCode::PaneNotFound,
                    format!("pane {id} not found"),
                ));
            }
            *target = Some(id);
        }
        ControlCommand::RecordStop { id, target }
        | ControlCommand::RecordMark { id, target, .. }
            if id.is_none() && target.is_none() =>
        {
            *target = source;
        }
        _ => {}
    }
    Ok(())
}

/// Send a UI action down the current attachment, holding its reply for on-screen feedback.
pub(crate) fn send(ctx: &mut Context<AppRoot>, request: ControlRequest, reply: AttachedReply) {
    let epoch = ctx.state.runtime_epoch;
    send_to_epoch(ctx, epoch, request, reply);
}

/// Send a request down attachment `epoch`, holding its reply until the server answers.
pub(super) fn send_to_epoch(
    ctx: &mut Context<AppRoot>,
    epoch: u64,
    request: ControlRequest,
    reply: AttachedReply,
) {
    send_watched(ctx, epoch, request, reply, None);
}

fn send_watched(
    ctx: &mut Context<AppRoot>,
    epoch: u64,
    request: ControlRequest,
    reply: AttachedReply,
    caller: Option<u64>,
) {
    let state = &mut ctx.state;
    forget_orphans(state);
    let Some((client, session)) = state.attachment_for_epoch(epoch).and_then(|attachment| {
        let client = attachment.session_client.clone()?;
        Some((client, attachment.session_name.clone().unwrap_or_default()))
    }) else {
        answer(
            ctx,
            epoch,
            reply,
            ControlResponse::error_with(
                ControlErrorCode::SessionNotAttached,
                "this rozi is not attached to a session",
            ),
        );
        return;
    };
    if let Some(capability) = request.command.required_session_capability()
        && let Err(refusal) = crate::session::headless::check_session_capability(
            &session,
            client.capabilities(),
            client.server_version(),
            capability,
        )
    {
        let refusal =
            ControlResponse::error_with(ControlErrorCode::Unsupported, refusal.to_string());
        answer(ctx, epoch, reply, refusal);
        return;
    }
    let request_id = state.next_attached_control_request_id;
    state.next_attached_control_request_id = request_id.wrapping_add(1).max(1);
    state.pending_attached_controls.insert(
        request_id,
        PendingAttachedControl {
            epoch,
            reply,
            caller,
        },
    );
    client.attached_control(request_id, request);
}

/// Relay a session server's answer to the request it belongs to.
pub(crate) fn result(
    ctx: &mut Context<AppRoot>,
    epoch: u64,
    request_id: u64,
    response: ControlResponse,
) -> Update {
    let state = &mut ctx.state;
    if state
        .pending_attached_controls
        .get(&request_id)
        .is_some_and(|pending| pending.epoch == epoch)
        && let Some(pending) = state.pending_attached_controls.remove(&request_id)
    {
        return answer(ctx, epoch, pending.reply, response);
    }
    Update::none()
}

fn answer(
    ctx: &mut Context<AppRoot>,
    epoch: u64,
    reply: AttachedReply,
    response: ControlResponse,
) -> Update {
    match reply {
        AttachedReply::Control(reply) => {
            let _ = reply.send(response);
            Update::none()
        }
        AttachedReply::LoadLinks {
            reply,
            workspace,
            before,
        } => crate::ops::linked_store::loaded(ctx, epoch, reply, workspace, before, response),
        AttachedReply::Action(action) => {
            crate::ops::recording::answered(ctx, epoch, action, response)
        }
        AttachedReply::PaletteAction(id) => {
            if response.ok {
                crate::pane::pty_events::notify_info(ctx, format!("`{id}` finished"));
            } else {
                crate::pane::pty_events::notify_error(
                    ctx,
                    id,
                    response.error.unwrap_or_else(|| "the action failed".into()),
                );
            }
            Update::full()
        }
        AttachedReply::Transfer { session, follow } => {
            crate::ops::transfer::answered(ctx, epoch, session, follow, response)
        }
        AttachedReply::Sharing(kind) => crate::ops::sharing::answered(ctx, epoch, kind, response),
        AttachedReply::AgentRequestText { id, updated_at } => {
            crate::ops::agent_conversations::text_arrived(ctx, epoch, id, updated_at, response)
        }
        AttachedReply::AgentRequestsHistory => {
            crate::ops::agent_conversations::history_arrived(ctx, epoch, response)
        }
        AttachedReply::LaunchableAgents => {
            crate::ops::context_menu::agents::arrived(ctx, epoch, response)
        }
    }
}

/// Answer every request still waiting on attachment `epoch`, which will now never reply.
///
/// This UI's own recording commands go unanswered: the attachment ending says more on screen than
/// a toast per command lost with it.
pub(crate) fn fail_epoch(state: &mut State, epoch: u64, message: &str) {
    let before = state.pending_recording_toggles.len();
    state
        .pending_recording_toggles
        .retain(|(pending_epoch, _), _| *pending_epoch != epoch);
    if state.pending_recording_toggles.len() != before {
        state.commands_dirty = true;
    }
    let ended = state
        .pending_attached_controls
        .iter()
        .filter_map(|(&id, pending)| (pending.epoch == epoch).then_some(id))
        .collect::<Vec<_>>();
    for id in ended {
        if let Some(PendingAttachedControl {
            reply: AttachedReply::Control(reply) | AttachedReply::LoadLinks { reply, .. },
            ..
        }) = state.pending_attached_controls.remove(&id)
        {
            let _ = reply.send(ControlResponse::error_with(
                ControlErrorCode::SessionNotConnected,
                message,
            ));
        }
    }
}

/// Answer requests whose attachment is gone without a disconnect to say so, such as one replaced
/// by a session switch.
pub(crate) fn forget_orphans(state: &mut State) {
    let gone = state
        .pending_attached_controls
        .values()
        .map(|pending| pending.epoch)
        .filter(|&epoch| state.attachment_for_epoch(epoch).is_none())
        .collect::<Vec<_>>();
    for epoch in gone {
        fail_epoch(
            state,
            epoch,
            "the session attachment ended before answering",
        );
    }
    let mut agent_replies = std::mem::take(&mut state.pending_agent_report_replies);
    reap_orphaned_pending_replies(
        &mut agent_replies,
        |epoch| state.attachment_for_epoch(epoch).is_none(),
        "the session attachment ended before acknowledging agent report",
    );
    state.pending_agent_report_replies = agent_replies;
    let mut mouse_replies = std::mem::take(&mut state.pending_send_mouse_replies);
    reap_orphaned_pending_replies(
        &mut mouse_replies,
        |epoch| state.attachment_for_epoch(epoch).is_none(),
        "the session attachment ended before answering send-mouse",
    );
    state.pending_send_mouse_replies = mouse_replies;
}

fn reap_orphaned_pending_replies(
    replies: &mut std::collections::HashMap<u64, crate::state::PendingAgentReportReply>,
    is_gone: impl Fn(u64) -> bool,
    message: &str,
) {
    let gone: Vec<u64> = replies
        .iter()
        .filter_map(|(&id, pending)| {
            pending
                .origin_epoch
                .filter(|&origin| is_gone(origin))
                .map(|_| id)
        })
        .collect();
    for id in gone {
        if let Some(pending) = replies.remove(&id) {
            let _ = pending.reply.send(ControlResponse::error_with(
                ControlErrorCode::SessionNotConnected,
                message,
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use tui_lipan::TestBackend;

    use crate::control::{ControlEnvelope, ControlRequest};
    use crate::session::client::{ClientOutbound, SessionClient};
    use crate::session::protocol::{ClientMessage, SessionInstanceId};

    use super::*;
    use tui_lipan::FloatRect;

    fn start(follow: bool) -> ControlCommand {
        ControlCommand::RecordStart {
            target: None,
            output: Some("/tmp/pane.rozirec".into()),
            max_fps: None,
            duration_ms: None,
            max_bytes: None,
            force: false,
            follow,
        }
    }

    fn ask(
        backend: &mut TestBackend<AppRoot>,
        command: ControlCommand,
    ) -> mpsc::Receiver<ControlResponse> {
        ask_from(backend, command, None, None)
    }

    /// Ask as a pane would: `ROZI_PANE` and `ROZI_SESSION_INSTANCE`.
    fn ask_from(
        backend: &mut TestBackend<AppRoot>,
        command: ControlCommand,
        source_pane: Option<crate::pane::id::PaneId>,
        source_session: Option<&str>,
    ) -> mpsc::Receiver<ControlResponse> {
        let (reply, response) = mpsc::channel();
        backend
            .dispatch(crate::Msg::ControlRequest(ControlEnvelope {
                request: ControlRequest {
                    command,
                    source_pane,
                    source_session: source_session.map(SessionInstanceId::for_test),
                    extension: None,
                    caller_context: None,
                    credential: None,
                },
                reply,
                worker: None,
                caller: None,
            }))
            .expect("dispatch a record request");
        response
    }

    fn attach(attachment: &mut crate::state::Attachment, client: SessionClient, instance: &str) {
        attachment.session_attached = true;
        attachment.session_client = Some(client);
        attachment.session_instance = Some(SessionInstanceId::for_test(instance));
    }

    fn code(response: &mpsc::Receiver<ControlResponse>) -> Option<ControlErrorCode> {
        response.try_recv().expect("answered at once").code
    }

    fn forwarded(outbound: &mpsc::Receiver<ClientOutbound>) -> Vec<(u64, ControlRequest)> {
        outbound
            .try_iter()
            .filter_map(|message| match message {
                ClientOutbound::Control(ClientMessage::AttachedControl {
                    request_id,
                    request,
                }) => Some((request_id, request)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn linked_load_waits_for_the_host_and_never_redirects_or_replaces_new_edits() {
        use crate::control::{LinkedAction, LinkedPaneRef, LinkedTarget};
        crate::test_support::on_large_stack(|| {
            let _guard = crate::test_support::lock_persisted_state();
            let _reset = crate::test_support::empty_persisted_state();
            let mut backend = TestBackend::new(AppRoot::default());
            *backend.state_mut().current_mut() = crate::state::Attachment::new();
            let (client, outbound) = SessionClient::test_channel();
            attach(backend.state_mut().current_mut(), client, "current");
            let epoch = backend.state().runtime_epoch;
            let load = || ControlCommand::Linked {
                operation: LinkedAction::Load {
                    name: "work".into(),
                },
            };
            let link = LinkedPaneRef {
                session_instance: SessionInstanceId::for_test("other"),
                pane_id: 1,
                generation: 2,
                launch: 7,
            };
            let answer = |request_id| crate::Msg::SessionAttachedControlResult {
                epoch,
                request_id,
                response: ControlResponse::ok(serde_json::json!({"links":[link]})),
            };
            let reply = ask(&mut backend, load());
            let [(id, _)] = forwarded(&outbound).try_into().unwrap();
            backend.dispatch(answer(id)).unwrap();
            assert!(reply.try_recv().unwrap().ok);
            assert!(backend.state().linked_screen(&link).is_err());
            let mut reopened = TestBackend::new(AppRoot::default());
            let list = ask(
                &mut reopened,
                ControlCommand::Linked {
                    operation: LinkedAction::List,
                },
            );
            assert_eq!(
                list.try_recv().unwrap().data,
                Some(serde_json::json!({"links":[link], "visible":false}))
            );
            let reply = ask(&mut backend, load());
            let [(id, _)] = forwarded(&outbound).try_into().unwrap();
            backend.state_mut().current_mut().active_workspace = 1;
            backend.dispatch(answer(id)).unwrap();
            assert_eq!(code(&reply), Some(ControlErrorCode::Conflict));
            assert!(!backend.state().has_linked_panes());
            backend.state_mut().current_mut().active_workspace = 0;
            let reply = ask(&mut backend, load());
            let [(id, _)] = forwarded(&outbound).try_into().unwrap();
            let remove = ControlCommand::Linked {
                operation: LinkedAction::Remove {
                    reference: link.clone(),
                },
            };
            assert!(ask(&mut backend, remove).try_recv().unwrap().ok);
            assert!(backend.state().focused_pane().is_none());
            backend.dispatch(answer(id)).unwrap();
            assert_eq!(code(&reply), Some(ControlErrorCode::Conflict));
            assert!(backend.state().linked.links.is_empty());
            let add = ControlCommand::Linked {
                operation: LinkedAction::Add {
                    target: LinkedTarget::Reference(link),
                },
            };
            assert_eq!(
                code(&ask(&mut backend, add)),
                Some(ControlErrorCode::StaleReference)
            );
        });
    }

    #[test]
    fn transfer_forwards_the_launch_of_the_shared_pane_on_screen() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(AppRoot::default());
            let (client, outbound) = SessionClient::test_channel();
            let state = backend.state_mut();
            attach(state.current_mut(), client, "source");
            let pane = &mut state.current_mut().workspaces[0].panes[0];
            pane.pty_generation = 14;
            pane.link_launch = Some(9);
            let target = pane.id;
            let command = ControlCommand::TransferPane {
                target,
                session: "other".into(),
                workspace: 4,
                reference: None,
            };
            let _waiting = ask(&mut backend, command);
            let [(_, request)] = forwarded(&outbound).try_into().unwrap();
            assert!(matches!(request.command,
                ControlCommand::TransferPane { target: id, reference: Some(crate::control::LinkedPaneRef { generation: 14, launch: 9, .. }), workspace: 4, .. } if id == target));
        });
    }

    /// Sessions outlive an update, so a new UI often shows one whose server is older.
    #[test]
    fn a_read_reaches_only_a_server_that_knows_it_and_an_extension_may_ask() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(AppRoot::default());
            backend.state_mut().extension_generations = [("demo".into(), "1".into())].into();
            let target = crate::control::AgentTarget::Pane(3);
            let question = ControlCommand::AgentQuestion {
                target: target.clone(),
            };
            let replies = ControlCommand::AgentResponses {
                target,
                limit: None,
            };
            let read = |backend: &mut TestBackend<AppRoot>, command: &ControlCommand| {
                let (reply, response) = mpsc::channel();
                let request = ControlRequest {
                    command: command.clone(),
                    source_pane: None,
                    source_session: None,
                    extension: Some(crate::control::ExtensionProvenance {
                        id: "demo".into(),
                        generation: "1".into(),
                    }),
                    caller_context: None,
                    credential: None,
                };
                backend
                    .dispatch(crate::Msg::ControlRequest(ControlEnvelope {
                        request,
                        reply,
                        worker: None,
                        caller: None,
                    }))
                    .unwrap();
                response
            };
            let (client, outbound) = SessionClient::test_channel();
            let old = client.clone().with_capabilities(Default::default());
            attach(backend.state_mut().current_mut(), old, "current");
            let refused = read(&mut backend, &question).try_recv().unwrap();
            assert_eq!(refused.code, Some(ControlErrorCode::Unsupported));
            assert!(
                refused
                    .error
                    .unwrap()
                    .contains("needs this session on rozi")
            );
            assert!(forwarded(&outbound).is_empty());

            attach(backend.state_mut().current_mut(), client, "current");
            for command in [question, replies] {
                read(&mut backend, &command);
                let sent = forwarded(&outbound);
                assert_eq!(sent.len(), 1, "{command:?}");
                assert_eq!(sent[0].1.extension, None);
            }
        });
    }

    #[test]
    fn a_watched_action_caller_hanging_up_cancels_only_its_own_call() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(AppRoot::default());
            let (client, outbound) = SessionClient::test_channel();
            attach(backend.state_mut().current_mut(), client, "current");
            let epoch = backend.state().runtime_epoch;
            let invoke = |caller| {
                crate::Msg::ControlRequest(ControlEnvelope {
                    request: ControlRequest {
                        command: ControlCommand::Invoke {
                            action: "demo.wait".into(),
                            args: serde_json::json!({}),
                            timeout_ms: None,
                        },
                        source_pane: None,
                        source_session: None,
                        extension: None,
                        caller_context: None,
                        credential: None,
                    },
                    reply: mpsc::channel().0,
                    worker: None,
                    caller: Some(caller),
                })
            };
            backend.dispatch(invoke(1)).unwrap();
            backend.dispatch(invoke(2)).unwrap();
            let [(first, _), (second, _)] = forwarded(&outbound).try_into().unwrap();

            backend
                .dispatch(crate::Msg::ControlCallerGone { caller: 2 })
                .unwrap();
            let cancelled: Vec<_> = outbound
                .try_iter()
                .filter_map(|message| match message {
                    ClientOutbound::Control(ClientMessage::CancelAttachedControl {
                        request_id,
                    }) => Some(request_id),
                    _ => None,
                })
                .collect();
            assert_eq!(cancelled, [second]);
            assert!(
                backend
                    .state()
                    .pending_attached_controls
                    .contains_key(&first),
                "the other call keeps waiting"
            );

            backend
                .dispatch(crate::Msg::SessionAttachedControlResult {
                    epoch,
                    request_id: second,
                    response: ControlResponse::empty(),
                })
                .unwrap();
            backend
                .dispatch(crate::Msg::ControlCallerGone { caller: 2 })
                .unwrap();
            assert_eq!(
                outbound.try_iter().count(),
                0,
                "a caller of a finished call has nothing left to cancel"
            );
        });
    }

    #[test]
    fn caller_context_distinguishes_the_displayed_and_background_sessions() {
        crate::test_support::on_large_stack(|| {
            crate::test_support::isolate_user_dirs();
            let mut backend = TestBackend::new(AppRoot::default());
            backend.state_mut().current_mut().session_instance =
                Some(SessionInstanceId::for_test("screen"));
            let background = crate::state::Attachment {
                session_instance: Some(SessionInstanceId::for_test("caller")),
                ..Default::default()
            };
            backend.state_mut().background.insert(99, background);
            let response = ask_from(
                &mut backend,
                ControlCommand::Context,
                Some(3),
                Some("caller"),
            )
            .try_recv()
            .unwrap();
            let data = response.data.unwrap();
            assert_eq!(data["displayed_session"], "screen");
            assert!(
                data["held_sessions"]
                    .as_array()
                    .unwrap()
                    .contains(&serde_json::json!("caller"))
            );
            assert!(
                data.get("pane").is_none(),
                "a UI does not verify environment hints as caller identity"
            );
        });
    }

    #[test]
    fn a_record_request_goes_to_the_session_pinned_to_a_pane_and_its_answer_comes_back() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(AppRoot::default());
            let (client, outbound) = SessionClient::test_channel();
            let (epoch, focused) = {
                let state = backend.state_mut();
                state.current_mut().session_attached = true;
                state.current_mut().session_client = Some(client);
                (state.runtime_epoch, state.focused_pane().unwrap())
            };

            let response = ask(&mut backend, start(false));
            let [(request_id, request)] = forwarded(&outbound).try_into().unwrap();
            let ControlCommand::RecordStart { target, .. } = request.command else {
                panic!("expected the start to be forwarded");
            };
            assert_eq!(target, Some(focused), "the server is told which pane");
            assert!(response.try_recv().is_err(), "held for the server's answer");

            let answer = |epoch, request_id| crate::Msg::SessionAttachedControlResult {
                epoch,
                request_id,
                response: ControlResponse::empty(),
            };
            backend.dispatch(answer(epoch + 1, request_id)).unwrap();
            assert!(
                response.try_recv().is_err(),
                "another attachment's answer is not this one"
            );
            backend.dispatch(answer(epoch, request_id)).unwrap();
            assert!(response.try_recv().unwrap().ok);

            let stop = ask(
                &mut backend,
                ControlCommand::RecordStop {
                    id: None,
                    target: None,
                },
            );
            assert_eq!(forwarded(&outbound).len(), 1);
            backend
                .dispatch(crate::Msg::SessionDisconnected {
                    epoch,
                    name: String::new(),
                })
                .unwrap();
            assert_eq!(
                stop.try_recv().unwrap().code,
                Some(ControlErrorCode::SessionNotConnected),
                "a dropped session answers what it left pending"
            );
            assert!(backend.state().pending_attached_controls.is_empty());
        });
    }

    #[test]
    fn an_agent_wait_goes_to_the_session_on_screen_and_needs_a_deadline() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(AppRoot::default());
            let (client, outbound) = SessionClient::test_channel();
            attach(backend.state_mut().current_mut(), client, "current");
            let wait = |timeout_ms| ControlCommand::AgentWait {
                target: crate::control::AgentTarget::Pane(3),
                until: crate::control::AgentWaitCondition::Quiescent,
                timeout_ms,
            };

            let unbounded = ask_from(&mut backend, wait(None), Some(1), Some("current"));
            assert_eq!(code(&unbounded), Some(ControlErrorCode::InvalidArgument));
            assert!(forwarded(&outbound).is_empty());

            let response = ask_from(&mut backend, wait(Some(30_000)), Some(1), Some("current"));
            let [(_, request)] = forwarded(&outbound).try_into().unwrap();
            assert_eq!(request.command, wait(Some(30_000)));
            assert_eq!(
                (request.source_pane, request.source_session),
                (None, None),
                "the server reads explicit targets only"
            );
            assert!(response.try_recv().is_err(), "held for the server's answer");
        });
    }

    #[test]
    fn an_agent_reference_from_an_unattached_session_is_refused() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(AppRoot::default());
            let (client, outbound) = SessionClient::test_channel();
            attach(backend.state_mut().current_mut(), client, "current");
            let reference = crate::session::protocol::AgentRef {
                pane: crate::session::protocol::PaneRef {
                    session_instance: SessionInstanceId::for_test("elsewhere"),
                    pane_id: 3,
                    generation: 1,
                },
                incarnation: 1,
                slot: None,
            };
            let response = ask(
                &mut backend,
                ControlCommand::AgentPrompt {
                    result: false,
                    target: crate::control::AgentTarget::Ref(reference),
                    prompt: "hi".into(),
                    wait: None,
                    timeout_ms: None,
                    capture: None,
                    allow_working: false,
                },
            );
            assert_eq!(code(&response), Some(ControlErrorCode::StaleReference));
            assert!(forwarded(&outbound).is_empty());
        });
    }

    #[test]
    fn agent_hooks_follow_the_calling_session_after_switching_away() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(AppRoot::default());
            let (background_client, background_outbound) = SessionClient::test_channel();
            let (current_client, current_outbound) = SessionClient::test_channel();
            let pane = backend.state().focused_pane().unwrap();
            {
                let state = backend.state_mut();
                attach(state.current_mut(), background_client, "background");
                state.current_mut().workspaces[0].panes[0].pty_generation = 9;
                let mut background = std::mem::take(state.current_mut());
                background.epoch = 4;
                state.background.insert(4, background);
                state.runtime_epoch = 5;
                attach(state.current_mut(), current_client, "current");
                state.current_mut().workspaces[0]
                    .panes
                    .push(crate::state::Pane::new(pane, 100, Default::default()));
            }
            let commands = [
                ControlCommand::AgentReport {
                    response: None,
                    target: None,
                    agent: "claude".into(),
                    integration: "hook-token".into(),
                    state: crate::session::protocol::AgentState::Working,
                    reason: None,
                    native_session: Some("native-id".into()),
                    seq: 1,
                    unless_quiet: None,
                    ended: false,
                },
                ControlCommand::AgentRelease {
                    target: None,
                    integration: "hook-token".into(),
                    seq: 2,
                },
            ];
            for command in commands {
                let response = ask_from(&mut backend, command, Some(pane), Some("background"));
                let reports = background_outbound
                    .try_iter()
                    .filter_map(|message| match message {
                        ClientOutbound::Control(ClientMessage::ReportAgent {
                            request_id,
                            pane_id,
                            generation,
                            local,
                            ..
                        }) => Some((request_id, pane_id, generation, local)),
                        _ => None,
                    })
                    .collect::<Vec<_>>();
                let [(request_id, pane_id, generation, local)] = reports.try_into().unwrap();
                assert_eq!((pane_id, generation, local), (pane, 9, false));
                assert_eq!(
                    backend.state().pending_agent_report_replies[&request_id].origin_epoch,
                    Some(4)
                );
                backend
                    .dispatch(crate::Msg::SessionAgentReportResult {
                        epoch: 4,
                        request_id,
                        response: ControlResponse::empty(),
                    })
                    .unwrap();
                assert!(response.try_recv().unwrap().ok);
            }
            assert!(!current_outbound.try_iter().any(|message| matches!(
                message,
                ClientOutbound::Control(ClientMessage::ReportAgent { .. })
            )));
            let unknown = ask_from(
                &mut backend,
                ControlCommand::AgentRelease {
                    target: None,
                    integration: "hook-token".into(),
                    seq: 3,
                },
                Some(pane),
                Some("detached"),
            );
            assert_eq!(code(&unknown), Some(ControlErrorCode::SessionNotAttached));
        });
    }

    #[test]
    fn forget_orphans_reaps_replies_for_gone_attachments_and_keeps_live_ones() {
        let mut state = State::new(
            crate::config::Config::default(),
            tui_lipan::Theme::default(),
        );
        let live_epoch = state.runtime_epoch;
        let gone_epoch = live_epoch + 99;

        let (gone_mouse_tx, gone_mouse_rx) = mpsc::channel();
        let (live_mouse_tx, live_mouse_rx) = mpsc::channel();
        let (scratch_mouse_tx, scratch_mouse_rx) = mpsc::channel();
        state.pending_send_mouse_replies.insert(
            1,
            crate::state::PendingAgentReportReply {
                origin_epoch: Some(gone_epoch),
                reply: gone_mouse_tx,
            },
        );
        state.pending_send_mouse_replies.insert(
            2,
            crate::state::PendingAgentReportReply {
                origin_epoch: Some(live_epoch),
                reply: live_mouse_tx,
            },
        );
        state.pending_send_mouse_replies.insert(
            3,
            crate::state::PendingAgentReportReply {
                origin_epoch: None,
                reply: scratch_mouse_tx,
            },
        );

        let (gone_agent_tx, gone_agent_rx) = mpsc::channel();
        let (live_agent_tx, live_agent_rx) = mpsc::channel();
        state.pending_agent_report_replies.insert(
            10,
            crate::state::PendingAgentReportReply {
                origin_epoch: Some(gone_epoch),
                reply: gone_agent_tx,
            },
        );
        state.pending_agent_report_replies.insert(
            11,
            crate::state::PendingAgentReportReply {
                origin_epoch: Some(live_epoch),
                reply: live_agent_tx,
            },
        );

        forget_orphans(&mut state);

        assert_eq!(
            code(&gone_mouse_rx),
            Some(ControlErrorCode::SessionNotConnected)
        );
        assert_eq!(
            code(&gone_agent_rx),
            Some(ControlErrorCode::SessionNotConnected)
        );
        assert!(live_mouse_rx.try_recv().is_err());
        assert!(scratch_mouse_rx.try_recv().is_err());
        assert!(live_agent_rx.try_recv().is_err());
        assert!(!state.pending_send_mouse_replies.contains_key(&1));
        assert!(state.pending_send_mouse_replies.contains_key(&2));
        assert!(state.pending_send_mouse_replies.contains_key(&3));
        assert!(!state.pending_agent_report_replies.contains_key(&10));
        assert!(state.pending_agent_report_replies.contains_key(&11));
    }

    #[test]
    fn a_stop_or_a_mark_run_inside_a_pane_names_that_pane() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(AppRoot::default());
            let (client, outbound) = SessionClient::test_channel();
            {
                let state = backend.state_mut();
                attach(state.current_mut(), client, "a");
            }
            let from_pane = |command| {
                crate::Msg::ControlRequest(ControlEnvelope {
                    request: ControlRequest {
                        command,
                        source_pane: Some(7),
                        source_session: Some(SessionInstanceId::for_test("a")),
                        extension: None,
                        caller_context: None,
                        credential: None,
                    },
                    reply: mpsc::channel().0,
                    worker: None,
                    caller: None,
                })
            };
            let commands = [
                ControlCommand::RecordStop {
                    id: None,
                    target: None,
                },
                ControlCommand::RecordMark {
                    label: "x".into(),
                    id: None,
                    target: None,
                },
                ControlCommand::RecordStop {
                    id: Some(3),
                    target: None,
                },
            ];
            for command in commands {
                backend.dispatch(from_pane(command)).unwrap();
            }
            let targets = forwarded(&outbound)
                .into_iter()
                .map(|(_, request)| match request.command {
                    ControlCommand::RecordStop { id, target }
                    | ControlCommand::RecordMark { id, target, .. } => (id, target),
                    other => panic!("unexpected {other:?}"),
                })
                .collect::<Vec<_>>();
            assert_eq!(
                targets,
                [(None, Some(7)), (None, Some(7)), (Some(3), None)],
                "a named recording is not narrowed to the caller's pane"
            );
        });
    }

    #[test]
    fn a_record_request_the_session_could_not_take_never_leaves_the_ui() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(AppRoot::default());
            let refused = ask(&mut backend, ControlCommand::RecordList);
            assert_eq!(
                refused.try_recv().unwrap().code,
                Some(ControlErrorCode::SessionNotAttached)
            );

            let (client, outbound) = SessionClient::test_channel();
            {
                let state = backend.state_mut();
                state.current_mut().session_attached = true;
                state.current_mut().session_client = Some(client);
            }
            let foreground = ask(&mut backend, start(true));
            assert_eq!(
                foreground.try_recv().unwrap().code,
                Some(ControlErrorCode::InvalidArgument)
            );
            let (reply, missing) = mpsc::channel();
            backend
                .dispatch(crate::Msg::ControlRequest(ControlEnvelope {
                    request: ControlRequest {
                        command: ControlCommand::RecordStart {
                            target: Some(999),
                            output: Some("/tmp/pane.rozirec".into()),
                            max_fps: None,
                            duration_ms: None,
                            max_bytes: None,
                            force: false,
                            follow: false,
                        },
                        source_pane: None,
                        source_session: None,
                        extension: None,
                        caller_context: None,
                        credential: None,
                    },
                    reply,
                    worker: None,
                    caller: None,
                }))
                .unwrap();
            assert_eq!(
                missing.try_recv().unwrap().code,
                Some(ControlErrorCode::PaneNotFound)
            );
            assert!(forwarded(&outbound).is_empty());
        });
    }

    /// Session A's pane 1 keeps running after the UI switches to session B, which has a pane 1 of
    /// its own. What A's pane asks for is A's business, not whatever is on screen.
    #[test]
    fn a_pane_in_a_background_session_is_answered_by_its_own_session() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(AppRoot::default());
            let (client_a, outbound_a) = SessionClient::test_channel();
            let (client_b, outbound_b) = SessionClient::test_channel();
            let (epoch_a, pane) = {
                let state = backend.state_mut();
                let epoch_a = state.runtime_epoch;
                let pane = state.focused_pane().unwrap();
                attach(state.current_mut(), client_a, "a");
                let mut b = crate::state::fresh_default_attachment(&state.config);
                attach(&mut b, client_b, "b");
                state.park_current(epoch_a, b);
                state.runtime_epoch = state.mint_attachment_id();
                assert_eq!(state.focused_pane(), Some(pane), "B has a pane {pane} too");
                (epoch_a, pane)
            };

            let response = ask_from(&mut backend, start(false), Some(pane), Some("a"));
            assert!(forwarded(&outbound_b).is_empty(), "B is only on screen");
            let [(request_id, request)] = forwarded(&outbound_a).try_into().unwrap();
            assert!(
                matches!(request.command, ControlCommand::RecordStart { target: Some(id), .. } if id == pane)
            );
            assert_eq!(request.source_session, None, "the server never reads it");
            backend
                .dispatch(crate::Msg::SessionAttachedControlResult {
                    epoch: epoch_a,
                    request_id,
                    response: ControlResponse::empty(),
                })
                .unwrap();
            assert!(response.try_recv().unwrap().ok);

            let _stop = ask_from(
                &mut backend,
                ControlCommand::RecordStop {
                    id: None,
                    target: None,
                },
                Some(pane),
                Some("a"),
            );
            assert_eq!(
                forwarded(&outbound_a).len(),
                1,
                "stop follows the caller too"
            );
            assert!(forwarded(&outbound_b).is_empty());

            let elsewhere = ask_from(
                &mut backend,
                ControlCommand::RecordList,
                Some(pane),
                Some("c"),
            );
            assert_eq!(code(&elsewhere), Some(ControlErrorCode::SessionNotAttached));
            let unnamed = ask_from(&mut backend, ControlCommand::RecordList, Some(pane), None);
            assert_eq!(
                code(&unnamed),
                Some(ControlErrorCode::Unsupported),
                "a bare pane id is not guessed onto the session on screen"
            );
            assert!(forwarded(&outbound_a).is_empty() && forwarded(&outbound_b).is_empty());

            let outside = ask(&mut backend, ControlCommand::RecordList);
            assert!(outside.try_recv().is_err(), "held for B's answer");
            assert_eq!(
                forwarded(&outbound_b).len(),
                1,
                "no pane asking means the screen"
            );
        });
    }

    #[test]
    fn a_scratch_pane_with_the_same_number_does_not_hide_the_session_pane() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(AppRoot::default());
            let (client, outbound) = SessionClient::test_channel();
            let shared = {
                let state = backend.state_mut();
                attach(state.current_mut(), client, "a");
                let shared = state.focused_pane().unwrap();
                state.scratch.panes.push(crate::state::Pane::new(
                    shared,
                    100,
                    FloatRect::default(),
                ));
                shared
            };

            let (reply, _response) = mpsc::channel();
            backend
                .dispatch(crate::Msg::ControlRequest(ControlEnvelope {
                    request: ControlRequest {
                        command: ControlCommand::RecordStart {
                            target: Some(shared),
                            output: Some("/tmp/pane.rozirec".into()),
                            max_fps: None,
                            duration_ms: None,
                            max_bytes: None,
                            force: false,
                            follow: false,
                        },
                        source_pane: None,
                        source_session: None,
                        extension: None,
                        caller_context: None,
                        credential: None,
                    },
                    reply,
                    worker: None,
                    caller: None,
                }))
                .unwrap();
            let [(_, request)] = forwarded(&outbound).try_into().unwrap();
            assert!(
                matches!(request.command, ControlCommand::RecordStart { target: Some(id), .. } if id == shared)
            );

            {
                let state = backend.state_mut();
                state.scratch_visible = true;
                state.scratch.focused_pane = Some(shared);
            }
            let focused_scratch = ask(&mut backend, start(false));
            assert_eq!(
                code(&focused_scratch),
                Some(ControlErrorCode::Unsupported),
                "focus on the scratch pane is not focus on session pane {shared}"
            );
            assert!(forwarded(&outbound).is_empty());
        });
    }
}
