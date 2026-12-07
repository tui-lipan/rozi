//! What a person reads for an agent.
//!
//! Agents and the CLI address an agent by its handle (`codex-3`, written `rozi:codex-3`). People
//! read its name instead: the agent's own label (`Codex`), with the handle's number only while
//! another agent of the same kind is about (`Codex 3`). The number is the handle's own, never a
//! recount, so `rozi:codex-3` in an agent's text and **Codex 3** on screen stay one agent.

use std::collections::{BTreeSet, HashMap};

use tui_lipan::prelude::*;

/// An agent's name as a person reads it. See the module documentation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AgentName {
    label: String,
    number: Option<u32>,
}

impl AgentName {
    /// The name of an agent with no handle, or none beside another of its kind: its label alone.
    #[cfg(test)]
    pub(crate) fn plain(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            number: None,
        }
    }

    /// `Codex 3`, or `Codex` when no other agent of its kind is about.
    pub(crate) fn text(&self) -> String {
        match self.number {
            Some(number) => format!("{} {number}", self.label),
            None => self.label.clone(),
        }
    }

    /// The name in `style`, its number in `number`, so the name reads first.
    pub(crate) fn spans(&self, style: Style, number: Style) -> Vec<Span> {
        let mut spans = vec![Span::new(self.label.clone()).style(style)];
        if let Some(value) = self.number {
            spans.push(Span::new(format!(" {value}")).style(number));
        }
        spans
    }
}

/// The kind and number of a handle: `codex-3` is `("codex", 3)`.
fn parse(handle: &str) -> Option<(&str, u32)> {
    let (kind, number) = handle.rsplit_once('-')?;
    Some((kind, number.parse().ok()?))
}

/// The handles one session knows, by kind: its agents' and those its requests name. Names are
/// numbered within a session, since handles are given out per session.
#[derive(Debug, Default)]
pub(crate) struct SessionHandles(HashMap<String, BTreeSet<u32>>);

impl SessionHandles {
    pub(crate) fn new<'a>(handles: impl IntoIterator<Item = &'a str>) -> Self {
        let mut kinds: HashMap<String, BTreeSet<u32>> = HashMap::new();
        for (kind, number) in handles.into_iter().filter_map(parse) {
            kinds.entry(kind.to_string()).or_default().insert(number);
        }
        Self(kinds)
    }

    /// The handles of `attachment`'s session: its live agents', and those its requests name, so an
    /// agent that has left a conversation keeps its number there.
    pub(crate) fn of(attachment: &crate::state::Attachment) -> Self {
        let live: Vec<String> = attachment
            .workspaces
            .iter()
            .flat_map(|workspace| workspace.panes.iter())
            .flat_map(|pane| pane.agent_runtimes())
            .filter_map(|runtime| runtime.handle)
            .collect();
        let asked = attachment.agent_requests.iter().flat_map(|request| {
            [request.from_handle.as_deref(), request.to_handle.as_deref()]
                .into_iter()
                .flatten()
        });
        Self::new(live.iter().map(String::as_str).chain(asked))
    }

    /// `label` numbered by `handle` while another agent of its kind is about. Without a handle,
    /// `label` as it is.
    pub(crate) fn name(&self, label: &str, handle: Option<&str>) -> AgentName {
        let number = handle.and_then(parse).and_then(|(kind, number)| {
            self.0
                .get(kind)
                .is_some_and(|numbers| numbers.len() > 1)
                .then_some(number)
        });
        AgentName {
            label: label.to_string(),
            number,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_agent_is_numbered_by_its_handle_only_beside_another_of_its_kind() {
        let alone = SessionHandles::new(["codex-3", "claude-1"]);
        assert_eq!(alone.name("Codex", Some("codex-3")).text(), "Codex");

        // The number is the handle's own: codex-1 has left, codex-3 stays Codex 3.
        let pair = SessionHandles::new(["codex-3", "codex-4", "claude-1"]);
        assert_eq!(pair.name("Codex", Some("codex-3")).text(), "Codex 3");
        assert_eq!(
            pair.name("Claude Code", Some("claude-1")).text(),
            "Claude Code"
        );
        assert_eq!(pair.name("Codex", None).text(), "Codex");
    }
}
