//! The card a dialog becomes when the answer it was given takes a while to carry out: each step as
//! it happens, and how it ended.

use std::collections::VecDeque;

use super::AskpassPrompt;

/// Work under way on screen. Putting the card away drops this and leaves the work running, whose
/// end then has to be told some other way.
pub struct TaskCard {
    /// The question it came from, which its worker's reports name.
    pub session: String,
    /// The title while it works.
    pub title: &'static str,
    /// The question's `Label: value` lines that stay true while it is carried out.
    pub facts: Vec<(String, String)>,
    /// The question's widest label. The card keeps that column, so the values stay in place.
    pub label_width: usize,
    pub steps: Vec<TaskStep>,
    /// The step under way, or the last one reached.
    pub step: usize,
    /// How much of the current step is done, for one that can tell: bytes so far, and in all.
    pub progress: Option<(u64, u64)>,
    pub end: Option<TaskEnd>,
    /// Offers that arrived meanwhile. They wait for the card, whose end would otherwise go unseen.
    pub held: VecDeque<AskpassPrompt>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TaskStep {
    pub name: &'static str,
    /// Its status while it runs, ending with `…`.
    pub working: &'static str,
}

/// How the work ended, as the card says it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskEnd {
    pub title: &'static str,
    pub kind: TaskEndKind,
    pub message: String,
    pub hint: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskEndKind {
    /// Everything was done, at this effect tick. The card closes itself.
    Worked {
        at: u64,
    },
    /// Everything was done, and there is something to read about it.
    Noted,
    /// The last step did not go as hoped, which leaves the rest in place.
    Warned,
    Failed,
}

/// Where a step of the card stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskStanding {
    Waiting,
    Working,
    Done,
    Stopped,
}

impl TaskCard {
    /// The card for `question`, keeping those of its lines whose label is in `kept`.
    pub fn new(
        session: String,
        title: &'static str,
        question: &str,
        kept: &[&str],
        steps: Vec<TaskStep>,
    ) -> Self {
        let lines: Vec<(&str, &str)> = question
            .lines()
            .filter_map(|line| line.split_once(": "))
            .collect();
        Self {
            session,
            title,
            label_width: lines
                .iter()
                .map(|(label, _)| label.chars().count())
                .max()
                .unwrap_or_default(),
            facts: lines
                .into_iter()
                .filter(|(label, _)| kept.contains(label))
                .map(|(label, value)| (label.to_string(), value.to_string()))
                .collect(),
            steps,
            step: 0,
            progress: None,
            end: None,
            held: VecDeque::new(),
        }
    }

    pub fn host(&self) -> &str {
        self.facts
            .iter()
            .find(|(label, _)| label == "Host")
            .map_or("the host", |(_, value)| value)
    }

    pub fn worked(&self) -> bool {
        matches!(
            self.end,
            Some(TaskEnd {
                kind: TaskEndKind::Worked { .. },
                ..
            })
        )
    }

    pub fn standing(&self, step: usize) -> TaskStanding {
        use std::cmp::Ordering;
        let kind = self.end.as_ref().map(|end| end.kind);
        match step.cmp(&self.step) {
            _ if matches!(kind, Some(TaskEndKind::Worked { .. } | TaskEndKind::Noted)) => {
                TaskStanding::Done
            }
            Ordering::Less => TaskStanding::Done,
            Ordering::Equal if kind.is_some() => TaskStanding::Stopped,
            Ordering::Equal => TaskStanding::Working,
            Ordering::Greater => TaskStanding::Waiting,
        }
    }
}
