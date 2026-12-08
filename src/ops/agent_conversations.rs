//! The Agent conversations view: the conversations between the session's agents, and one of them
//! read as a transcript.

use tui_lipan::prelude::*;

use crate::app::AppRoot;
use crate::control::{AgentRequestInfo, ControlCommand, ControlRequest, ControlResponse};
use crate::pane::id::PaneId;
use crate::state::{AgentConversationsState, AttachedReply, RequestText, TranscriptMessage};
use crate::view::agent_requests::{conversations, requests, transcript};

pub(crate) fn open(ctx: &mut Context<AppRoot>) -> Update {
    // Land on the newest conversation still waiting, else the newest one at all.
    let listed = conversations(requests(&ctx.state));
    let selected = listed
        .iter()
        .find(|conversation| conversation.waiting())
        .or_else(|| listed.first())
        .map(|conversation| conversation.id.to_string());
    ctx.state.agent_conversations = Some(AgentConversationsState::new(selected));
    ctx.state.commands_dirty = true;
    fetch_texts(ctx);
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
        view.input.set_text(query);
    }
    Update::full()
}

pub(crate) fn select(ctx: &mut Context<AppRoot>, conversation: String) -> Update {
    if let Some(view) = ctx.state.agent_conversations.as_mut() {
        view.selected = Some(conversation);
    }
    Update::full()
}

/// Read `conversation` as a transcript, at its latest message.
pub(crate) fn open_conversation(ctx: &mut Context<AppRoot>, conversation: String) -> Update {
    let latest = transcript(requests(&ctx.state), &conversation).pop();
    let Some(view) = ctx.state.agent_conversations.as_mut() else {
        return Update::none();
    };
    view.selected = Some(conversation.clone());
    view.open = Some(conversation);
    view.message = latest;
    fetch_texts(ctx);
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

/// Ask the session server for the text the view shows and does not have yet, or has only for an
/// older state of its request: the first request of every conversation for the list, and every
/// request of the open conversation for its transcript.
pub(crate) fn fetch_texts(ctx: &mut Context<AppRoot>) {
    let Some(view) = ctx.state.agent_conversations.as_ref() else {
        return;
    };
    let mut wanted: Vec<(String, u64)> = Vec::new();
    for conversation in conversations(requests(&ctx.state)) {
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
            Some(info) => RequestText::Loaded(Box::new(info)),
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
            state,
            reason: None,
            created_at_unix_ms: at,
            updated_at_unix_ms: at,
            delivered_at_unix_ms: None,
            no_reply: false,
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
                        request_id, ..
                    }) => Some(request_id),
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
}
