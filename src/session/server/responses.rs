//! Ephemeral content journal. It is deliberately absent from runtime broadcasts and snapshots.
use std::collections::{HashMap, VecDeque};

use crate::control::{AgentResponse, AgentResponsePayload};
use crate::session::protocol::AgentRef;

pub(super) const MAX_RESPONSE_BYTES: usize = crate::session::protocol::MAX_AGENT_RESPONSE_BYTES;
const MAX_AGENT_BYTES: usize = 2 * MAX_RESPONSE_BYTES;
const MAX_AGENT_RESPONSES: usize = 32;
const MAX_STORE_BYTES: usize = 16 * MAX_RESPONSE_BYTES;

#[derive(Default)]
pub(super) struct AgentResponseStore {
    generation: u64,
    entries: HashMap<AgentRef, VecDeque<StoredResponse>>,
}

struct StoredResponse {
    response: AgentResponse,
    native_session: Option<String>,
}

#[derive(Clone)]
pub(super) struct AgentResponseFence {
    generation: u64,
    pub(super) native_session: Option<String>,
}

/// A detected agent taking its published row's reference, with the id its conversation goes by
/// on each side. A hook reports under the session its process runs as, which a row that moved to
/// another process keeps apart from the one it resumes, so the two ids can differ for one
/// conversation.
pub(super) struct AgentHandoff {
    pub old: AgentRef,
    pub new: AgentRef,
    /// What `old` named the conversation: the session the pane's claim reported, if any.
    pub old_session: Option<String>,
    /// What the row names it.
    pub new_session: Option<String>,
}

impl AgentHandoff {
    /// Rename a conversation recorded under `old` to the row's id for it. One not known yet is
    /// the row's too; any other keeps its id, so it still reads as a different conversation.
    pub fn rename_session(&self, session: &mut Option<String>) {
        if session.is_none() || *session == self.old_session {
            session.clone_from(&self.new_session);
        }
    }
}

impl AgentResponseStore {
    pub(super) fn handoff(&mut self, handoff: &AgentHandoff) {
        if let Some(mut entries) = self.entries.remove(&handoff.old) {
            // A detected agent has no id for its conversation. The row's stays on the responses, so
            // they are not taken for those of another conversation begun meanwhile.
            if handoff.new_session.is_some() {
                for entry in &mut entries {
                    handoff.rename_session(&mut entry.native_session);
                }
            }
            self.entries.insert(handoff.new.clone(), entries);
        }
    }

    pub fn fence(&self, native_session: Option<String>) -> AgentResponseFence {
        AgentResponseFence {
            generation: self.generation,
            native_session,
        }
    }

    /// The responses after `fence` that come after `seen` too: those not yet read.
    pub fn after_seen(
        &self,
        reference: &AgentRef,
        fence: &AgentResponseFence,
        seen_id: Option<u64>,
    ) -> Option<&AgentResponse> {
        let fence = AgentResponseFence {
            generation: seen_id.map_or(fence.generation, |id| id.max(fence.generation)),
            native_session: fence.native_session.clone(),
        };
        self.after(reference, &fence)
    }

    /// The responses of a conversation, which goes by any of `sessions`, oldest first; see
    /// [`super::SessionServer::readable_sessions`]. A named one is the same conversation under
    /// every reference its pane had for it: rows that come and go do not always hand theirs on.
    fn conversation(
        &self,
        reference: &AgentRef,
        sessions: &[Option<String>],
    ) -> Vec<&AgentResponse> {
        let mut responses: Vec<_> = self
            .entries
            .iter()
            .filter(|(kept, _)| kept.pane == reference.pane)
            .flat_map(|(kept, entries)| entries.iter().map(move |entry| (kept, entry)))
            .filter(|(kept, entry)| {
                sessions.contains(&entry.native_session)
                    && (*kept == reference || entry.native_session.is_some())
            })
            .map(|(_, entry)| &entry.response)
            .collect();
        responses.sort_by_key(|response| response.response_id);
        responses
    }

    pub fn latest(
        &self,
        reference: &AgentRef,
        sessions: &[Option<String>],
    ) -> Option<&AgentResponse> {
        self.conversation(reference, sessions).pop()
    }

    /// The last `limit` responses of a conversation, oldest first. Under all its references it can
    /// have more than one agent may keep, so the same bounds hold here and it fits a reply. One that two integrations of
    /// the agent both reported is listed once.
    pub fn recent(
        &self,
        reference: &AgentRef,
        sessions: &[Option<String>],
        limit: usize,
    ) -> Vec<AgentResponse> {
        let mut responses = self.conversation(reference, sessions);
        let mut paired = false;
        responses.dedup_by(|next, last| {
            let (next, last) = (&next.content, &last.content);
            // An agent may well end two turns in the same words, so a reply without a turn id is
            // taken for the report of one turn that has one, and of no more.
            let twice = next.text == last.text
                && match (&next.turn_id, &last.turn_id) {
                    (Some(next), Some(last)) => next == last,
                    (None, None) => false,
                    _ => !paired,
                };
            paired = twice;
            twice
        });
        let mut bytes = 0;
        let mut recent: Vec<_> = responses
            .into_iter()
            .rev()
            .take(limit.min(MAX_AGENT_RESPONSES))
            .take_while(|response| {
                bytes += response.content.text.len();
                bytes <= MAX_AGENT_BYTES
            })
            .cloned()
            .collect();
        recent.reverse();
        recent
    }

    /// An id for a response kept outside this store, in sequence with the ones in it.
    pub fn next_id(&mut self) -> u64 {
        self.generation += 1;
        self.generation
    }

    /// The first response to the turn `fence` started.
    pub fn after(
        &self,
        reference: &AgentRef,
        fence: &AgentResponseFence,
    ) -> Option<&AgentResponse> {
        self.entries
            .get(reference)?
            .iter()
            .find(|entry| {
                entry.response.response_id > fence.generation
                    && (fence.native_session.is_none()
                        || entry.native_session == fence.native_session)
            })
            .map(|entry| &entry.response)
    }

    pub fn insert(
        &mut self,
        reference: AgentRef,
        native_session: Option<String>,
        content: AgentResponsePayload,
    ) -> Option<u64> {
        if self.contains_turn(&reference, &native_session, &content) {
            return None;
        }
        self.generation += 1;
        let entries = self.entries.entry(reference).or_default();
        entries.push_back(StoredResponse {
            response: AgentResponse {
                response_id: self.generation,
                content,
            },
            native_session,
        });
        while entries.len() > MAX_AGENT_RESPONSES || response_bytes(entries) > MAX_AGENT_BYTES {
            entries.pop_front();
        }
        self.evict_oldest();
        Some(self.generation)
    }
    fn contains_turn(
        &self,
        reference: &AgentRef,
        native_session: &Option<String>,
        content: &AgentResponsePayload,
    ) -> bool {
        content.turn_id.is_some()
            && self.entries.get(reference).is_some_and(|entries| {
                entries.iter().any(|entry| {
                    &entry.native_session == native_session
                        && entry.response.content.turn_id == content.turn_id
                        && entry.response.content.source == content.source
                })
            })
    }

    fn evict_oldest(&mut self) {
        // Bound the whole server as well: dead incarnations must not accumulate indefinitely.
        while self.entries.values().map(response_bytes).sum::<usize>() > MAX_STORE_BYTES {
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, entries)| entries.front().map(|r| r.response.response_id))
                .map(|(reference, _)| reference.clone());
            let Some(reference) = oldest else { break };
            let entries = self.entries.get_mut(&reference).expect("selected above");
            entries.pop_front();
            if entries.is_empty() {
                self.entries.remove(&reference);
            }
        }
    }
}

fn response_bytes(entries: &VecDeque<StoredResponse>) -> usize {
    entries
        .iter()
        .map(|response| {
            response.response.content.text.len()
                + response.native_session.as_ref().map_or(0, String::len)
                + response
                    .response
                    .content
                    .turn_id
                    .as_ref()
                    .map_or(0, String::len)
                + 256
        })
        .sum()
}

pub(super) fn validate_payload(
    response: &AgentResponsePayload,
) -> Result<(), (&'static str, String)> {
    super::protocol::validate_agent_response_payload(response)
}

pub(super) fn validate_published(
    publisher: &super::runtime::PanePublisher,
    rows: &[super::protocol::PublishedRow],
) -> Result<(), (&'static str, String)> {
    super::protocol::validate_published_responses(publisher.kind, rows, &publisher.responses)
}

impl super::SessionServer {
    pub(super) fn response_native_session(&self, reference: &AgentRef) -> Option<String> {
        let pane = self.panes.get(&reference.pane.pane_id)?;
        super::protocol::occupant_native_session(
            &pane.runtime.rows,
            pane.runtime.integration.as_deref(),
            reference.slot.as_ref(),
        )
    }

    /// What the conversation `reference` shows goes by in the response store. A detected agent
    /// whose pane no report names a conversation for shows the one the pane would resume: the one
    /// its hook named, or that of the row a departed client published. Responses kept while
    /// nothing named it are its own too.
    pub(super) fn readable_sessions(&self, reference: &AgentRef) -> Vec<Option<String>> {
        let named = self.response_native_session(reference);
        let resumed = if named.is_none() && reference.slot.is_none() {
            self.panes
                .get(&reference.pane.pane_id)
                .and_then(|pane| pane.agent.retained_resume.as_ref())
                .map(|retained| Some(retained.session.clone()))
        } else {
            None
        };
        std::iter::once(named).chain(resumed).collect()
    }

    pub(super) fn store_agent_response(
        &mut self,
        reference: AgentRef,
        native_session: Option<String>,
        mut response: AgentResponsePayload,
    ) {
        let ids = std::mem::take(&mut response.read_requests);
        if ids.is_empty() {
            self.agent_responses
                .insert(reference, native_session, response);
        } else if let Some(response_id) =
            self.agent_responses
                .insert(reference.clone(), native_session.clone(), response)
        {
            self.agent_requests
                .mark_read(&reference, native_session.as_deref(), &ids, response_id);
        }
    }

    pub(super) fn store_published_responses(
        &mut self,
        owner: Option<super::ClientId>,
        pane_id: super::PaneId,
        publisher: &super::runtime::PanePublisher,
    ) {
        let Some(pane) = self.pane(owner, pane_id) else {
            return;
        };
        let runtimes = self.agent_runtimes_for(pane_id, pane);
        let accepted = publisher
            .responses
            .iter()
            .filter_map(|item| {
                let runtime =
                    runtimes.iter().find(|runtime| {
                        runtime.reference.slot.as_ref().is_some_and(|slot| {
                            slot.publisher == publisher.id && slot.id == item.id
                        })
                    })?;
                let slot = runtime.reference.clone();
                let next = (publisher.epoch, item.seq);
                if pane
                    .agent
                    .response_sequences
                    .get(&slot)
                    .is_some_and(|previous| *previous >= next)
                {
                    return None;
                }
                Some((
                    runtime.reference.clone(),
                    slot,
                    next,
                    super::protocol::occupant_native_session(
                        &pane.runtime.rows,
                        pane.runtime.integration.as_deref(),
                        runtime.reference.slot.as_ref(),
                    ),
                    item.response.clone(),
                ))
            })
            .collect::<Vec<_>>();
        self.pane_mut(owner, pane_id)
            .expect("pane read above")
            .agent
            .response_sequences
            .retain(|reference, _| {
                runtimes
                    .iter()
                    .any(|runtime| runtime.reference == *reference)
            });
        for (reference, slot, next, native_session, response) in accepted {
            self.pane_mut(owner, pane_id)
                .expect("pane read above")
                .agent
                .response_sequences
                .insert(slot, next);
            self.store_agent_response(reference, native_session, response);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::{AgentResponseFidelity, AgentResponseSource};

    pub(super) fn payload(text: &str) -> AgentResponsePayload {
        AgentResponsePayload {
            read_requests: Vec::new(),
            text: text.into(),
            turn_id: None,
            source: AgentResponseSource::NativeHook,
            fidelity: AgentResponseFidelity::Semantic,
            complete: true,
            truncated: false,
        }
    }

    #[test]
    fn fences_and_incarnations_cannot_read_an_old_response() {
        let mut store = AgentResponseStore::default();
        let first = AgentRef::for_test(7, 1, None);
        store.insert(first.clone(), None, payload("old"));
        let fence = store.fence(None);
        assert!(store.after(&first, &fence).is_none());
        store.insert(first.clone(), None, payload("new"));
        assert_eq!(store.after(&first, &fence).unwrap().content.text, "new");
        let mut replacement = first;
        replacement.incarnation += 1;
        assert!(store.latest(&replacement, &[None]).is_none());
        assert!(store.after(&replacement, &fence).is_none());
    }

    #[test]
    fn native_session_fences_separate_conversations_in_one_process() {
        let mut store = AgentResponseStore::default();
        let reference = AgentRef::for_test(7, 1, None);
        let fence = store.fence(Some("first-session".into()));
        store.insert(
            reference.clone(),
            Some("second-session".into()),
            payload("other conversation"),
        );
        assert!(store.after(&reference, &fence).is_none());
        assert!(
            store
                .latest(&reference, &[Some("first-session".into())])
                .is_none()
        );
        assert_eq!(
            store
                .latest(&reference, &[Some("second-session".into())])
                .unwrap()
                .content
                .text,
            "other conversation"
        );
    }

    #[test]
    fn retrying_a_native_turn_cannot_cross_a_prompt_fence() {
        let mut store = AgentResponseStore::default();
        let reference = AgentRef::for_test(7, 1, None);
        let mut content = payload("reply");
        content.turn_id = Some("native-turn".into());
        store.insert(reference.clone(), None, content.clone());
        let fence = store.fence(None);
        store.insert(reference.clone(), None, content);
        assert!(store.after(&reference, &fence).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn publisher_response_is_owned_sequenced_and_atomic_with_done() {
        use super::super::{SessionServer, headless::ReplyTo, protocol, runtime, tests};
        use crate::control::{AgentWaitCondition, AgentWaitResult, PublishedAgentResponse};
        let mut server = SessionServer::new_named("dev");
        server.panes.insert(7, tests::test_pane(1));
        let (client, mut stream) = tests::attach_client(&mut server);
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(2)))
            .unwrap();
        let row = |status: &str| {
            serde_json::from_value(serde_json::json!({
                "id":"background", "title":"review", "status":status, "native_session":"native"
            }))
            .unwrap()
        };
        let publisher = |seq, response: bool| runtime::PanePublisher {
            id: "provider".into(),
            kind: protocol::PublisherKind::Agent,
            epoch: 3,
            responses: response
                .then(|| PublishedAgentResponse {
                    id: "background".into(),
                    seq,
                    response: payload("exact answer"),
                })
                .into_iter()
                .collect(),
        };
        server
            .report_pane_rows(
                client,
                7,
                1,
                false,
                publisher(0, false),
                vec![row("working")],
            )
            .unwrap();
        let reference = server.agent_runtimes_for(7, &server.panes[&7])[0]
            .reference
            .clone();
        server
            .register_post_prompt_wait(
                client,
                reference.clone(),
                AgentWaitCondition::Turn,
                None,
                None,
                true,
                ReplyTo::Attached {
                    request_id: 42,
                    permission: crate::session::protocol::Permission::View,
                },
            )
            .unwrap();
        server
            .report_pane_rows(client, 7, 1, false, publisher(1, true), vec![row("done")])
            .unwrap();
        assert!(server.agent_waits.is_empty());
        server.flush_clients();
        let message: protocol::ServerMessage = protocol::read_frame(&mut stream).unwrap();
        let protocol::ServerMessage::AttachedControlResult {
            request_id: 42,
            response,
        } = message
        else {
            panic!("{message:?}")
        };
        let result: AgentWaitResult = serde_json::from_value(response.data.unwrap()).unwrap();
        assert_eq!(result.response.unwrap().content.text, "exact answer");
        let fence = server.agent_responses.fence(Some("native".into()));
        server
            .report_pane_rows(client, 7, 1, false, publisher(1, true), vec![row("done")])
            .unwrap();
        assert!(server.agent_responses.after(&reference, &fence).is_none());
        let mut forged = publisher(2, true);
        forged.responses[0].id = "another-publisher".into();
        assert!(
            server
                .report_pane_rows(client, 7, 1, false, forged, vec![row("done")])
                .is_err()
        );
        let mut activity = publisher(2, true);
        activity.kind = protocol::PublisherKind::Activity;
        assert!(
            server
                .report_pane_rows(client, 7, 1, false, activity, vec![row("done")])
                .is_err()
        );
        let snapshot = serde_json::to_string(&server.panes[&7].runtime).unwrap();
        assert!(!snapshot.contains("exact answer"));

        // A publisher that sends no response still answers from the conversation on screen.
        server
            .report_pane_rows(
                client,
                7,
                1,
                false,
                publisher(0, false),
                vec![row("working")],
            )
            .unwrap();
        server
            .register_post_prompt_wait(
                client,
                reference.clone(),
                AgentWaitCondition::Turn,
                None,
                None,
                true,
                ReplyTo::Attached {
                    request_id: 43,
                    permission: crate::session::protocol::Permission::View,
                },
            )
            .unwrap();
        server
            .panes
            .get_mut(&7)
            .unwrap()
            .screen_mut()
            .process_bytes(b"PONG");
        server
            .report_pane_rows(client, 7, 1, false, publisher(0, false), vec![row("done")])
            .unwrap();
        server.flush_clients();
        let response = loop {
            match protocol::read_frame(&mut stream).unwrap() {
                protocol::ServerMessage::AttachedControlResult {
                    request_id: 43,
                    response,
                } => break response,
                protocol::ServerMessage::SessionEvent { .. } => {}
                message => panic!("{message:?}"),
            }
        };
        let result: AgentWaitResult = serde_json::from_value(response.data.unwrap()).unwrap();
        let content = result.response.unwrap().content;
        assert_eq!(content.source, AgentResponseSource::Terminal);
        assert!(content.text.contains("PONG"), "{}", content.text);
        assert!(!content.complete);
    }

    /// Many short turns end in "Done.", and each is a reply of its own.
    #[test]
    fn turns_that_end_in_the_same_words_are_listed_each_and_one_reported_twice_once() {
        let mut store = AgentResponseStore::default();
        let reference = AgentRef {
            pane: crate::session::protocol::PaneRef {
                session_instance: crate::session::protocol::SessionInstanceId::for_test("s"),
                pane_id: 1,
                generation: 1,
            },
            slot: None,
            incarnation: 1,
        };
        let mut listed = |turn: Option<&str>| {
            let mut done = payload("Done.");
            done.turn_id = turn.map(str::to_owned);
            store.insert(reference.clone(), None, done);
            store.recent(&reference, &[None], usize::MAX).len()
        };
        assert_eq!([listed(None), listed(None)], [1, 2]);
        assert_eq!([listed(Some("a")), listed(Some("b"))], [2, 3]);
        assert_eq!([listed(None), listed(Some("c")), listed(None)], [3, 4, 4]);

        // A client that comes and goes gives the conversation a new reference each time.
        for incarnation in 2..5 {
            let reference = AgentRef {
                incarnation,
                ..reference.clone()
            };
            for turn in 0..MAX_AGENT_RESPONSES {
                store.insert(
                    reference.clone(),
                    Some("c".into()),
                    payload(&turn.to_string()),
                );
            }
        }
        let kept = store.recent(&reference, &[Some("c".into())], usize::MAX);
        assert_eq!(kept.len(), MAX_AGENT_RESPONSES);
        assert_eq!(kept.last().unwrap().content.text, "31");
    }

    #[cfg(unix)]
    #[test]
    fn a_hook_reply_goes_to_the_row_of_its_conversation_only() {
        use super::super::{SessionServer, protocol, runtime, tests};
        let mut server = SessionServer::new_named("dev");
        server.panes.insert(7, tests::test_pane(1));
        let (client, _stream) = tests::attach_client(&mut server);
        let row = |id: &str| -> protocol::PublishedRow {
            serde_json::from_value(serde_json::json!({
                "id": id, "title": id, "status": "done", "native_session": id
            }))
            .unwrap()
        };
        let publisher = runtime::PanePublisher {
            id: "provider".into(),
            kind: protocol::PublisherKind::Agent,
            epoch: 1,
            responses: Vec::new(),
        };
        server
            .report_pane_rows(client, 7, 1, false, publisher, vec![row("one"), row("two")])
            .unwrap();
        server
            .store_hook_response(None, 7, "two", payload("answer of two"))
            .unwrap();
        let unlisted = server.store_hook_response(None, 7, "three", payload("answer of three"));
        assert_eq!(unlisted.map_err(|(code, _)| code), Err("conflict"));

        let kept: Vec<_> = server
            .agent_runtimes_for(7, &server.panes[&7])
            .into_iter()
            .map(|runtime| {
                let sessions = server.readable_sessions(&runtime.reference);
                let kept = server
                    .agent_responses
                    .recent(&runtime.reference, &sessions, usize::MAX);
                (sessions[0].clone().unwrap(), kept.len())
            })
            .collect();
        assert_eq!(kept, [("one".into(), 0), ("two".into(), 1)]);
    }

    #[cfg(unix)]
    #[test]
    fn a_conversation_keeps_its_replies_while_no_client_lists_it() {
        use super::super::{SessionServer, protocol, runtime, tests};
        use crate::control::PublishedAgentResponse;
        let mut server = SessionServer::new_named("dev");
        let mut pane = tests::test_pane(1);
        pane.agent.identity = Some("claude".into());
        pane.runtime.detected_agent = Some(protocol::DetectedAgent {
            blocker: None,
            agent: protocol::AgentIdentity::new("claude", "Claude Code").into(),
            state: protocol::DetectedAgentState::Idle,
        });
        server.panes.insert(7, pane);
        let read = |server: &mut SessionServer| -> Vec<String> {
            let pane = server.panes.get_mut(&7).unwrap();
            pane.agent.sync_references(&pane.runtime);
            let runtimes = server.agent_runtimes_for(7, &server.panes[&7]);
            let [runtime] = &runtimes[..] else {
                panic!("one agent expected: {runtimes:?}");
            };
            let sessions = server.readable_sessions(&runtime.reference);
            server
                .agent_responses
                .recent(&runtime.reference, &sessions, usize::MAX)
                .into_iter()
                .map(|response| response.content.text)
                .collect()
        };
        let publish = |server: &mut SessionServer, epoch, responses| {
            let (client, stream) = tests::attach_client(server);
            let row: protocol::PublishedRow = serde_json::from_value(serde_json::json!({
                "id": "one", "title": "one", "status": "done", "native_session": "one",
                "active": true, "agent": {"id": "claude", "label": "Claude Code"}
            }))
            .unwrap();
            let publisher = runtime::PanePublisher {
                id: "provider".into(),
                kind: protocol::PublisherKind::Agent,
                epoch,
                responses,
            };
            server
                .report_pane_rows(client, 7, 1, false, publisher, vec![row])
                .unwrap();
            (client, stream)
        };
        assert!(read(&mut server).is_empty());

        let first = PublishedAgentResponse {
            id: "one".into(),
            seq: 1,
            response: payload("attached"),
        };
        let (client, _stream) = publish(&mut server, 1, vec![first]);
        assert_eq!(read(&mut server), ["attached"]);

        server.withdraw_client_rows(client);
        assert_eq!(read(&mut server), ["attached"]);
        server
            .store_hook_response(None, 7, "one", payload("detached"))
            .unwrap();
        assert_eq!(read(&mut server), ["attached", "detached"]);

        let (client, _stream) = publish(&mut server, 2, Vec::new());
        assert_eq!(read(&mut server), ["attached", "detached"]);

        // The client left again, and `/clear` started another conversation meanwhile. The last turn
        // before it was read off the screen.
        server.withdraw_client_rows(client);
        let reference = server.agent_runtimes_for(7, &server.panes[&7])[0]
            .reference
            .clone();
        let fence = server.agent_responses.fence(None);
        server.store_terminal_response(&reference, &fence, "screen".into());
        assert_eq!(read(&mut server), ["attached", "detached", "screen"]);
        server
            .panes
            .get_mut(&7)
            .unwrap()
            .agent
            .retained_resume
            .as_mut()
            .unwrap()
            .session = "two".into();
        server
            .store_hook_response(None, 7, "two", payload("cleared"))
            .unwrap();
        assert_eq!(read(&mut server), ["cleared"]);
    }

    #[cfg(unix)]
    #[test]
    fn standby_publisher_retains_responses_until_promoted() {
        use super::super::{SessionServer, protocol, runtime, tests};
        use crate::control::PublishedAgentResponse;
        let mut server = SessionServer::new_named("dev");
        server.panes.insert(7, tests::test_pane(1));
        let (first, _first_stream) = tests::attach_client(&mut server);
        let (second, _second_stream) = tests::attach_client(&mut server);
        let (third, _third_stream) = tests::attach_client(&mut server);
        let row = |status: &str| -> protocol::PublishedRow {
            serde_json::from_value(serde_json::json!({
                "id": "conv-1", "title": "review", "status": status, "native_session": "native"
            }))
            .unwrap()
        };
        let publisher = |responses| runtime::PanePublisher {
            id: "provider".into(),
            kind: protocol::PublisherKind::Agent,
            epoch: 5,
            responses,
        };
        // First client speaks for the pane; second and third wait in standby with semantic
        // responses.
        server
            .report_pane_rows(
                first,
                7,
                1,
                false,
                publisher(Vec::new()),
                vec![row("working")],
            )
            .unwrap();
        server
            .report_pane_rows(
                second,
                7,
                1,
                false,
                publisher(vec![PublishedAgentResponse {
                    id: "conv-1".into(),
                    seq: 1,
                    response: payload("from second"),
                }]),
                vec![row("done")],
            )
            .unwrap();
        // A follow-up rows-only report from the standby client with the same status keeps the
        // pending response.
        server
            .report_pane_rows(
                second,
                7,
                1,
                false,
                publisher(Vec::new()),
                vec![row("done")],
            )
            .unwrap();
        server
            .report_pane_rows(
                third,
                7,
                1,
                false,
                publisher(vec![PublishedAgentResponse {
                    id: "conv-1".into(),
                    seq: 2,
                    response: payload("from third"),
                }]),
                vec![row("done")],
            )
            .unwrap();

        // Departing client promotes the second client's standby rows and stores its response.
        server.withdraw_client_rows(first);
        let second_ref = server.agent_runtimes_for(7, &server.panes[&7])[0]
            .reference
            .clone();
        assert_eq!(
            server
                .agent_responses
                .latest(&second_ref, &[Some("native".into())])
                .unwrap()
                .content
                .text,
            "from second"
        );

        // Explicit withdrawal by the second client promotes the third client and stores its
        // response.
        server
            .report_pane_rows(second, 7, 1, false, publisher(Vec::new()), Vec::new())
            .unwrap();
        let third_ref = server.agent_runtimes_for(7, &server.panes[&7])[0]
            .reference
            .clone();
        assert_eq!(
            server
                .agent_responses
                .latest(&third_ref, &[Some("native".into())])
                .unwrap()
                .content
                .text,
            "from third"
        );
    }

    #[cfg(unix)]
    #[test]
    fn standby_responses_do_not_cross_native_sessions_and_stay_bounded() {
        use super::super::{SessionServer, protocol, runtime, tests};
        use crate::control::PublishedAgentResponse;
        let mut server = SessionServer::new_named("dev");
        server.panes.insert(7, tests::test_pane(1));
        let (first, _first_stream) = tests::attach_client(&mut server);
        let (second, _second_stream) = tests::attach_client(&mut server);
        let row_for = |id: &str, session: &str| -> protocol::PublishedRow {
            serde_json::from_value(serde_json::json!({
                "id": id, "title": "review", "status": "done", "native_session": session
            }))
            .unwrap()
        };
        let publisher = |responses| runtime::PanePublisher {
            id: "provider".into(),
            kind: protocol::PublisherKind::Agent,
            epoch: 1,
            responses,
        };
        server
            .report_pane_rows(
                first,
                7,
                1,
                false,
                publisher(Vec::new()),
                vec![row_for("conv-1", "s1")],
            )
            .unwrap();
        // Standby client reports a response for `s1`, then switches `conv-1` to `s2` without a
        // new response; `s1`'s response must not survive to be stored under `s2`.
        server
            .report_pane_rows(
                second,
                7,
                1,
                false,
                publisher(vec![PublishedAgentResponse {
                    id: "conv-1".into(),
                    seq: 1,
                    response: payload("answer from s1"),
                }]),
                vec![row_for("conv-1", "s1")],
            )
            .unwrap();
        server
            .report_pane_rows(
                second,
                7,
                1,
                false,
                publisher(Vec::new()),
                vec![row_for("conv-1", "s2")],
            )
            .unwrap();
        // Accumulate ten 1 MiB responses across standby updates; standby storage must evict the
        // oldest to stay within the 4 MiB per-update budget.
        let big = "x".repeat(crate::session::protocol::MAX_AGENT_RESPONSE_BYTES);
        let rows: Vec<_> = (0..10)
            .map(|n| row_for(&format!("r{n}"), &format!("s-{n}")))
            .collect();
        for n in 0..10 {
            server
                .report_pane_rows(
                    second,
                    7,
                    1,
                    false,
                    publisher(vec![PublishedAgentResponse {
                        id: format!("r{n}"),
                        seq: 1,
                        response: payload(&big),
                    }]),
                    rows.clone(),
                )
                .unwrap();
        }
        let standby_key = protocol::qualified_publisher(second, "provider");
        let kept = &server.panes[&7].agent.standby_rows[&standby_key].responses;
        assert!(
            kept.iter()
                .map(PublishedAgentResponse::wire_len)
                .sum::<usize>()
                <= crate::session::protocol::MAX_AGENT_RESPONSES_UPDATE_BYTES
        );
        assert!(!kept.iter().any(|r| r.id == "conv-1" || r.id == "r0"));
        assert!(kept.iter().any(|r| r.id == "r9"));

        server.withdraw_client_rows(first);
        for runtime in server.agent_runtimes_for(7, &server.panes[&7]) {
            assert!(
                server
                    .agent_responses
                    .latest(&runtime.reference, &[Some("s2".into())])
                    .is_none(),
                "s1 response must never be promoted under s2"
            );
        }
    }

    #[test]
    fn a_response_must_name_a_row_that_survives_sanitizing() {
        use super::super::{protocol, runtime};
        use crate::control::PublishedAgentResponse;
        let row = |id: &str| -> protocol::PublishedRow {
            serde_json::from_value(serde_json::json!({
                "id": id, "title": "t", "status": "done", "native_session": "native"
            }))
            .unwrap()
        };
        let publisher = |id: &str| runtime::PanePublisher {
            id: "provider".into(),
            kind: protocol::PublisherKind::Agent,
            epoch: 1,
            responses: vec![PublishedAgentResponse {
                id: id.into(),
                seq: 1,
                response: payload("answer"),
            }],
        };
        let long = "x".repeat(100);
        let cut = "x".repeat(64);
        // The id cleaning would change cannot own a response, whichever spelling names it.
        assert!(validate_published(&publisher(&long), &[row(&long)]).is_err());
        assert!(validate_published(&publisher(&cut), &[row(&long)]).is_err());
        assert!(validate_published(&publisher(" a "), &[row(" a ")]).is_err());
        // Two rows that clean to the same id make ownership ambiguous.
        assert!(validate_published(&publisher("a"), &[row("a"), row(" a")]).is_err());
        let mut rows: Vec<_> = (0..70).map(|n| row(&format!("row-{n}"))).collect();
        assert!(validate_published(&publisher("row-69"), &rows).is_err());
        rows.truncate(3);
        assert!(validate_published(&publisher("row-2"), &rows).is_ok());
        // One update is one report, so its responses share a budget.
        let mut heavy = publisher("row-0");
        heavy.responses = (0..5)
            .map(|n| PublishedAgentResponse {
                id: format!("row-{}", n % 3),
                seq: 1,
                response: payload(&"x".repeat(crate::session::protocol::MAX_AGENT_RESPONSE_BYTES)),
            })
            .collect();
        for (n, item) in heavy.responses.iter_mut().enumerate() {
            item.id = format!("row-{n}");
        }
        let rows: Vec<_> = (0..5).map(|n| row(&format!("row-{n}"))).collect();
        assert!(validate_published(&heavy, &rows).is_err());
        heavy.responses.truncate(3);
        assert!(validate_published(&heavy, &rows).is_ok());
    }

    #[test]
    fn retention_bounds_count_bytes_and_dead_incarnations() {
        let mut store = AgentResponseStore::default();
        let reference = AgentRef::for_test(7, 1, None);
        for number in 0..MAX_AGENT_RESPONSES + 6 {
            store.insert(reference.clone(), None, payload(&number.to_string()));
        }
        let texts = |limit| {
            let recent = store.recent(&reference, &[None], limit);
            recent
                .into_iter()
                .map(|response| response.content.text)
                .collect::<Vec<_>>()
        };
        assert_eq!(texts(2), ["36", "37"]);
        assert_eq!(texts(usize::MAX).len(), MAX_AGENT_RESPONSES);
        assert_eq!(store.entries[&reference].len(), MAX_AGENT_RESPONSES);
        let text = "🌷".repeat(MAX_RESPONSE_BYTES / 4 - 256);
        for _ in 0..4 {
            store.insert(reference.clone(), None, payload(&text));
        }
        assert_eq!(store.entries[&reference].len(), 2);
        assert_eq!(
            store.latest(&reference, &[None]).unwrap().content.text,
            text
        );
        for incarnation in 2..40 {
            let mut next = reference.clone();
            next.incarnation = incarnation;
            store.insert(next, None, payload(&text));
        }
        assert!(store.entries.values().map(response_bytes).sum::<usize>() <= MAX_STORE_BYTES);
        assert!(store.latest(&reference, &[None]).is_none());
    }
}
