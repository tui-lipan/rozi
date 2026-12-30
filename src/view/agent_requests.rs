//! How the session's agents are talking to each other, as the views draw it.
//!
//! The session server sends the requests between its agents without their prompts or answers:
//! everything here is who asks whom and how far it got. What was said is fetched on demand.

use crate::control::{AgentRequestState, AgentRequestSummary};
use crate::pane::id::PaneId;
use crate::session::protocol::{AgentRef, PaneRef};
use crate::state::{Pane, State};

/// The requests that touch one pane's agents, for the marks in its title.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PaneLinks {
    /// Unanswered requests this pane's agents asked.
    pub(crate) asking: usize,
    /// Unanswered requests this pane's agents were asked.
    pub(crate) answering: usize,
}

/// Now on the session server's clock, the clock the requests' timestamps are on: its time when it
/// last sent them, advanced by how long ago that was here. `None` before the first list arrives.
pub(crate) fn server_now_ms(state: &State) -> Option<u64> {
    let (server_ms, received) = state.attachment.agent_requests_clock?;
    Some(server_ms.saturating_add(received.elapsed().as_millis() as u64))
}

/// The session's requests as this client last heard of them.
pub(crate) fn requests(state: &State) -> &[AgentRequestSummary] {
    &state.attachment.agent_requests
}

/// The requests shown in the Agent conversations view: the server's retained history once fetched,
/// else the broadcast summaries until that answer arrives.
pub(crate) fn conversation_requests(state: &State) -> &[AgentRequestSummary] {
    state
        .agent_conversations
        .as_ref()
        .and_then(|view| view.history.as_deref())
        .unwrap_or_else(|| requests(state))
}

/// Whether `agent` belongs to `pane`: the pane the server knows it by.
fn in_pane(agent: &AgentRef, pane: &[PaneRef]) -> bool {
    pane.contains(&agent.pane)
}

/// The panes the server knows `pane`'s agents by.
fn server_panes(pane: &Pane) -> Vec<PaneRef> {
    let mut panes: Vec<PaneRef> = pane
        .agent_runtimes()
        .into_iter()
        .map(|runtime| runtime.reference.pane)
        .collect();
    panes.dedup();
    panes
}

pub(crate) fn pane_links(state: &State, pane: &Pane) -> PaneLinks {
    if !requests(state).iter().any(|request| request.waiting()) {
        return PaneLinks::default();
    }
    links(requests(state), &server_panes(pane))
}

/// The name `pane`'s title shows for its on-screen agent, while the session runs more than one
/// agent. See [`super::agent_names`].
pub(crate) fn title_name(state: &State, pane: &Pane) -> Option<String> {
    if !state.config.pane.show_agent_names {
        return None;
    }
    let agent = pane
        .agents_on_screen()
        .into_iter()
        .find(|runtime| runtime.handle.is_some())?;
    let mut agents = panes(state).flat_map(|pane| pane.agent_runtimes());
    (agents.next().is_some() && agents.next().is_some()).then(|| {
        super::agent_names::SessionHandles::live(state.current())
            .name(&agent.identity.label, agent.handle.as_deref())
            .text()
    })
}

/// The unanswered requests among `requests` that the agents in `panes` asked or were asked.
fn links(requests: &[AgentRequestSummary], panes: &[PaneRef]) -> PaneLinks {
    let mut links = PaneLinks::default();
    if panes.is_empty() {
        return links;
    }
    for request in requests.iter().filter(|request| request.waiting()) {
        let asked = request
            .from
            .as_ref()
            .is_some_and(|from| in_pane(from, panes));
        let answering = in_pane(&request.to, panes);
        links.asking += usize::from(asked);
        links.answering += usize::from(answering);
    }
    links
}

/// Something one agent just sent another: a request typed into its target, or an answer back to
/// its asker. The sender is `None` for a request asked from outside any agent.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Handoff<'a> {
    pub(crate) sender: Option<&'a AgentRef>,
    pub(crate) receiver: &'a AgentRef,
}

/// What a change from `old` to `new` hands over: each request just delivered, sent by its asker
/// to its target, and each just answered, sent back by its target to its asker. Failures and
/// cancellations hand nothing over.
pub(crate) fn handoffs<'a>(
    old: &[AgentRequestSummary],
    new: &'a [AgentRequestSummary],
) -> Vec<Handoff<'a>> {
    new.iter()
        .filter_map(|request| {
            let before = old.iter().find(|previous| previous.id == request.id)?.state;
            match (before, request.state) {
                (
                    AgentRequestState::Queued,
                    AgentRequestState::Active | AgentRequestState::Delivered,
                ) => Some(Handoff {
                    sender: request.from.as_ref(),
                    receiver: &request.to,
                }),
                (before, AgentRequestState::Answered) if !before.is_resolved() => Some(Handoff {
                    sender: Some(&request.to),
                    receiver: request.from.as_ref()?,
                }),
                _ => None,
            }
        })
        .collect()
}

/// Every live pane of the session on screen.
fn panes(state: &State) -> impl Iterator<Item = &Pane> {
    state
        .attachment
        .workspaces
        .iter()
        .flat_map(|workspace| workspace.panes.iter())
        .filter(|pane| pane.id != crate::pane::id::POPUP_PANE_ID && !pane.closing)
}

/// The pane on screen that runs `agent`.
pub(crate) fn pane_of(state: &State, agent: &AgentRef) -> Option<PaneId> {
    panes(state)
        .find(|pane| server_panes(pane).contains(&agent.pane))
        .map(|pane| pane.id)
}

/// Whether `agent` belongs to this session and no longer runs in any of its panes: it exited, or
/// its pane closed. An agent of another session is never taken for closed, since its panes are
/// not on screen to ask.
pub(crate) fn has_left(state: &State, agent: &AgentRef) -> bool {
    let current = state.current();
    current.session_instance.as_ref() == Some(&agent.pane.session_instance)
        && !panes(state).any(|pane| {
            pane.agent_runtimes()
                .into_iter()
                .any(|runtime| runtime.reference.instance() == agent.instance())
        })
}

/// The PTY generation running in `pane` on screen now.
pub(crate) fn pty_generation(state: &State, pane: PaneId) -> Option<u64> {
    panes(state)
        .find(|candidate| candidate.id == pane)
        .map(|pane| pane.pty_generation)
}

/// What a request calls one side of it: the agent's name as the server recorded it when the
/// request was asked, numbered by its handle as [`super::agent_names`] says (`Codex 2`); for a
/// server without handles, the agent's name with its pane. [`OUTSIDE`] for a request asked from outside any agent. Never the name of whatever runs in
/// that pane now: a request from a replaced agent must not read as one from its successor.
pub(crate) fn agent_name(
    state: &State,
    agent: Option<&AgentRef>,
    recorded: Option<&str>,
    handle: Option<&str>,
) -> String {
    let Some(agent) = agent else {
        // An outside asker's own description, marked so it never passes for an agent here.
        return recorded.map_or_else(
            || OUTSIDE.to_string(),
            |label| format!("{label}{OUTSIDE_MARK}"),
        );
    };
    let label = recorded.map(str::to_string).or_else(|| {
        panes(state).find_map(|pane| {
            pane.agent_runtimes()
                .into_iter()
                .find(|runtime| runtime.reference.instance() == agent.instance())
                .map(|runtime| runtime.label)
        })
    });
    match (label, handle) {
        (Some(label), Some(handle)) => super::agent_names::SessionHandles::of(state.current())
            .name(&label, Some(handle))
            .text(),
        (None, Some(handle)) => handle.to_string(),
        (Some(label), None) => format!("{label} ({})", agent.pane.pane_id),
        (None, None) => format!("Pane {}", agent.pane.pane_id),
    }
}

/// Who asked a request from outside any agent: a person or a script at the `rozi` CLI.
pub(crate) const OUTSIDE: &str = "rozi CLI";

/// After the name an asker outside this session gave itself.
const OUTSIDE_MARK: &str = ", outside";

/// One conversation: every request in it, in the order they were asked.
pub(crate) struct Conversation<'a> {
    pub(crate) id: &'a str,
    pub(crate) requests: Vec<&'a AgentRequestSummary>,
}

impl<'a> Conversation<'a> {
    /// The request that started it.
    pub(crate) fn first(&self) -> &'a AgentRequestSummary {
        self.requests[0]
    }

    /// The request that changed last, for ordering and timestamps.
    pub(crate) fn latest(&self) -> &'a AgentRequestSummary {
        self.requests
            .iter()
            .copied()
            .max_by_key(|request| (request.updated_at_unix_ms, request.created_at_unix_ms))
            .expect("a conversation has a request")
    }

    /// The request whose state the conversation wears: an unresolved one while any still waits
    /// (actively answering ahead of promised later, and active ahead of queued), else the one
    /// that changed last.
    pub(crate) fn status(&self) -> &'a AgentRequestSummary {
        self.requests
            .iter()
            .copied()
            .filter(|request| request.waiting())
            .max_by_key(|request| {
                let rank = match request.state {
                    AgentRequestState::Active if !request.answering_later() => 2u8,
                    AgentRequestState::Active => 1,
                    _ => 0,
                };
                (rank, request.updated_at_unix_ms, request.created_at_unix_ms)
            })
            .unwrap_or_else(|| self.latest())
    }

    /// Whether any request in it still waits.
    pub(crate) fn waiting(&self) -> bool {
        self.requests.iter().any(|request| request.waiting())
    }

    /// Whether older messages of this conversation were evicted from the session server's
    /// retained history. When `complete_history` is true, missing opening or parent requests also
    /// signal eviction from servers that predate `earlier_evicted`.
    pub(crate) fn earlier_evicted(&self, complete_history: bool) -> bool {
        if self.requests.iter().any(|request| request.earlier_evicted) {
            return true;
        }
        complete_history
            && (!self.requests.iter().any(|request| request.id == self.id)
                || self.requests.iter().any(|request| {
                    request
                        .parent
                        .as_deref()
                        .is_some_and(|parent| !self.requests.iter().any(|r| r.id == parent))
                }))
    }
}

/// `requests` by conversation, the one that changed last first, as a messenger lists its chats.
pub(crate) fn conversations(requests: &[AgentRequestSummary]) -> Vec<Conversation<'_>> {
    let mut conversations: Vec<Conversation<'_>> = Vec::new();
    for request in requests {
        match conversations
            .iter_mut()
            .find(|conversation| conversation.id == request.conversation())
        {
            Some(conversation) => conversation.requests.push(request),
            None => conversations.push(Conversation {
                id: request.conversation(),
                requests: vec![request],
            }),
        }
    }
    for conversation in &mut conversations {
        conversation
            .requests
            .sort_by_key(|request| (request.created_at_unix_ms, request.id.as_str()));
    }
    // A tie keeps the order the conversations started in.
    conversations.sort_by(|a, b| {
        let at = |conversation: &Conversation<'_>| conversation.latest().updated_at_unix_ms;
        at(b)
            .cmp(&at(a))
            .then_with(|| {
                a.first()
                    .created_at_unix_ms
                    .cmp(&b.first().created_at_unix_ms)
            })
            .then_with(|| a.id.cmp(b.id))
    });
    conversations
}

/// A conversation's messages in the order they were sent: each request as asked, and what came
/// back for it once it settled. A message that needed no reply sends nothing back.
pub(crate) fn transcript(
    requests: &[AgentRequestSummary],
    conversation: &str,
) -> Vec<crate::state::TranscriptMessage> {
    chain_events(requests, conversation)
        .into_iter()
        .filter_map(|event| match event {
            ChainEvent::Ask(request) => Some(crate::state::TranscriptMessage {
                request: request.id.clone(),
                reply: false,
            }),
            ChainEvent::Settle(request) if request.state == AgentRequestState::Delivered => None,
            ChainEvent::Settle(request) => Some(crate::state::TranscriptMessage {
                request: request.id.clone(),
                reply: true,
            }),
        })
        .collect()
}

/// Whether `request` continues a conversation an earlier exchange started, rather than starting
/// it or being asked on behalf of another request.
pub(crate) fn is_follow_up(request: &AgentRequestSummary) -> bool {
    request.parent.is_none() && request.conversation() != request.id
}

/// What an answered request's answer is when the agent did not give it with `agents reply`: the
/// word for its last message or its screen, read when its turn ended.
pub(crate) fn not_a_reply(request: &AgentRequestSummary) -> Option<&'static str> {
    use super::vocabulary::{REQUEST_FROM_TERMINAL, REQUEST_LAST_MESSAGE};
    let source = request.response_source?;
    match source {
        _ if request.state != AgentRequestState::Answered => None,
        crate::control::AgentResponseSource::AgentCli => None,
        source if source.is_screen() => Some(REQUEST_FROM_TERMINAL),
        _ => Some(REQUEST_LAST_MESSAGE),
    }
}

/// One step of a conversation.
#[derive(Clone, Debug, PartialEq)]
enum ChainEvent<'a> {
    /// The request was asked.
    Ask(&'a AgentRequestSummary),
    /// The request settled: answered, failed, or cancelled.
    Settle(&'a AgentRequestSummary),
}

/// The steps of a conversation, in the order they happened: each request asked, and each settled
/// one answered back. An ask comes before a settle at the same moment.
fn chain_events<'a>(
    requests: &'a [AgentRequestSummary],
    conversation: &str,
) -> Vec<ChainEvent<'a>> {
    let mut events: Vec<(u64, u8, ChainEvent<'a>)> = Vec::new();
    for request in requests
        .iter()
        .filter(|request| request.conversation() == conversation)
    {
        events.push((request.created_at_unix_ms, 0, ChainEvent::Ask(request)));
        if request.state.is_resolved() {
            events.push((request.updated_at_unix_ms, 1, ChainEvent::Settle(request)));
        }
    }
    events.sort_by_key(|(at, order, _)| (*at, *order));
    events.into_iter().map(|(_, _, event)| event).collect()
}

/// How long `ms` milliseconds read in a row: `12s`, `3m`, `2h`.
pub(crate) fn short_duration(ms: u64) -> String {
    let seconds = ms / 1000;
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m", seconds / 60),
        _ => format!("{}h", seconds / 3600),
    }
}

/// The word for a request's state, as every surface spells it.
pub(crate) fn state_word(request: &AgentRequestSummary) -> &'static str {
    use super::vocabulary::{
        REQUEST_ACTIVE, REQUEST_ANSWERED, REQUEST_CANCELLED, REQUEST_DELIVERED, REQUEST_FAILED,
        REQUEST_LATER, REQUEST_QUEUED,
    };
    match request.state {
        _ if request.sent_only() => "Sent",
        AgentRequestState::Queued => REQUEST_QUEUED,
        AgentRequestState::Active if request.no_reply => super::vocabulary::REQUEST_CONFIRMING,
        AgentRequestState::Active if request.answering_later() => REQUEST_LATER,
        AgentRequestState::Active => REQUEST_ACTIVE,
        AgentRequestState::Answered => REQUEST_ANSWERED,
        AgentRequestState::Delivered => REQUEST_DELIVERED,
        AgentRequestState::Unknown => "Unknown",
        AgentRequestState::Failed => REQUEST_FAILED,
        AgentRequestState::Cancelled => REQUEST_CANCELLED,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(
        id: &str,
        from: Option<u32>,
        to: u32,
        state: AgentRequestState,
    ) -> AgentRequestSummary {
        AgentRequestSummary {
            id: id.into(),
            root: id.into(),
            parent: None,
            conversation: None,
            response_source: None,
            response_complete: None,
            response_truncated: None,
            from: from.map(|pane| AgentRef::for_test(pane, 1, None)),
            to: AgentRef::for_test(to, 1, None),
            from_label: None,
            to_label: None,
            from_handle: None,
            to_handle: None,
            from_address: None,
            state,
            reason: None,
            created_at_unix_ms: 0,
            updated_at_unix_ms: 0,
            delivery: None,
            delivered_at_unix_ms: None,
            no_reply: false,
            to_session: None,
            earlier_evicted: false,
        }
    }

    #[test]
    fn conversations_list_by_latest_change_and_read_in_the_order_things_were_said() {
        let at = |mut request: AgentRequestSummary, created: u64, updated: u64, of: &str| {
            request.created_at_unix_ms = created;
            request.updated_at_unix_ms = updated;
            request.conversation = Some(of.into());
            request
        };
        // `a` asked `b` while answering; `b` was answered at 16, after `c` was asked at 12. `f`
        // follows `a` later; `z` is its own conversation, started after `a` but last changed
        // before `f` was asked.
        let requests = [
            at(
                request("f", None, 1, AgentRequestState::Queued),
                25,
                25,
                "a",
            ),
            at(
                request("a", None, 1, AgentRequestState::Active),
                10,
                10,
                "a",
            ),
            at(
                request("b", Some(1), 2, AgentRequestState::Answered),
                11,
                16,
                "a",
            ),
            at(
                request("z", None, 3, AgentRequestState::Answered),
                20,
                22,
                "z",
            ),
            at(
                request("c", Some(2), 3, AgentRequestState::Delivered),
                12,
                13,
                "a",
            ),
        ];
        let listed: Vec<(&str, Vec<&str>)> = conversations(&requests)
            .iter()
            .map(|conversation| {
                (
                    conversation.id,
                    conversation
                        .requests
                        .iter()
                        .map(|r| r.id.as_str())
                        .collect(),
                )
            })
            .collect();
        assert_eq!(listed, [("a", vec!["a", "b", "c", "f"]), ("z", vec!["z"])]);
        // A delivered message sends nothing back; an answer comes back when it was given.
        let said: Vec<String> = transcript(&requests, "a")
            .into_iter()
            .map(|message| {
                format!(
                    "{}{}",
                    message.request,
                    if message.reply { "<" } else { ">" }
                )
            })
            .collect();
        assert_eq!(said, ["a>", "b>", "c>", "b<", "f>"]);
    }

    #[test]
    fn a_delivery_goes_asker_to_target_and_an_answer_comes_back() {
        let before = [
            request("a", Some(1), 2, AgentRequestState::Queued),
            request("b", Some(1), 3, AgentRequestState::Active),
            request("c", Some(2), 3, AgentRequestState::Active),
            request("d", None, 3, AgentRequestState::Active),
            request("f", Some(4), 5, AgentRequestState::Queued),
        ];
        let after = [
            request("a", Some(1), 2, AgentRequestState::Active),
            request("b", Some(1), 3, AgentRequestState::Answered),
            request("c", Some(2), 3, AgentRequestState::Failed),
            request("d", None, 3, AgentRequestState::Answered),
            request("e", Some(3), 1, AgentRequestState::Active),
            request("f", Some(4), 5, AgentRequestState::Delivered),
        ];
        let pairs: Vec<(Option<u32>, u32)> = handoffs(&before, &after)
            .into_iter()
            .map(|handoff| {
                (
                    handoff.sender.map(|agent| agent.pane.pane_id),
                    handoff.receiver.pane.pane_id,
                )
            })
            .collect();
        // `a` delivered from 1 to 2; `b` answered by 3 back to 1; `d` answered to the CLI, which
        // has no pane to receive it; `f` is a one-way message, delivered the same way as `a`.
        assert_eq!(pairs, [(Some(1), 2), (Some(3), 1), (Some(4), 5)]);
        assert!(handoffs(&after, &after).is_empty());
    }

    #[test]
    fn ages_run_on_the_servers_clock_not_this_machines() {
        let mut state = State::new(
            crate::config::Config::default(),
            tui_lipan::Theme::default(),
        );
        assert_eq!(server_now_ms(&state), None);
        // A server whose clock reads 1970 plus five seconds, far behind this machine's.
        state.attachment.agent_requests_clock = Some((5_000, std::time::Instant::now()));
        let now = server_now_ms(&state).unwrap();
        assert!((5_000..6_000).contains(&now), "{now}");
    }

    #[test]
    fn a_pane_counts_only_unanswered_requests_on_each_side() {
        let requests = [
            request("a", Some(1), 2, AgentRequestState::Active),
            request("b", Some(1), 3, AgentRequestState::Queued),
            request("c", Some(3), 1, AgentRequestState::Queued),
            request("d", Some(1), 2, AgentRequestState::Answered),
        ];
        let links = |pane: u32| links(&requests, &[AgentRef::for_test(pane, 1, None).pane]);
        assert_eq!(
            links(1),
            PaneLinks {
                asking: 2,
                answering: 1,
            }
        );
        assert_eq!(
            links(3),
            PaneLinks {
                asking: 1,
                answering: 1,
            }
        );
    }
}
