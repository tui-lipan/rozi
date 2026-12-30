//! When a phone that watches this host should keep quiet about an agent, because the person sits
//! at the computer and may see to it there.
//!
//! Attached clients report whether they have focus and when the person last did something in them
//! ([`super::protocol::ClientMessage::ReportPresence`]). A session answers a host sweep with the
//! least of those times, and the watch channel turns that into the agents to keep quiet about. A
//! client of the channel learns only those, never when the person did what.

use std::time::Duration;

use super::protocol::{AgentState, AgentSummary};

/// How long after the last key or pointer move the person still counts as busy in rozi.
const ACTIVE: Duration = Duration::from_secs(2 * 60);
/// How long someone may read what an agent did before rozi takes them to be away.
const DONE_GRACE: Duration = Duration::from_secs(45);
/// The same for an agent that waits for them, which costs more to miss.
const WAITING_GRACE: Duration = Duration::from_secs(30);
/// The most that being busy elsewhere in rozi keeps an agent waiting.
const WAITING_LIMIT: Duration = Duration::from_secs(60);

/// Whether the person may be at a client. `None` is a terminal that never told whether it has
/// focus: it may have lost it long ago, so only recent activity counts there.
pub(crate) fn is_at_client(focused: Option<bool>, idle: Duration) -> bool {
    focused.unwrap_or(idle < ACTIVE)
}

/// Whether to say nothing about this agent yet. `idle` is how long ago the person last did
/// something in a client that has focus, `None` when no client has.
///
/// Only what they did since the agent stopped shows that they are there: someone who watched a
/// long run looks the same until then as someone who left. Whoever looked at the agent itself has
/// marked a finished run as seen, and the server lists the waiting ones they looked at.
pub(crate) fn keeps_quiet(agent: &AgentSummary, idle: Option<Duration>, now_ms: u64) -> bool {
    let Some(idle) = idle else {
        return false;
    };
    let since = Duration::from_millis(now_ms.saturating_sub(agent.changed_at));
    let acted = idle < since;
    match agent.state {
        AgentState::Blocked | AgentState::Error => {
            since < WAITING_GRACE || acted && since < WAITING_LIMIT
        }
        AgentState::Idle | AgentState::Done => {
            let unseen = agent.seen.map_or(agent.state == AgentState::Done, |seen| {
                agent.announced_runs() > seen
            });
            unseen && (since < DONE_GRACE || acted && idle < ACTIVE)
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STOPPED: u64 = 1_000_000;

    /// Whether an agent is kept quiet `since` seconds after it stopped, with the person idle for
    /// `idle` seconds.
    fn quiet(state: AgentState, seen: u64, since: u64, idle: Option<u64>) -> bool {
        let agent = serde_json::from_value(serde_json::json!({
            "session": "dev",
            "reference": {
                "pane": {
                    "session_instance": crate::session::protocol::SessionInstanceId::for_test("dev"),
                    "pane_id": 1,
                    "generation": 1,
                },
                "incarnation": 1,
            },
            "agent": "claude",
            "label": "Claude Code",
            "state": state,
            "completions": 1,
            "seen": seen,
            "changed_at": STOPPED,
        }))
        .unwrap();
        keeps_quiet(
            &agent,
            idle.map(Duration::from_secs),
            STOPPED + since * 1000,
        )
    }

    #[test]
    fn someone_who_left_the_pane_open_hears_of_it_soon() {
        // However recently they did something before it stopped.
        for before in [1, 600] {
            assert!(quiet(AgentState::Done, 0, 44, Some(44 + before)));
            assert!(!quiet(AgentState::Done, 0, 45, Some(45 + before)));
            assert!(quiet(AgentState::Blocked, 0, 29, Some(29 + before)));
            assert!(!quiet(AgentState::Blocked, 0, 30, Some(30 + before)));
        }
    }

    #[test]
    fn someone_busy_in_rozi_hears_of_what_waits_but_not_of_what_is_done() {
        assert!(quiet(AgentState::Done, 0, 600, Some(5)));
        assert!(!quiet(AgentState::Done, 0, 600, Some(120)));
        assert!(quiet(AgentState::Error, 0, 59, Some(5)));
        assert!(!quiet(AgentState::Error, 0, 60, Some(5)));
    }

    #[test]
    fn nothing_is_kept_from_someone_who_is_not_there_or_has_seen_it() {
        assert!(!quiet(AgentState::Done, 0, 0, None));
        assert!(!quiet(AgentState::Blocked, 0, 0, None));
        assert!(!quiet(AgentState::Done, 1, 1, Some(0)));
        assert!(!quiet(AgentState::Working, 0, 1, Some(0)));
    }
}
