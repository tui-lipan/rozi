//! Shared vocabulary for linked tiles and the named sets of links a session keeps.
//! Neither form contains terminal data or instructions to connect to another host.

use crate::pane::id::PaneId;
use crate::session::protocol::SessionInstanceId;
use serde::{Deserialize, Serialize};

pub const MAX_LINKED_PANES: usize = 64;

/// An exact link to one terminal launch. The same session may reuse both
/// a pane number and its generation after the original pane closes.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct LinkedPaneRef {
    pub session_instance: SessionInstanceId,
    pub pane_id: PaneId,
    pub generation: u64,
    #[serde(deserialize_with = "nonzero_launch")]
    #[cfg_attr(feature = "schema-gen", schemars(range(min = 1)))]
    pub launch: u64,
}

fn nonzero_launch<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    std::num::NonZeroU64::deserialize(deserializer).map(std::num::NonZeroU64::get)
}

impl LinkedPaneRef {
    pub(crate) fn from_launch(
        session_instance: &SessionInstanceId,
        pane_id: PaneId,
        generation: u64,
        launch: Option<u64>,
    ) -> Option<Self> {
        Some(Self {
            session_instance: session_instance.clone(),
            pane_id,
            generation,
            launch: launch.filter(|id| *id != 0)?,
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum LinkedAction {
    List,
    Show,
    Hide,
    /// Resolve a numeric target in the displayed session only.
    Add {
        target: LinkedTarget,
    },
    Remove {
        reference: LinkedPaneRef,
    },
    /// Publish remembered links or an explicit ordered set of pane references.
    Save {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        links: Option<Vec<LinkedPaneRef>>,
    },
    Load {
        name: String,
    },
    Saved,
    Delete {
        name: String,
    },
    #[serde(other, skip_serializing)]
    #[cfg_attr(feature = "schema-gen", schemars(skip))]
    Unknown,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(untagged)]
pub enum LinkedTarget {
    Pane(PaneId),
    Reference(LinkedPaneRef),
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct LinkedReport {
    pub links: Vec<LinkedPaneRef>,
    /// Whether the active workspace contains linked tiles. Returned by the UI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visible: Option<bool>,
    /// The named sets of links on this session, returned by `saved` and `delete`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub names: Option<Vec<String>>,
}

pub(crate) fn validate_links(links: &[LinkedPaneRef]) -> Result<(), &'static str> {
    if links.len() > MAX_LINKED_PANES {
        return Err("a linked workspace holds up to 64 panes");
    }
    let mut seen = std::collections::HashSet::new();
    for link in links {
        if link.launch == 0 {
            return Err("linked panes require a nonzero launch identifier");
        }
        let instance = link.session_instance.as_str();
        if instance.is_empty()
            || instance.len() > 128
            || !instance
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        {
            return Err("invalid linked session instance");
        }
        if !seen.insert(link) {
            return Err("a pane can appear only once in a linked workspace");
        }
    }
    Ok(())
}
