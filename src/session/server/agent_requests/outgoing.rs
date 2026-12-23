//! Read-only copies of asks sent to other sessions. They never enter the delivery queue,
//! answer waits, or participate in the receiving server's request-id namespace.
use super::*;
use crate::control::{AgentDestination, ControlCommand, ControlRequest};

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
    fn summary(&self) -> AgentRequestSummary {
        let mut summary = AgentRequestSummary::from(&self.info);
        summary.to_session = Some(self.destination.clone());
        summary
    }
}

// Request and conversation ids are unique only on the server that minted them.
fn key(info: &AgentRequestInfo, id: &str) -> String {
    format!("sent/{}/{id}", info.to.pane.session_instance)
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
            || !info.id.starts_with("rq_")
            || info.id.contains('/')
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
        if old.state.is_resolved()
            || old.created_at_unix_ms != next.created_at_unix_ms
            || old.prompt != next.prompt
            || (!next.state.is_resolved() && next.updated_at_unix_ms < old.updated_at_unix_ms)
            || (old.state == next.state && old.reason == next.reason)
        {
            return false;
        }
        let mut info = old.clone();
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
        let previous = self.copies.remove(index);
        if self.insert(updated) {
            true
        } else {
            self.copies.insert(index, previous);
            false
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
                match next {
                    Refresh::Found(info) => changed |= self.update(*info),
                    Refresh::Gone(id) => {
                        if let Some(copy) = self.copies.iter_mut().find(|c| c.info.id == id) {
                            copy.destination.tracking = false;
                            changed = true;
                        }
                    }
                }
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
                    batch
                        .into_iter()
                        .filter_map(|(session, instance, id)| refresh(&session, instance, id))
                        .collect()
                })
                .ok();
        }
        changed
    }
}

/// A missing server or evicted request ends tracking. A transient transport error can be retried.
/// The instance fence keeps a replacement server with the same name from supplying a reply.
fn refresh(session: &str, instance: protocol::SessionInstanceId, key: String) -> Option<Refresh> {
    use crate::session::headless::{SessionControlError, run_session_control};
    let id = key.rsplit_once('/')?.1.to_string();
    let request = ControlRequest {
        command: ControlCommand::AgentRequest { id },
        source_session: Some(instance),
        source_pane: None,
        caller_context: None,
        extension: None,
        credential: None,
    };
    match run_session_control(session, request) {
        Ok(answer) if answer.ok => Some(Refresh::Found(serde_json::from_value(answer.data?).ok()?)),
        Err(SessionControlError::Transport(_)) => None,
        _ => Some(Refresh::Gone(key)),
    }
}
