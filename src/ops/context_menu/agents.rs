//! "Open agent pane": the agents the session's host can start, and starting the one chosen.
//!
//! The host answers over the session's connection, which takes longer than opening a menu may. So
//! a menu shows the last answer and asks for the next one: an agent installed since shows up the
//! second time.

use tui_lipan::prelude::*;

use crate::AppRoot;
use crate::control::{
    ControlCommand, ControlRequest, ControlResponse, LaunchableAgent, LaunchableAgentList,
};
use crate::input::Action;
use crate::pane::id::PaneId;
use crate::pane::launch::PaneLaunch;
use crate::session::protocol::Capability;
use crate::state::{AttachedReply, ContextMenuTarget, State};

/// `agent:<index>` for each row of the submenu.
pub(crate) const PREFIX: &str = "agent:";

/// Ask the session on screen what its host can start.
pub(crate) fn refresh(ctx: &mut Context<AppRoot>) {
    let attachment = ctx.state.current();
    if attachment
        .shared
        .as_ref()
        .is_some_and(|shared| shared.read_only)
        || !attachment
            .session_client
            .as_ref()
            .is_some_and(|client| client.supports(Capability::AgentLaunch))
    {
        return;
    }
    crate::ops::attached_control::send(
        ctx,
        ControlRequest {
            command: ControlCommand::AgentsAvailable,
            source_pane: None,
            source_session: None,
            extension: None,
            caller_context: None,
            credential: None,
        },
        AttachedReply::LaunchableAgents,
    );
}

pub(crate) fn arrived(ctx: &mut Context<AppRoot>, epoch: u64, response: ControlResponse) -> Update {
    let listed = response
        .ok
        .then_some(response.data)
        .flatten()
        .and_then(|data| serde_json::from_value::<LaunchableAgentList>(data).ok())
        .unwrap_or_default();
    if let Some(attachment) = ctx.state.attachment_for_epoch_mut(epoch) {
        attachment.launchable_agents = listed.agents;
    }
    // Nothing on screen reads it until a menu opens.
    Update::none()
}

/// The agents a menu on `target` offers. The scratchpad's panes run on this machine, whose agents
/// the session's host does not know.
pub(crate) fn offered(state: &State, target: &ContextMenuTarget) -> Vec<LaunchableAgent> {
    let offers = match target {
        ContextMenuTarget::Pane { id, .. } => super::visible_pane(state, *id).is_some(),
        ContextMenuTarget::EmptyWorkspace(_) | ContextMenuTarget::SpatialCanvas(..) => true,
        _ => false,
    };
    if !offers || state.scratch_visible || state.needs_session_for_pty() {
        return Vec::new();
    }
    state.current().launchable_agents.clone()
}

/// Start the agent row `entry` names among those the menu opened with, beside the pane it opened on.
pub(crate) fn activate(
    ctx: &mut Context<AppRoot>,
    target: &ContextMenuTarget,
    offered: &[LaunchableAgent],
    entry: &str,
) -> Update {
    let source: Option<PaneId> = match target {
        ContextMenuTarget::Pane { id, .. } => Some(*id),
        _ => None,
    };
    let Some(agent) = entry
        .strip_prefix(PREFIX)
        .and_then(|index| offered.get(index.parse::<usize>().ok()?))
    else {
        return Update::full();
    };
    let launch = match (&agent.argv, &agent.command) {
        (Some(argv), _) => PaneLaunch::direct(argv.clone()),
        (None, Some(command)) => Ok(PaneLaunch::shell(command.clone())),
        (None, None) => Err("the session named nothing to run".to_string()),
    };
    let launch = match launch {
        Ok(launch) => launch,
        Err(error) => {
            let title = format!("Cannot open {}", agent.label);
            crate::pane::pty_events::notify_error(ctx, title, error);
            return Update::full();
        }
    };
    super::admitted(ctx, Action::Spawn, |ctx| {
        crate::ops::user_command::open_in_session(ctx, launch, source)
    })
}
