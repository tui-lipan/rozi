//! What a host monitor may know about an agent in a session nothing is attached to.
//!
//! The boundary this type draws is the whole point of the monitor layer:
//!
//! ```text
//! host monitor        "what exists here, and does any of it want me?"
//! session attachment  "I am participating in this session."
//! ```
//!
//! So this carries semantics only — who, what state, what it works on, when it changed. Screen
//! contents, scrollback, cwd, project, layout, and process arguments belong to an attachment, and
//! adding one of them here would turn a supervisor into a second session protocol. The terminal
//! title an agent sets is the exception that proves the rule: it travels only as the agent's name
//! for its work, filtered the way every row filters it, never as the raw title.
use serde::{Deserialize, Serialize};

/// One agent's state, as reported by the session server that owns it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct AgentSummary {
    pub session: String,
    /// Which agent this is: its pane, that pane's spawn generation, the published row for a pane
    /// running several agents, and the incarnation of the occupant. Everything identifying is
    /// here, so a respawned pane, a relaunched agent, or a row that left and came back each read as
    /// a different agent rather than as the old one changing state.
    pub reference: super::AgentRef,
    /// Agent id: the detected or reported definition (`claude`, `codex`), or for an agent publisher
    /// in a pane with neither, the row's own id.
    pub agent: String,
    /// The agent's display name (`Claude Code`). Several agents of one pane share it; [`Self::task`]
    /// is what tells them apart.
    pub label: String,
    #[serde(deserialize_with = "super::tolerant::deserialize")]
    #[cfg_attr(feature = "schema-gen", schemars(with = "super::AgentState"))]
    pub state: super::AgentState,
    /// Why the agent is in its state, as it said (`Permission required`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// A blocker recognized in the live screen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocker: Option<std::sync::Arc<super::AgentBlocker>>,
    /// What the agent works on, when it named its work. See [`super::AgentRuntime::task`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// What a pane's own agent calls its work in its terminal title, when that says more than its
    /// name or its directory: what names a run with no [`Self::task`]. `None` for a published row,
    /// whose title is its task. See [`super::agent_title::screen_title`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screen_title: Option<String>,
    /// Runs this agent has finished. See [`super::AgentRecord::completions`].
    #[serde(default, skip_serializing_if = "is_zero")]
    pub completions: u64,
    /// Of `completions`, the runs that answered another agent's request. See
    /// [`super::AgentRecord::answered`].
    #[serde(default, skip_serializing_if = "is_zero")]
    pub answered: u64,
    /// Of [`Self::noticed_runs`], how many finished runs have already been looked at. Absent when
    /// the session server does not track seen runs. See [`super::AgentRecord::seen`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seen: Option<u64>,
    /// Of `noticed_runs`, those whose finish is not news yet. See [`super::AgentRecord::held`].
    #[serde(default, skip_serializing_if = "is_zero")]
    pub held: u64,
    /// How many of its own requests this agent waits on right now.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub awaiting: u32,
    /// Whether another agent's request started its current or latest run. See
    /// [`super::AgentRecord::helper`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub helper: bool,
    /// The program lists this conversation but does not show it in the pane.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub background: bool,
    /// Whether the agent accepts mid-turn input, according to the server's definition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow_ups: Option<bool>,
    /// Unix milliseconds when this pane's semantic agent state last changed.
    pub changed_at: u64,
    /// The agent's handle, such as `codex-2`. See [`super::AgentRuntime::handle`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    /// Whether this agent carries its handle's number beside another of its kind in its session
    /// (live or in a shown conversation).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub numbered: bool,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

impl AgentSummary {
    pub fn pane(&self) -> crate::pane::id::PaneId {
        self.reference.pane.pane_id
    }

    pub fn row(&self) -> Option<&super::RowKey> {
        self.reference.slot.as_ref()
    }

    /// The finished runs worth the user's attention. See [`super::AgentRecord::noticed_runs`].
    pub fn noticed_runs(&self) -> u64 {
        self.completions.saturating_sub(self.answered)
    }

    /// The noticed runs a client may announce: all but the held ones, which become news once the
    /// agent has stopped waiting and stayed idle.
    pub fn announced_runs(&self) -> u64 {
        self.noticed_runs().saturating_sub(self.held)
    }

    /// The replies a resting agent waits for before it carries on, zero right after the last one
    /// came. `None` for an agent that is busy, or that rests with nothing to wait for.
    pub fn awaited_replies(&self) -> Option<u32> {
        (self.state.is_quiescent() && (self.awaiting > 0 || self.held > 0)).then_some(self.awaiting)
    }

    /// Whether two summaries describe the same agent, so a client can tell a state *change* from a
    /// different agent appearing in the same pane. Everything identifying is compared and nothing
    /// that varies with state is, which is what makes this usable as a diff key across polls.
    pub fn same_agent(&self, other: &Self) -> bool {
        self.session == other.session
            && self.reference.instance() == other.reference.instance()
            && self.agent == other.agent
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A host monitor matches each agent to its previous summary before reading an edge. A
    /// restarted process matched to its predecessor read `working` -> `idle` as a finished run and
    /// notified for it; matched to nothing, its first summary is a baseline.
    #[test]
    fn a_relaunched_agent_is_a_different_agent() {
        let summary = |incarnation, state| AgentSummary {
            session: "dev".into(),
            reference: super::super::AgentRef {
                pane: super::super::PaneRef {
                    session_instance: super::super::SessionInstanceId::for_test("dev"),
                    pane_id: 1,
                    generation: 1,
                },
                slot: None,
                incarnation,
            },
            agent: "pi".into(),
            label: "Pi".into(),
            state,
            reason: None,
            blocker: None,
            task: None,
            screen_title: None,
            completions: 0,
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
        use super::super::AgentState::{Idle, Working};
        assert!(summary(1, Working).same_agent(&summary(1, Idle)));
        assert!(!summary(1, Working).same_agent(&summary(2, Idle)));
    }
}
