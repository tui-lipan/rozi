//! `agents-available`: which coding agents this session's host can start, and how.
//!
//! The server answers rather than a client because the programs, and the config that picks and
//! tunes them, are on the host where the pane would run. Looking for programs reads many
//! directories, slow ones included, so each request is answered on a thread of its own.

use super::headless::ReplyTo;
use super::*;
use crate::agent_detection::AgentCatalog;
use crate::config::AgentLaunchConfig;
use crate::control::{ControlErrorCode, ControlResponse, LaunchableAgent, LaunchableAgentList};
use crate::platform::command::ProgramFinder;

const MAX_PENDING: usize = 8;

struct Answer {
    client: ClientId,
    reply: ReplyTo,
    response: ControlResponse,
}

pub(super) struct AgentLaunches {
    sender: mpsc::Sender<Answer>,
    answers: mpsc::Receiver<Answer>,
    /// Clients owed an answer, once per request.
    pending: Vec<ClientId>,
}

impl Default for AgentLaunches {
    fn default() -> Self {
        let (sender, answers) = mpsc::channel();
        Self {
            sender,
            answers,
            pending: Vec::new(),
        }
    }
}

impl SessionServer {
    pub(super) fn submit_agents_available(
        &mut self,
        client: ClientId,
        reply: ReplyTo,
    ) -> Option<ControlResponse> {
        if self.agent_launches.pending.len() >= MAX_PENDING {
            return Some(ControlResponse::error_with(
                ControlErrorCode::Unavailable,
                "too many requests are looking for agents; retry later",
            ));
        }
        let sender = self.agent_launches.sender.clone();
        let wake = self.loop_wake();
        let spawned = std::thread::Builder::new()
            .name("rozi-agent-launch".into())
            .spawn(move || {
                let response = answer();
                if sender
                    .send(Answer {
                        client,
                        reply,
                        response,
                    })
                    .is_ok()
                {
                    wake.wake();
                }
            });
        if let Err(error) = spawned {
            return Some(ControlResponse::error(format!(
                "cannot look for agents: {error}"
            )));
        }
        self.agent_launches.pending.push(client);
        None
    }

    pub(super) fn holds_agents_available_reply(&self, client: ClientId) -> bool {
        self.agent_launches.pending.contains(&client)
    }

    pub(super) fn drain_agents_available(&mut self) {
        while let Ok(answer) = self.agent_launches.answers.try_recv() {
            if let Some(index) = self
                .agent_launches
                .pending
                .iter()
                .position(|client| *client == answer.client)
            {
                self.agent_launches.pending.swap_remove(index);
            }
            self.answer_held(answer.client, &answer.reply, answer.response);
        }
    }
}

/// Read the config now rather than when the session started, so an edit counts at once even while
/// no client is attached to reload it.
fn answer() -> ControlResponse {
    let loaded = crate::config::load_config();
    if loaded.rejected {
        // Starting an agent without the arguments the user gave it could drop a safeguard.
        return ControlResponse::error(format!(
            "config.toml on the session's host cannot be read: {}",
            loaded.warnings.first().map_or("", String::as_str)
        ));
    }
    let finder = ProgramFinder::from_process();
    ControlResponse::ok(LaunchableAgentList {
        agents: launchable(
            &agent_catalog(loaded.config.agents),
            &loaded.config.agent_launch,
            |program| finder.find(program),
        ),
    })
}

fn launchable(
    catalog: &AgentCatalog,
    config: &AgentLaunchConfig,
    find: impl Fn(&str) -> Option<PathBuf>,
) -> Vec<LaunchableAgent> {
    let chosen: Vec<_> = if config.agents.is_empty() {
        catalog.definitions().collect()
    } else {
        config
            .agents
            .iter()
            .filter_map(|id| catalog.by_id(id))
            .collect()
    };
    let installed = chosen.into_iter().filter_map(|agent| {
        let program = agent.launch.iter().find_map(|program| find(program))?;
        let args = config.args.get(agent.id()).into_iter().flatten();
        Some(LaunchableAgent {
            id: agent.id().to_string(),
            label: agent.label().to_string(),
            argv: Some(
                std::iter::once(program.to_str()?.to_string())
                    .chain(args.cloned())
                    .collect(),
            ),
            command: None,
        })
    });
    let custom = config.custom.iter().map(|entry| LaunchableAgent {
        id: format!("custom:{}", entry.label),
        label: entry.label.clone(),
        argv: None,
        command: Some(entry.command.clone()),
    });
    installed.chain(custom).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::CustomAgentLaunch;

    fn listed(config: &AgentLaunchConfig, installed: &[&str]) -> Vec<LaunchableAgent> {
        launchable(&AgentCatalog::builtin(), config, |program| {
            installed
                .contains(&program)
                .then(|| PathBuf::from(format!("/bin/{program}")))
        })
    }

    /// The `cursor` and `kiro` programs are editors, though the agents run under those names too.
    #[test]
    fn an_editor_that_shares_an_agents_name_is_not_offered() {
        assert!(
            listed(
                &AgentLaunchConfig::default(),
                &["cursor", "kiro", "qoder", "antigravity"]
            )
            .is_empty()
        );
        let agents = listed(
            &AgentLaunchConfig::default(),
            &["cursor", "cursor-agent", "claude"],
        );
        let programs: Vec<_> = agents
            .iter()
            .map(|agent| agent.argv.as_deref().unwrap())
            .collect();
        assert_eq!(programs, [["/bin/claude"], ["/bin/cursor-agent"]]);
    }

    #[test]
    fn config_picks_orders_and_tunes_what_is_installed() {
        let config = AgentLaunchConfig {
            agents: vec!["codex".into(), "gemini".into(), "claude".into()],
            args: [("claude".into(), vec!["--model".into(), "opus 5".into()])].into(),
            custom: vec![CustomAgentLaunch {
                label: "Review".into(),
                command: "claude /review".into(),
            }],
        };
        let agents = listed(&config, &["claude", "codex", "aider"]);
        let ids: Vec<_> = agents.iter().map(|agent| agent.id.as_str()).collect();
        assert_eq!(ids, ["codex", "claude", "custom:Review"]);
        assert_eq!(
            agents[1].argv.as_deref().unwrap(),
            ["/bin/claude", "--model", "opus 5"]
        );
        assert_eq!(agents[2].command.as_deref(), Some("claude /review"));
    }
}
