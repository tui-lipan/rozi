//! Session-owned asynchronous requests from one agent to another.
//!
//! An `ask` is stored and typed into its target once the target is ready to take a prompt; the
//! answer comes from an explicit `agents reply`, from the target's integration, or from its screen
//! when the turn ends. Like responses, requests are ephemeral: never in snapshots, runtime
//! broadcasts, or the session event stream.
mod outgoing;

use super::headless::ReplyTo;
use super::responses::MAX_RESPONSE_BYTES;
use super::runtime::HELD_FINISH_GRACE;
use super::waits::{AgentTurnTracker, WaitKey};
use super::*;
use crate::control::{
    AgentRequestDelivery, AgentRequestDirection, AgentRequestInfo, AgentRequestList,
    AgentRequestState, AgentRequestSummary, AgentResponse, AgentResponseFidelity,
    AgentResponsePayload, AgentResponseSource, AgentTarget, ControlErrorCode, ControlResponse,
};

/// Why nothing is typed into an agent whose prompt holds text its user has not sent.
const UNSENT_TEXT: &str = "the agent's prompt holds unsent text; send or clear it";
const WAITING_FOR_RESUME: &str = "waiting for the agent to resume its conversation";

use crate::session::protocol::MAX_AGENT_PROMPT_BYTES as MAX_PROMPT_BYTES;
const MAX_DEPTH: usize = 8;
const MAX_PER_ROOT: usize = 64;
const MAX_QUEUED_PER_TARGET: usize = 16;
const MAX_RESOLVED_BYTES: usize = 16 * MAX_RESPONSE_BYTES;
/// Answered requests whose delivery slots prevent ordinary retention eviction.
const MAX_PROTECTED_BYTES: usize = 16 * MAX_RESPONSE_BYTES;
/// With `MAX_LIVE`, keeps the list of every request within one session frame.
const MAX_RESOLVED: usize = 1024;
/// Unresolved requests and answered requests whose delivery turn has not ended.
const MAX_LIVE: usize = 1024;
/// How long a target must have been stopped, with nobody typing into its pane, before a request is
/// typed into it.
const QUIET_WINDOW: Duration = Duration::from_secs(2);
/// How long after delivery a stopped agent that was never seen leaving its stopped state counts
/// as having answered anyway, so a turn too short to observe cannot hold its slot forever.
const UNDETECTED_TURN: Duration = Duration::from_secs(60);
/// How long after delivery an agent that has neither started a turn nor shown the request is
/// checked for having taken it at all. A program still starting, or busy redrawing, can drop
/// what is typed into it without a trace.
const DELIVERY_CHECK: Duration = Duration::from_secs(10);
/// How long to wait for an agent's conversation to be confirmed again during a switch.
const SWITCH_WINDOW: Duration = Duration::from_secs(10);
/// Why a turn's request fails when its agent's row and its own report never agree.
const UNSETTLED_SWITCH: &str =
    "the agent's published row and its own report kept naming different conversations";
/// How many times a request is typed into an agent that shows no trace of it.
const MAX_DELIVERY_ATTEMPTS: u8 = 2;
/// The trailing lines of a pane, visible screen and scrollback, searched for a delivered request.
const RECENT_LINES: usize = 500;
/// Why a request fails when delivery could not be confirmed.
const NOT_TAKEN: &str = "rozi never saw the request on the agent's screen";
const AMBIGUOUS_ANSWER: &str = "rozi could not tell this answer apart from others in the same run. Ask again or read the pane.";
/// How long a stopped agent whose screen keeps changing is waited on before it counts as still.
/// Some agents animate even at rest, and those must not hold their requests forever.
const SCREEN_SETTLE_LIMIT: Duration = Duration::from_secs(10);
/// What an active request says once it has been typed into its agent.
const DELIVERED: &str = "typed into the agent; waiting for its answer";
/// What an active request says once typed into an agent that was busy at the time.
const DELIVERED_MID_TURN: &str =
    "typed into the agent while it was busy; it takes it as a follow-up";
/// How many follow-up questions can join an active run.
const MAX_RIDERS: usize = 4;
/// How long a queued question or message waits before delivery to a working agent that takes follow-ups.
const DIGEST_AFTER: Duration = Duration::from_secs(5 * 60);
/// A prompt longer than this is typed as its first line and the command that shows the rest, as
/// is a message once a digest has typed this much.
const INLINE_PROMPT_BYTES: usize = 4 * 1024;
/// How much of its first line a prompt typed as a pointer shows.
const EXCERPT_CHARS: usize = 120;

/// What an ask asks for besides its target and text.
#[derive(Default)]
pub(super) struct AskOptions<'a> {
    /// The request the asking agent asks on behalf of.
    pub parent: Option<&'a str>,
    /// An earlier request whose conversation this one continues.
    pub follows: Option<&'a str>,
    /// How an asker that is not an agent of this session names itself.
    pub asker_label: Option<String>,
    /// Where an asker that is not an agent of this session says it can be reached.
    pub asker_address: Option<crate::control::AskerAddress>,
    /// Type the request in at once, or refuse it.
    pub now: bool,
    pub no_reply: bool,
}

pub(super) struct AgentRequestStore {
    outgoing: outgoing::Outgoing,
    /// Oldest first.
    requests: Vec<StoredRequest>,
    /// The request each agent is answering, until its turn ends.
    slots: HashMap<protocol::AgentRef, DeliverySlot>,
    /// Resolved no-reply messages whose receiving agent has not yet finished the run they were
    /// typed into after `reply --later` released the run's delivery slot. Kept from eviction
    /// until that agent stops and rests or leaves its pane.
    retained_digests: HashMap<protocol::AgentRef, Vec<String>>,
    awaits: HashMap<WaitKey, PendingAwait>,
    /// Whether, at the last look, an agent waited on its own requests, had just stopped, or had a
    /// finish held.
    awaiting: bool,
    /// When the next held finish becomes news.
    held_until: Option<Instant>,
    /// When unsubmitted input was last written to a pane (keyboard input, `send-text`, or
    /// `send-keys`), kept for one quiet window so requests do not type over a draft.
    pane_input: HashMap<PaneId, Instant>,
    /// When rozi last submitted a prompt to a pane, kept for one quiet window. Until the agent
    /// takes it, that prompt is what its prompt box shows, and not someone's draft.
    submitted: HashMap<PaneId, Instant>,
    /// Each watched pane's content generation, and since when it has had it.
    screens: HashMap<PaneId, (u64, Instant)>,
    /// Since when each target has been seen stopped.
    stopped_since: HashMap<protocol::AgentRef, Instant>,
    pub(super) quiet: Duration,
    undetected_turn: Duration,
    delivery_check: Duration,
    switch_window: Duration,
    digest_after: Duration,
    /// [`MAX_PROTECTED_BYTES`], or less in tests.
    protected_budget: usize,
    /// Deliveries so far. Follow-up headers order by this, not the wall clock.
    next_delivery: u64,
    /// Bumped on every change to `requests`, so attached clients are told only when it moves.
    revision: u64,
    /// The revision attached clients were last sent, and what they were sent.
    sent_revision: u64,
    sent: Vec<AgentRequestSummary>,
    /// Conversations that still have retained requests after older ones were evicted by [`Self::prune`].
    evicted_conversations: HashSet<String>,
}

impl Default for AgentRequestStore {
    fn default() -> Self {
        Self {
            outgoing: Default::default(),
            requests: Vec::new(),
            slots: HashMap::new(),
            retained_digests: HashMap::new(),
            awaits: HashMap::new(),
            awaiting: false,
            held_until: None,
            pane_input: HashMap::new(),
            submitted: HashMap::new(),
            screens: HashMap::new(),
            stopped_since: HashMap::new(),
            quiet: QUIET_WINDOW,
            undetected_turn: UNDETECTED_TURN,
            delivery_check: DELIVERY_CHECK,
            switch_window: SWITCH_WINDOW,
            digest_after: DIGEST_AFTER,
            protected_budget: MAX_PROTECTED_BYTES,
            next_delivery: 0,
            revision: 0,
            sent_revision: 0,
            sent: Vec::new(),
            evicted_conversations: HashSet::new(),
        }
    }
}

struct StoredRequest {
    info: AgentRequestInfo,
    /// Agent kind that can prove it resumed the recorded native conversation.
    target_agent: String,
    /// The native conversation the request was bound to before a handoff to a reference that
    /// names none stopped it insisting on one. Its agent can still exit and resume it.
    resumable_session: Option<String>,
    /// The pane's agent launch the request was asked of, delivered to, or later resumed in. Only a later
    /// launch can have resumed it in a conversation other than the row it was sent to.
    launch: u64,
    /// 1 for a request asked outside any other.
    depth: usize,
    /// When it was asked, for how long it has waited.
    asked: Instant,
    /// When we lost confirmation of the conversation that asked this queued question.
    asker_unconfirmed_since: Option<Instant>,
    /// Its agent will reply after the turn it was delivered in, so that turn's end does not
    /// answer it from the terminal.
    later: bool,
    /// When this request was typed in, as a count of deliveries in this session. Absent until
    /// then. The wall clock can step backwards or repeat a millisecond; this does not.
    delivered_order: Option<u64>,
}

/// One side of a conversation: an agent, in the native conversation it was in. A `/clear` or
/// a resumed session keeps the agent but not what it knew, so it starts a new conversation.
#[derive(Clone)]
struct Party<'a> {
    agent: protocol::AgentInstance,
    native_session: Option<&'a str>,
}

impl<'a> Party<'a> {
    fn new(agent: &protocol::AgentRef, native_session: Option<&'a str>) -> Self {
        Self {
            agent: agent.instance(),
            native_session,
        }
    }

    /// Whether this side, as a request recorded it, is `now`. An agent often reports its native
    /// conversation only after its first turn, so one unknown then is not a different one.
    fn is(&self, now: &Party<'_>) -> bool {
        self.agent == now.agent
            && (self.native_session.is_none() || self.native_session == now.native_session)
    }
}

/// How an asker that is not an agent of this session names itself: one line, at most
/// [`MAX_ASKER_LABEL_CHARS`] characters. It comes from outside the session, so it is never trusted
/// to name anything; it is only shown.
fn outside_asker_label(label: Option<String>) -> Option<String> {
    // Only letters, digits, and plain punctuation are kept: anything else, such as a line break,
    // an escape, a bidirectional control, or an invisible tag character, could hide or reorder
    // text, or smuggle instructions into the agent's prompt. A quote cannot close the quotes the
    // request's header puts around the label.
    let label: String = label?
        .chars()
        .map(|c| match c {
            '"' => '\'',
            c if shown_in_asker_label(c) => c,
            _ => ' ',
        })
        .collect();
    let label: String = label
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MAX_ASKER_LABEL_CHARS)
        .collect();
    (!label.is_empty()).then_some(label)
}

const MAX_ASKER_LABEL_CHARS: usize = 80;

fn shown_in_asker_label(c: char) -> bool {
    // `·` separates the pane, session and host an outside caller names itself with.
    c.is_alphanumeric() || " -_.,:;()[]/@#+'&·".contains(c)
}

/// Where an asker that is not an agent of this session says it can be reached: an exact agent in
/// another session of this machine's user, or on a trusted remote peer (configured under
/// `[remote.peers.*]` or connected through a live reverse peer bridge). Like the label it is only
/// shown, so it is kept only when every part is something a command can carry as it is, and never
/// when it names this session (or this machine as a peer), where the asker would be local. The
/// published row the agent was listed in is dropped: it does not change who the agent is, and its
/// text is the publisher's.
fn outside_asker_address(
    address: Option<crate::control::AskerAddress>,
    own_session: &str,
    own_instance: &protocol::SessionInstanceId,
    own_identity: Option<&str>,
    trusted_peers: &std::collections::BTreeMap<String, crate::config::RemotePeerConfig>,
    has_live_bridge: impl FnOnce(&str) -> bool,
) -> Option<crate::control::AskerAddress> {
    let address = address?;
    let handle = crate::session::protocol::parse_agent_handle(&address.handle)?.to_string();
    let instance = address.agent.pane.session_instance.as_str();
    let opaque = !instance.is_empty()
        && instance.len() <= MAX_SESSION_INSTANCE_CHARS
        && instance.bytes().all(|byte| byte.is_ascii_hexdigit());
    if !crate::session::naming::valid_bare_name(&address.session)
        || !opaque
        || address.agent.pane.session_instance == *own_instance
    {
        return None;
    }
    let peer = match address.peer {
        None => {
            if address.session == own_session {
                return None;
            }
            None
        }
        Some(peer) => {
            if !crate::session::remote::valid_peer_identity(&peer)
                || own_identity == Some(peer.as_str())
            {
                return None;
            }
            let reachable = trusted_peers.contains_key(&peer) || has_live_bridge(&peer);
            if !reachable {
                return None;
            }
            Some(peer)
        }
    };
    Some(crate::control::AskerAddress {
        peer,
        session: address.session,
        handle,
        agent: protocol::AgentRef {
            slot: None,
            ..address.agent
        },
    })
}

/// Longer than any session instance rozi generates, which is 32 hex digits.
const MAX_SESSION_INSTANCE_CHARS: usize = 64;

/// How the agent a request reached can write back to an asker outside its session. It names the
/// exact agent, so a session recreated under the same name refuses the reply instead of handing it
/// to a later agent with the same handle.
fn write_back(address: &crate::control::AskerAddress) -> String {
    let agent = serde_json::to_string(&address.agent).unwrap_or_default();
    match address.peer.as_deref() {
        Some(peer) => format!(
            "To write back to {}, run `rozi --peer {peer} --session {} agents ask --no-reply --ref '{agent}' -- <TEXT>`.",
            address.handle, address.session
        ),
        None => format!(
            "To write back to {}, run `rozi --session {} agents ask --no-reply --ref '{agent}' -- <TEXT>`.",
            address.handle, address.session
        ),
    }
}

/// One follow-up typed into an active delivery slot, in delivery order.
enum RunDelivery {
    /// A follow-up question that settles with this run unless answered first.
    Request(String),
    /// A `--no-reply` message or digest typed in mid-turn. Owes no answer and does not count
    /// against [`MAX_RIDERS`], yet keeps its turn position so its integration response cannot
    /// overwrite an earlier request's.
    NoReply(std::ops::Range<usize>),
}

impl RunDelivery {
    fn request_id(&self) -> Option<&str> {
        match self {
            Self::Request(id) => Some(id.as_str()),
            Self::NoReply(_) => None,
        }
    }
}

struct DeliverySlot {
    request: String,
    /// Follow-ups typed in during this run, in delivery order: questions and mid-turn
    /// no-reply digests. Keeping both in order preserves response attribution while only
    /// `RunDelivery::Request` entries count against [`MAX_RIDERS`].
    riders: Vec<RunDelivery>,
    /// Messages typed in with this run's request or a mid-turn digest that owe no answer.
    /// Their agent may still have to read them with `agents request`, so they are kept until the
    /// run ends.
    digested: Vec<String>,
    /// Something was typed in while the agent was busy, which it may take as a follow-up turn
    /// straight after this one: the run ends only once the agent has stayed stopped for a quiet
    /// window, and its requests are matched to the integration's answers.
    mid_turn: bool,
    /// What the agent's integration published during the run that may still be needed by an open
    /// request, paired with its zero-based publication order in the run. Bounded to
    /// `MAX_RIDERS + 1` payloads even when many no-reply digests arrive mid-turn.
    answers: Vec<(usize, AgentResponse)>,
    /// Latest response naming each question in this run. Several questions can share one answer.
    receipts: HashMap<String, u64>,
    /// Total number of integration responses observed in this run, including discarded ones.
    answers_seen: usize,
    /// `response_id` of the latest integration response observed in this run.
    last_answer_id: Option<u64>,
    tracker: AgentTurnTracker,
    /// When the request was last typed.
    delivered: Instant,
    /// Whether the agent has been seen leaving its stopped state since delivery.
    departed: bool,
    /// A blocker held the turn open. Wait for work to resume or for a fresh quiet window.
    waiting_after_screen_block: bool,
    /// Number of messages in the first frame, before any follow-ups.
    initial_messages: usize,
    started_idle: bool,
    /// How many times the request has been typed.
    attempts: u8,
    /// Since when the agent's published row and its own report have named different
    /// conversations.
    contradicted_since: Option<Instant>,
    /// The pane's recent text just before the request was last typed, to tell a delivery that
    /// left no trace at all from a screen that moved on to something else.
    before: u64,
}

impl DeliverySlot {
    fn request_riders(&self) -> impl Iterator<Item = &str> {
        self.riders.iter().filter_map(RunDelivery::request_id)
    }

    fn request_rider_count(&self) -> usize {
        self.request_riders().count()
    }

    fn has_request_riders(&self) -> bool {
        self.request_riders().next().is_some()
    }
}

struct PendingAwait {
    id: String,
    caller: Option<protocol::AgentRef>,
    deadline: Option<Instant>,
    reply: ReplyTo,
}

/// Which native conversation an agent is in now, as a request trusts it.
enum Answering {
    Known(String),
    Unknown,
    /// Its row and its own report name different ones.
    Contradicted,
}

enum RequesterStatus {
    Present,
    Unconfirmed,
    Gone(String),
}

/// Whether a queued request can be typed into its target now.
enum Readiness {
    Ready(protocol::AgentState),
    Wait(String),
    Fail(String),
}

/// How a delivered request's turn ended.
enum TurnOutcome {
    Failed(String),
    Answered(AgentResponse),
    /// Answered by the run's [`DeliverySlot::answers`].
    Published,
    /// Ended with nothing to answer with.
    Unanswered,
}

impl AgentRequestStore {
    /// Move every request and slot the handoff's old reference holds to its row's, under the
    /// row's id for the conversation. A request that did not yet know it is pinned to the row's,
    /// so a later conversation in that row cannot answer it.
    pub(super) fn handoff(&mut self, handoff: &super::responses::AgentHandoff) {
        let (old, new) = (&handoff.old, &handoff.new);
        self.revision += 1;
        for stored in &mut self.requests {
            if stored.info.to == *old {
                stored.info.to = new.clone();
                let known = stored.info.to_native_session.clone();
                handoff.rename_session(&mut stored.info.to_native_session);
                if stored.info.to_native_session.is_none() && known.is_some() {
                    stored.resumable_session = known;
                }
            }
            if stored.info.from.as_ref() == Some(old) {
                stored.info.from = Some(new.clone());
                handoff.rename_session(&mut stored.info.from_native_session);
            }
        }
        for pending in self.awaits.values_mut() {
            if pending.caller.as_ref() == Some(old) {
                pending.caller = Some(new.clone());
            }
        }
        if let Some(mut slot) = self.slots.remove(old) {
            slot.tracker.handoff(handoff);
            self.slots.insert(new.clone(), slot);
        }
        if let Some(retained) = self.retained_digests.remove(old) {
            self.retained_digests
                .entry(new.clone())
                .or_default()
                .extend(retained);
        }
        if let Some(since) = self.stopped_since.remove(old) {
            self.stopped_since.insert(new.clone(), since);
        }
    }

    pub(super) fn note_pane_input(&mut self, pane: PaneId) {
        self.pane_input.insert(pane, Instant::now());
    }

    /// Record that request `id` was typed into its agent, after the deliveries before it.
    fn note_delivery(&mut self, id: &str) {
        self.next_delivery = self.next_delivery.saturating_add(1);
        let order = self.next_delivery;
        if let Some(stored) = self.get_mut(id) {
            stored.delivered_order = Some(order);
        }
    }

    /// Record that rozi submitted a complete prompt (text + Enter) to `pane`.
    /// That leaves no unsent draft, so it clears any prior typing mark and resets the pane's
    /// stopped-state quiet timer.
    pub(super) fn note_prompt_submitted(&mut self, pane: PaneId) {
        self.pane_input.remove(&pane);
        self.submitted.insert(pane, Instant::now());
        self.stopped_since
            .retain(|agent, _| agent.pane.pane_id != pane);
    }

    /// The request `agent` is answering, if any.
    pub(super) fn answering(&self, agent: &protocol::AgentRef) -> Option<&str> {
        self.slots.get(agent).map(|slot| slot.request.as_str())
    }

    /// Whether request `id` was typed into `agent` in the run it is in now.
    fn in_run(&self, agent: &protocol::AgentRef, id: &str) -> bool {
        self.slots.get(agent).is_some_and(|slot| {
            slot.request == id
                || slot.request_riders().any(|rider| rider == id)
                || slot.digested.iter().any(|message| message == id)
        })
    }

    /// Whether resolved request `id` is still protected from eviction because `agent` has not yet
    /// finished the run it was typed into.
    fn is_protected(&self, agent: &protocol::AgentRef, id: &str) -> bool {
        self.in_run(agent, id)
            || self
                .retained_digests
                .get(agent)
                .is_some_and(|ids| ids.iter().any(|retained| retained == id))
    }

    /// Whether someone typed into `pane` within the quiet window.
    fn someone_typed(&self, pane: PaneId) -> bool {
        self.recent_human_input(pane).is_some()
    }

    /// When someone last typed into `pane`, if within the quiet window.
    pub(super) fn recent_human_input(&self, pane: PaneId) -> Option<Instant> {
        self.pane_input
            .get(&pane)
            .copied()
            .filter(|input| input.elapsed() < self.quiet)
    }

    /// Note what `pane` shows now.
    fn watch_screen(&mut self, pane: PaneId, generation: u64) -> bool {
        if self
            .screens
            .get(&pane)
            .is_some_and(|seen| seen.0 == generation)
        {
            return false;
        }
        self.screens.insert(pane, (generation, Instant::now()));
        true
    }

    /// Whether `pane` has shown the same thing for a quiet window, or its agent has been stopped
    /// too long to keep waiting for a screen that will not settle.
    fn screen_still(&self, pane: PaneId, stopped_since: Instant) -> bool {
        self.screen_still_at(pane, stopped_since, Instant::now())
    }

    fn screen_still_at(&self, pane: PaneId, stopped_since: Instant, now: Instant) -> bool {
        self.screens
            .get(&pane)
            .is_some_and(|&(_, since)| now.saturating_duration_since(since) >= self.quiet)
            || now.saturating_duration_since(stopped_since) >= SCREEN_SETTLE_LIMIT
    }

    /// The requests each agent waits on, of those it asked itself.
    fn awaited(&self) -> HashMap<protocol::AgentInstance, HashSet<&str>> {
        let mut awaited: HashMap<_, HashSet<&str>> = HashMap::new();
        for pending in self.awaits.values() {
            let Some(caller) = pending.caller.as_ref().map(protocol::AgentRef::instance) else {
                continue;
            };
            let asker = self
                .read(&pending.id)
                .filter(|info| !info.no_reply)
                .and_then(|info| info.from.as_ref())
                .map(protocol::AgentRef::instance);
            if asker.as_ref() == Some(&caller) {
                awaited.entry(caller).or_default().insert(&pending.id);
            }
        }
        awaited
    }

    /// A request kept here: one this session delivers, or its copy of one sent to another.
    fn read(&self, id: &str) -> Option<&AgentRequestInfo> {
        self.get(id)
            .map(|stored| &stored.info)
            .or_else(|| self.outgoing.read(id))
    }

    /// When the earliest `await` times out, or a held finish becomes news.
    pub(super) fn await_deadline(&self) -> Option<Instant> {
        self.awaits
            .values()
            .filter_map(|pending| pending.deadline)
            .chain(self.held_until)
            .min()
    }

    pub(super) fn remove_awaits(&mut self, client: ClientId) {
        self.awaits.retain(|&(holder, _), _| holder != client);
    }

    /// Replies go back to the server which accepted the request. Moving an involved
    /// pane while a request is unresolved would leave nobody able to answer it there.
    pub(super) fn involves_pane(&self, pane: &protocol::PaneRef) -> bool {
        self.requests.iter().any(|request| {
            let info = &request.info;
            !info.state.is_resolved()
                && (&info.to.pane == pane
                    || info.from.as_ref().is_some_and(|from| &from.pane == pane))
        }) || self.outgoing.summaries().any(|info| {
            !info.state.is_resolved() && info.from.as_ref().is_some_and(|from| &from.pane == pane)
        })
    }

    pub(super) fn holds_await(&self, client: ClientId) -> bool {
        self.awaits.keys().any(|&(holder, _)| holder == client)
    }

    fn get(&self, id: &str) -> Option<&StoredRequest> {
        self.requests.iter().find(|stored| stored.info.id == id)
    }

    fn get_mut(&mut self, id: &str) -> Option<&mut StoredRequest> {
        self.requests.iter_mut().find(|stored| stored.info.id == id)
    }

    pub(super) fn mark_read(
        &mut self,
        target: &protocol::AgentRef,
        session: Option<&str>,
        ids: &[String],
        response_id: u64,
    ) {
        for stored in &mut self.requests {
            let info = &mut stored.info;
            if info.to == *target
                && (info.to_native_session.is_none()
                    || info.to_native_session.as_deref() == session)
                && matches!(
                    info.delivery,
                    Some(
                        AgentRequestDelivery::Typed
                            | AgentRequestDelivery::Shown
                            | AgentRequestDelivery::Read
                    )
                )
                && ids.contains(&info.id)
            {
                if !info.no_reply
                    && !stored.later
                    && info.state == AgentRequestState::Active
                    && let Some(slot) = self.slots.get_mut(target)
                    && (slot.request == info.id || slot.request_riders().any(|id| id == info.id))
                {
                    slot.receipts.insert(info.id.clone(), response_id);
                }
                if info.delivery == Some(AgentRequestDelivery::Read) {
                    continue;
                }
                info.delivery = Some(AgentRequestDelivery::Read);
                info.updated_at_unix_ms = crate::runtime_metrics::unix_time_millis();
                if info.no_reply && info.state == AgentRequestState::Active {
                    settle(info, AgentRequestState::Delivered, None);
                }
                self.revision += 1;
            }
        }
    }

    fn info_mut(&mut self, id: &str) -> Option<&mut AgentRequestInfo> {
        self.revision += 1;
        self.get_mut(id).map(|stored| &mut stored.info)
    }

    /// Note the agent launch request `id` is answered from. Clients are not shown it.
    fn set_launch(&mut self, id: &str, launch: u64) {
        if let Some(stored) = self.get_mut(id) {
            stored.launch = launch;
        }
    }

    fn lookup(&self, id: &str) -> std::result::Result<&AgentRequestInfo, ControlResponse> {
        self.get(id).map(|stored| &stored.info).ok_or_else(|| {
            ControlResponse::error_with(
                ControlErrorCode::StaleReference,
                format!("no request `{id}` in this session"),
            )
        })
    }

    /// The conversation a new request from `from` to `to` joins, or `None` to start one. A
    /// request asked on behalf of another stays in that one's conversation; one that `follows`
    /// an earlier request to the same agent joins its conversation; otherwise an agent asking
    /// joins the latest conversation between the same two agents, either way round, as long as
    /// both are still in the native conversations it was held in. Callers that are not agents
    /// all look alike, so they never join one without `follows`.
    fn conversation(
        &self,
        from: Option<Party<'_>>,
        to: Party<'_>,
        parent: Option<&str>,
        follows: Option<&str>,
    ) -> std::result::Result<Option<String>, ControlResponse> {
        let of = |info: &AgentRequestInfo| info.conversation().to_string();
        if let Some(parent) = parent {
            return Ok(self.get(parent).map(|stored| of(&stored.info)));
        }
        if let Some(id) = follows {
            let earlier = self.lookup(id)?;
            if earlier.to.instance() != to.agent {
                return Err(invalid(format!(
                    "request `{id}` asked another agent; follow a request to this one"
                )));
            }
            // Only the asker continues its own conversation.
            if earlier.from.as_ref().map(protocol::AgentRef::instance)
                != from.as_ref().map(|from| from.agent.clone())
            {
                return Err(invalid(format!(
                    "request `{id}` was asked by someone else; follow one of your own"
                )));
            }
            // Nor can it continue once either side has moved on to another native conversation:
            // the agent no longer knows what was said. Where each side last held the conversation
            // decides, not the request named, which may predate the agent naming its own.
            let conversation = earlier.conversation();
            let still_held = |now: &Party<'_>| {
                self.last_held(conversation, &now.agent)
                    .is_none_or(|held| held.is(now))
            };
            let still_held = still_held(&to) && from.as_ref().is_none_or(still_held);
            if !still_held {
                return Err(invalid(format!(
                    "the conversation of request `{id}` ended when its agent moved to another one; ask without --follows"
                )));
            }
            return Ok(Some(of(earlier)));
        }
        let Some(from) = from else {
            return Ok(None);
        };
        // Only the latest exchange between these two agents decides: an older one, however it
        // matches, was left behind when they moved to the conversation the latest one was in.
        let latest = self
            .requests
            .iter()
            .rev()
            .map(|stored| &stored.info)
            .find_map(|info| {
                // A request asked on behalf of another belongs to that one's conversation, so
                // it says nothing about what these two agents were discussing.
                let (Some(asker), None) = (info.from.as_ref(), info.parent.as_ref()) else {
                    return None;
                };
                let asker = Party::new(asker, info.from_native_session.as_deref());
                let asked = Party::new(&info.to, info.to_native_session.as_deref());
                let still_held = if asker.agent == from.agent && asked.agent == to.agent {
                    asker.is(&from) && asked.is(&to)
                } else if asker.agent == to.agent && asked.agent == from.agent {
                    asker.is(&to) && asked.is(&from)
                } else {
                    return None;
                };
                // A cancelled, unseen request cannot start a conversation. Keep evidence of
                // native conversation changes so an older conversation cannot come back.
                let unseen_cancellation = info.state == AgentRequestState::Cancelled
                    && info.delivered_at_unix_ms.is_none();
                (!still_held || !unseen_cancellation).then_some((info, still_held))
            });
        Ok(latest
            .filter(|(_, still_held)| *still_held)
            .map(|(info, _)| of(info)))
    }

    /// How `agent` was recorded in the latest request of `conversation` it took part in, on
    /// either side, including one asked on another's behalf: it held the conversation there too.
    fn last_held(&self, conversation: &str, agent: &protocol::AgentInstance) -> Option<Party<'_>> {
        self.requests
            .iter()
            .rev()
            .map(|stored| &stored.info)
            .filter(|info| info.conversation() == conversation)
            .find_map(|info| {
                if info.to.instance() == *agent {
                    Some(Party::new(&info.to, info.to_native_session.as_deref()))
                } else {
                    info.from
                        .as_ref()
                        .filter(|from| from.instance() == *agent)
                        .map(|from| Party::new(from, info.from_native_session.as_deref()))
                }
            })
    }

    fn has_work(&self) -> bool {
        !self.slots.is_empty()
            || !self.retained_digests.is_empty()
            || !self.awaits.is_empty()
            || self.requests.iter().any(|stored| {
                stored.info.state == AgentRequestState::Queued
                    || (stored.later && stored.info.state == AgentRequestState::Active)
            })
    }

    /// Where a request asked by `from` sits in the lineage: under `parent` when it names one,
    /// else under the one request `from` owes, whether it is answering it now or promised to
    /// answer it later. Several owed requests make the parent ambiguous, so the ask must name it.
    fn lineage(
        &self,
        from: Option<&protocol::AgentRef>,
        parent: Option<&str>,
    ) -> std::result::Result<Option<(String, String, usize)>, ControlResponse> {
        let Some(from) = from else {
            return match parent {
                Some(_) => Err(invalid("only an agent can ask on behalf of a request")),
                None => Ok(None),
            };
        };
        let owed: Vec<&StoredRequest> = self
            .requests
            .iter()
            .filter(|stored| {
                // The first message owns the run. Other messages awaiting delivery
                // confirmation do not create extra parents.
                (!stored.info.no_reply
                    && self.in_run(from, &stored.info.id)
                    && stored.info.state == AgentRequestState::Active)
                    || self.answering(from) == Some(stored.info.id.as_str())
                    || (stored.later
                        && stored.info.state == AgentRequestState::Active
                        && stored.info.to == *from)
            })
            .collect();
        let parent = match (parent, owed.as_slice()) {
            (Some(id), _) => *owed
                .iter()
                .find(|stored| stored.info.id == id)
                .ok_or_else(|| {
                    not_permitted(format!(
                        "request `{id}` is not one this agent is answering or promised to answer"
                    ))
                })?,
            (None, []) => return Ok(None),
            (None, [only]) => only,
            (None, several) => {
                let ids = several
                    .iter()
                    .map(|stored| format!("`{}`", stored.info.id))
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(invalid(format!(
                    "this agent owes requests {ids}; pass --for <ID> to say which one this ask is for"
                )));
            }
        };
        Ok(Some((
            parent.info.id.clone(),
            parent.info.root.clone(),
            parent.depth + 1,
        )))
    }

    fn admit(
        &self,
        to: &protocol::AgentRef,
        lineage: Option<&(String, String, usize)>,
    ) -> std::result::Result<(), ControlResponse> {
        let refuse = |message: String| {
            Err(ControlResponse::error_with(
                ControlErrorCode::Conflict,
                message,
            ))
        };
        let live = self
            .requests
            .iter()
            .filter(|stored| {
                !stored.info.state.is_resolved()
                    || self.is_protected(&stored.info.to, &stored.info.id)
            })
            .count();
        if live >= MAX_LIVE {
            return refuse(format!("{live} requests are still live in this session"));
        }
        let queued = self
            .requests
            .iter()
            .filter(|stored| {
                stored.info.state == AgentRequestState::Queued && stored.info.to == *to
            })
            .count();
        if queued >= MAX_QUEUED_PER_TARGET {
            return refuse(format!(
                "{queued} requests are already queued for this agent"
            ));
        }
        let Some((_, root, depth)) = lineage else {
            return Ok(());
        };
        if *depth > MAX_DEPTH {
            return refuse(format!(
                "request chain `{root}` is already {MAX_DEPTH} requests deep"
            ));
        }
        let in_root = self
            .requests
            .iter()
            .filter(|stored| stored.info.root == *root)
            .count();
        if in_root >= MAX_PER_ROOT {
            return refuse(format!(
                "request chain `{root}` already has {MAX_PER_ROOT} requests"
            ));
        }
        Ok(())
    }

    /// Refuse an answer that would exceed the storage protected by unfinished delivery turns.
    fn admit_reply(
        &self,
        request: &AgentRequestInfo,
        text: &str,
    ) -> std::result::Result<(), ControlResponse> {
        if !self.is_protected(&request.to, &request.id) {
            return Ok(());
        }
        if self.protected_bytes() + request_bytes(request) + text.len() > self.protected_budget {
            return Err(conflict(
                "reply would exceed the session's 16 MiB budget for unfinished delivery turns",
            ));
        }
        Ok(())
    }

    /// What the resolved requests that unfinished delivery turns keep take up.
    fn protected_bytes(&self) -> usize {
        self.requests
            .iter()
            .filter(|stored| {
                (stored.info.state.is_resolved() || stored.info.no_reply)
                    && self.is_protected(&stored.info.to, &stored.info.id)
            })
            .map(|stored| request_bytes(&stored.info))
            .sum()
    }

    /// Whether adding `bytes` of resolved requests to an unfinished turn fits within
    /// [`Self::protected_budget`].
    fn fits_protected_budget(&self, bytes: usize) -> bool {
        self.protected_bytes().saturating_add(bytes) <= self.protected_budget
    }

    /// Whether `request` is `ancestor` or descends from it.
    fn descends_from(&self, request: &AgentRequestInfo, ancestor: &str) -> bool {
        let mut current = Some(request);
        for _ in 0..=MAX_DEPTH {
            let Some(info) = current else {
                return false;
            };
            if info.id == ancestor {
                return true;
            }
            current = info
                .parent
                .as_deref()
                .and_then(|parent| self.get(parent))
                .map(|stored| &stored.info);
        }
        false
    }

    /// A request `caller` has yet to answer, queued for it or already typed into it, that
    /// `awaited` cannot resolve without.
    fn await_cycle(
        &self,
        caller: Option<&protocol::AgentRef>,
        awaited: &str,
    ) -> Option<&AgentRequestInfo> {
        let caller = caller?;
        self.requests
            .iter()
            .map(|stored| &stored.info)
            .find(|info| {
                !info.no_reply
                    && !info.state.is_resolved()
                    && info.to == *caller
                    && self.descends_from(info, awaited)
            })
    }

    /// Note whether `agent` is stopped now, and answer since when it has been.
    fn observe(&mut self, agent: &protocol::AgentRef, stopped: bool) -> Option<Instant> {
        self.observe_at(agent, stopped, Instant::now())
    }

    fn observe_at(
        &mut self,
        agent: &protocol::AgentRef,
        stopped: bool,
        now: Instant,
    ) -> Option<Instant> {
        if !stopped {
            self.stopped_since.remove(agent);
            return None;
        }
        Some(*self.stopped_since.entry(agent.clone()).or_insert(now))
    }

    fn quiet_since(&self, pane: PaneId, stopped_since: Instant) -> bool {
        self.quiet_since_at(pane, stopped_since, Instant::now())
    }

    fn quiet_since_at(&self, pane: PaneId, stopped_since: Instant, now: Instant) -> bool {
        now.saturating_duration_since(stopped_since) >= self.quiet
            && self
                .pane_input
                .get(&pane)
                .is_none_or(|&input| now.saturating_duration_since(input) >= self.quiet)
    }

    /// Forget what no request needs any more, and drop the oldest resolved requests over the cap.
    fn prune(&mut self) {
        let quiet = self.quiet;
        self.pane_input.retain(|_, input| input.elapsed() < quiet);
        self.submitted.retain(|_, at| at.elapsed() < quiet);
        let targets: HashSet<protocol::AgentRef> = self
            .requests
            .iter()
            .filter(|stored| stored.info.state == AgentRequestState::Queued)
            .map(|stored| stored.info.to.clone())
            .chain(self.slots.keys().cloned())
            .chain(self.retained_digests.keys().cloned())
            .collect();
        self.stopped_since
            .retain(|agent, _| targets.contains(agent));
        let panes: HashSet<PaneId> = targets.iter().map(|agent| agent.pane.pane_id).collect();
        self.screens.retain(|pane, _| panes.contains(pane));
        let resolved = || {
            self.requests
                .iter()
                .filter(|stored| stored.info.state.is_resolved())
        };
        let mut resolved_count = resolved().count();
        let mut resolved_bytes: usize = resolved().map(|stored| request_bytes(&stored.info)).sum();
        while resolved_bytes > MAX_RESOLVED_BYTES || resolved_count > MAX_RESOLVED {
            let Some(index) = self.requests.iter().position(|stored| {
                stored.info.state.is_resolved()
                    && !self.is_protected(&stored.info.to, &stored.info.id)
            }) else {
                break;
            };
            let removed = self.requests.remove(index);
            self.evicted_conversations
                .insert(removed.info.conversation().to_string());
            resolved_bytes -= request_bytes(&removed.info);
            self.revision += 1;
            resolved_count -= 1;
        }
        if !self.evicted_conversations.is_empty() {
            let retained: HashSet<&str> = self
                .requests
                .iter()
                .map(|stored| stored.info.conversation())
                .collect();
            self.evicted_conversations
                .retain(|conversation| retained.contains(conversation.as_str()));
        }
    }
}

/// How many settled requests attached clients are shown besides every live one.
const SHOWN_SETTLED: usize = 32;

impl AgentRequestStore {
    fn summary(&self, info: &AgentRequestInfo) -> AgentRequestSummary {
        let mut summary = AgentRequestSummary::from(info);
        summary.earlier_evicted = self.evicted_conversations.contains(info.conversation());
        summary
    }

    /// What attached clients are shown: every live request, the most recently settled ones, and
    /// the opening retained request of each shown conversation so previews stay stable, oldest
    /// first, without prompts or answers.
    pub(super) fn summaries(&self) -> Vec<AgentRequestSummary> {
        let mut settled: Vec<&AgentRequestInfo> = self
            .requests
            .iter()
            .map(|stored| &stored.info)
            .filter(|info| info.state.is_resolved())
            .collect();
        settled.sort_by_key(|info| std::cmp::Reverse(info.updated_at_unix_ms));
        settled.truncate(SHOWN_SETTLED);
        let shown_settled: HashSet<&str> = settled.iter().map(|info| info.id.as_str()).collect();
        let shown_conversations: HashSet<&str> = self
            .requests
            .iter()
            .map(|stored| &stored.info)
            .filter(|info| !info.state.is_resolved() || shown_settled.contains(info.id.as_str()))
            .map(AgentRequestInfo::conversation)
            .collect();
        let mut openers: HashMap<&str, (&str, u64)> = HashMap::new();
        for stored in &self.requests {
            let info = &stored.info;
            let conversation = info.conversation();
            if !shown_conversations.contains(conversation) {
                continue;
            }
            let key = (info.created_at_unix_ms, info.id.as_str());
            match openers.get(conversation) {
                Some(&(best_id, best_at)) if (best_at, best_id) <= key => {}
                _ => {
                    openers.insert(conversation, (info.id.as_str(), info.created_at_unix_ms));
                }
            }
        }
        let opener_ids: HashSet<&str> = openers.values().map(|&(id, _)| id).collect();
        self.requests
            .iter()
            .map(|stored| &stored.info)
            .filter(|info| {
                !info.state.is_resolved()
                    || shown_settled.contains(info.id.as_str())
                    || opener_ids.contains(info.id.as_str())
            })
            .map(|info| self.summary(info))
            .collect()
    }
}

fn prompt_request_bytes(prompt_len: usize) -> usize {
    prompt_len + 512
}

fn request_bytes(info: &AgentRequestInfo) -> usize {
    prompt_request_bytes(info.prompt.len())
        + info
            .response
            .as_ref()
            .map_or(0, |response| response.content.text.len())
}

/// A request id no request in this session has: `rq_` and a few random hex digits, short enough
/// to read and to repeat in every prompt.
fn new_request_id(requests: &AgentRequestStore) -> String {
    loop {
        let mut bytes = [0u8; crate::control::AGENT_REQUEST_ID_HEX_LEN / 2];
        getrandom::fill(&mut bytes).expect("operating-system randomness unavailable");
        let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        let id = format!("rq_{hex}");
        if requests.get(&id).is_none() {
            return id;
        }
    }
}

fn error_text(response: ControlResponse) -> String {
    response.error.unwrap_or_default()
}

fn not_permitted(message: impl Into<String>) -> ControlResponse {
    ControlResponse::error_with(ControlErrorCode::NotPermitted, message)
}

fn conflict(message: impl Into<String>) -> ControlResponse {
    ControlResponse::error_with(ControlErrorCode::Conflict, message)
}

fn invalid(message: impl Into<String>) -> ControlResponse {
    ControlResponse::error_with(ControlErrorCode::InvalidArgument, message)
}

fn settle(info: &mut AgentRequestInfo, state: AgentRequestState, reason: Option<String>) {
    info.state = state;
    info.reason = reason;
    info.updated_at_unix_ms = crate::runtime_metrics::unix_time_millis();
}

impl SessionServer {
    pub(super) fn ask_agent(
        &mut self,
        from: Option<protocol::AgentRef>,
        target: AgentTarget,
        prompt: String,
        options: AskOptions<'_>,
    ) -> ControlResponse {
        let AskOptions {
            parent,
            follows,
            asker_label,
            asker_address,
            now,
            no_reply,
        } = options;
        if prompt.trim().is_empty() {
            return invalid("a request needs prompt text");
        }
        if prompt.len() > MAX_PROMPT_BYTES {
            return invalid(format!(
                "a request prompt is limited to {} KiB",
                MAX_PROMPT_BYTES / 1024
            ));
        }
        let to = match self.resolve_agent_wait_target(target) {
            Ok(to) => to,
            Err(response) => return response,
        };
        if from.as_ref() == Some(&to) {
            return invalid("an agent cannot ask itself");
        }
        let lineage = match self.agent_requests.lineage(from.as_ref(), parent) {
            Ok(lineage) => lineage,
            Err(response) => return response,
        };
        if lineage.is_some() && follows.is_some() {
            return invalid(
                "this ask belongs to the request you are answering, so it cannot follow another",
            );
        }
        if let Err(response) = self.agent_requests.admit(&to, lineage.as_ref()) {
            return response;
        }
        let now_state = if now {
            match self.now_readiness(&to, no_reply, prompt.len()) {
                Ok(state) => Some(state),
                Err(response) => return response,
            }
        } else {
            None
        };
        let from_native_session = from.as_ref().and_then(|from| self.answering_session(from));
        let to_native_session = self.answering_session(&to);
        let conversation = match self.agent_requests.conversation(
            from.as_ref()
                .map(|from| Party::new(from, from_native_session.as_deref())),
            Party::new(&to, to_native_session.as_deref()),
            lineage.as_ref().map(|(parent, _, _)| parent.as_str()),
            follows,
        ) {
            Ok(conversation) => conversation,
            Err(response) => return response,
        };
        let id = new_request_id(&self.agent_requests);
        let created = crate::runtime_metrics::unix_time_millis();
        let (parent, root, depth) = match lineage {
            Some((parent, root, depth)) => (Some(parent), root, depth),
            None => (None, id.clone(), 1),
        };
        let asker = from
            .as_ref()
            .and_then(|from| self.current_agent_runtime(from).ok());
        let from_handle = asker.as_ref().and_then(|runtime| runtime.handle.clone());
        let from_label = match &from {
            Some(_) => asker.map(|runtime| runtime.label),
            None => outside_asker_label(asker_label),
        };
        let from_address = from
            .is_none()
            .then(|| {
                outside_asker_address(
                    asker_address,
                    &self.session_name,
                    &self.instance_id,
                    self.settings.remote_identity.as_deref(),
                    &self.settings.remote_peers,
                    crate::session::remote::peer_bridge::has_live_bridge,
                )
            })
            .flatten();
        let target_agent = match self.current_agent_runtime(&to) {
            Ok(runtime) => runtime,
            Err(response) => return response,
        };
        let to_handle = target_agent.handle;
        let to_label = Some(target_agent.label);
        let info = AgentRequestInfo {
            conversation: Some(conversation.unwrap_or_else(|| id.clone())),
            id: id.clone(),
            root,
            parent,
            from_label,
            to_label,
            from_handle,
            to_handle,
            from_address,
            from_native_session,
            from,
            to_native_session: to_native_session.clone(),
            to: to.clone(),
            prompt,
            no_reply,
            state: AgentRequestState::Queued,
            reason: Some("waiting for the agent to be ready".into()),
            response: None,
            created_at_unix_ms: created,
            updated_at_unix_ms: created,
            delivery: None,
            delivered_at_unix_ms: None,
        };
        self.agent_requests.revision += 1;
        let launch = self.panes[&to.pane.pane_id].runtime.agent_launch;
        self.agent_requests.requests.push(StoredRequest {
            info,
            target_agent: target_agent.identity.id,
            resumable_session: None,
            launch,
            depth,
            asked: Instant::now(),
            asker_unconfirmed_since: None,
            later: false,
            delivered_order: None,
        });
        if let Some(state) = now_state {
            if to_native_session.is_none() {
                let native_session = self.answering_session(&to);
                let info = self.agent_requests.info_mut(&id).expect("just asked");
                info.to_native_session = native_session;
            }
            if let Err(reason) = self.deliver_request(std::slice::from_ref(&id), state) {
                let info = self.agent_requests.info_mut(&id).expect("just asked");
                settle(info, AgentRequestState::Failed, Some(reason));
            }
        }
        self.pump_agent_requests();
        self.agent_request(&id)
    }

    /// The state of an agent a request may be typed into now, whatever it is doing, or why not.
    /// Only what would make the typing land somewhere else refuses it: a dialog, or someone else's
    /// draft.
    fn now_readiness(
        &mut self,
        to: &protocol::AgentRef,
        no_reply: bool,
        prompt_bytes: usize,
    ) -> std::result::Result<protocol::AgentState, ControlResponse> {
        let runtime = self
            .request_agent(to)
            .map_err(|reason| ControlResponse::error_with(ControlErrorCode::AgentGone, reason))?;
        let blocked = || {
            ControlResponse::error_with(
                ControlErrorCode::AgentBlocked,
                "the agent shows a dialog; refusing to type a request into it",
            )
        };
        // A usage-limit notice is not a dialog: the request reaches the composer, and the agent
        // takes it up once its limit resets.
        let usage_limit = runtime
            .blocker
            .as_deref()
            .is_some_and(protocol::AgentBlocker::is_usage_limit);
        if runtime.state == protocol::AgentState::Blocked && !usage_limit {
            return Err(blocked());
        }
        if self.refuse_blocked_agent_screen(to.pane.pane_id).is_err() {
            return Err(blocked());
        }
        // A launching agent's work is its loading, which can drop what is typed into it.
        let loading = runtime.state == protocol::AgentState::Working
            && to.slot.is_none()
            && self
                .panes
                .get(&to.pane.pane_id)
                .is_some_and(|pane| pane.agent.launch.is_some());
        if loading {
            return Err(conflict(
                "the agent is still starting; ask without --now to queue the request",
            ));
        }
        if self.agent_requests.someone_typed(to.pane.pane_id) {
            return Err(conflict(
                "someone is typing into the agent's pane; ask again once they stop, or without --now to queue it",
            ));
        }
        if let Some(reason) = self.typing_blocker(to) {
            return Err(conflict(reason));
        }
        if self.holds_unsent_text(to.pane.pane_id) {
            return Err(conflict(format!(
                "{UNSENT_TEXT}, or ask without --now to queue the request"
            )));
        }
        if no_reply
            && !self
                .agent_requests
                .fits_protected_budget(prompt_request_bytes(prompt_bytes))
        {
            return Err(conflict(
                "message would exceed the session's 16 MiB budget for unfinished delivery turns",
            ));
        }
        if !no_reply
            && self
                .agent_requests
                .slots
                .get(to)
                .is_some_and(|slot| slot.request_rider_count() >= MAX_RIDERS)
        {
            return Err(conflict(format!(
                "{} requests were already typed into the agent while it answers request `{}`; ask without --now to queue it",
                MAX_RIDERS + 1,
                self.agent_requests.answering(to).unwrap_or_default()
            )));
        }
        Ok(runtime.state)
    }

    pub(super) fn reply_to_request(
        &mut self,
        caller: Option<protocol::AgentRef>,
        id: &str,
        text: String,
    ) -> ControlResponse {
        self.refresh_deferred_request(id);
        let request = match self.agent_requests.lookup(id) {
            Ok(request) => request,
            Err(response) => return response,
        };
        if let Some(response) = self.settled_reply(caller.as_ref(), request, &text) {
            return response;
        }
        let payload = AgentResponsePayload {
            read_requests: Vec::new(),
            text,
            turn_id: None,
            source: AgentResponseSource::AgentCli,
            fidelity: AgentResponseFidelity::Semantic,
            complete: true,
            truncated: false,
        };
        if payload.text.is_empty() {
            return invalid("a reply needs text");
        }
        if let Err((_, message)) = super::responses::validate_payload(&payload) {
            return invalid(message);
        }
        if let Err(response) = self.agent_requests.admit_reply(request, &payload.text) {
            return response;
        }
        // Kept on the request alone: `agent-cli` must not reach a peer through `agent-response`,
        // which a client without the request capability may send.
        let response = AgentResponse {
            response_id: self.agent_responses.next_id(),
            content: payload,
        };
        let info = self.agent_requests.info_mut(id).expect("looked up above");
        info.delivery = Some(AgentRequestDelivery::Read);
        info.response = Some(response);
        settle(info, AgentRequestState::Answered, None);
        let answered = info.clone();
        self.pump_agent_requests();
        ControlResponse::ok(answered)
    }

    /// The requests attached clients are shown, for a client that has just attached.
    pub(super) fn agent_requests_message(
        &self,
        include_messages: bool,
        include_sent: bool,
    ) -> protocol::ServerMessage {
        protocol::ServerMessage::AgentRequestsChanged {
            requests: self
                .agent_requests
                .sent
                .iter()
                .filter(|request| {
                    (include_messages || !request.no_reply)
                        && (include_sent || request.to_session.is_none())
                })
                .cloned()
                .collect(),
            server_now_unix_ms: crate::runtime_metrics::unix_time_millis(),
        }
    }

    /// Tell attached clients about requests that changed since they were last told.
    pub(super) fn broadcast_agent_request_changes(&mut self) {
        let store = &mut self.agent_requests;
        if store.outgoing.refresh() {
            store.revision += 1;
        }
        if store.revision == store.sent_revision {
            return;
        }
        store.sent_revision = store.revision;
        let mut requests = store.summaries();
        requests.extend(store.outgoing.summaries());
        if requests == store.sent {
            return;
        }
        store.sent = requests;
        let all = self.agent_requests_message(true, true);
        if !self
            .agent_requests
            .sent
            .iter()
            .any(|request| request.no_reply || request.to_session.is_some())
        {
            self.broadcast_control(&all);
            return;
        }
        let clients: Vec<_> = self
            .clients
            .iter()
            .filter(|client| client.attached)
            .map(|client| {
                (
                    client.id,
                    client
                        .capabilities
                        .supports(protocol::Capability::AgentAskNoReply),
                    client
                        .capabilities
                        .supports(protocol::Capability::AgentSent),
                )
            })
            .collect();
        for (id, messages, sent) in clients {
            let message = if messages && sent {
                all.clone()
            } else {
                self.agent_requests_message(messages, sent)
            };
            self.enqueue(id, Target::Client(id), message);
        }
    }

    /// Keep request `id` open for its agent to reply after the turn it was delivered in: that
    /// turn's end no longer answers it from the terminal, and the agent can take the next request.
    pub(super) fn reply_later(
        &mut self,
        caller: Option<protocol::AgentRef>,
        id: &str,
    ) -> ControlResponse {
        let request = match self.agent_requests.lookup(id) {
            Ok(request) => request,
            Err(response) => return response,
        };
        if let Some(refusal) = self.settled_reply(caller.as_ref(), request, "") {
            return refusal;
        }
        if request.state != AgentRequestState::Active {
            return conflict(format!(
                "request `{id}` is {}; only a delivered request can be answered later",
                state_name(request.state)
            ));
        }
        let to = request.to.clone();
        // The conversation the turn bound itself to, so the reply comes from the same one.
        let mut turn_session = None;
        if let Some(slot) = self.agent_requests.slots.get(&to)
            && (slot.request_riders().any(|rider| rider == id)
                || (slot.request == id && slot.has_request_riders()))
        {
            // The run goes on for what was typed in with it. The request keeps its place, so the
            // answer its turn publishes is not taken for another's; the run's end skips it.
            turn_session = slot
                .tracker
                .fence()
                .and_then(|fence| fence.native_session.clone());
        } else if self.agent_requests.answering(&to) == Some(id) {
            let slot = self
                .agent_requests
                .slots
                .remove(&to)
                .expect("answering slot");
            if !slot.digested.is_empty() {
                // Keep pointer-based messages delivered in this run protected from eviction until
                // the agent actually comes to rest, even though the slot is free for new requests.
                self.agent_requests
                    .retained_digests
                    .entry(to.clone())
                    .or_default()
                    .extend(slot.digested);
            }
            if let Some(pane) = self.panes.get_mut(&to.pane.pane_id) {
                pane.agent.end_request_run(&to);
            }
            turn_session = slot
                .tracker
                .fence()
                .and_then(|fence| fence.native_session.clone());
        }
        self.agent_requests.revision += 1;
        let stored = self
            .agent_requests
            .requests
            .iter_mut()
            .find(|stored| stored.info.id == id)
            .expect("looked up above");
        stored.later = true;
        stored.info.delivery = Some(AgentRequestDelivery::Read);
        if stored.info.to_native_session.is_none() {
            stored.info.to_native_session = turn_session;
        }
        settle(
            &mut stored.info,
            AgentRequestState::Active,
            Some(crate::control::REPLY_LATER_REASON.into()),
        );
        let deferred = stored.info.clone();
        self.pump_agent_requests();
        ControlResponse::ok(deferred)
    }

    /// The native conversation the agent `reference` names is in now, as far as a request trusts
    /// it: what every reply to a request bound to a conversation must match. None when that is
    /// unknown or contradicted.
    fn answering_session(&self, reference: &protocol::AgentRef) -> Option<String> {
        match self.answering(reference) {
            Answering::Known(session) => Some(session),
            Answering::Unknown | Answering::Contradicted => None,
        }
    }

    /// A row says which conversation it shows, unless the agent's own report on the pane names
    /// another for the row on screen. A row that lingered across its agent's exit or relaunch says
    /// nothing until that report confirms it.
    fn answering(&self, reference: &protocol::AgentRef) -> Answering {
        let current = self.response_native_session(reference);
        let known = |session: Option<String>| session.map_or(Answering::Unknown, Answering::Known);
        let Some(pane) = self.panes.get(&reference.pane.pane_id) else {
            return Answering::Unknown;
        };
        let Some(row) = reference
            .slot
            .as_ref()
            .and_then(|slot| pane.runtime.rows.iter().find(|row| row.has_key(slot)))
        else {
            return known(current);
        };
        let agent = pane
            .runtime
            .detected_agent
            .as_ref()
            .map(|detected| detected.agent.id.as_str());
        let claim = pane.runtime.integration.as_deref().filter(|claim| {
            row.active
                && claim.native_session.is_some()
                && Some(claim.identity.id.as_str()) == agent
        });
        if let Some(claim) = claim {
            return match protocol::row_reporting_session(row) {
                // A row that names no conversation cannot be held to one.
                None => Answering::Unknown,
                Some(session) if claim.native_session.as_deref() == Some(session) => known(current),
                Some(_) => Answering::Contradicted,
            };
        }
        if pane
            .agent
            .row_resume
            .is_stale(&row.publisher, &pane.agent.publisher_epochs)
        {
            return Answering::Unknown;
        }
        known(current)
    }

    /// Rebind a pending reply to a verified resume in its original pane.
    fn resumed_request_target(
        &self,
        stored: &StoredRequest,
        native_session: &str,
    ) -> std::result::Result<Option<protocol::AgentRef>, String> {
        let target = &stored.info.to;
        let pane_id = target.pane.pane_id;
        let pane = self
            .panes
            .get(&pane_id)
            .filter(|pane| pane.exited.is_none())
            .ok_or_else(|| "the agent's pane has exited".to_string())?;
        if pane.generation != target.pane.generation {
            return Err(format!("pane {pane_id} has been replaced"));
        }
        if let Some(detected) = &pane.runtime.detected_agent
            && detected.agent.id != stored.target_agent
        {
            return Err("another agent runs in the pane now".into());
        }

        let runtimes = self.agent_runtimes_for(pane_id, pane);
        // A published slot resumes in that slot while its row lasts. Existing row handoffs update
        // the stored reference when the server has evidence that a slot moved. Once the agent
        // has been launched again, the request follows the conversation on screen instead; none
        // on screen, as while the agent lists conversations to resume, is not yet a resume.
        let listed = target.slot.as_ref().and_then(|slot| {
            runtimes
                .iter()
                .find(|runtime| runtime.reference.slot.as_ref() == Some(slot))
                .cloned()
        });
        let relaunched = pane.runtime.agent_launch != stored.launch;
        let candidate = match listed {
            Some(runtime) => Some(runtime),
            None if target.slot.is_none() || relaunched => {
                match protocol::pane_agent(runtimes, &pane.runtime.rows) {
                    protocol::PaneAgent::One(runtime) => Some(*runtime),
                    protocol::PaneAgent::Missing | protocol::PaneAgent::NoneOnScreen => None,
                }
            }
            None => None,
        };
        let Some(candidate) = candidate else {
            return Ok(None);
        };
        // A row outlives the agent that ran it. With no agent detected under it, it stands in for
        // one under its own id, so the pane is still between agents.
        if candidate.identity.id != stored.target_agent {
            return if candidate.reference.slot.is_some() && pane.runtime.detected_agent.is_none() {
                Ok(None)
            } else {
                Err("another agent runs in the pane now".into())
            };
        }
        // The launch that owes the request can show another conversation and come back to it, and
        // its publisher and its own report can disagree while it switches. Only a later launch
        // in another conversation has left it for good.
        match self.answering(&candidate.reference) {
            Answering::Known(current) if current == native_session => Ok(Some(candidate.reference)),
            Answering::Known(_) | Answering::Contradicted if relaunched => {
                Err("the agent moved to another conversation".into())
            }
            Answering::Known(_) | Answering::Contradicted | Answering::Unknown => Ok(None),
        }
    }

    /// Keep delivered requests open for an explicit reply if the pane can still resume them.
    fn suspend_request_slot(&mut self, target: &protocol::AgentRef) -> bool {
        if self
            .panes
            .get(&target.pane.pane_id)
            .is_none_or(|pane| pane.exited.is_some() || pane.generation != target.pane.generation)
        {
            return false;
        }
        let slot = &self.agent_requests.slots[target];
        let ids: Vec<_> = std::iter::once(slot.request.as_str())
            .chain(slot.request_riders())
            .filter(|id| self.settles_in_run(id))
            .map(str::to_owned)
            .collect();
        let Some(session) = slot
            .tracker
            .fence()
            .and_then(|fence| fence.native_session.clone())
            .or_else(|| {
                ids.iter().find_map(|id| {
                    self.agent_requests
                        .get(id)
                        .and_then(|stored| stored.resumable_session.clone())
                })
            })
        else {
            return false;
        };
        if ids.is_empty() {
            return false;
        }
        for id in ids {
            let stored = self
                .agent_requests
                .requests
                .iter_mut()
                .find(|stored| stored.info.id == id)
                .expect("active request");
            stored.later = true;
            stored.info.to_native_session = Some(session.clone());
            settle(
                &mut stored.info,
                AgentRequestState::Active,
                Some(WAITING_FOR_RESUME.into()),
            );
            self.agent_requests.revision += 1;
        }
        let slot = self
            .agent_requests
            .slots
            .remove(target)
            .expect("suspended slot");
        self.fail_pending_messages(slot.digested);
        if let Some(pane) = self.panes.get_mut(&target.pane.pane_id) {
            pane.agent.end_request_run(target);
        }
        true
    }

    fn check_deferred_requests(&mut self) {
        let deferred: Vec<_> = self
            .agent_requests
            .requests
            .iter()
            .filter(|stored| stored.later && stored.info.state == AgentRequestState::Active)
            .map(|stored| stored.info.id.clone())
            .collect();
        for id in deferred {
            self.refresh_deferred_request(&id);
        }
    }

    fn refresh_deferred_request(&mut self, id: &str) {
        let Some(stored) = self
            .agent_requests
            .get(id)
            .filter(|stored| stored.later && stored.info.state == AgentRequestState::Active)
        else {
            return;
        };
        let info = &stored.info;
        let waiting = info.reason.as_deref() == Some(WAITING_FOR_RESUME);
        let route = self.deferred_reply_route(stored);
        match route {
            Ok(Some((target, native_session))) => {
                let unchanged =
                    info.to == target && info.to_native_session == native_session && !waiting;
                // The launch it is answered from now, even one that resumed it unobserved.
                let launch = self.panes[&target.pane.pane_id].runtime.agent_launch;
                self.agent_requests.set_launch(id, launch);
                if unchanged {
                    return;
                }
                let info = self.agent_requests.info_mut(id).expect("listed above");
                info.to = target;
                info.to_native_session = native_session;
                settle(
                    info,
                    AgentRequestState::Active,
                    Some(crate::control::REPLY_LATER_REASON.into()),
                );
            }
            Ok(None) if !waiting => {
                let info = self.agent_requests.info_mut(id).expect("listed above");
                settle(
                    info,
                    AgentRequestState::Active,
                    Some(WAITING_FOR_RESUME.into()),
                );
            }
            Ok(None) => {}
            Err(reason) => {
                let info = self.agent_requests.info_mut(id).expect("listed above");
                settle(info, AgentRequestState::Failed, Some(reason));
            }
        }
    }

    /// The route for a deferred reply. An open pane can be between agent processes.
    fn deferred_reply_route(
        &self,
        stored: &StoredRequest,
    ) -> std::result::Result<Option<(protocol::AgentRef, Option<String>)>, String> {
        let target = &stored.info.to;
        let agent = self.request_agent(target);
        let current = self.answering_session(target);
        // An agent that exits leaves the conversation it was last bound to, even one the request
        // no longer insisted on: only that one can answer it once the agent resumes.
        let resumable = agent
            .is_err()
            .then_some(stored.resumable_session.as_deref())
            .flatten();
        let Some(expected) = stored.info.to_native_session.as_deref().or(resumable) else {
            return agent.map(|agent| Some((agent.reference, current)));
        };
        if let Ok(agent) = agent
            && current.as_deref() == Some(expected)
        {
            return Ok(Some((agent.reference, current)));
        }
        Ok(self
            .resumed_request_target(stored, expected)?
            .map(|target| (target, Some(expected.to_string()))))
    }

    /// The answer to a reply that stores nothing: a refusal, or an identical repeat.
    fn settled_reply(
        &self,
        caller: Option<&protocol::AgentRef>,
        request: &AgentRequestInfo,
        text: &str,
    ) -> Option<ControlResponse> {
        let id = &request.id;
        // `--session` and `--remote` send no calling pane, so the reply has no sender at all.
        if caller.is_none() {
            return Some(not_permitted(format!(
                "a reply to request `{id}` must come from the agent it was sent to; run `rozi agents reply` in that agent's pane, without --session or --remote"
            )));
        }
        if caller != Some(&request.to) {
            return Some(not_permitted(format!(
                "only the agent request `{id}` was sent to can reply to it"
            )));
        }
        if request.to_native_session.is_some()
            && self.answering_session(&request.to) != request.to_native_session
        {
            return Some(not_permitted(format!(
                "the agent has moved to another conversation since request `{id}` was sent"
            )));
        }
        if let Some(existing) = &request.response {
            let repeat = existing.content.source == AgentResponseSource::AgentCli
                && existing.content.text == text;
            return Some(if repeat {
                ControlResponse::ok(request.clone())
            } else {
                conflict(format!("request `{id}` is already answered"))
            });
        }
        if !request.no_reply
            && request.state == AgentRequestState::Failed
            && matches!(
                request.reason.as_deref(),
                Some(NOT_TAKEN | AMBIGUOUS_ANSWER)
            )
            && !text.is_empty()
        {
            return None;
        }
        if request.no_reply || request.state.is_resolved() {
            return Some(conflict(format!(
                "request `{id}` is {}",
                state_name(request.state)
            )));
        }
        None
    }

    pub(super) fn conversation_request(&self, id: &str) -> ControlResponse {
        self.agent_requests
            .outgoing
            .read(id)
            .map_or_else(|| self.agent_request(id), ControlResponse::ok)
    }

    pub(super) fn agent_request(&self, id: &str) -> ControlResponse {
        match self.agent_requests.lookup(id) {
            Ok(request) => ControlResponse::ok(request.clone()),
            Err(response) => response,
        }
    }

    pub(super) fn agent_request_list(
        &self,
        caller: Option<protocol::AgentRef>,
        direction: Option<AgentRequestDirection>,
        include_sent: bool,
    ) -> ControlResponse {
        let filter = match (direction, caller) {
            (None, _) => None,
            (Some(direction), Some(caller)) => Some((direction, caller)),
            (Some(_), None) => {
                return invalid("--incoming and --outgoing need to be run by an agent");
            }
        };
        let mut requests: Vec<_> = self
            .agent_requests
            .requests
            .iter()
            .map(|stored| &stored.info)
            .filter(|info| match &filter {
                None => true,
                Some((AgentRequestDirection::Incoming, caller)) => info.to == *caller,
                Some((AgentRequestDirection::Outgoing, caller)) => {
                    info.from.as_ref() == Some(caller)
                }
            })
            .map(|info| self.agent_requests.summary(info))
            .collect();
        if include_sent && filter.is_none() {
            requests.extend(self.agent_requests.outgoing.summaries());
            requests.sort_by_key(|request| request.created_at_unix_ms);
        }
        ControlResponse::ok(AgentRequestList(requests))
    }

    pub(super) fn cancel_request(
        &mut self,
        caller: Option<protocol::AgentRef>,
        id: &str,
    ) -> ControlResponse {
        let request = match self.agent_requests.lookup(id) {
            Ok(request) => request,
            Err(response) => return response,
        };
        if request.from != caller {
            return not_permitted(format!("only whoever asked request `{id}` can cancel it"));
        }
        match request.state {
            AgentRequestState::Cancelled => return ControlResponse::ok(request.clone()),
            AgentRequestState::Answered
            | AgentRequestState::Delivered
            | AgentRequestState::Failed
            | AgentRequestState::Unknown => {
                return conflict(format!(
                    "request `{id}` is already {}",
                    state_name(request.state)
                ));
            }
            AgentRequestState::Queued | AgentRequestState::Active => {}
        }
        let reason = if request.delivered_at_unix_ms.is_some() {
            "cancelled by the requester after it was typed into the agent, which may still act on it"
        } else {
            "cancelled by the requester"
        };
        let info = self.agent_requests.info_mut(id).expect("looked up above");
        settle(info, AgentRequestState::Cancelled, Some(reason.into()));
        let cancelled = info.clone();
        self.pump_agent_requests();
        ControlResponse::ok(cancelled)
    }

    /// Answer at once for a resolved request, or hold `reply` until it resolves.
    pub(super) fn register_request_await(
        &mut self,
        client_id: ClientId,
        caller: Option<protocol::AgentRef>,
        id: &str,
        timeout_ms: Option<u64>,
        reply: ReplyTo,
    ) -> Option<ControlResponse> {
        let pending = PendingAwait {
            id: id.to_owned(),
            caller,
            deadline: timeout_ms
                .map(Duration::from_millis)
                .and_then(|duration| Instant::now().checked_add(duration)),
            reply,
        };
        if let Some(response) = self.await_answer(&pending) {
            return Some(response);
        }
        self.agent_requests
            .awaits
            .insert((client_id, pending.reply.hold_id()), pending);
        None
    }

    /// The answer an await gets now, or `None` while it keeps waiting.
    fn await_answer(&self, pending: &PendingAwait) -> Option<ControlResponse> {
        let request = match self.agent_requests.lookup(&pending.id) {
            Ok(request) => request,
            // The asker's own copy of what it asked another session.
            Err(response) => match self.agent_requests.outgoing.read(&pending.id) {
                Some(copy)
                    if copy.from.as_ref().map(protocol::AgentRef::instance)
                        == pending.caller.as_ref().map(protocol::AgentRef::instance) =>
                {
                    copy
                }
                _ => return Some(response),
            },
        };
        if request.state.is_resolved() {
            return Some(ControlResponse::ok(request.clone()));
        }
        if let Some(inbound) = self
            .agent_requests
            .await_cycle(pending.caller.as_ref(), &pending.id)
        {
            let id = &inbound.id;
            let mut response = conflict(format!(
                "request `{id}` is yours to answer and `{}` waits on it; answer it with `rozi agents reply {id} --format text --stdin` instead of waiting",
                pending.id
            ));
            response.data = Some(serde_json::json!({
                "incoming": {
                    "id": id,
                    "from": inbound.from,
                    "from_label": inbound.from_label,
                    "prompt": inbound.prompt,
                },
            }));
            return Some(response);
        }
        if let Ok(target) = self.request_agent(&request.to) {
            let pane = request.to.pane.pane_id;
            if request.state == AgentRequestState::Queued
                && let Some(blocker) = self.unanswered_startup_blocker(&target)
            {
                return Some(ControlResponse::error_with(
                    ControlErrorCode::AgentBlocked,
                    format!(
                        "request `{}` is queued: the agent in pane {pane} is blocked ({}); await the request again once its prompt is answered",
                        pending.id,
                        blocker.reason()
                    ),
                ));
            }
            // Nothing answers before the limit resets, which can be hours away.
            if let Some(blocker) = target.usage_limit() {
                let next = if request.state == AgentRequestState::Queued {
                    "it is typed in once the limit resets"
                } else {
                    "the agent may not answer it; ask again once the limit resets"
                };
                return Some(ControlResponse::error_with(
                    ControlErrorCode::AgentBlocked,
                    format!(
                        "request `{}` is {}: the agent in pane {pane} hit its usage limit{}; {next}",
                        pending.id,
                        state_name(request.state),
                        resets_suffix(blocker),
                    ),
                ));
            }
        }
        pending
            .deadline
            .filter(|deadline| Instant::now() >= *deadline)
            .map(|_| {
                ControlResponse::error_with(
                    ControlErrorCode::Timeout,
                    format!(
                        "timed out waiting for request `{}`; it is {}",
                        pending.id,
                        state_name(request.state)
                    ),
                )
            })
    }

    /// Send the held Enters that are due, then advance every request: settle the turns of delivered
    /// ones, deliver what is ready, and answer the awaits that can be answered.
    pub(super) fn pump_agent_requests(&mut self) {
        self.send_due_submits();
        if self.agent_requests.has_work() {
            self.watch_request_screens();
            let targets: Vec<_> = self.agent_requests.slots.keys().cloned().collect();
            for target in targets {
                self.settle_request_turn(&target);
            }
            self.release_retained_digests();
            self.check_deferred_requests();
            self.deliver_queued_requests();
            self.answer_request_awaits();
        }
        self.sync_agent_awaiting();
        self.agent_requests.prune();
    }

    /// Tell every client which agents wait on their own requests, and which finishes became news.
    fn sync_agent_awaiting(&mut self) {
        let awaited = self.agent_requests.awaited();
        if awaited.is_empty() && !self.agent_requests.awaiting {
            return;
        }
        let now = Instant::now();
        let mut held_until: Option<Instant> = None;
        let mut moved = Vec::new();
        let mut waiting = !awaited.is_empty();
        for (&id, pane) in &mut self.panes {
            let count = |incarnation| {
                let agent = protocol::AgentInstance {
                    pane: protocol::PaneRef {
                        session_instance: self.instance_id.clone(),
                        pane_id: id,
                        generation: pane.generation,
                    },
                    incarnation,
                };
                awaited.get(&agent).map_or(0, |ids| ids.len() as u32)
            };
            let (changed, due) =
                pane.agent
                    .sync_awaiting(&pane.runtime, count, now, HELD_FINISH_GRACE);
            waiting |= pane.agent.may_hold_finish(now, HELD_FINISH_GRACE);
            held_until = held_until.into_iter().chain(due).min();
            if changed {
                pane.runtime.sequence = pane.runtime.sequence.wrapping_add(1);
                moved.push((id, pane.generation, pane.runtime.clone()));
            }
        }
        self.agent_requests.awaiting = waiting;
        self.agent_requests.held_until = held_until;
        for (id, generation, state) in moved {
            let message = self.finish_pane_runtime_change(None, id, generation, state, None);
            self.broadcast_control(&message);
        }
    }

    /// Drop retention protection for digests whose delivery slot was released by `reply --later`
    /// once the receiving agent has actually stopped and rested (or left its pane).
    fn release_retained_digests(&mut self) {
        let targets: Vec<_> = self
            .agent_requests
            .retained_digests
            .keys()
            .cloned()
            .collect();
        for target in targets {
            if self.agent_requests.slots.contains_key(&target) {
                continue;
            }
            if let Ok(runtime) = self.request_agent(&target) {
                let stopped = runtime.state.is_stopped()
                    && self.agent_screen_block(target.pane.pane_id).is_none();
                let Some(since) = self.agent_requests.observe(&target, stopped) else {
                    continue;
                };
                if !self.agent_requests.screen_still(target.pane.pane_id, since)
                    || since.elapsed() < self.agent_requests.quiet
                {
                    continue;
                }
            }
            let ids = self
                .agent_requests
                .retained_digests
                .remove(&target)
                .unwrap();
            self.fail_pending_messages(ids);
        }
    }

    fn fail_pending_messages(&mut self, ids: Vec<String>) {
        for id in ids {
            if self.request_active(&id) {
                let info = self.agent_requests.info_mut(&id).unwrap();
                settle(info, AgentRequestState::Failed, Some(NOT_TAKEN.into()));
            }
        }
    }

    /// Note what the pane of every agent with a request to take or answer shows now.
    fn watch_request_screens(&mut self) {
        let panes: HashSet<PaneId> = self
            .agent_requests
            .requests
            .iter()
            .filter(|stored| stored.info.state == AgentRequestState::Queued)
            .map(|stored| stored.info.to.pane.pane_id)
            .chain(
                self.agent_requests
                    .slots
                    .keys()
                    .map(|agent| agent.pane.pane_id),
            )
            .chain(
                self.agent_requests
                    .retained_digests
                    .keys()
                    .map(|agent| agent.pane.pane_id),
            )
            .collect();
        for pane in panes {
            if let Some(p) = self.panes.get(&pane)
                && self.agent_requests.watch_screen(pane, p.content_generation)
            {
                self.observe_delivery(pane);
            }
        }
    }

    // A queued follow-up can disappear from an alternate screen well before the turn ends.
    fn observe_delivery(&mut self, pane: PaneId) {
        let pending = self.agent_requests.requests.iter_mut().filter(|stored| {
            let info = &stored.info;
            info.to.pane.pane_id == pane
                && info.state == AgentRequestState::Active
                && info.delivery == Some(AgentRequestDelivery::Typed)
                && !stored.later
        });
        let mut text = None;
        for stored in pending {
            let info = &mut stored.info;
            let screen = text.get_or_insert_with(|| {
                let screen = self.panes[&pane].screen();
                let total = screen.total_text_lines();
                screen
                    .export_text(total.saturating_sub(RECENT_LINES), total)
                    .replace('\n', "")
            });
            // A later frame can itself mention this id in its conversation header.
            if screen
                .match_indices(&info.id)
                .any(|(i, _)| !screen[..i].trim_end().ends_with("following"))
            {
                info.delivery = Some(AgentRequestDelivery::Shown);
                info.updated_at_unix_ms = crate::runtime_metrics::unix_time_millis();
                if info.no_reply {
                    settle(info, AgentRequestState::Delivered, None);
                }
                self.agent_requests.revision += 1;
            }
        }
    }

    fn settle_request_turn(&mut self, target: &protocol::AgentRef) {
        let slot = self.agent_requests.slots.get(target).expect("listed slot");
        // The history read settles it when it finishes.
        if self.reading_request_history(&slot.request) {
            return;
        }
        let runtime = match self.request_agent(target) {
            Ok(runtime) => runtime,
            Err(reason) => {
                if !self.suspend_request_slot(target) {
                    self.finish_request_turn(target, TurnOutcome::Failed(reason));
                }
                return;
            }
        };
        let answering = self.answering(target);
        let switching =
            matches!(answering, Answering::Contradicted) && !self.relaunched_since_delivery(target);
        let window = self.agent_requests.switch_window;
        let slot = slot_mut(&mut self.agent_requests, target);
        if !switching {
            slot.contradicted_since = None;
        } else if slot
            .contradicted_since
            .get_or_insert_with(Instant::now)
            .elapsed()
            < window
        {
            // The launch that took the request is switching conversations: its row and its own
            // report disagree until both have moved, and the switch may yet come back.
            return;
        } else {
            return self.finish_request_turn(target, TurnOutcome::Failed(UNSETTLED_SWITCH.into()));
        }
        let native_session = match answering {
            Answering::Known(session) => Some(session),
            Answering::Unknown | Answering::Contradicted => None,
        };
        let slot = self.agent_requests.slots.get(target).expect("listed slot");
        if slot.tracker.native_session_changed(&native_session) {
            if native_session.is_none() && self.suspend_request_slot(target) {
                return;
            }
            return self.finish_request_turn(
                target,
                TurnOutcome::Failed("the agent moved to another conversation".into()),
            );
        }
        let stopped = runtime.state.is_stopped();
        if runtime.state == protocol::AgentState::Working && !slot.departed {
            let messages = slot.digested[..slot.initial_messages].to_vec();
            for id in messages {
                if self.request_active(&id) {
                    let info = self.agent_requests.info_mut(&id).unwrap();
                    settle(info, AgentRequestState::Delivered, None);
                }
            }
        }
        self.collect_run_answers(target);
        let slot = self.agent_requests.slots.get(target).expect("listed slot");
        if !slot.mid_turn
            && let Some((_, response)) = slot.answers.first()
        {
            let response = response.clone();
            return self.finish_request_turn(target, TurnOutcome::Answered(response));
        }
        if !self.request_turn_ready(target, runtime.state) {
            return;
        }
        let rested = self.agent_rested(target);
        let undetected_turn = self.agent_requests.undetected_turn;
        let slot = slot_mut(&mut self.agent_requests, target);
        slot.tracker.adopt_native_session(native_session);
        slot.departed |= !stopped;
        let elapsed = slot.delivered.elapsed();
        let turn_ended = slot.tracker.turn_ended(stopped, Some(runtime.state));
        if slot.mid_turn {
            // Typed in while the agent was busy, the request may have been taken in that turn or
            // in one straight after it: only an agent that has come to rest has had its say.
            if !rested || !(turn_ended || slot.departed || elapsed >= undetected_turn) {
                return;
            }
            if !slot.answers.is_empty() {
                return self.finish_request_turn(target, TurnOutcome::Published);
            }
            return self.answer_request_from_screen(target);
        }
        let unconfirmed = stopped && !slot.departed && !turn_ended;
        let undetected = stopped && !slot.departed && elapsed >= undetected_turn;
        let id = slot.request.clone();
        // Neither a turn, a reply, nor the screen has shown that the agent took the request.
        if unconfirmed
            && (undetected || elapsed >= self.agent_requests.delivery_check)
            && self.request_active(&id)
            && self.agent_requests.get(&id).unwrap().info.delivery
                == Some(AgentRequestDelivery::Typed)
        {
            let before = self.agent_requests.slots[target].before;
            if !undetected
                && self.agent_requests.slots[target]
                    .digested
                    .iter()
                    .all(|id| self.request_active(id))
                && self
                    .recent_pane_text(target.pane.pane_id)
                    .is_some_and(|text| fingerprint(&text) == before)
                && self.retype_request(target)
            {
                return;
            }
            return self.finish_request_turn(target, TurnOutcome::Failed(NOT_TAKEN.into()));
        }
        // An agent can report the end of its turn while it is still writing what it answers.
        if (turn_ended || undetected) && rested {
            self.answer_request_from_screen(target);
        }
    }

    /// Whether `target`'s pane has launched its agent again since the request its turn settles was
    /// delivered.
    fn relaunched_since_delivery(&self, target: &protocol::AgentRef) -> bool {
        let slot = &self.agent_requests.slots[target];
        let launch = self
            .agent_requests
            .get(&slot.request)
            .map(|stored| stored.launch);
        self.panes
            .get(&target.pane.pane_id)
            .is_none_or(|pane| Some(pane.runtime.agent_launch) != launch)
    }

    /// One position per confirmed frame, including a single gap per digest.
    fn response_positions<'a>(&self, slot: &'a DeliverySlot) -> Vec<Option<&'a str>> {
        let seen = |id: &str| {
            self.agent_requests.get(id).is_some_and(|stored| {
                matches!(
                    stored.info.delivery,
                    Some(AgentRequestDelivery::Shown | AgentRequestDelivery::Read)
                ) || stored.info.state == AgentRequestState::Delivered
            })
        };
        let mut positions = Vec::new();
        if !slot.mid_turn
            || (slot.started_idle && slot.departed)
            || seen(&slot.request)
            || slot.digested[..slot.initial_messages]
                .iter()
                .any(|id| seen(id))
        {
            positions.push(Some(slot.request.as_str()));
        }
        for rider in &slot.riders {
            match rider {
                RunDelivery::Request(id) if seen(id) => positions.push(Some(id.as_str())),
                RunDelivery::NoReply(range)
                    if slot.digested[range.clone()].iter().any(|id| seen(id)) =>
                {
                    positions.push(None)
                }
                _ => {}
            }
        }
        positions
    }

    /// Keep what `target`'s integration published since the last look, so a run that takes several
    /// turns keeps each open request's answer even once the response journal has dropped it.
    ///
    /// At most `MAX_RIDERS + 1` payloads are retained in `slot.answers` even if many mid-turn
    /// no-reply digests trigger extra turns: `answers_seen` and `last_answer_id` track every
    /// published response lightly, while eviction always preserves the responses currently
    /// attributed to open requests.
    fn collect_run_answers(&mut self, target: &protocol::AgentRef) {
        let slot = &self.agent_requests.slots[target];
        if !std::iter::once(slot.request.as_str())
            .chain(slot.request_riders())
            .any(|id| self.settles_in_run(id))
        {
            return;
        }
        let positions = self.response_positions(slot);
        let count = positions.len();
        let open_indices: Vec<_> = positions
            .into_iter()
            .enumerate()
            .filter_map(|(i, id)| {
                id.filter(|id| self.settles_in_run(id))
                    .map(|id| (i, slot.receipts.get(id).copied()))
            })
            .collect();

        let slot = slot_mut(&mut self.agent_requests, target);
        let Some(fence) = slot.tracker.fence() else {
            return;
        };
        while let Some(response) =
            self.agent_responses
                .after_seen(target, fence, slot.last_answer_id)
        {
            let seq = slot.answers_seen;
            slot.answers_seen += 1;
            slot.last_answer_id = Some(response.response_id);
            slot.answers.push((seq, response.clone()));
        }
        // Retain at most `MAX_RIDERS + 1` payloads. Never drop a response currently attributed to
        // an open request; otherwise drop entries strictly older than the earliest open request
        // first, and then entries furthest past the nearest open request below them so trailing
        // digest acknowledgements are evicted before plausible shifted answers for open requests.
        let max_keep = MAX_RIDERS + 1;
        while slot.answers.len() > max_keep {
            let wanted: Vec<usize> = open_indices
                .iter()
                .filter_map(|&(index, receipt)| match receipt {
                    Some(id) => slot
                        .answers
                        .iter()
                        .find(|(_, answer)| answer.response_id == id)
                        .map(|(seq, _)| *seq),
                    None => Some((slot.answers_seen + index).saturating_sub(count)),
                })
                .collect();
            let min_wanted = wanted.iter().copied().min().unwrap_or(0);
            let drop_pos = slot
                .answers
                .iter()
                .enumerate()
                .max_by_key(|&(_, &(seq, _))| {
                    if wanted.contains(&seq) {
                        (0u8, 0usize, 0usize)
                    } else if seq < min_wanted {
                        (2, usize::MAX - seq, 0)
                    } else {
                        let gap = wanted
                            .iter()
                            .copied()
                            .filter(|&w| w < seq)
                            .map(|w| seq - w)
                            .min()
                            .unwrap_or(seq);
                        (1, gap, seq)
                    }
                })
                .map_or(0, |(pos, _)| pos);
            slot.answers.remove(drop_pos);
        }
    }

    /// Whether `target` has been stopped for a quiet window with its screen still, so a turn that
    /// seems to have ended has not merely paused or is still being written out.
    fn agent_rested(&self, target: &protocol::AgentRef) -> bool {
        let Some(&since) = self.agent_requests.stopped_since.get(target) else {
            return false;
        };
        let quiet = self.agent_requests.quiet;
        let screen_still = self.agent_requests.screen_still(target.pane.pane_id, since);
        let slot = self.agent_requests.slots.get(target);
        let stopped_long_enough =
            !slot.is_some_and(|slot| slot.mid_turn) || since.elapsed() >= quiet;
        screen_still && stopped_long_enough
    }

    /// A screen can clear before the agent reports work again. Wait out that gap before
    /// treating the old stopped report as a turn ending or a delivery timing out.
    fn request_turn_ready(
        &mut self,
        target: &protocol::AgentRef,
        state: protocol::AgentState,
    ) -> bool {
        let was_blocked = self.agent_requests.slots[target].waiting_after_screen_block;
        let working = state == protocol::AgentState::Working;
        let screen_blocked = (!working || was_blocked)
            && self.validate_agent_input_reference(target).is_ok()
            && self.agent_screen_block(target.pane.pane_id).is_some();
        let stopped_since = self
            .agent_requests
            .observe(target, state.is_stopped() && !screen_blocked);
        let waiting_after_screen_block = screen_blocked
            || (was_blocked
                && !working
                && stopped_since.is_none_or(|since| {
                    !self.agent_requests.quiet_since(target.pane.pane_id, since)
                }));
        self.agent_requests
            .slots
            .get_mut(target)
            .expect("listed slot")
            .waiting_after_screen_block = waiting_after_screen_block;
        !waiting_after_screen_block
    }

    /// Whether request `id` is owed by the run it was typed in: it is unanswered, and its agent
    /// has not promised a later reply. Only such a request needs proof its agent took it, since a
    /// promise could only follow reading it, and only it is settled by the run's end.
    fn settles_in_run(&self, id: &str) -> bool {
        self.agent_requests.get(id).is_some_and(|stored| {
            stored.info.state == AgentRequestState::Active && !stored.later && !stored.info.no_reply
        })
    }

    /// Type `target`'s request again after the first typing left no trace, when nothing stops a
    /// delivery now. False when it cannot be retyped, having been typed as often as it may be.
    fn retype_request(&mut self, target: &protocol::AgentRef) -> bool {
        let slot = self.agent_requests.slots.get(target).expect("listed slot");
        if slot.attempts >= MAX_DELIVERY_ATTEMPTS {
            return false;
        }
        let id = slot.request.clone();
        // The same guards as the first typing: the pane must have been quiet for the whole quiet
        // window, so a draft someone just started is never sent with the request.
        let quiet = self
            .agent_requests
            .stopped_since
            .get(target)
            .is_some_and(|since| self.agent_requests.quiet_since(target.pane.pane_id, *since));
        let blocked = !quiet
            || self.typing_blocker(target).is_some()
            || self.agent_screen_block(target.pane.pane_id).is_some()
            || self.holds_unsent_text(target.pane.pane_id);
        if blocked {
            // Typed nowhere yet; the next pump looks again, until the turn is given up on.
            return true;
        }
        let request = &self.agent_requests.get(&id).expect("slot request").info;
        let slot = &self.agent_requests.slots[target];
        let frame = if slot.digested.len() > 1 {
            self.digest_frame(&slot.digested)
        } else {
            self.request_frame(request)
        };
        let before = self
            .recent_pane_text(target.pane.pane_id)
            .map(|text| fingerprint(&text));
        let typed = self
            .session_prompt_input(target.pane.pane_id, &frame)
            .and_then(|input| self.write_prompt(target.pane.pane_id, input, false));
        if typed.is_err() {
            return false;
        }
        let slot = self
            .agent_requests
            .slots
            .get_mut(target)
            .expect("listed slot");
        slot.attempts += 1;
        slot.delivered = Instant::now();
        slot.before = before.unwrap_or_default();
        true
    }

    /// The trailing [`RECENT_LINES`] of pane `pane`, scrollback included.
    fn recent_pane_text(&self, pane: PaneId) -> Option<String> {
        let screen = self.panes.get(&pane)?.screen();
        let total = screen.total_text_lines();
        Some(screen.export_text(total.saturating_sub(RECENT_LINES), total))
    }

    /// Answer `target`'s request from what its turn left on the terminal. The slot stays occupied
    /// until any history read this starts has restored the viewport.
    fn answer_request_from_screen(&mut self, target: &protocol::AgentRef) {
        let slot = self.agent_requests.slots.get(target).expect("listed slot");
        let id = slot.request.clone();
        // A request its agent already replied to needs nothing from the screen.
        let open = self
            .response_positions(slot)
            .iter()
            .flatten()
            .any(|id| self.settles_in_run(id));
        let Some(fence) = slot.tracker.fence().cloned().filter(|_| open) else {
            return self.finish_request_turn(target, TurnOutcome::Unanswered);
        };
        let wait = super::agent_history::HistoryWait {
            consumer: super::agent_history::HistoryConsumer::Request {
                id,
                reference: target.clone(),
            },
            deadline: None,
            fence,
        };
        self.answer_from_screen(wait, Some(target.clone()));
    }

    /// Settle request `id` with what was read from `target`'s terminal, and free the slot.
    pub(super) fn finish_request_history(
        &mut self,
        target: &protocol::AgentRef,
        id: &str,
        error: Option<ControlResponse>,
        response: Option<AgentResponse>,
    ) {
        if self.agent_requests.answering(target) != Some(id) {
            return;
        }
        let outcome = match (error, response) {
            (Some(error), _) => TurnOutcome::Failed(error_text(error)),
            (None, Some(response)) => TurnOutcome::Answered(response),
            (None, None) => TurnOutcome::Unanswered,
        };
        self.finish_request_turn(target, outcome);
    }

    pub(super) fn request_active(&self, id: &str) -> bool {
        self.agent_requests
            .get(id)
            .is_some_and(|stored| stored.info.state == AgentRequestState::Active)
    }

    /// Free `target`'s slot, resolving its request if nothing has resolved it yet.
    fn finish_request_turn(&mut self, target: &protocol::AgentRef, outcome: TurnOutcome) {
        let slot = self
            .agent_requests
            .slots
            .remove(target)
            .expect("listed slot");
        if let Some(pane) = self.panes.get_mut(&target.pane.pane_id) {
            pane.agent.end_request_run(target);
        }
        let published = matches!(outcome, TurnOutcome::Published);
        let (state, reason, response) = match outcome {
            TurnOutcome::Failed(reason) => (AgentRequestState::Failed, Some(reason), None),
            TurnOutcome::Answered(response) => (AgentRequestState::Answered, None, Some(response)),
            TurnOutcome::Published => (AgentRequestState::Answered, None, None),
            TurnOutcome::Unanswered => (
                AgentRequestState::Failed,
                Some("the turn ended with nothing on screen".into()),
                None,
            ),
        };
        // What was typed in during the run is answered by its end as much as the first request.
        // The integration answers each turn: the agent takes what was typed in order (including
        // mid-turn digests), so the last answer is the last delivery's, and deliveries folded into
        // one turn share that turn's.
        let positions = self.response_positions(&slot);
        let count = positions.len();
        for id in std::iter::once(slot.request.as_str()).chain(slot.request_riders()) {
            if self.settles_in_run(id) && !positions.contains(&Some(id)) {
                let info = self.agent_requests.info_mut(id).unwrap();
                settle(info, AgentRequestState::Failed, Some(NOT_TAKEN.into()));
            }
        }
        for (index, id) in positions.into_iter().enumerate() {
            let Some(id) = id else {
                continue;
            };
            if !self.settles_in_run(id) {
                continue;
            }
            let (req_state, req_reason, mut response) = if published {
                let answer = if let Some(named) = slot.receipts.get(id) {
                    slot.answers
                        .iter()
                        .find(|(_, answer)| answer.response_id == *named)
                } else {
                    // An unseen follow-up may still have run. Only later frames can shift this answer.
                    let trailing = slot
                        .riders
                        .iter()
                        .rev()
                        .take_while(|rider| rider.request_id() != Some(id))
                        .count();
                    let wanted = slot.answers_seen.saturating_sub(count - index);
                    if wanted != slot.answers_seen.saturating_sub(trailing + 1) {
                        let info = self.agent_requests.info_mut(id).unwrap();
                        settle(
                            info,
                            AgentRequestState::Failed,
                            Some(AMBIGUOUS_ANSWER.into()),
                        );
                        continue;
                    }
                    slot.answers.iter().find(|(seq, _)| *seq == wanted)
                };
                match answer {
                    Some((_, response)) => {
                        (AgentRequestState::Answered, None, Some(response.clone()))
                    }
                    None => (
                        AgentRequestState::Failed,
                        Some(
                            "the agent's answer was evicted after too many follow-up turns in one run"
                                .into(),
                        ),
                        None,
                    ),
                }
            } else {
                (state, reason.clone(), response.clone())
            };
            if let Some(response) = response.as_mut() {
                response.response_id = self.agent_responses.next_id();
            }
            let info = self.agent_requests.info_mut(id).expect("checked above");
            info.response = response;
            settle(info, req_state, req_reason);
        }
        self.fail_pending_messages(slot.digested);
    }

    fn deliver_queued_requests(&mut self) {
        let now = Instant::now();
        let mut waiting_targets: HashSet<protocol::AgentRef> = HashSet::new();
        let queued: Vec<String> = self
            .agent_requests
            .requests
            .iter()
            .filter(|stored| stored.info.state == AgentRequestState::Queued)
            .map(|stored| stored.info.id.clone())
            .collect();
        for id in queued {
            // A digest typed for an earlier message may have taken this one too.
            let Some(to) = self
                .agent_requests
                .get(&id)
                .filter(|stored| stored.info.state == AgentRequestState::Queued)
                .map(|stored| stored.info.to.clone())
            else {
                continue;
            };
            let requester = self.requester_status(&id, now);
            if let RequesterStatus::Gone(reason) = requester {
                let info = self.agent_requests.info_mut(&id).expect("queued above");
                settle(info, AgentRequestState::Cancelled, Some(reason));
                continue;
            }
            let readiness = match self.request_readiness(&id, now) {
                failed @ Readiness::Fail(_) => failed,
                _ if matches!(requester, RequesterStatus::Unconfirmed) => {
                    Readiness::Wait("waiting to confirm the asking agent's conversation".into())
                }
                _ if waiting_targets.contains(&to) => {
                    Readiness::Wait("waiting for an earlier request to this agent".into())
                }
                Readiness::Wait(reason) => self
                    .mid_turn_delivery(&id, now)
                    .map_or(Readiness::Wait(reason), Readiness::Ready),
                other => other,
            };
            let outcome = match readiness {
                Readiness::Ready(state) => {
                    let batch = self.with_waiting_messages(&id);
                    match self.deliver_request(&batch, state) {
                        Ok(()) => continue,
                        Err(reason) => Readiness::Wait(reason),
                    }
                }
                other => other,
            };
            if matches!(outcome, Readiness::Wait(_)) {
                waiting_targets.insert(to);
            }
            let info = self.agent_requests.info_mut(&id).expect("queued above");
            match outcome {
                Readiness::Fail(reason) => settle(info, AgentRequestState::Failed, Some(reason)),
                Readiness::Wait(reason) if info.reason.as_deref() != Some(reason.as_str()) => {
                    settle(info, AgentRequestState::Queued, Some(reason));
                }
                Readiness::Wait(_) | Readiness::Ready(_) => {}
            }
        }
    }

    /// `id`, and when it is a message, the consecutive messages queued for that agent in the same
    /// conversation it is in now, oldest first: they are typed in together as one digest. The run
    /// keeps them until it ends, so only those that fit in what is left of the protected budget
    /// join; the rest wait for the next turn. `id` goes alone, as any single delivery does.
    fn with_waiting_messages(&mut self, id: &str) -> Vec<String> {
        let first = &self.agent_requests.get(id).expect("queued request").info;
        if !first.no_reply {
            return vec![id.to_owned()];
        }
        let to = first.to.clone();
        // A message queued before its agent named its conversation joins the one it is in now.
        // Readiness has already failed any message bound to another.
        let native_session =
            first
                .to_native_session
                .clone()
                .or_else(|| match self.answering(&to) {
                    Answering::Known(session) => Some(session),
                    Answering::Unknown | Answering::Contradicted => None,
                });
        let mut room = self
            .agent_requests
            .protected_budget
            .saturating_sub(self.agent_requests.protected_bytes() + request_bytes(first));
        let batch: Vec<String> = self
            .agent_requests
            .requests
            .iter()
            .map(|stored| &stored.info)
            .filter(|info| info.state == AgentRequestState::Queued && info.to == to)
            .take_while(|info| {
                info.no_reply
                    && (info.to_native_session.is_none()
                        || info.to_native_session == native_session)
            })
            .take_while(|info| {
                if info.id == id {
                    return true;
                }
                let fits = request_bytes(info) <= room;
                if fits {
                    room -= request_bytes(info);
                }
                fits
            })
            .map(|info| info.id.clone())
            .collect();
        for id in &batch {
            let info = self.agent_requests.info_mut(id).expect("listed above");
            if info.to_native_session.is_none() {
                info.to_native_session = native_session.clone();
            }
        }
        batch
    }

    /// Deliver only the head of this agent's queue, with the same guards as `--now`.
    fn mid_turn_delivery(&mut self, id: &str, now: Instant) -> Option<protocol::AgentState> {
        let stored = self.agent_requests.get(id)?;
        if now.saturating_duration_since(stored.asked) < self.agent_requests.digest_after {
            return None;
        }
        let no_reply = stored.info.no_reply;
        let prompt_len = stored.info.prompt.len();
        let to = stored.info.to.clone();
        let runtime = self.request_agent(&to).ok()?;
        let follow_ups = self
            .settings
            .agents
            .by_id(&runtime.identity.id)
            .is_some_and(|definition| definition.follow_ups);
        if !follow_ups
            || runtime.state != protocol::AgentState::Working
            || matches!(self.answering(&to), Answering::Contradicted)
        {
            return None;
        }
        let state = self.now_readiness(&to, no_reply, prompt_len).ok()?;
        if !no_reply && let Some(session) = self.answering_session(&to) {
            self.agent_requests.info_mut(id)?.to_native_session = Some(session);
        }
        Some(state)
    }

    /// Keep a queued question bound to the conversation that asked it. A publisher and
    /// the agent's own report can temporarily disagree, even within a single turn.
    fn requester_status(&mut self, id: &str, now: Instant) -> RequesterStatus {
        let stored = self.agent_requests.get(id).expect("queued request");
        let info = &stored.info;
        let Some(from) = info.from.as_ref().filter(|_| !info.no_reply) else {
            return RequesterStatus::Present;
        };
        let runtime = match self.request_agent(from) {
            Ok(runtime) => runtime,
            Err(reason) => {
                return RequesterStatus::Gone(format!("the asking agent is gone: {reason}"));
            }
        };
        let current = self.answering_session(&runtime.reference);
        let unconfirmed = stored.asker_unconfirmed_since.is_some();
        match (&info.from_native_session, &current) {
            (Some(expected), Some(session)) if expected != session => {
                return RequesterStatus::Gone(
                    "the asking agent moved to another conversation".into(),
                );
            }
            (Some(_), None) => {
                // A missing confirmation must neither let a mid-turn delivery through nor
                // hold up the target's queue forever.
                let window = self.agent_requests.switch_window;
                let request = self.agent_requests.get_mut(id).expect("queued request");
                let since = request.asker_unconfirmed_since.get_or_insert(now);
                return if now.duration_since(*since) < window {
                    RequesterStatus::Unconfirmed
                } else {
                    RequesterStatus::Gone(
                        "could not confirm the asking agent's conversation".into(),
                    )
                };
            }
            (None, Some(_)) => {
                self.agent_requests
                    .info_mut(id)
                    .expect("queued request")
                    .from_native_session = current;
            }
            _ => {}
        }
        if unconfirmed {
            self.agent_requests
                .get_mut(id)
                .expect("queued request")
                .asker_unconfirmed_since = None;
        }
        RequesterStatus::Present
    }

    /// The current runtime of `agent`, or why it is gone.
    fn request_agent(
        &self,
        agent: &protocol::AgentRef,
    ) -> std::result::Result<protocol::AgentRuntime, String> {
        if self
            .panes
            .get(&agent.pane.pane_id)
            .is_some_and(|pane| pane.exited.is_some())
        {
            return Err("the agent's pane has exited".into());
        }
        self.current_agent_runtime(agent).map_err(|response| {
            let exited = response.code == Some(ControlErrorCode::AgentReplaced)
                && self.panes.get(&agent.pane.pane_id).is_some_and(|pane| {
                    pane.runtime.detected_agent.is_none() && pane.runtime.integration.is_none()
                });
            if exited {
                "the agent exited".into()
            } else {
                error_text(response)
            }
        })
    }

    fn request_readiness(&mut self, id: &str, now: Instant) -> Readiness {
        let request = &self.agent_requests.get(id).expect("queued request").info;
        let to = request.to.clone();
        let recorded_session = request.to_native_session.clone();
        let runtime = match self.request_agent(&to) {
            Ok(runtime) => runtime,
            Err(reason) => return Readiness::Fail(reason),
        };
        let answering = self.answering(&to);
        let launch = self.agent_requests.get(id).map(|stored| stored.launch);
        // The launch it was asked of may be switching back to the conversation it is bound to.
        if matches!(answering, Answering::Contradicted)
            && recorded_session.is_some()
            && Some(self.panes[&to.pane.pane_id].runtime.agent_launch) == launch
        {
            return Readiness::Wait("the agent is switching conversations".into());
        }
        let native_session = match answering {
            Answering::Known(session) => Some(session),
            Answering::Unknown | Answering::Contradicted => None,
        };
        if recorded_session.is_some() && native_session != recorded_session {
            return Readiness::Fail("the agent moved to another conversation".into());
        }
        if let Some(busy) = self.agent_requests.answering(&to) {
            let reason = match self
                .agent_requests
                .get(busy)
                .map(|stored| stored.info.state)
            {
                Some(AgentRequestState::Answered) => {
                    format!("the agent answered request `{busy}` and is finishing its turn")
                }
                Some(AgentRequestState::Active) => {
                    format!("waiting for the agent to finish request `{busy}`")
                }
                _ => format!("waiting for the agent to end its turn on request `{busy}`"),
            };
            if !runtime.state.is_stopped() {
                self.agent_requests.observe(&to, false);
            }
            return Readiness::Wait(reason);
        }
        if !runtime.state.is_stopped() {
            self.agent_requests.observe(&to, false);
            return Readiness::Wait(runtime.usage_limit().map_or_else(
                || format!("the agent is {}", runtime.state.as_str()),
                usage_limit_text,
            ));
        }
        if let Some(reason) = self.typing_blocker(&to) {
            return Readiness::Wait(reason);
        }
        if let Some(block) = self.agent_screen_block(to.pane.pane_id) {
            self.agent_requests.observe(&to, false);
            return Readiness::Wait(match block {
                crate::agent_detection::ScreenBlock::Dialog => {
                    "the agent's screen is blocked".into()
                }
                crate::agent_detection::ScreenBlock::UsageLimit(blocker) => {
                    usage_limit_text(&blocker)
                }
            });
        }
        if self.holds_unsent_text(to.pane.pane_id) {
            return Readiness::Wait(UNSENT_TEXT.into());
        }
        let stopped_since = self
            .agent_requests
            .observe_at(&to, true, now)
            .expect("stopped agent has a timestamp");
        let screen_still = self
            .agent_requests
            .screen_still_at(to.pane.pane_id, stopped_since, now);
        if !self
            .agent_requests
            .quiet_since_at(to.pane.pane_id, stopped_since, now)
        {
            return Readiness::Wait("waiting for the agent's pane to settle".into());
        }
        // An agent can say it stopped while it is still writing out its last answer.
        if !screen_still {
            return Readiness::Wait("the agent's screen is still changing".into());
        }
        if recorded_session.is_none() {
            let info = self.agent_requests.info_mut(id).expect("queued request");
            info.to_native_session = native_session;
        }
        Readiness::Ready(runtime.state)
    }

    /// What makes typing into `to`'s pane unsafe now, whether a request is first typed or typed
    /// again: anything but the request it may already be answering.
    fn typing_blocker(&self, to: &protocol::AgentRef) -> Option<String> {
        if let Err(response) = self.validate_agent_input_reference(to) {
            return Some(error_text(response));
        }
        if self.input_locked {
            return Some("the session's input is locked".into());
        }
        if self.has_prompt_in_progress(to, true) {
            return Some("the agent has a prompt or history read in progress".into());
        }
        None
    }

    /// Whether the agent's prompt in `pane` holds text someone typed and has not sent. A request
    /// typed after it would send both as one prompt.
    fn holds_unsent_text(&mut self, pane: PaneId) -> bool {
        let quiet = self.agent_requests.quiet;
        let just_submitted = self
            .agent_requests
            .submitted
            .get(&pane)
            .is_some_and(|at| at.elapsed() < quiet);
        if just_submitted {
            return false;
        }
        let Some(pane) = self.panes.get_mut(&pane) else {
            return false;
        };
        let Some(agent) = pane.agent.identity.clone() else {
            return false;
        };
        let snapshot = pane.screen_without_change().render_snapshot();
        crate::agent_detection::holds_draft(&agent, &snapshot)
    }

    /// Type request `ids[0]` into its target, armed to recognize the end of the turn it starts,
    /// or the messages `ids` as one digest. An agent already answering another request takes it
    /// in that run; one that is busy takes it as a follow-up.
    fn deliver_request(
        &mut self,
        ids: &[String],
        state: protocol::AgentState,
    ) -> std::result::Result<(), String> {
        let id = ids[0].as_str();
        let request = &self.agent_requests.get(id).expect("queued request").info;
        let to = request.to.clone();
        let no_reply = request.no_reply;
        if no_reply {
            let batch_bytes: usize = ids
                .iter()
                .filter_map(|id| self.agent_requests.get(id))
                .map(|stored| request_bytes(&stored.info))
                .sum();
            if !self.agent_requests.fits_protected_budget(batch_bytes) {
                return Err(
                    "message would exceed the session's 16 MiB budget for unfinished delivery turns"
                        .into(),
                );
            }
        }
        let frame = if ids.len() > 1 {
            self.digest_frame(ids)
        } else {
            self.request_frame(request)
        };
        let input = self
            .session_prompt_input(to.pane.pane_id, &frame)
            .map_err(error_text)?;
        // Only a conversation the request trusts filters the answers: behind a stale or
        // contradicted row, any answer is the new agent's.
        let fence = self.agent_responses.fence(self.answering_session(&to));
        let before = self
            .recent_pane_text(to.pane.pane_id)
            .map(|text| fingerprint(&text))
            .unwrap_or_default();
        let busy = !state.is_stopped();
        let rider = self.agent_requests.slots.contains_key(&to);
        // The delivery may end without the agent ever leaving its stopped state, so the next
        // request waits out a fresh quiet window instead of inheriting the one before it.
        self.agent_requests.stopped_since.remove(&to);
        if !rider {
            self.agent_requests.slots.insert(
                to.clone(),
                DeliverySlot {
                    request: id.to_owned(),
                    riders: Vec::new(),
                    digested: Vec::new(),
                    mid_turn: busy,
                    answers: Vec::new(),
                    receipts: HashMap::new(),
                    answers_seen: 0,
                    last_answer_id: None,
                    // A busy agent's turn ends the first time it stops.
                    tracker: AgentTurnTracker::new(!busy, Some(state), false, Some(fence)),
                    delivered: Instant::now(),
                    departed: busy,
                    waiting_after_screen_block: false,
                    started_idle: !busy,
                    initial_messages: if no_reply { ids.len() } else { 0 },
                    attempts: 1,
                    contradicted_since: None,
                    before,
                },
            );
        }
        if let Err(response) = self.write_prompt(to.pane.pane_id, input, false) {
            if !rider {
                self.agent_requests.slots.remove(&to);
            }
            return Err(error_text(response));
        }
        let slot = slot_mut(&mut self.agent_requests, &to);
        let start = slot.digested.len();
        if no_reply {
            slot.digested.extend_from_slice(ids);
        }
        if rider {
            slot.riders.push(if no_reply {
                RunDelivery::NoReply(start..slot.digested.len())
            } else {
                RunDelivery::Request(id.to_owned())
            });
            slot.mid_turn = true;
        } else if let Some(pane) = self.panes.get_mut(&to.pane.pane_id) {
            pane.agent.begin_request_run(&to);
        }
        let reason = if no_reply {
            "waiting for delivery confirmation"
        } else if busy || rider {
            DELIVERED_MID_TURN
        } else {
            DELIVERED
        };
        let launch = self.panes[&to.pane.pane_id].runtime.agent_launch;
        let mut delivered_at = 0;
        for id in ids {
            self.agent_requests.set_launch(id, launch);
            let info = self.agent_requests.info_mut(id).expect("queued request");
            info.delivery = Some(AgentRequestDelivery::Typed);
            settle(info, AgentRequestState::Active, Some(reason.into()));
            info.delivered_at_unix_ms = Some(info.updated_at_unix_ms);
            delivered_at = info.updated_at_unix_ms;
            self.agent_requests.note_delivery(id);
        }
        let label = if ids.len() > 1 {
            Some(format!("{} messages", ids.len()))
        } else {
            let prompt = &self
                .agent_requests
                .get(id)
                .expect("queued request")
                .info
                .prompt;
            excerpt(prompt)
        };
        if let Some(label) = label {
            let task = protocol::AgentTask {
                label,
                delivered_at_unix_ms: delivered_at,
            };
            self.record_request_task(&to, task);
        }
        Ok(())
    }

    fn record_request_task(&mut self, target: &protocol::AgentRef, task: protocol::AgentTask) {
        let pane_id = target.pane.pane_id;
        let Some(pane) = self.panes.get_mut(&pane_id) else {
            return;
        };
        if !pane.agent.record_request_task(target, task) {
            return;
        }
        pane.runtime.sequence = pane.runtime.sequence.wrapping_add(1);
        let generation = pane.generation;
        let state = pane.runtime.clone();
        let message = self.finish_pane_runtime_change(None, pane_id, generation, state, None);
        self.broadcast_control(&message);
    }

    /// Who asked `request`, as its typed text names them: `Codex in pane 4`, or `"label",
    /// outside this session`. `None` for an asker from outside that gave no label.
    fn asker(&self, request: &AgentRequestInfo) -> Option<String> {
        match &request.from {
            Some(from) => {
                // A one-way message stays queued after its sender exits. The label was recorded
                // when it was asked, and the reference still names that pane.
                let runtime = self.current_agent_runtime(from).ok();
                let label = runtime
                    .as_ref()
                    .map(|runtime| runtime.label.clone())
                    .or_else(|| request.from_label.clone())
                    .unwrap_or_default();
                let handle = request
                    .from_handle
                    .clone()
                    .or_else(|| runtime.and_then(|runtime| runtime.handle));
                let pane = from.pane.pane_id;
                let place = if label.is_empty() {
                    format!("pane {pane}")
                } else {
                    format!("{label} in pane {pane}")
                };
                Some(match handle {
                    Some(handle) => format!("{}{handle} ({place})", protocol::AGENT_HANDLE_PREFIX),
                    None => place,
                })
            }
            None => request
                .from_label
                .as_ref()
                .map(|label| format!("\"{label}\", outside this session")),
        }
    }

    /// Several messages typed in as one: each in full while the digest stays within
    /// [`INLINE_PROMPT_BYTES`], and any that would not fit as a pointer.
    fn digest_frame(&self, ids: &[String]) -> String {
        let mut budget = INLINE_PROMPT_BYTES;
        let entries: Vec<String> = ids
            .iter()
            .filter_map(|id| self.agent_requests.get(id))
            .map(|stored| {
                let info = &stored.info;
                let asker = self
                    .asker(info)
                    .unwrap_or_else(|| "outside this session".into());
                let text = if info.prompt.len() <= budget {
                    budget -= info.prompt.len();
                    info.prompt.clone()
                } else {
                    pointer(info)
                };
                match &info.from_address {
                    Some(address) => format!("From {asker}:\n{text}\n{}", write_back(address)),
                    None => format!("From {asker}:\n{text}"),
                }
            })
            .collect();
        format!(
            "{} messages (no reply needed) {}\n\n{}",
            entries.len(),
            ids.join(" "),
            entries.join("\n\n")
        )
    }

    fn request_frame(&self, request: &AgentRequestInfo) -> String {
        // Naming the agent to itself lets it tell others who it is, as the asker is named.
        let target = request
            .to_handle
            .as_ref()
            .map(|handle| format!(" for {}{handle}", protocol::AGENT_HANDLE_PREFIX))
            .unwrap_or_default();
        let asker = self
            .asker(request)
            .map(|asker| format!("{target} from {asker}"))
            .unwrap_or(target);
        let prompt = if request.prompt.len() > INLINE_PROMPT_BYTES {
            pointer(request)
        } else {
            request.prompt.clone()
        };
        if request.no_reply {
            let back = request
                .from_address
                .as_ref()
                .map(|address| format!("\n\n{}", write_back(address)))
                .unwrap_or_default();
            return format!(
                "Message{asker} (no reply needed) {}\n\n{prompt}{back}",
                request.id
            );
        }
        // Only name a request that has already reached the conversation. Order is
        // the order they were typed, not `delivered_at_unix_ms`: that clock is what
        // a person sees, and it can step backwards or repeat a millisecond.
        let follows = self
            .agent_requests
            .requests
            .iter()
            .filter(|_| request.parent.is_none())
            .filter(|earlier| {
                earlier.info.id != request.id
                    && earlier.info.parent.is_none()
                    && earlier.info.conversation() == request.conversation()
            })
            .filter_map(|earlier| Some((earlier.delivered_order?, &earlier.info.id)))
            .max_by_key(|(order, _)| *order)
            .map(|(_, id)| format!(", following {id}"))
            .unwrap_or_default();
        format!(
            "Request {id}{asker}{follows}:\n\n{prompt}\n\nAnswer with `rozi agents reply {id} --format text --stdin`. To answer after this turn ends, such as when a background command finishes, run `rozi agents reply {id} --format text --later` first.",
            id = request.id,
        )
    }

    fn answer_request_awaits(&mut self) {
        let answered: Vec<(WaitKey, ControlResponse)> = self
            .agent_requests
            .awaits
            .iter()
            .filter_map(|(key, pending)| Some((*key, self.await_answer(pending)?)))
            .collect();
        for (key, response) in answered {
            if let Some(pending) = self.agent_requests.awaits.remove(&key) {
                self.answer_held(key.0, &pending.reply, response);
            }
        }
    }
}

/// The first line of `prompt`, without control characters and cut to [`EXCERPT_CHARS`].
fn excerpt(prompt: &str) -> Option<String> {
    let line = prompt
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    let shown: String = line
        .chars()
        .filter(|ch| !ch.is_control())
        .take(EXCERPT_CHARS)
        .collect();
    (!shown.is_empty()).then_some(shown)
}

/// A long prompt as typed: its first line and the command that shows all of it.
fn pointer(request: &AgentRequestInfo) -> String {
    let start = excerpt(&request.prompt).map_or_else(String::new, |line| format!("{line} …\n"));
    format!(
        "{start}({} KiB in all: run `rozi agents request {}` to read it)",
        request.prompt.len().div_ceil(1024),
        request.id
    )
}

fn fingerprint(text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

fn slot_mut<'a>(
    store: &'a mut AgentRequestStore,
    target: &protocol::AgentRef,
) -> &'a mut DeliverySlot {
    store.slots.get_mut(target).expect("listed slot")
}

fn state_name(state: AgentRequestState) -> &'static str {
    match state {
        AgentRequestState::Queued => "queued",
        AgentRequestState::Active => "active",
        AgentRequestState::Answered => "answered",
        AgentRequestState::Delivered => "delivered",
        AgentRequestState::Unknown => "unknown",
        AgentRequestState::Failed => "failed",
        AgentRequestState::Cancelled => "cancelled",
    }
}

/// Why a request waits on an agent at its usage limit.
fn usage_limit_text(blocker: &protocol::AgentBlocker) -> String {
    format!("the agent hit its usage limit{}", resets_suffix(blocker))
}

/// ` (resets 2pm)`, when the agent displayed its reset time.
pub(super) fn resets_suffix(blocker: &protocol::AgentBlocker) -> String {
    blocker
        .reset
        .as_ref()
        .map_or_else(String::new, |reset| format!(" (resets {reset})"))
}

#[cfg(all(test, unix))]
mod tests;
