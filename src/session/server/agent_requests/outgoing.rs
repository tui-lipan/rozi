//! Read-only copies of asks sent to other sessions. They never enter the delivery queue
//! or participate in the receiving server's request-id namespace. The asker can await its
//! own copy, which is how its session knows that it still waits for the answer.
use super::*;
use crate::control::{AgentDestination, ControlCommand, ControlRequest};
use crate::session::headless::{SessionControlConnection, SessionControlError};

const MAX_COPIES: usize = 128;
const MAX_SUMMARY_BYTES: usize = 2048;

#[derive(Default)]
pub(super) struct Outgoing {
    copies: Vec<SentRequest>,
    refresh: Option<std::thread::JoinHandle<Vec<Refresh>>>,
    next_refresh: Option<Instant>,
    cursor: usize,
}

struct SentRequest {
    destination: AgentDestination,
    info: AgentRequestInfo,
    bytes: usize,
}

enum Refresh {
    Found(Box<AgentRequestInfo>),
    Gone(String),
}

impl SentRequest {
    /// A history fetch started before the last broadcast must not restore the waiting state.
    fn stop_tracking(&mut self) -> bool {
        if !self.destination.tracking {
            return false;
        }
        self.destination.tracking = false;
        self.info.updated_at_unix_ms = self.info.updated_at_unix_ms.saturating_add(1);
        self.bytes = super::super::headless::serialized_json_len(&self.info);
        true
    }

    fn summary(&self) -> AgentRequestSummary {
        let mut summary = AgentRequestSummary::from(&self.info);
        summary.to_session = Some(self.destination.clone());
        summary
    }
}

fn valid_request_id(id: &str) -> bool {
    id.strip_prefix("rq_").is_some_and(|suffix| {
        !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_hexdigit())
    })
}

// Request and conversation ids are unique only on the server that minted them.
fn key(info: &AgentRequestInfo, id: &str) -> String {
    crate::control::sent_request_id(&info.to.pane.session_instance, id)
}

impl SessionServer {
    pub(in crate::session::server) fn record_sent(
        &mut self,
        caller: Option<protocol::AgentRef>,
        sender: Option<protocol::AgentRef>,
        session: String,
        host: Option<String>,
        mut info: AgentRequestInfo,
    ) -> ControlResponse {
        let Some(caller) = caller else {
            return invalid("missing sending agent");
        };
        let instance = info.to.pane.session_instance.as_str();
        if info.to.pane.session_instance == self.instance_id
            || instance.is_empty()
            || instance.len() > MAX_SESSION_INSTANCE_CHARS
            || !instance.bytes().all(|c| c.is_ascii_hexdigit())
            || !crate::session::naming::valid_bare_name(&session)
            || !valid_request_id(&info.id)
            || !valid_request_id(info.conversation())
            || info.from.is_some()
            || info.parent.is_some()
            || info.root != info.id
        {
            return invalid("expected an ask to another session");
        }
        let host =
            host.map(|name| outside_asker_label(Some(name)).unwrap_or_else(|| "remote".into()));
        if let Some(sender) = sender {
            if sender.instance() != caller.instance() {
                return invalid("the asking agent changed");
            }
            let Ok(runtime) = self.current_agent_runtime(&caller) else {
                return invalid("the asking agent left");
            };
            info.to_label = outside_asker_label(info.to_label);
            info.to_handle = info
                .to_handle
                .as_deref()
                .and_then(protocol::parse_agent_handle)
                .map(str::to_owned);
            info.from = Some(caller);
            info.from_label = Some(runtime.label);
            info.from_handle = runtime.handle;
            info.from_address = None;
            info.conversation = Some(key(&info, info.conversation()));
            info.id = key(&info, &info.id);
            info.root = info.id.clone();
            let copy = SentRequest {
                destination: AgentDestination {
                    tracking: host.is_none() && !info.state.is_resolved(),
                    session,
                    host,
                },
                bytes: 0,
                info,
            };
            let store = &mut self.agent_requests.outgoing;
            if store.get(&copy.info.id).is_some() || !store.insert(copy) {
                return invalid("invalid or duplicate sent request");
            }
        } else {
            let store = &mut self.agent_requests.outgoing;
            let Some(copy) = store.get(&key(&info, &info.id)) else {
                return invalid("unknown sent request");
            };
            if copy.info.from.as_ref().map(protocol::AgentRef::instance) != Some(caller.instance())
                || copy.destination.host.is_some() != host.is_some()
                || !store.update(info)
            {
                return invalid("unmatched sent request");
            }
        }
        self.agent_requests.revision += 1;
        ControlResponse::ok(())
    }
}

impl Outgoing {
    fn get(&self, id: &str) -> Option<&SentRequest> {
        self.copies.iter().find(|copy| copy.info.id == id)
    }

    pub(super) fn read(&self, id: &str) -> Option<&AgentRequestInfo> {
        Some(&self.get(id)?.info)
    }

    pub(super) fn summaries(&self) -> impl Iterator<Item = AgentRequestSummary> + '_ {
        self.copies.iter().map(SentRequest::summary)
    }

    fn insert(&mut self, mut copy: SentRequest) -> bool {
        use super::super::headless::serialized_json_len;
        copy.bytes = serialized_json_len(&copy.info);
        if copy.bytes > MAX_RESOLVED_BYTES
            || serialized_json_len(&copy.summary()) > MAX_SUMMARY_BYTES
        {
            return false;
        }
        self.copies.push(copy);
        let mut bytes: usize = self.copies.iter().map(|copy| copy.bytes).sum();
        while self.copies.len() > MAX_COPIES || bytes > MAX_RESOLVED_BYTES {
            bytes -= self.copies.remove(0).bytes;
        }
        true
    }

    // Only the state and answer travel back. A late refresh cannot undo a collected reply,
    // or replace the local identity with an outside asker's self-description.
    fn update(&mut self, next: AgentRequestInfo) -> bool {
        let id = key(&next, &next.id);
        let Some(index) = self.copies.iter().position(|copy| copy.info.id == id) else {
            return false;
        };
        let copy = &self.copies[index];
        let old = &copy.info;
        if (old.state.is_resolved()
            && !(matches!(old.reason.as_deref(), Some(NOT_TAKEN | AMBIGUOUS_ANSWER))
                && next.delivery == Some(AgentRequestDelivery::Read)))
            || old.created_at_unix_ms != next.created_at_unix_ms
            || old.prompt != next.prompt
            || (!next.state.is_resolved() && next.updated_at_unix_ms < old.updated_at_unix_ms)
            || (old.state == next.state
                && old.reason == next.reason
                && old.delivery == next.delivery)
        {
            return false;
        }
        let mut info = old.clone();
        info.delivery = next.delivery.or(old.delivery);
        info.state = next.state;
        info.reason = next.reason;
        info.response = next.response;
        info.delivered_at_unix_ms = next.delivered_at_unix_ms;
        info.updated_at_unix_ms = next
            .updated_at_unix_ms
            .max(old.updated_at_unix_ms.saturating_add(1));
        let updated = SentRequest {
            destination: AgentDestination {
                tracking: copy.destination.tracking && !info.state.is_resolved(),
                ..copy.destination.clone()
            },
            info,
            bytes: 0,
        };
        let mut previous = self.copies.remove(index);
        if self.insert(updated) {
            true
        } else {
            // The final answer will never shrink. Keep the prompt without polling forever.
            let changed = next.state.is_resolved() && previous.stop_tracking();
            self.copies.insert(index, previous);
            changed
        }
    }

    fn apply_refresh(&mut self, next: Refresh) -> bool {
        match next {
            Refresh::Found(info) => self.update(*info),
            Refresh::Gone(id) => self
                .copies
                .iter_mut()
                .find(|copy| copy.info.id == id)
                .is_some_and(SentRequest::stop_tracking),
        }
    }

    /// Keep asynchronous local asks current even after the asking CLI exits. One bounded batch
    /// at a time, off the session loop. Never start SSH or follow a claimed return address.
    pub(super) fn refresh(&mut self) -> bool {
        let mut changed = false;
        if self.refresh.as_ref().is_some_and(|job| job.is_finished())
            && let Some(job) = self.refresh.take()
        {
            for next in job.join().unwrap_or_default() {
                changed |= self.apply_refresh(next);
            }
        }
        if self.copies.is_empty()
            || self.refresh.is_some()
            || self.next_refresh.is_some_and(|at| at > Instant::now())
        {
            return changed;
        }
        self.next_refresh = Some(Instant::now() + Duration::from_secs(2));
        let mut batch = Vec::new();
        for _ in 0..self.copies.len() {
            self.cursor %= self.copies.len();
            let copy = &self.copies[self.cursor];
            self.cursor += 1;
            if copy.destination.tracking {
                let info = &copy.info;

                batch.push((
                    copy.destination.session.clone(),
                    info.to.pane.session_instance.clone(),
                    info.id.clone(),
                ));
                if batch.len() == 8 {
                    break;
                }
            }
        }
        if !batch.is_empty() {
            self.refresh = std::thread::Builder::new()
                .name("sent-requests".into())
                .spawn(move || {
                    // Each read opens its own stream, but only the first one per destination
                    // needs to probe the server's capabilities.
                    let mut connections = HashMap::new();
                    batch
                        .into_iter()
                        .filter_map(|(session, instance, key)| {
                            let connection =
                                connections.entry(session).or_insert_with_key(|session| {
                                    SessionControlConnection::new(session)
                                });
                            refresh(connection, instance, key)
                        })
                        .collect()
                })
                .ok();
        }
        changed
    }
}

/// A missing server or evicted request ends tracking. A transient transport error can be retried.
/// The instance fence keeps a replacement server with the same name from supplying a reply.
fn refresh(
    connection: &mut std::result::Result<SessionControlConnection, SessionControlError>,
    instance: protocol::SessionInstanceId,
    key: String,
) -> Option<Refresh> {
    let connection = match connection {
        Ok(connection) => connection,
        Err(SessionControlError::Transport(_)) => return None,
        Err(_) => return Some(Refresh::Gone(key)),
    };
    let id = key.rsplit_once('/')?.1.to_string();
    let request = ControlRequest {
        command: ControlCommand::AgentRequest { id },
        source_session: Some(instance),
        source_pane: None,
        caller_context: None,
        extension: None,
        credential: None,
    };
    match connection.run(request) {
        Ok(answer) if answer.ok => Some(Refresh::Found(serde_json::from_value(answer.data?).ok()?)),
        Err(SessionControlError::Transport(_)) => None,
        _ => Some(Refresh::Gone(key)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tracked(n: usize) -> SentRequest {
        let id = format!("sent/abcd/rq_{n:06x}");
        let mut to = protocol::AgentRef::for_test(1, 1, None);
        to.pane.session_instance = protocol::SessionInstanceId::for_test("abcd");
        SentRequest {
            destination: AgentDestination {
                session: "review".into(),
                host: None,
                tracking: true,
            },
            info: serde_json::from_value(serde_json::json!({
                "id": id, "root": id, "to": to, "prompt": "review",
                "state": "queued", "created_at_unix_ms": 10, "updated_at_unix_ms": 10
            }))
            .unwrap(),
            bytes: 0,
        }
    }

    #[test]
    fn a_lost_destination_supersedes_in_flight_history_only_once() {
        let mut outgoing = Outgoing::default();
        assert!(outgoing.insert(tracked(1)));
        let before = outgoing.summaries().next().unwrap();
        assert!(before.waiting());
        assert!(outgoing.apply_refresh(Refresh::Gone(before.id.clone())));
        let after = outgoing.summaries().next().unwrap();
        assert!(after.sent_only());
        assert!(after.updated_at_unix_ms > before.updated_at_unix_ms);
        assert!(!outgoing.apply_refresh(Refresh::Gone(before.id)));
        assert_eq!(outgoing.summaries().next(), Some(after));
    }

    #[test]
    fn an_oversized_failure_keeps_the_prompt_and_ends_tracking() {
        let mut outgoing = Outgoing::default();
        assert!(outgoing.insert(tracked(1)));
        let mut failure = tracked(1).info;
        failure.id = "rq_000001".into();
        failure.state = AgentRequestState::Failed;
        failure.reason = Some("x".repeat(MAX_SUMMARY_BYTES));
        assert!(outgoing.update(failure));
        let summary = outgoing.summaries().next().unwrap();
        assert!(summary.sent_only());
        assert_eq!(outgoing.read(&summary.id).unwrap().prompt, "review");
    }

    #[test]
    fn sent_history_evicts_the_oldest_copy_under_either_limit() {
        let mut outgoing = Outgoing::default();
        for n in 0..=MAX_COPIES {
            assert!(outgoing.insert(tracked(n)));
        }
        assert_eq!(outgoing.summaries().count(), MAX_COPIES);
        assert!(outgoing.read(&tracked(0).info.id).is_none());
        assert!(outgoing.read(&tracked(1).info.id).is_some());

        // Full-size answers exhaust the byte budget well before the count limit.
        let mut outgoing = Outgoing::default();
        let count = MAX_RESOLVED_BYTES / MAX_RESPONSE_BYTES;
        for n in 0..count {
            let mut copy = tracked(n);
            copy.destination.tracking = false;
            copy.info.state = AgentRequestState::Answered;
            copy.info.response = Some(AgentResponse {
                response_id: 1,
                content: AgentResponsePayload {
                    read_requests: Vec::new(),
                    text: "x".repeat(MAX_RESPONSE_BYTES),
                    turn_id: None,
                    source: AgentResponseSource::AgentCli,
                    fidelity: AgentResponseFidelity::Semantic,
                    complete: true,
                    truncated: false,
                },
            });
            assert!(outgoing.insert(copy));
        }
        assert_eq!(outgoing.summaries().count(), count - 1);
        assert!(outgoing.read(&tracked(0).info.id).is_none());
        assert!(outgoing.read(&tracked(count - 1).info.id).is_some());
    }
}
