//! The key login card: what **Use key** sets in motion, step by step, and how it ended.

use crate::session::remote::{KeyLoginOutcome, KeyLoginPlan, KeyLoginStep};

/// One key login being set up on screen. Putting the card away drops this and leaves the work
/// running, whose result then arrives as a toast.
pub struct KeyLoginCard {
    /// The offer it came from, which its worker's reports name.
    pub session: String,
    /// The offer's `Label: value` lines that stay true while it is carried out.
    pub facts: Vec<(String, String)>,
    pub plan: KeyLoginPlan,
    /// The step under way, or the last one reached.
    pub step: KeyLoginStep,
    pub outcome: Option<KeyLoginOutcome>,
    /// The effect tick at which it worked, which starts the ripple.
    pub worked_at: Option<u64>,
}

/// Where a step of the card stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyLoginStanding {
    Waiting,
    Working,
    Done,
    Stopped,
}

impl KeyLoginCard {
    pub fn new(session: String, question: &str, plan: KeyLoginPlan) -> Self {
        let facts = question
            .lines()
            .filter_map(|line| line.split_once(": "))
            .filter(|(label, _)| matches!(*label, "Host" | "Key"))
            .map(|(label, value)| (label.to_string(), value.to_string()))
            .collect();
        Self {
            session,
            facts,
            step: plan.steps().next().unwrap_or(KeyLoginStep::Authorize),
            plan,
            outcome: None,
            worked_at: None,
        }
    }

    pub fn host(&self) -> &str {
        self.facts
            .iter()
            .find(|(label, _)| label == "Host")
            .map_or("the host", |(_, value)| value)
    }

    pub fn standing(&self, step: KeyLoginStep) -> KeyLoginStanding {
        use std::cmp::Ordering;
        let succeeded = matches!(
            self.outcome,
            Some(KeyLoginOutcome::Works | KeyLoginOutcome::AsksPassphrase)
        );
        match step.cmp(&self.step) {
            _ if succeeded => KeyLoginStanding::Done,
            Ordering::Less => KeyLoginStanding::Done,
            Ordering::Equal if self.outcome.is_some() => KeyLoginStanding::Stopped,
            Ordering::Equal => KeyLoginStanding::Working,
            Ordering::Greater => KeyLoginStanding::Waiting,
        }
    }
}
