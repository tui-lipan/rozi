//! Which finished agent runs have been looked at.
//!
//! The session server counts every run an agent finishes ([`AgentRecord::completions`]) and
//! remembers how many noticed runs ([`AgentRecord::noticed_runs`]) have been looked at
//! ([`AgentRecord::seen`]). Looking at an agent in a writable client advances that count on the
//! server, clearing it across every client and host monitor watching that session. Read-only
//! clients keep their own local answer here without clearing it on the server, and clients talking
//! to an older server that omits `seen` fall back to this per-client record.
//!
//! All sources — a live pane in the session on screen, a pane in a background attachment, or a
//! summary from a host monitor — name an agent by its [`AgentInstance`], so looking at an agent
//! anywhere acknowledges it everywhere, and a row that starts or stops listing it does not make
//! its finished runs news again.
//!
//! An agent whose latest finished run has not been seen is "done, not yet looked at": the filled
//! dot in the sidebar and, when the pane shows that agent, the pane and workspace alerts. Once
//! looked at, the agent reads and sorts as idle. A run that answered another agent went to that
//! agent, so it never asks for the user's attention. Generic activities (`rozi status`, activity
//! rows) have no agent identity and keep their own per-pane flags.

use std::collections::HashMap;

use crate::session::protocol::{
    AgentInstance, AgentRecord, AgentRef, AgentRuntime, AgentState, AgentSummary,
};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentAttention {
    /// The completion count each agent had when it was last looked at.
    seen: HashMap<AgentInstance, u64>,
}

/// How a newly observed agent's history is treated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FirstSighting {
    /// Part of the first picture of a source - attaching to a session, a monitor's first snapshot of
    /// a host. Whatever finished before this client was watching is not news.
    Baseline,
    /// Appeared while this client was already watching the source, so every run it has finished
    /// happened since.
    New,
}

impl AgentAttention {
    /// Record an agent's completion count the first time it is seen, without server-side `seen`
    /// tracking (fallback for older servers).
    pub fn observe(&mut self, reference: &AgentRef, completions: u64, sighting: FirstSighting) {
        self.observe_with_seen(reference, completions, None, sighting);
    }

    /// Record an agent's completion count and optional server-tracked `seen` count.
    ///
    /// When the server tracks `seen` (`Some`), its count seeds new sightings (so finishes that
    /// happened while nobody was attached stay unseen) and monotonically advances any lower local
    /// count (so looking at an agent in another client clears it here), while never lowering a
    /// higher local count (preserving read-only clients' local answers and optimistic clears).
    /// When the server omits `seen` (`None`), falls back to the per-client baseline/new rule.
    pub fn observe_with_seen(
        &mut self,
        reference: &AgentRef,
        completions: u64,
        server_seen: Option<u64>,
        sighting: FirstSighting,
    ) -> bool {
        match server_seen {
            Some(server_seen) => {
                let entry = self.seen.entry(reference.instance());
                match entry {
                    std::collections::hash_map::Entry::Vacant(slot) => {
                        slot.insert(server_seen);
                        true
                    }
                    std::collections::hash_map::Entry::Occupied(mut slot) => {
                        let current = *slot.get();
                        if server_seen > current {
                            slot.insert(server_seen);
                            true
                        } else {
                            false
                        }
                    }
                }
            }
            None => {
                let entry = self.seen.entry(reference.instance());
                match entry {
                    std::collections::hash_map::Entry::Vacant(slot) => {
                        slot.insert(match sighting {
                            FirstSighting::Baseline => completions,
                            FirstSighting::New => 0,
                        });
                        true
                    }
                    std::collections::hash_map::Entry::Occupied(_) => false,
                }
            }
        }
    }

    pub fn observe_records(&mut self, records: &[AgentRecord], sighting: FirstSighting) -> bool {
        let mut changed = false;
        for record in records {
            changed |= self.observe_with_seen(
                &record.reference,
                record.noticed_runs(),
                record.seen,
                sighting,
            );
        }
        changed
    }

    pub fn observe_summaries(
        &mut self,
        summaries: &[AgentSummary],
        sighting: FirstSighting,
    ) -> bool {
        let mut changed = false;
        for summary in summaries {
            changed |= self.observe_with_seen(
                &summary.reference,
                summary.noticed_runs(),
                summary.seen,
                sighting,
            );
        }
        changed
    }

    /// Whether this agent finished a run that has not been looked at. Only a quiet agent can be:
    /// one that is working or waiting again shows that instead, and its next finish is news anew.
    pub fn finished_unseen(
        &self,
        reference: &AgentRef,
        completions: u64,
        state: AgentState,
    ) -> bool {
        self.finished_unseen_with_seen(reference, completions, None, state)
    }

    pub fn finished_unseen_with_seen(
        &self,
        reference: &AgentRef,
        completions: u64,
        server_seen: Option<u64>,
        state: AgentState,
    ) -> bool {
        if !state.is_quiescent() {
            return false;
        }
        let seen = match (self.seen.get(&reference.instance()).copied(), server_seen) {
            (Some(local), Some(server)) => Some(local.max(server)),
            (Some(local), None) => Some(local),
            (None, Some(server)) => Some(server),
            (None, None) => None,
        };
        seen.is_some_and(|seen| completions > seen)
    }

    pub fn runtime_finished_unseen(&self, runtime: &AgentRuntime) -> bool {
        self.finished_unseen_with_seen(
            &runtime.reference,
            runtime.announced_runs(),
            runtime.seen,
            runtime.state,
        )
    }

    pub fn summary_finished_unseen(&self, summary: &AgentSummary) -> bool {
        self.finished_unseen_with_seen(
            &summary.reference,
            summary.announced_runs(),
            summary.seen,
            summary.state,
        )
    }

    /// The user looked at this agent: every run it has finished so far is seen. Returns whether
    /// that changed anything.
    pub fn acknowledge(&mut self, reference: &AgentRef, completions: u64) -> bool {
        self.acknowledge_with_seen(reference, completions, None)
    }

    pub fn acknowledge_with_seen(
        &mut self,
        reference: &AgentRef,
        completions: u64,
        server_seen: Option<u64>,
    ) -> bool {
        let initial = server_seen.unwrap_or(completions);
        let seen = self.seen.entry(reference.instance()).or_insert(initial);
        let changed = *seen < completions;
        *seen = (*seen).max(completions);
        changed
    }

    /// Forget agents no source reports any more. An incarnation never comes back once gone, so
    /// nothing worth keeping is lost.
    pub fn retain(&mut self, mut live: impl FnMut(&AgentInstance) -> bool) {
        self.seen.retain(|agent, _| live(agent));
    }

    #[cfg(test)]
    pub(crate) fn tracked(&self) -> usize {
        self.seen.len()
    }
}

impl crate::state::State {
    /// Forget attention for agents nothing reports any more: no live pane in any attachment, and no
    /// monitor snapshot.
    pub(crate) fn prune_agent_attention(&mut self) {
        let mut live: std::collections::HashSet<AgentInstance> = std::collections::HashSet::new();
        let attachments = std::iter::once(self.current()).chain(self.background.values());
        for attachment in attachments {
            for pane in attachment
                .workspaces
                .iter()
                .flat_map(|workspace| &workspace.panes)
            {
                live.extend(pane.agents.iter().map(|record| record.reference.instance()));
            }
        }
        for pane in self.popup.iter().chain(&self.scratch.panes) {
            live.extend(pane.agents.iter().map(|record| record.reference.instance()));
        }
        let summaries = self
            .local_agent_snapshot
            .iter()
            .flat_map(|snapshot| &snapshot.agents)
            .chain(self.remote.agents.values().flatten());
        live.extend(summaries.map(|summary| summary.reference.instance()));
        self.agent_attention.retain(|agent| live.contains(agent));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference(incarnation: u64) -> AgentRef {
        AgentRef {
            incarnation,
            ..AgentRef::for_test(3, 1, None)
        }
    }

    /// Connecting to a host that finished six jobs an hour ago is not six fresh finishes; a run
    /// that ends while this client is watching is one.
    #[test]
    fn a_baseline_hides_old_finishes_and_a_new_finish_shows() {
        let mut attention = AgentAttention::default();
        attention.observe(&reference(1), 6, FirstSighting::Baseline);
        assert!(!attention.finished_unseen(&reference(1), 6, AgentState::Idle));
        assert!(attention.finished_unseen(&reference(1), 7, AgentState::Idle));
        assert!(
            !attention.finished_unseen(&reference(1), 7, AgentState::Working),
            "an agent working again shows that, not its last finish"
        );
        assert!(attention.acknowledge(&reference(1), 7));
        assert!(!attention.finished_unseen(&reference(1), 7, AgentState::Done));
        assert!(!attention.acknowledge(&reference(1), 7));
    }

    /// An agent that appears after a source was first seen started while this client watched, so
    /// a run it has already finished by the time it is first reported is still news.
    #[test]
    fn an_agent_that_appears_later_keeps_its_finishes() {
        let mut attention = AgentAttention::default();
        attention.observe(&reference(2), 1, FirstSighting::New);
        assert!(attention.finished_unseen(&reference(2), 1, AgentState::Done));
        // A second source reporting the same agent does not reset what has been seen.
        attention.observe(&reference(2), 1, FirstSighting::Baseline);
        assert!(attention.finished_unseen(&reference(2), 1, AgentState::Done));
        attention.retain(|candidate| *candidate != reference(2).instance());
        assert_eq!(attention.tracked(), 0);
    }

    /// Another window's publisher taking over lists the same agent under another row. What was
    /// seen of it stays seen; its next finish is news.
    #[test]
    fn an_agent_moving_to_another_row_keeps_what_was_seen() {
        let row = |id: &str| AgentRef {
            incarnation: 7,
            ..AgentRef::for_test(3, 1, Some(crate::session::protocol::RowKey::new("1/s", id)))
        };
        let mut attention = AgentAttention::default();
        attention.observe(&row("a"), 3, FirstSighting::New);
        assert!(attention.acknowledge(&row("a"), 3));
        attention.observe(&row("b"), 3, FirstSighting::New);
        assert!(!attention.finished_unseen(&row("b"), 3, AgentState::Idle));
        assert!(attention.finished_unseen(&row("b"), 4, AgentState::Idle));
    }

    /// One agent, two sources: its live pane and a monitor's summary of the same session. Looking
    /// at the pane acknowledges the finish both of them report, and pruning keeps an agent while
    /// any source still reports it.
    #[test]
    fn looking_at_a_pane_acknowledges_the_agent_everywhere() {
        let mut state = crate::state::State::new(
            crate::config::Config::default(),
            tui_lipan::Theme::default(),
        );
        let pane_id = state.current().workspaces[0].panes[0].id;
        let reference = AgentRef::for_test(pane_id, 1, None);
        let summary = AgentSummary {
            session: "dev".into(),
            reference: reference.clone(),
            agent: "claude".into(),
            label: "Claude Code".into(),
            state: AgentState::Idle,
            reason: None,
            blocker: None,
            task: None,
            screen_title: None,
            completions: 1,
            answered: 0,
            held: 0,
            awaiting: 0,
            helper: false,
            background: false,
            follow_ups: None,
            seen: None,
            changed_at: 0,
            handle: None,
            numbered: false,
        };
        {
            let pane = &mut state.current_mut().workspaces[0].panes[0];
            pane.terminal.detected_agent = Some(crate::session::protocol::DetectedAgent {
                blocker: None,
                agent: crate::session::protocol::AgentIdentity::new("claude", "Claude Code").into(),
                state: crate::session::protocol::DetectedAgentState::Idle,
            });
            pane.agents = vec![AgentRecord {
                reference: reference.clone(),
                completions: 1,
                answered: 0,
                held: 0,
                awaiting: 0,
                helper: false,
                follow_ups: None,
                seen: None,
                request_task: None,
                task_updated_at_unix_ms: None,
                handle: None,
            }];
        }
        state
            .agent_attention
            .observe(&reference, 0, FirstSighting::Baseline);
        state.local_agent_snapshot = Some(crate::session::discovery::LocalAgentSnapshot {
            sessions: Vec::new(),
            agents: vec![summary.clone()],
            projects: Vec::new(),
        });
        assert!(state.agent_attention.summary_finished_unseen(&summary));

        state.window_focused = true;
        state.current_mut().focused_pane = Some(pane_id);
        assert!(crate::ops::focus::acknowledge_pane_if_attended(
            &mut state, pane_id
        ));
        assert!(!state.agent_attention.summary_finished_unseen(&summary));

        state.prune_agent_attention();
        assert_eq!(state.agent_attention.tracked(), 1);
        state.current_mut().workspaces[0].panes[0].agents.clear();
        state.local_agent_snapshot = None;
        state.prune_agent_attention();
        assert_eq!(state.agent_attention.tracked(), 0);
    }

    /// A finish that happened while nobody was attached is unseen on attach when the server tracks
    /// `seen`, whereas an older server that omits `seen` still treats pre-attach finishes as a
    /// quiet baseline.
    #[test]
    fn server_seen_makes_detached_finishes_unseen_and_old_servers_fall_back_to_baseline() {
        let mut attention = AgentAttention::default();
        let tracked = reference(10);
        let legacy = reference(11);
        attention.observe_with_seen(&tracked, 2, Some(0), FirstSighting::Baseline);
        assert!(attention.finished_unseen_with_seen(&tracked, 2, Some(0), AgentState::Idle));
        assert!(attention.finished_unseen_with_seen(&tracked, 2, Some(0), AgentState::Done));

        // Another client advancing `seen` on the server clears it here too.
        assert!(attention.observe_with_seen(&tracked, 2, Some(2), FirstSighting::New));
        assert!(!attention.finished_unseen_with_seen(&tracked, 2, Some(2), AgentState::Done));

        // Older server (`seen: None`): pre-attach finishes are not news; a new finish is.
        attention.observe_with_seen(&legacy, 4, None, FirstSighting::Baseline);
        assert!(!attention.finished_unseen_with_seen(&legacy, 4, None, AgentState::Done));
        assert!(attention.finished_unseen_with_seen(&legacy, 5, None, AgentState::Idle));
    }

    /// A read-only client clears locally without notifying the server, and keeps its local answer
    /// when later server updates still report the lower `seen` count. A writable client notifies a
    /// capable server and stays quiet toward an older server lacking `agent-seen`.
    #[test]
    fn read_only_and_legacy_clients_do_not_send_mark_agent_seen_while_writable_clients_do() {
        use crate::session::client::{ClientOutbound, SessionClient};
        use crate::session::protocol::{Capabilities, Capability, ClientMessage};

        for (read_only, supports_seen, expect_sent) in [
            (false, true, true),
            (true, true, false),
            (false, false, false),
        ] {
            let mut state = crate::state::State::new(
                crate::config::Config::default(),
                tui_lipan::Theme::default(),
            );
            let (client, rx) = SessionClient::test_channel();
            let client = if supports_seen {
                client
            } else {
                client.with_capabilities(Capabilities::current().without(Capability::AgentSeen))
            };
            state.current_mut().session_client = Some(client);
            let mut shared = crate::state::SharedSessionState::new(1);
            shared.read_only = read_only;
            state.current_mut().shared = Some(shared);
            let pane_id = state.current().workspaces[0].panes[0].id;
            let reference = AgentRef::for_test(pane_id, 1, None);
            {
                let pane = &mut state.current_mut().workspaces[0].panes[0];
                pane.terminal.detected_agent = Some(crate::session::protocol::DetectedAgent {
                    blocker: None,
                    agent: crate::session::protocol::AgentIdentity::new("claude", "Claude Code")
                        .into(),
                    state: crate::session::protocol::DetectedAgentState::Idle,
                });
                pane.agents = vec![AgentRecord {
                    reference: reference.clone(),
                    completions: 2,
                    answered: 1,
                    seen: supports_seen.then_some(0),
                    held: 0,
                    awaiting: 0,
                    helper: false,
                    follow_ups: None,
                    request_task: None,
                    task_updated_at_unix_ms: None,
                    handle: None,
                }];
            }
            if !supports_seen {
                state
                    .agent_attention
                    .observe(&reference, 0, FirstSighting::Baseline);
            }
            state.window_focused = true;
            state.current_mut().focused_pane = Some(pane_id);
            assert!(crate::ops::focus::acknowledge_pane_if_attended(
                &mut state, pane_id
            ));
            let sent: Vec<_> = rx
                .try_iter()
                .filter_map(|outbound| match outbound {
                    ClientOutbound::Control(message) => Some(message),
                    _ => None,
                })
                .collect();
            if expect_sent {
                let marked = ClientMessage::MarkAgentSeen {
                    reference: reference.clone(),
                    runs: Some(1),
                };
                assert_eq!(sent, vec![marked.clone()]);
                // The connection dropped before the server heard of it. The next look says it again.
                crate::ops::focus::acknowledge_pane_if_attended(&mut state, pane_id);
                assert!(rx.try_iter().any(
                    |sent| matches!(sent, ClientOutbound::Control(message) if message == marked)
                ));
                // Once the server knows, looking says nothing.
                state.current_mut().workspaces[0].panes[0].agents[0].seen = Some(1);
                crate::ops::focus::acknowledge_pane_if_attended(&mut state, pane_id);
                assert_eq!(rx.try_iter().count(), 0);
            } else {
                assert!(sent.is_empty(), "unexpected wire message: {sent:?}");
            }
            // Even if the server still reports `seen: Some(0)`, the read-only client keeps its
            // local answer for run 1, while a later run (2) becomes unseen again.
            if read_only && supports_seen {
                assert!(!state.agent_attention.observe_with_seen(
                    &reference,
                    1,
                    Some(0),
                    FirstSighting::New
                ));
                assert!(!state.agent_attention.finished_unseen_with_seen(
                    &reference,
                    1,
                    Some(0),
                    AgentState::Done
                ));
                assert!(state.agent_attention.finished_unseen_with_seen(
                    &reference,
                    2,
                    Some(0),
                    AgentState::Done
                ));
            }
        }
    }
}
