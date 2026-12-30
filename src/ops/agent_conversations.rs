//! The Agent conversations view: the conversations between the session's agents, and one of them
//! read as a transcript.

use tui_lipan::prelude::*;

use crate::app::AppRoot;
use crate::control::{
    AgentRequestInfo, AgentRequestList, ControlCommand, ControlRequest, ControlResponse,
};
use crate::pane::id::PaneId;
use crate::state::{AgentConversationsState, AttachedReply, RequestText, TranscriptMessage};
use crate::view::agent_requests::{conversation_requests, conversations, requests, transcript};

fn default_selected(state: &crate::state::State) -> Option<String> {
    let listed = conversations(conversation_requests(state));
    listed
        .iter()
        .find(|conversation| conversation.waiting())
        .or_else(|| listed.first())
        .map(|conversation| conversation.id.to_string())
}

pub(crate) fn open(ctx: &mut Context<AppRoot>) -> Update {
    // Land on the newest conversation still waiting, else the newest one at all.
    let selected = default_selected(&ctx.state);
    ctx.state.agent_conversations = Some(AgentConversationsState::new(selected));
    ctx.state.commands_dirty = true;
    fetch_texts(ctx);
    fetch_history(ctx);
    request_focus(ctx);
    Update::full()
}

pub(crate) fn close(ctx: &mut Context<AppRoot>) -> Update {
    if ctx.state.agent_conversations.take().is_none() {
        return Update::none();
    }
    ctx.state.commands_dirty = true;
    if ctx.state.is_launcher() {
        return Update::full();
    }
    crate::ops::focus::request_current_pane_focus(ctx);
    Update::full()
}

/// Focus whichever of the list or the transcript is showing.
pub(crate) fn request_focus(ctx: &mut Context<AppRoot>) {
    crate::ops::focus::request_agent_conversations_focus(ctx);
}

pub(crate) fn query_changed(ctx: &mut Context<AppRoot>, query: String) -> Update {
    if let Some(view) = ctx.state.agent_conversations.as_mut() {
        if view.input.text() != query {
            view.pending_request = None;
        }
        view.input.set_text(query);
    }
    Update::full()
}

pub(crate) fn select(ctx: &mut Context<AppRoot>, conversation: String) -> Update {
    if let Some(view) = ctx.state.agent_conversations.as_mut() {
        if view.selected.is_some() && view.selected.as_deref() != Some(conversation.as_str()) {
            view.pending_request = None;
        }
        view.selected = Some(conversation);
    }
    Update::full()
}

/// Open the view on the transcript of the conversation request `id` is in, at that request.
///
/// Always fetches the server's full retained history so the transcript includes messages past the
/// broadcast cap. When `id` is not in the broadcast summaries, the view waits for retained history
/// to resolve it before falling back to the conversation list.
pub(crate) fn open_request(ctx: &mut Context<AppRoot>, id: String) -> Update {
    let mut view = AgentConversationsState::new(default_selected(&ctx.state));
    if let Some(conversation) = conversation_requests(&ctx.state)
        .iter()
        .find(|request| request.id == id)
        .map(|request| request.conversation().to_string())
    {
        view.selected = Some(conversation.clone());
        view.open = Some(conversation);
        view.message = Some(TranscriptMessage {
            request: id,
            reply: false,
        });
    } else {
        view.pending_request = Some(id);
    }
    ctx.state.agent_conversations = Some(view);
    ctx.state.commands_dirty = true;
    fetch_texts(ctx);
    fetch_history(ctx);
    request_focus(ctx);
    Update::full()
}

/// Read `conversation` as a transcript, at its latest message.
pub(crate) fn open_conversation(ctx: &mut Context<AppRoot>, conversation: String) -> Update {
    let latest = transcript(conversation_requests(&ctx.state), &conversation).pop();
    let Some(view) = ctx.state.agent_conversations.as_mut() else {
        return Update::none();
    };
    view.pending_request = None;
    view.selected = Some(conversation.clone());
    view.open = Some(conversation);
    view.message = latest;
    let needs_history = view.history.is_none() || view.history_stale;
    fetch_texts(ctx);
    if needs_history {
        fetch_history(ctx);
    }
    request_focus(ctx);
    Update::full()
}

pub(crate) fn highlight(ctx: &mut Context<AppRoot>, message: TranscriptMessage) -> Update {
    if let Some(view) = ctx.state.agent_conversations.as_mut() {
        view.message = Some(message);
    }
    Update::full()
}

/// Expand `message`, or collapse it again, and highlight it.
pub(crate) fn toggle(ctx: &mut Context<AppRoot>, message: TranscriptMessage) -> Update {
    if let Some(view) = ctx.state.agent_conversations.as_mut() {
        if !view.expanded.remove(&message) {
            view.expanded.insert(message.clone());
        }
        view.message = Some(message);
    }
    Update::full()
}

pub(crate) fn back(ctx: &mut Context<AppRoot>) -> Update {
    let Some(view) = ctx.state.agent_conversations.as_mut() else {
        return Update::none();
    };
    view.pending_request = None;
    if view.open.take().is_none() {
        return close(ctx);
    }
    view.message = None;
    request_focus(ctx);
    Update::full()
}

/// Focus `pane`, where an agent of the conversation runs, and close the view.
pub(crate) fn go_to(ctx: &mut Context<AppRoot>, pane: PaneId) -> Update {
    // Landed on before the view closes, so the focus the close returns to is the agent's pane.
    crate::ops::focus::focus_pane_anywhere(ctx, pane);
    close(ctx)
}

/// Update the open view when the session server broadcasts new request summaries.
///
/// Broadcasts only carry live requests plus the most recently settled ones, so incoming summaries
/// are merged into the fetched retained history rather than replacing it and dropping older
/// messages.
pub(crate) fn requests_changed(ctx: &mut Context<AppRoot>) {
    let incoming = requests(&ctx.state).to_vec();
    if let Some(view) = ctx.state.agent_conversations.as_mut() {
        if let Some(history) = view.history.as_mut() {
            for summary in incoming {
                if let Some(existing) = history.iter_mut().find(|item| item.id == summary.id) {
                    *existing = summary;
                } else {
                    history.push(summary);
                }
            }
        }
        view.history_stale = true;
    }
    fetch_texts(ctx);
}

/// Fetch the session server's full retained request list independently of the capped broadcast
/// summaries, so conversations keep their earlier messages and opening previews.
pub(crate) fn fetch_history(ctx: &mut Context<AppRoot>) {
    let Some(view) = ctx.state.agent_conversations.as_mut() else {
        return;
    };
    if view.history_in_flight {
        return;
    }
    view.history_in_flight = true;
    view.history_stale = false;
    crate::ops::attached_control::send(
        ctx,
        ControlRequest {
            command: ControlCommand::AgentRequests { direction: None },
            source_pane: None,
            source_session: None,
            extension: None,
            caller_context: None,
            credential: None,
        },
        AttachedReply::AgentRequestsHistory,
    );
}

/// The session server's answer with its full retained request list.
pub(crate) fn history_arrived(
    ctx: &mut Context<AppRoot>,
    epoch: u64,
    response: ControlResponse,
) -> Update {
    if epoch != ctx.state.runtime_epoch {
        return Update::none();
    }
    let Some(view) = ctx.state.agent_conversations.as_mut() else {
        return Update::none();
    };
    view.history_in_flight = false;
    let pending_request = view.pending_request.take();
    if !response.ok {
        return Update::none();
    }
    let Some(AgentRequestList(mut retained)) = response
        .data
        .and_then(|data| serde_json::from_value::<AgentRequestList>(data).ok())
    else {
        return Update::none();
    };
    if view.history_stale {
        for summary in ctx.state.attachment.agent_requests.iter() {
            if let Some(existing) = retained.iter_mut().find(|item| item.id == summary.id) {
                if summary.updated_at_unix_ms > existing.updated_at_unix_ms {
                    *existing = summary.clone();
                }
            } else if !summary.state.is_resolved() {
                retained.push(summary.clone());
            }
        }
    }
    let open = view.open.clone();
    let needs_message = view.message.is_none();
    let needs_selected = view.open.is_none() && view.selected.is_none();
    view.history = Some(retained);
    let mut opened_pending = false;
    if let Some(id) = pending_request
        && open.is_none()
        && let Some(conversation) = conversation_requests(&ctx.state)
            .iter()
            .find(|request| request.id == id)
            .map(|request| request.conversation().to_string())
    {
        if let Some(view) = ctx.state.agent_conversations.as_mut() {
            view.selected = Some(conversation.clone());
            view.open = Some(conversation);
            view.message = Some(TranscriptMessage {
                request: id,
                reply: false,
            });
            opened_pending = true;
        }
    } else if let Some(conversation) = open
        && needs_message
    {
        let latest = transcript(conversation_requests(&ctx.state), &conversation).pop();
        if let Some(view) = ctx.state.agent_conversations.as_mut() {
            view.message = latest;
        }
    } else if needs_selected {
        let selected = default_selected(&ctx.state);
        if let Some(view) = ctx.state.agent_conversations.as_mut() {
            view.selected = selected;
        }
    }
    fetch_texts(ctx);
    if opened_pending {
        request_focus(ctx);
    }
    Update::full()
}

/// Ask the session server for the text the view shows and does not have yet, or has only for an
/// older state of its request: the first request of every conversation for the list, and every
/// request of the open conversation for its transcript.
pub(crate) fn fetch_texts(ctx: &mut Context<AppRoot>) {
    let Some(view) = ctx.state.agent_conversations.as_ref() else {
        return;
    };
    let mut wanted: Vec<(String, u64)> = Vec::new();
    for conversation in conversations(conversation_requests(&ctx.state)) {
        let shown: &[_] = if view.open.as_deref() == Some(conversation.id) {
            &conversation.requests
        } else {
            &conversation.requests[..1]
        };
        wanted.extend(
            shown
                .iter()
                .filter(|request| {
                    !view.has_current_or_in_flight(&request.id, request.updated_at_unix_ms)
                })
                .map(|request| (request.id.clone(), request.updated_at_unix_ms)),
        );
    }
    for (id, updated_at) in wanted {
        let Some(view) = ctx.state.agent_conversations.as_mut() else {
            return;
        };
        view.in_flight.insert(id.clone(), updated_at);
        // A loaded text stays on screen until the newer one replaces it.
        if !matches!(view.texts.get(&id), Some(RequestText::Loaded(_))) {
            view.texts.insert(id.clone(), RequestText::Loading);
        }
        crate::ops::attached_control::send(
            ctx,
            ControlRequest {
                command: ControlCommand::AgentRequest { id: id.clone() },
                source_pane: None,
                source_session: None,
                extension: None,
                caller_context: None,
                credential: None,
            },
            AttachedReply::AgentRequestText { id, updated_at },
        );
    }
}

/// The session server's answer for the text of request `id`.
pub(crate) fn text_arrived(
    ctx: &mut Context<AppRoot>,
    epoch: u64,
    id: String,
    requested_at: u64,
    response: ControlResponse,
) -> Update {
    if epoch != ctx.state.runtime_epoch {
        return Update::none();
    }
    let Some(view) = ctx.state.agent_conversations.as_mut() else {
        return Update::none();
    };
    if view.in_flight.get(&id).copied() <= Some(requested_at) {
        view.in_flight.remove(&id);
    }
    let text = if response.ok {
        match response
            .data
            .and_then(|data| serde_json::from_value::<AgentRequestInfo>(data).ok())
        {
            Some(info) => RequestText::Loaded(info.into()),
            None => RequestText::Unavailable("the session server sent no request".into()),
        }
    } else {
        RequestText::Unavailable(
            response
                .error
                .unwrap_or_else(|| "the session server would not say".into()),
        )
    };
    let stale = match (view.texts.get(&id), &text) {
        (Some(RequestText::Loaded(existing)), RequestText::Loaded(arrived)) => {
            arrived.updated_at_unix_ms < existing.updated_at_unix_ms
        }
        (Some(RequestText::Loaded(existing)), RequestText::Unavailable(_)) => {
            requested_at < existing.updated_at_unix_ms
        }
        _ => false,
    };
    if !stale {
        view.texts.insert(id, text);
    }
    // An answer to an earlier ask can land after a later one: ask again for what is now stale.
    fetch_texts(ctx);
    Update::full()
}

#[cfg(test)]
mod tests {
    use tui_lipan::TestBackend;

    use super::*;
    use crate::control::{AgentRequestState, AgentRequestSummary};
    use crate::input::Action;
    use crate::session::client::{ClientOutbound, SessionClient};
    use crate::session::protocol::{AgentRef, ClientMessage};

    fn request(
        id: &str,
        conversation: &str,
        at: u64,
        state: AgentRequestState,
    ) -> AgentRequestSummary {
        AgentRequestSummary {
            id: id.into(),
            root: id.into(),
            parent: None,
            conversation: Some(conversation.into()),
            response_source: None,
            response_complete: None,
            response_truncated: None,
            from: Some(AgentRef::for_test(1, 1, None)),
            to: AgentRef::for_test(2, 1, None),
            from_label: None,
            to_label: None,
            from_handle: Some("claude-1".into()),
            to_handle: Some("codex-1".into()),
            from_address: None,
            state,
            reason: None,
            created_at_unix_ms: at,
            updated_at_unix_ms: at,
            delivery: None,
            delivered_at_unix_ms: None,
            no_reply: false,
            to_session: None,
            earlier_evicted: false,
        }
    }

    /// The text of `summary`, as `agents request` returns it.
    fn info(summary: &AgentRequestSummary, prompt: &str) -> ControlResponse {
        let mut value = serde_json::to_value(summary).unwrap();
        value["prompt"] = prompt.into();
        ControlResponse::ok(value)
    }

    #[test]
    fn the_view_fetches_what_it_shows_once_and_again_when_it_changes() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(AppRoot::default());
            let (client, outbound) = SessionClient::test_channel();
            let asked = request("a", "a", 10, AgentRequestState::Answered);
            let mut follow_up = request("b", "a", 20, AgentRequestState::Active);
            let other = request("z", "z", 15, AgentRequestState::Answered);
            {
                let state = backend.state_mut();
                state.current_mut().session_attached = true;
                state.current_mut().session_name = Some("dev".into());
                state.current_mut().session_client = Some(client);
                state.current_mut().agent_requests =
                    vec![asked.clone(), follow_up.clone(), other.clone()];
            }
            let epoch = backend.state().runtime_epoch;
            let fetched = |outbound: &std::sync::mpsc::Receiver<ClientOutbound>| {
                let mut fetched: Vec<(u64, String)> = outbound
                    .try_iter()
                    .filter_map(|message| match message {
                        ClientOutbound::Control(ClientMessage::AttachedControl {
                            request_id,
                            request,
                        }) => match request.command {
                            ControlCommand::AgentRequest { id } => Some((request_id, id)),
                            _ => None,
                        },
                        _ => None,
                    })
                    .collect();
                fetched.sort_by(|a, b| a.1.cmp(&b.1));
                fetched
            };

            // The list shows each conversation by its first request.
            backend
                .dispatch(crate::Msg::RunAction(Action::OpenAgentConversations))
                .unwrap();
            let first = fetched(&outbound);
            let ids: Vec<&str> = first.iter().map(|(_, id)| id.as_str()).collect();
            assert_eq!(ids, ["a", "z"]);
            backend
                .dispatch(crate::Msg::SessionAttachedControlResult {
                    epoch,
                    request_id: first[0].0,
                    response: info(&asked, "Review the parser"),
                })
                .unwrap();

            // Reading a conversation fetches the rest of it, and nothing twice.
            backend
                .dispatch(crate::Msg::AgentConversationsOpen("a".into()))
                .unwrap();
            let rest = fetched(&outbound);
            assert_eq!(
                rest.iter().map(|(_, id)| id.as_str()).collect::<Vec<_>>(),
                ["b"]
            );
            backend
                .dispatch(crate::Msg::SessionAttachedControlResult {
                    epoch,
                    request_id: rest[0].0,
                    response: info(&follow_up, "And the lexer?"),
                })
                .unwrap();
            let texts = &backend.state().agent_conversations.as_ref().unwrap().texts;
            assert!(
                matches!(texts.get("a"), Some(RequestText::Loaded(info)) if info.prompt == "Review the parser")
            );
            assert!(fetched(&outbound).is_empty());

            // Once the follow-up is answered, its text is fetched again for the answer, while its
            // loaded prompt stays displayed until the refresh lands.
            follow_up.state = AgentRequestState::Answered;
            follow_up.updated_at_unix_ms = 30;
            backend
                .dispatch(crate::Msg::AgentRequestsChanged {
                    epoch,
                    requests: vec![asked.clone(), follow_up.clone(), other.clone()],
                    server_now_unix_ms: 40,
                })
                .unwrap();
            let refresh_30 = fetched(&outbound);
            assert_eq!(
                refresh_30
                    .iter()
                    .map(|(_, id)| id.as_str())
                    .collect::<Vec<_>>(),
                ["b"]
            );
            assert!(matches!(
                backend
                    .state()
                    .agent_conversations
                    .as_ref()
                    .unwrap()
                    .texts
                    .get("b"),
                Some(RequestText::Loaded(info)) if info.prompt == "And the lexer?"
            ));

            // Additional updates and unrelated replies arriving before the refresh lands must not
            // send duplicate fetches for the same version.
            backend
                .dispatch(crate::Msg::AgentRequestsChanged {
                    epoch,
                    requests: vec![asked.clone(), follow_up.clone(), other.clone()],
                    server_now_unix_ms: 45,
                })
                .unwrap();
            assert!(fetched(&outbound).is_empty());
            backend
                .dispatch(crate::Msg::SessionAttachedControlResult {
                    epoch,
                    request_id: first[1].0,
                    response: info(&other, "Check CI"),
                })
                .unwrap();
            assert!(fetched(&outbound).is_empty());

            // A newer version of the same request while the first refresh is still in flight sends
            // one fetch for the newer version, and the earlier reply landing first does not trigger
            // another duplicate fetch.
            let mut follow_up_v40 = follow_up.clone();
            follow_up_v40.updated_at_unix_ms = 40;
            backend
                .dispatch(crate::Msg::AgentRequestsChanged {
                    epoch,
                    requests: vec![asked, follow_up_v40.clone(), other],
                    server_now_unix_ms: 50,
                })
                .unwrap();
            let refresh_40 = fetched(&outbound);
            assert_eq!(
                refresh_40
                    .iter()
                    .map(|(_, id)| id.as_str())
                    .collect::<Vec<_>>(),
                ["b"]
            );
            backend
                .dispatch(crate::Msg::SessionAttachedControlResult {
                    epoch,
                    request_id: refresh_30[0].0,
                    response: info(&follow_up, "And the lexer?"),
                })
                .unwrap();
            assert!(fetched(&outbound).is_empty());
            backend
                .dispatch(crate::Msg::SessionAttachedControlResult {
                    epoch,
                    request_id: refresh_40[0].0,
                    response: info(&follow_up_v40, "And the lexer?"),
                })
                .unwrap();
            assert!(fetched(&outbound).is_empty());
            assert!(matches!(
                backend
                    .state()
                    .agent_conversations
                    .as_ref()
                    .unwrap()
                    .texts
                    .get("b"),
                Some(RequestText::Loaded(info)) if info.updated_at_unix_ms == 40
            ));
        });
    }

    #[test]
    fn a_long_message_shows_its_first_lines_until_enter_expands_it() {
        crate::test_support::on_large_stack(|| {
            crate::test_support::isolate_user_dirs();
            let mut backend = TestBackend::new(AppRoot::default());
            backend.set_viewport(tui_lipan::Rect {
                x: 0,
                y: 0,
                w: 160,
                h: 60,
            });
            let (client, outbound) = SessionClient::test_channel();
            let asked = request("a", "a", 10, AgentRequestState::Active);
            {
                let state = backend.state_mut();
                state.current_mut().session_attached = true;
                state.current_mut().session_name = Some("dev".into());
                state.current_mut().session_client = Some(client);
                state.current_mut().agent_requests = vec![asked.clone()];
            }
            let epoch = backend.state().runtime_epoch;
            backend
                .dispatch(crate::Msg::RunAction(Action::OpenAgentConversations))
                .unwrap();
            backend
                .dispatch(crate::Msg::AgentConversationsOpen("a".into()))
                .unwrap();
            let request_id = outbound
                .try_iter()
                .find_map(|message| match message {
                    ClientOutbound::Control(ClientMessage::AttachedControl {
                        request_id,
                        request,
                    }) if matches!(request.command, ControlCommand::AgentRequest { .. }) => {
                        Some(request_id)
                    }
                    _ => None,
                })
                .expect("the transcript fetches what was asked");
            // Headings drop the blank line after them, so the message is shorter drawn than its
            // source: it must be measured as drawn.
            let prompt = (1..=7)
                .map(|line| format!("## Part {line}\n\nPoint {line} of the review."))
                .collect::<Vec<_>>()
                .join("\n\n");
            backend
                .dispatch(crate::Msg::SessionAttachedControlResult {
                    epoch,
                    request_id,
                    response: info(&asked, &prompt),
                })
                .unwrap();
            let screen = |backend: &mut TestBackend<AppRoot>| {
                backend.render();
                backend.advance(std::time::Duration::from_secs(1));
                backend.render();
                backend.capture_frame().to_fixed_grid_lines().join("\n")
            };

            let collapsed = screen(&mut backend);
            assert!(collapsed.contains("Point 1 of"), "{collapsed}");
            assert!(!collapsed.contains("Point 4 of"), "{collapsed}");
            assert!(collapsed.contains("Click to expand"), "{collapsed}");

            backend
                .send_key(tui_lipan::KeyEvent::new(
                    KeyCode::Enter,
                    tui_lipan::KeyMods::NONE,
                ))
                .unwrap();
            let expanded = screen(&mut backend);
            assert!(expanded.contains("Point 4 of"), "{expanded}");
            // Expanded, the message ends where its text does, with no empty rows below.
            let rows: Vec<&str> = expanded.lines().collect();
            let last = rows
                .iter()
                .position(|row| row.contains("is answering"))
                .expect("the request says what it waits on");
            assert!(!rows[last + 1].contains('▌'), "{expanded}");

            // Highlighted, the message folds again wherever it is clicked, its text included.
            let (row, line) = expanded
                .lines()
                .enumerate()
                .find(|(_, line)| line.contains("Point 2 of"))
                .expect("point 2 is on screen");
            let column = line.chars().take_while(|&ch| ch != 'P').count() as u16 + 2;
            for kind in [
                tui_lipan::core::event::MouseKind::Down(tui_lipan::core::event::MouseButton::Left),
                tui_lipan::core::event::MouseKind::Up(tui_lipan::core::event::MouseButton::Left),
            ] {
                backend
                    .send_mouse(tui_lipan::core::event::MouseEvent {
                        x: column,
                        y: row as u16,
                        kind,
                        mods: tui_lipan::KeyMods::NONE,
                    })
                    .unwrap();
            }
            let folded = screen(&mut backend);
            assert!(!folded.contains("Point 4 of"), "{folded}");
        });
    }

    #[test]
    fn transcript_fetches_retained_history_beyond_broadcast_cap_and_reports_eviction() {
        crate::test_support::on_large_stack(|| {
            crate::test_support::isolate_user_dirs();
            let mut backend = TestBackend::new(AppRoot::default());
            backend.set_viewport(tui_lipan::Rect {
                x: 0,
                y: 0,
                w: 140,
                h: 40,
            });
            let (client, outbound) = SessionClient::test_channel();
            let r0 = request("r0", "r0", 10, AgentRequestState::Answered);
            let r1 = request("r1", "r0", 20, AgentRequestState::Answered);
            let mut r2 = request("r2", "r0", 30, AgentRequestState::Active);
            // Broadcast summaries only contain `r2` (simulating `r0` and `r1` falling past the
            // 32-settled broadcast cap while still retained on the server).
            {
                let state = backend.state_mut();
                state.current_mut().session_attached = true;
                state.current_mut().session_name = Some("dev".into());
                state.current_mut().session_client = Some(client);
                state.current_mut().agent_requests = vec![r2.clone()];
            }
            let epoch = backend.state().runtime_epoch;
            let take_commands = |outbound: &std::sync::mpsc::Receiver<ClientOutbound>| {
                outbound
                    .try_iter()
                    .filter_map(|message| match message {
                        ClientOutbound::Control(ClientMessage::AttachedControl {
                            request_id,
                            request,
                        }) => Some((request_id, request.command)),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            };
            let screen = |backend: &mut TestBackend<AppRoot>| {
                backend.render();
                backend.advance(std::time::Duration::from_secs(1));
                backend.render();
                backend.capture_frame().to_fixed_grid_lines().join("\n")
            };

            backend
                .dispatch(crate::Msg::RunAction(Action::OpenAgentConversations))
                .unwrap();
            backend
                .dispatch(crate::Msg::AgentConversationsOpen("r0".into()))
                .unwrap();
            let commands = take_commands(&outbound);
            let history_req = commands
                .iter()
                .find_map(|(id, cmd)| {
                    matches!(cmd, ControlCommand::AgentRequests { direction: None }).then_some(*id)
                })
                .expect("opening fetches full retained request summaries");
            let r2_req = commands
                .iter()
                .find_map(|(id, cmd)| match cmd {
                    ControlCommand::AgentRequest { id: req_id } if req_id == "r2" => Some(*id),
                    _ => None,
                })
                .expect("r2 text is fetched");
            backend
                .dispatch(crate::Msg::SessionAttachedControlResult {
                    epoch,
                    request_id: r2_req,
                    response: info(&r2, "Latest follow-up"),
                })
                .unwrap();

            // Before retained history lands, a capped broadcast must not falsely claim eviction.
            let before_history = screen(&mut backend);
            assert!(
                !before_history.contains("Older messages were evicted"),
                "{before_history}"
            );

            // Once retained history arrives with `r0` and `r1`, the transcript shows them and
            // fetches their texts too.
            backend
                .dispatch(crate::Msg::SessionAttachedControlResult {
                    epoch,
                    request_id: history_req,
                    response: ControlResponse::ok(AgentRequestList(vec![
                        r0.clone(),
                        r1.clone(),
                        r2.clone(),
                    ])),
                })
                .unwrap();
            let fetched_older: Vec<(u64, String)> = take_commands(&outbound)
                .into_iter()
                .filter_map(|(id, cmd)| match cmd {
                    ControlCommand::AgentRequest { id: req_id } => Some((id, req_id)),
                    _ => None,
                })
                .collect();
            let mut older_ids: Vec<&str> =
                fetched_older.iter().map(|(_, id)| id.as_str()).collect();
            older_ids.sort();
            assert_eq!(older_ids, ["r0", "r1"]);
            for (req_id, id) in fetched_older {
                let (summary, prompt) = if id == "r0" {
                    (&r0, "Opening question")
                } else {
                    (&r1, "Middle question")
                };
                backend
                    .dispatch(crate::Msg::SessionAttachedControlResult {
                        epoch,
                        request_id: req_id,
                        response: info(summary, prompt),
                    })
                    .unwrap();
            }

            // A subsequent capped broadcast must not drop `r0` or `r1` from the open transcript.
            r2.updated_at_unix_ms = 35;
            backend
                .dispatch(crate::Msg::AgentRequestsChanged {
                    epoch,
                    requests: vec![r2.clone()],
                    server_now_unix_ms: 40,
                })
                .unwrap();
            let full = screen(&mut backend);
            assert!(full.contains("Opening question"), "{full}");
            assert!(full.contains("Middle question"), "{full}");
            assert!(full.contains("Latest follow-up"), "{full}");
            assert!(!full.contains("Older messages were evicted"), "{full}");

            // Reopening after server eviction fetches fresh retained history and clearly states
            // that older messages were evicted.
            let _ = take_commands(&outbound);
            backend
                .dispatch(crate::Msg::AgentConversationsBack)
                .unwrap();
            backend
                .dispatch(crate::Msg::AgentConversationsOpen("r0".into()))
                .unwrap();
            let refresh_history = take_commands(&outbound)
                .into_iter()
                .find_map(|(id, cmd)| {
                    matches!(cmd, ControlCommand::AgentRequests { direction: None }).then_some(id)
                })
                .expect("reopening after changes refreshes retained history");
            r2.earlier_evicted = true;
            backend
                .dispatch(crate::Msg::SessionAttachedControlResult {
                    epoch,
                    request_id: refresh_history,
                    response: ControlResponse::ok(AgentRequestList(vec![r2.clone()])),
                })
                .unwrap();
            let evicted = screen(&mut backend);
            assert!(
                evicted.contains("Older messages were evicted from this session"),
                "{evicted}"
            );
            assert!(evicted.contains("older evicted"), "{evicted}");

            // Fallback for older servers without `earlier_evicted`: missing opening request in the
            // fetched retained history still displays the eviction notice.
            r2.earlier_evicted = false;
            backend
                .state_mut()
                .agent_conversations
                .as_mut()
                .unwrap()
                .history = Some(vec![r2]);
            let fallback = screen(&mut backend);
            assert!(
                fallback.contains("Older messages were evicted from this session"),
                "{fallback}"
            );
        });
    }

    #[test]
    fn losing_the_receiver_while_loading_history_clears_the_senders_wait() {
        use crate::session::protocol::{
            AgentIdentity, AgentRecord, DetectedAgent, DetectedAgentState, SessionInstanceId,
        };
        crate::test_support::on_large_stack(|| {
            crate::test_support::isolate_user_dirs();
            let mut backend = TestBackend::new(AppRoot::default());
            backend.set_viewport(tui_lipan::Rect {
                x: 0,
                y: 0,
                w: 140,
                h: 40,
            });
            let (client, outbound) = SessionClient::test_channel();
            let state = backend.state_mut();
            let epoch = state.runtime_epoch;
            let source = state.focused_pane().unwrap();
            let mut sent = request(
                "sent/abcd/rq_111111",
                "sent/abcd/rq_111111",
                10,
                AgentRequestState::Active,
            );
            sent.from = Some(AgentRef::for_test(source, 1, None));
            sent.from_label = Some("Claude Code".into());
            sent.to.pane.session_instance = SessionInstanceId::for_test("abcd");
            sent.to_label = Some("Claude Code".into());
            sent.to_handle = Some("claude-2".into());
            sent.to_session = Some(crate::control::AgentDestination {
                session: "review".into(),
                host: None,
                tracking: true,
            });
            let pane = crate::pane::lifecycle::find_pane_mut(state, source).unwrap();
            pane.terminal.detected_agent = Some(DetectedAgent {
                blocker: None,
                agent: AgentIdentity::new("claude", "Claude Code").into(),
                state: DetectedAgentState::Idle,
            });
            let mut record = AgentRecord::from(sent.from.clone().unwrap());
            record.handle = sent.from_handle.clone();
            pane.agents.push(record);
            state.current_mut().session_attached = true;
            state.current_mut().session_client = Some(client);
            state.current_mut().agent_requests = vec![sent.clone()];
            let asking = |state: &crate::state::State| {
                let pane = crate::pane::lifecycle::find_pane(state, source).unwrap();
                crate::view::agent_requests::pane_links(state, pane).asking
            };
            assert_eq!(asking(state), 1);
            backend
                .dispatch(crate::Msg::RunAction(Action::OpenAgentConversations))
                .unwrap();
            let history = outbound
                .try_iter()
                .find_map(|message| match message {
                    ClientOutbound::Control(ClientMessage::AttachedControl {
                        request_id,
                        request,
                    }) if matches!(request.command, ControlCommand::AgentRequests { .. }) => {
                        Some(request_id)
                    }
                    _ => None,
                })
                .unwrap();

            let mut gone = sent.clone();
            gone.to_session.as_mut().unwrap().tracking = false;
            gone.updated_at_unix_ms += 1;
            backend
                .dispatch(crate::Msg::AgentRequestsChanged {
                    epoch,
                    requests: vec![gone],
                    server_now_unix_ms: 11,
                })
                .unwrap();
            backend
                .dispatch(crate::Msg::SessionAttachedControlResult {
                    epoch,
                    request_id: history,
                    response: ControlResponse::ok(AgentRequestList(vec![sent])),
                })
                .unwrap();
            assert_eq!(asking(backend.state()), 0);
            let screen = |backend: &mut TestBackend<AppRoot>| {
                backend.render();
                backend.advance(std::time::Duration::from_secs(1));
                backend.render();
                backend.capture_frame().to_fixed_grid_lines().join("\n")
            };
            let list = screen(&mut backend);
            // The recipient's handle must not cause the single local agent to be numbered.
            assert!(
                list.contains("→ Claude Code → Claude Code (2 · review)") && list.contains("Sent"),
                "{list}"
            );
            assert!(
                list.contains("History") && !list.contains("Settled"),
                "{list}"
            );
            assert!(list.contains("go to Ctrl+G"), "{list}");
            backend
                .send_key(tui_lipan::KeyEvent::new(
                    KeyCode::Enter,
                    tui_lipan::KeyMods::NONE,
                ))
                .unwrap();
            let transcript = screen(&mut backend);
            assert!(
                transcript.contains("Sent · no live updates"),
                "{transcript}"
            );
        });
    }

    #[test]
    fn conversations_list_matches_agents_by_handle() {
        crate::test_support::on_large_stack(|| {
            crate::test_support::isolate_user_dirs();
            let mut backend = TestBackend::new(AppRoot::default());
            backend.set_viewport(tui_lipan::Rect {
                x: 0,
                y: 0,
                w: 140,
                h: 40,
            });
            let (client, outbound) = SessionClient::test_channel();
            let mut first = request("rq_111111", "rq_111111", 10, AgentRequestState::Answered);
            first.from_label = Some("Claude Code".into());
            first.to_label = Some("Codex".into());
            first.from_handle = Some("claude-1".into());
            first.to_handle = Some("codex-1".into());

            let mut second = request("rq_222222", "rq_222222", 20, AgentRequestState::Answered);
            second.to = AgentRef::for_test(3, 1, None);
            second.from_label = Some("Claude Code".into());
            second.to_label = Some("Codex".into());
            second.from_handle = Some("claude-1".into());
            second.to_handle = Some("codex-2".into());
            {
                let state = backend.state_mut();
                state.current_mut().session_attached = true;
                state.current_mut().session_name = Some("dev".into());
                state.current_mut().session_client = Some(client);
                state.current_mut().agent_requests = vec![first.clone(), second.clone()];
            }
            let epoch = backend.state().runtime_epoch;
            backend
                .dispatch(crate::Msg::RunAction(Action::OpenAgentConversations))
                .unwrap();
            for message in outbound.try_iter() {
                if let ClientOutbound::Control(ClientMessage::AttachedControl {
                    request_id,
                    request,
                }) = message
                    && let ControlCommand::AgentRequest { id } = request.command
                {
                    let (summary, prompt) = if id == first.id {
                        (&first, "Review the parser")
                    } else {
                        (&second, "Check the lexer")
                    };
                    backend
                        .dispatch(crate::Msg::SessionAttachedControlResult {
                            epoch,
                            request_id,
                            response: info(summary, prompt),
                        })
                        .unwrap();
                }
            }
            backend.render();
            backend.advance(std::time::Duration::from_secs(1));
            backend.render();
            for ch in "codex-2".chars() {
                backend
                    .send_key(tui_lipan::KeyEvent::new(
                        KeyCode::Char(ch),
                        tui_lipan::KeyMods::NONE,
                    ))
                    .unwrap();
            }
            backend.render();
            let screen = backend.capture_frame().to_fixed_grid_lines().join("\n");
            assert!(
                screen.contains("Codex 2") && screen.contains("Check the lexer"),
                "searching by handle finds the matching conversation:\n{screen}"
            );
            assert!(
                !screen.contains("Review the parser"),
                "non-matching conversations are filtered out:\n{screen}"
            );
        });
    }

    /// An agent that has left the session is marked closed where its conversation names it, so
    /// its number there is not taken for a live agent's. One in another session is not: its panes
    /// are not here to ask.
    #[test]
    fn a_transcript_marks_agents_that_have_left_the_session_closed() {
        crate::test_support::on_large_stack(|| {
            crate::test_support::isolate_user_dirs();
            let render = |instance: &str| {
                let mut backend = TestBackend::new(AppRoot::default());
                backend.set_viewport(tui_lipan::Rect {
                    x: 0,
                    y: 0,
                    w: 140,
                    h: 40,
                });
                let (client, _outbound) = SessionClient::test_channel();
                let mut asked = request("a", "a", 10, AgentRequestState::Answered);
                asked.from_label = Some("Claude Code".into());
                asked.to_label = Some("Codex".into());
                {
                    let state = backend.state_mut();
                    state.current_mut().session_attached = true;
                    state.current_mut().session_name = Some("dev".into());
                    state.current_mut().session_client = Some(client);
                    state.current_mut().session_instance = Some(
                        crate::session::protocol::SessionInstanceId::for_test(instance),
                    );
                    state.current_mut().agent_requests = vec![asked];
                }
                backend
                    .dispatch(crate::Msg::RunAction(Action::OpenAgentConversations))
                    .unwrap();
                backend
                    .dispatch(crate::Msg::AgentConversationsOpen("a".into()))
                    .unwrap();
                backend.render();
                backend.advance(std::time::Duration::from_secs(1));
                backend.render();
                backend.capture_frame().to_fixed_grid_lines().join("\n")
            };

            let here = render("test-server");
            assert!(
                here.contains("Claude Code (closed) → Codex (closed)"),
                "both agents of this session have left:\n{here}"
            );
            let elsewhere = render("another-server");
            assert!(
                elsewhere.contains("Claude Code → Codex") && !elsewhere.contains("(closed)"),
                "agents of another session are not this client's to call closed:\n{elsewhere}"
            );
        });
    }
}
