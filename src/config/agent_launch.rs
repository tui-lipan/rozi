//! `[agent_launch]`: which coding agents rozi offers to start, and with what arguments.

use std::collections::BTreeMap;

use serde::Deserialize;

/// Entries `[[agent_launch.custom]]` may add.
pub(super) const MAX_CUSTOM: usize = 32;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentLaunchConfig {
    /// The agents offered, in this order. Empty offers every installed one.
    pub agents: Vec<String>,
    /// Arguments an agent starts with, by its id.
    pub args: BTreeMap<String, Vec<String>>,
    pub custom: Vec<CustomAgentLaunch>,
}

impl AgentLaunchConfig {
    pub(crate) fn can_add_custom(&self) -> bool {
        self.custom.len() < MAX_CUSTOM
    }
}

/// An entry of the user's own, run through `command_shell`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CustomAgentLaunch {
    pub label: String,
    pub command: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct AgentLaunchFileConfig {
    agents: Vec<String>,
    args: BTreeMap<String, Vec<String>>,
    custom: Vec<CustomFileConfig>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct CustomFileConfig {
    label: String,
    command: String,
}

/// `known` says whether an agent definition has this id.
pub(super) fn build(
    file: AgentLaunchFileConfig,
    known: impl Fn(&str) -> bool,
    warnings: &mut Vec<String>,
) -> AgentLaunchConfig {
    let mut launch = AgentLaunchConfig::default();
    for id in file.agents {
        if !known(&id) {
            warnings.push(format!(
                "Ignored unknown agent `{id}` in agent_launch.agents"
            ));
        } else if !launch.agents.contains(&id) {
            launch.agents.push(id);
        }
    }
    for (id, args) in file.args {
        if !known(&id) {
            warnings.push(format!("Ignored unknown agent `{id}` in agent_launch.args"));
        } else if args.iter().any(|arg| arg.contains('\0')) {
            warnings.push(format!(
                "Ignored agent_launch.args.{id}: an argument contains a NUL character"
            ));
        } else {
            launch.args.insert(id, args);
        }
    }
    for (index, entry) in file.custom.into_iter().enumerate() {
        let noun = format!("agent_launch.custom[{index}]");
        if launch.custom.len() == MAX_CUSTOM {
            warnings.push(format!(
                "Ignored {noun} and later ones: at most {MAX_CUSTOM} are allowed"
            ));
            break;
        }
        let Some(label) = super::menus::clean_label(&entry.label) else {
            warnings.push(format!("Ignored {noun}: it needs a label"));
            continue;
        };
        let command = entry.command.trim();
        if command.is_empty() || command.contains('\0') {
            warnings.push(format!("Ignored {noun}: it needs a command"));
        } else if launch.custom.iter().any(|other| other.label == label) {
            warnings.push(format!("Ignored {noun}: the label `{label}` is taken"));
        } else {
            launch.custom.push(CustomAgentLaunch {
                label,
                command: command.to_string(),
            });
        }
    }
    launch
}
