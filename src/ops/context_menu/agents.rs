//! Installed agents and custom commands the session host can launch in a pane.
//!
//! The host answers over the session's connection, which takes longer than opening a menu may. So
//! a menu shows the last answer and asks for the next one: an agent installed since shows up the
//! second time.

use tui_lipan::prelude::*;

use crate::AppRoot;
use crate::control::{
    ControlCommand, ControlRequest, ControlResponse, LaunchableAgent, LaunchableAgentList,
};
use crate::git::worktrees::WorktreeInfo;
use crate::input::Action;
use crate::pane::id::PaneId;
use crate::pane::launch::PaneLaunch;
use crate::session::protocol::Capability;
use crate::state::{AttachedReply, ContextMenuTarget, LauncherEditor, LauncherField, State};

/// `agent:<index>` for each row of the submenu.
pub(crate) const PREFIX: &str = "agent:";

/// Ask the session on screen what its host can start.
pub(crate) fn refresh(ctx: &mut Context<AppRoot>) {
    refresh_on(ctx, ctx.state.runtime_epoch);
}

fn refresh_on(ctx: &mut Context<AppRoot>, epoch: u64) {
    let Some(attachment) = ctx.state.attachment_for_epoch(epoch) else {
        return;
    };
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
    crate::ops::attached_control::send_to_epoch(
        ctx,
        epoch,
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
    let mut update = Update::none();
    if ctx.state.runtime_epoch == epoch
        && let Some(picker) = ctx.state.launcher_picker.as_mut()
        && picker.epoch == epoch
        && picker.agents.is_none()
    {
        if let Some(id) = picker.reveal.take() {
            picker.selected = listed.agents.iter().position(|agent| agent.id == id);
        }
        picker.agents = Some(listed.agents.clone());
        if let Some(message) = response.error {
            crate::pane::pty_events::notify_error(ctx, "Cannot list launchers", message);
        }
        update = Update::full();
    }
    if let Some(attachment) = ctx.state.attachment_for_epoch_mut(epoch)
        && attachment.launchable_agents != listed.agents
    {
        attachment.launchable_agents = listed.agents;
        if epoch == ctx.state.runtime_epoch && ctx.state.launchers_visible() {
            update = Update::full();
        }
    }
    update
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
    if entry == PROJECT_ENTRY {
        return open_at(ctx, None, Some(target.clone()));
    }
    if let Some(index) = entry.strip_prefix(EDIT_PREFIX) {
        return index
            .parse::<usize>()
            .ok()
            .and_then(|i| offered.get(i))
            .map_or_else(Update::none, |agent| edit(ctx, agent));
    }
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
    launch(ctx, source, agent, None, None)
}

pub(crate) fn launch_from_sidebar(ctx: &mut Context<AppRoot>, index: usize) -> Update {
    let Some(entry) = ctx.state.current().launchable_agents.get(index).cloned() else {
        return Update::none();
    };
    let source = ctx.state.focused_pane();
    launch(ctx, source, &entry, None, None)
}

fn launch(
    ctx: &mut Context<AppRoot>,
    source: Option<PaneId>,
    agent: &LaunchableAgent,
    worktree: Option<WorktreeInfo>,
    cwd: Option<String>,
) -> Update {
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
    super::admitted(ctx, Action::Spawn, |ctx| match worktree {
        Some(tree) => crate::ops::worktrees::launch_at(ctx, tree, launch),
        None => {
            let cwd =
                cwd.or_else(|| crate::ops::user_command::launch_directory(&ctx.state, source));
            crate::ops::user_command::open_in_session(ctx, launch, source, cwd)
        }
    })
}

pub(crate) const PROJECT_ENTRY: &str = "agent:project";
pub(crate) const PROJECT_KEY: &str = "rozi-launch-project";
pub(crate) const PICKER_KEY: &str = "rozi-agent-launcher";

pub(crate) fn open_picker(ctx: &mut Context<AppRoot>) -> Update {
    open_picker_for(ctx, None)
}

pub(crate) fn open_picker_for(
    ctx: &mut Context<AppRoot>,
    worktree: Option<WorktreeInfo>,
) -> Update {
    open_at(ctx, worktree, None)
}

fn source(state: &State, target: Option<&ContextMenuTarget>) -> Option<PaneId> {
    match target {
        Some(ContextMenuTarget::Pane { id, .. }) => Some(*id),
        Some(_) => None,
        None => state.focused_pane(),
    }
}

fn open_at(
    ctx: &mut Context<AppRoot>,
    worktree: Option<WorktreeInfo>,
    target: Option<ContextMenuTarget>,
) -> Update {
    let epoch = ctx.state.runtime_epoch;
    let cwd =
        crate::ops::user_command::launch_directory(&ctx.state, source(&ctx.state, target.as_ref()));
    let choosing = target.is_some();
    let projects = ctx.state.launch_projects(cwd.as_deref());
    // A previous menu request may still be in flight. Only the new list should populate the picker.
    ctx.state.pending_attached_controls.retain(|_, pending| {
        pending.epoch != epoch || !matches!(pending.reply, AttachedReply::LaunchableAgents)
    });
    ctx.state.launcher_picker = Some(crate::state::LauncherPicker {
        epoch,
        agents: None,
        query: String::new(),
        selected: None,
        reveal: None,
        pending_delete: None,
        target,
        cwd,
        projects,
        project_query: choosing.then(String::new),
        worktree: worktree.map(Box::new),
    });
    ctx.state.sidebar.focused = false;
    ctx.state.show_palette = false;
    ctx.request_focus(if choosing { PROJECT_KEY } else { PICKER_KEY });
    refresh(ctx);
    Update::full()
}

pub(super) fn projects(ctx: &mut Context<AppRoot>) -> Update {
    let Some(picker) = ctx
        .state
        .launcher_picker
        .as_mut()
        .filter(|p| p.worktree.is_none())
    else {
        return Update::none();
    };
    picker.pending_delete = None;
    picker.project_query = Some(String::new());
    ctx.request_focus(PROJECT_KEY);
    Update::full()
}

pub(super) fn finish_project(ctx: &mut Context<AppRoot>, path: Option<String>) -> Update {
    let Some(picker) = ctx
        .state
        .launcher_picker
        .as_mut()
        .filter(|p| p.project_query.is_some())
    else {
        return Update::none();
    };
    if let Some(path) = path {
        // Reopening the list should highlight the chosen folder, including a typed one.
        let branch = picker
            .projects
            .iter()
            .position(|(root, _)| root == &path)
            .and_then(|i| picker.projects.remove(i).1);
        picker.projects.insert(0, (path.clone(), branch));
        picker.cwd = Some(path);
    }
    picker.project_query = None;
    ctx.request_focus(PICKER_KEY);
    Update::full()
}

pub(super) fn back(ctx: &mut Context<AppRoot>) -> Update {
    ctx.state.launcher_picker = None;
    if ctx.state.worktree_picker.is_some() {
        crate::ops::focus::request_worktree_picker_focus(ctx);
    } else {
        crate::ops::focus::request_current_pane_focus(ctx);
    }
    Update::full()
}

fn picker_entry(state: &State, index: usize) -> Option<&LaunchableAgent> {
    let picker = state
        .launcher_picker
        .as_ref()
        .filter(|picker| picker.epoch == state.runtime_epoch)?;
    picker.agents.as_ref()?.get(index)
}

pub(super) fn edit_selected(ctx: &mut Context<AppRoot>, index: usize) -> Update {
    let Some(agent) = picker_entry(&ctx.state, index).cloned() else {
        return Update::none();
    };
    edit(ctx, &agent)
}

pub(crate) fn can_add(state: &State) -> bool {
    let Some(agents) = state
        .launcher_picker
        .as_ref()
        .filter(|picker| picker.epoch == state.runtime_epoch)
        .and_then(|picker| picker.agents.as_deref())
    else {
        return false;
    };
    // Custom commands are always listed, even for programs the host cannot find. If
    // the lists differ, the local client and server may be reading separate files.
    let config = &state.config.agent_launch;
    can_edit(state)
        && config.can_add_custom()
        && agents
            .iter()
            .filter_map(|agent| Some((&agent.label, agent.command.as_ref()?)))
            .eq(config
                .custom
                .iter()
                .map(|entry| (&entry.label, &entry.command)))
}

pub(super) fn new_launcher(ctx: &mut Context<AppRoot>) -> Update {
    if !can_add(&ctx.state) {
        return Update::none();
    }
    open_custom_editor(ctx, None, String::new(), String::new())
}

/// A duplicate always opens as a draft. Installed launchers carry argv, whereas custom
/// commands are interpreted by command_shell, so quote words for that shell before editing.
pub(super) fn duplicate(ctx: &mut Context<AppRoot>, index: usize) -> Update {
    use crate::pane::launch::{PromptQuoting, prompt_line};

    let Some(agent) = picker_entry(&ctx.state, index)
        .filter(|agent| can_add(&ctx.state) && editable(&ctx.state, agent))
    else {
        return Update::none();
    };
    let command = if let Some(command) = &agent.command {
        command.clone()
    } else if let Some(argv) = &agent.argv {
        let shell = ctx
            .state
            .config
            .command_shell
            .as_ref()
            .and_then(|argv| argv.first());
        let quoting = PromptQuoting::of(shell.map(String::as_str));
        if argv.iter().any(|arg| arg.contains(char::is_control))
            || (quoting == PromptQuoting::Cmd
                && argv.iter().any(|arg| arg.contains(['%', '!', '"'])))
        {
            crate::pane::pty_events::notify_error(
                ctx,
                "Cannot duplicate launcher",
                "The shell cannot quote these arguments safely",
            );
            return Update::full();
        }
        prompt_line(argv, quoting)
    } else {
        return Update::none();
    };
    let name = format!("{} copy", agent.label.chars().take(55).collect::<String>());
    open_custom_editor(ctx, None, name, command)
}

pub(super) fn delete(ctx: &mut Context<AppRoot>, index: usize) -> Update {
    let Some(agent) = picker_entry(&ctx.state, index).filter(|agent| editable(&ctx.state, agent))
    else {
        return Update::none();
    };
    let Some(command) = &agent.command else {
        return Update::none();
    };
    let original = crate::config::CustomAgentLaunch {
        label: agent.label.clone(),
        command: command.clone(),
    };
    let picker = ctx.state.launcher_picker.as_mut().unwrap();
    if picker.pending_delete.take() != Some(index) {
        picker.pending_delete = Some(index);
        return crate::ops::confirm::arm(ctx);
    }
    if let Err(message) = crate::config::persist_custom_launcher(Some(&original), None) {
        crate::pane::pty_events::notify_error(ctx, "Cannot delete launcher", message);
        return Update::full();
    }
    picker.agents = None;
    picker.selected = None;
    picker.reveal = None;
    let epoch = picker.epoch;
    refresh_after_save(ctx, epoch);
    Update::full().merge(crate::ops::config::reload_config_quiet(ctx))
}

pub(super) fn choose(ctx: &mut Context<AppRoot>, index: usize) -> Update {
    let Some(picker) = ctx.state.launcher_picker.as_ref() else {
        return Update::none();
    };
    if picker.epoch != ctx.state.runtime_epoch
        || !crate::commands::command_available(Action::OpenAgentPane, &ctx.state)
    {
        return back(ctx);
    }
    let Some(agent) = picker
        .agents
        .as_ref()
        .and_then(|agents| agents.get(index))
        .cloned()
    else {
        return Update::none();
    };
    let worktree = picker.worktree.as_deref().cloned();
    if picker.project_query.is_some() {
        return Update::none();
    }
    if let Some(target) = &picker.target
        && !super::target_live(&ctx.state, target)
    {
        return back(ctx);
    }
    let source = source(&ctx.state, picker.target.as_ref());
    let cwd = picker.cwd.clone();
    if let Some(ContextMenuTarget::SpatialCanvas(_, at)) = picker.target {
        ctx.state.spatial_spawn_at = Some(at);
    }
    let closed = back(ctx);
    let update = closed.merge(launch(ctx, source, &agent, worktree, cwd));
    ctx.state.spatial_spawn_at = None;
    update
}

pub(crate) const EDIT_PREFIX: &str = "agent:edit:";
pub(crate) const NAME_KEY: &str = "rozi-launcher-name";
pub(crate) const COMMAND_KEY: &str = "rozi-launcher-command";
pub(crate) const EDITOR_KEY: &str = "rozi-launcher-args";

fn can_edit(state: &State) -> bool {
    let host = state.current();
    host.remote_host.is_none()
        && !host.is_guest_session()
        && host.shared.as_ref().is_none_or(|shared| !shared.read_only)
        && !state.scratch_visible
}

/// The list comes from the session server. Only offer to edit matching local definitions.
/// A single-line input cannot edit multiline arguments or shell commands.
pub(crate) fn editable(state: &State, agent: &LaunchableAgent) -> bool {
    if !can_edit(state) {
        return false;
    }
    if let Some(command) = &agent.command {
        return !command.contains(char::is_control)
            && agent.id.strip_prefix("custom:") == Some(agent.label.as_str())
            && state
                .config
                .agent_launch
                .custom
                .iter()
                .any(|entry| entry.label == agent.label && entry.command == *command);
    }
    let Some(args) = agent.argv.as_deref().and_then(|argv| argv.get(1..)) else {
        return false;
    };
    (state.config.agents.iter().any(|a| a.id() == agent.id)
        || crate::agent_detection::AgentCatalog::shared_builtin()
            .by_id(&agent.id)
            .is_some())
        && state
            .config
            .agent_launch
            .args
            .get(&agent.id)
            .map(Vec::as_slice)
            .unwrap_or_default()
            == args
        && !args.iter().any(|arg| arg.contains(char::is_control))
}

/// The inverse of quoted_words. Switch quote styles only for embedded double quotes.
fn arguments_text(args: &[String]) -> String {
    args.iter()
        .map(|arg| {
            if arg.is_empty()
                || arg
                    .chars()
                    .any(|c| c.is_whitespace() || matches!(c, '\'' | '"'))
            {
                format!("\"{}\"", arg.replace('"', r#""'"'""#))
            } else {
                arg.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn edit(ctx: &mut Context<AppRoot>, agent: &LaunchableAgent) -> Update {
    if !editable(&ctx.state, agent) {
        return Update::none();
    }
    if let Some(command) = &agent.command {
        return open_custom_editor(
            ctx,
            Some(crate::config::CustomAgentLaunch {
                label: agent.label.clone(),
                command: command.clone(),
            }),
            agent.label.clone(),
            command.clone(),
        );
    }
    let original = ctx
        .state
        .config
        .agent_launch
        .args
        .get(&agent.id)
        .cloned()
        .unwrap_or_default();
    let text = arguments_text(&original);
    open_editor(
        ctx,
        LauncherField::Arguments {
            id: agent.id.clone(),
            original,
        },
        text,
    )
}

fn open_custom_editor(
    ctx: &mut Context<AppRoot>,
    original: Option<crate::config::CustomAgentLaunch>,
    name: String,
    command: String,
) -> Update {
    open_editor(
        ctx,
        LauncherField::Custom {
            name: Box::new(TextInput::new(name)),
            original,
            name_error: None,
        },
        command,
    )
}

fn open_editor(ctx: &mut Context<AppRoot>, field: LauncherField, text: String) -> Update {
    let key = if matches!(field, LauncherField::Custom { .. }) {
        NAME_KEY
    } else {
        EDITOR_KEY
    };
    if let Some(picker) = ctx.state.launcher_picker.as_mut() {
        picker.pending_delete = None;
    }
    ctx.state.launcher_editor = Some(LauncherEditor {
        epoch: ctx.state.runtime_epoch,
        field,
        input: TextInput::new(text),
        error: None,
    });
    ctx.state.sidebar.focused = false;
    ctx.request_focus(key);
    Update::full()
}

pub(super) fn name_changed(ctx: &mut Context<AppRoot>, event: InputEvent) -> Update {
    if let Some(editor) = ctx.state.launcher_editor.as_mut()
        && let LauncherField::Custom {
            name, name_error, ..
        } = &mut editor.field
    {
        event.apply_to(name);
        *name_error = None;
    }
    Update::full()
}

pub(super) fn changed(ctx: &mut Context<AppRoot>, event: InputEvent) -> Update {
    if let Some(editor) = ctx.state.launcher_editor.as_mut() {
        event.apply_to(&mut editor.input);
        editor.error = None;
    }
    Update::full()
}

pub(super) fn cancel(ctx: &mut Context<AppRoot>) -> Update {
    ctx.state.launcher_editor = None;
    if let Some(picker) = ctx.state.launcher_picker.as_ref()
        && picker.epoch == ctx.state.runtime_epoch
    {
        ctx.request_focus(PICKER_KEY);
    } else {
        ctx.state.launcher_picker = None;
        crate::ops::focus::request_current_pane_focus(ctx);
    }
    Update::full()
}

pub(super) fn save(ctx: &mut Context<AppRoot>) -> Update {
    if !can_edit(&ctx.state) {
        return cancel(ctx);
    }
    let Some(editor) = ctx.state.launcher_editor.as_mut() else {
        return Update::none();
    };
    if editor.epoch != ctx.state.runtime_epoch {
        return cancel(ctx);
    }
    let input = editor.input.text();
    let mut reveal_new_name = false;
    let result = match &mut editor.field {
        LauncherField::Custom {
            name,
            original,
            name_error,
        } => {
            let label = name.text().trim();
            let command = input.trim();
            reveal_new_name = original.as_ref().is_none_or(|old| old.label != label);
            let taken = reveal_new_name
                && ctx
                    .state
                    .attachment
                    .launchable_agents
                    .iter()
                    .any(|agent| agent.label == label);
            *name_error = if taken {
                Some("That name is already in use".into())
            } else {
                crate::config::validate_launcher_label(label).err()
            };
            editor.error = (command.is_empty() || command.contains(char::is_control))
                .then(|| "Enter a single-line shell command".into());
            if name_error.is_some() || editor.error.is_some() {
                let key = if name_error.is_some() {
                    NAME_KEY
                } else {
                    COMMAND_KEY
                };
                ctx.request_focus(key);
                return Update::full();
            }
            if original
                .as_ref()
                .is_some_and(|old| old.label == label && old.command == command)
            {
                return cancel(ctx);
            }
            let replacement = crate::config::CustomAgentLaunch {
                label: label.to_string(),
                command: command.to_string(),
            };
            crate::config::persist_custom_launcher(original.as_ref(), Some(&replacement))
                .map(|()| format!("custom:{label}"))
        }
        LauncherField::Arguments { id, original } => {
            let (args, quote) = crate::ops::config::quoted_words(input);
            if let Some(quote) = quote {
                Err(format!("Close the {quote} quote before saving"))
            } else if args == *original {
                return cancel(ctx);
            } else {
                crate::config::persist_agent_launch_args(id, original, &args).map(|_| id.clone())
            }
        }
    };
    let id = match result {
        Ok(id) => id,
        Err(error) => {
            editor.error = Some(error);
            let key = if matches!(editor.field, LauncherField::Custom { .. }) {
                COMMAND_KEY
            } else {
                EDITOR_KEY
            };
            ctx.request_focus(key);
            return Update::full();
        }
    };
    let epoch = editor.epoch;
    if let Some(picker) = ctx.state.launcher_picker.as_mut() {
        picker.agents = None;
        picker.reveal = Some(id);
        if reveal_new_name {
            picker.query.clear();
        }
    }
    let update = cancel(ctx);
    refresh_after_save(ctx, epoch);
    update.merge(crate::ops::config::reload_config_quiet(ctx))
}

fn refresh_after_save(ctx: &mut Context<AppRoot>, epoch: u64) {
    // Parked local sessions may share this file. Discard pre-edit replies and ask
    // each host for its own list before the user switches back and opens a menu.
    let parked: Vec<_> = ctx
        .state
        .background
        .iter_mut()
        .filter_map(|(&id, host)| {
            if host.remote_host.is_some() || host.is_guest_session() {
                return None;
            }
            host.launchable_agents.clear();
            Some(id)
        })
        .collect();
    ctx.state.pending_attached_controls.retain(|_, pending| {
        !matches!(pending.reply, AttachedReply::LaunchableAgents)
            || (pending.epoch != epoch && !parked.contains(&pending.epoch))
    });
    for id in parked {
        refresh_on(ctx, id);
    }
    // Reload refreshes the foreground session.
    ctx.state.current_mut().launchable_agents.clear();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Msg;
    use crate::ops::context_menu::ContextMenuMsg;
    use tui_lipan::TestBackend;

    #[test]
    fn launcher_picker_filters_a_fresh_reply_and_launches_the_selected_command() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(AppRoot::default());
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 80,
                h: 24,
            });
            let (client, _outbound) = crate::session::client::SessionClient::test_channel();
            let state = backend.state_mut();
            state.config.animations.enabled = false;
            state.current_mut().session_client = Some(client);
            let epoch = state.runtime_epoch;
            let stale = LaunchableAgent {
                id: "codex".into(),
                label: "Codex".into(),
                argv: Some(vec!["codex".into()]),
                command: None,
            };
            state.current_mut().launchable_agents = vec![stale.clone()];
            backend.render();
            backend
                .dispatch(Msg::RunAction(Action::TogglePalette))
                .unwrap();
            backend.render();
            let press = |backend: &mut TestBackend<AppRoot>, code| {
                backend
                    .send_key(KeyEvent::new(code, KeyMods::NONE))
                    .unwrap();
                backend.render();
            };
            for ch in "open agent".chars() {
                press(&mut backend, KeyCode::Char(ch));
            }
            press(&mut backend, KeyCode::Enter);
            assert!(
                backend
                    .state()
                    .launcher_picker
                    .as_ref()
                    .unwrap()
                    .agents
                    .is_none()
            );
            // The user can type while the host is still looking for installed programs.
            for ch in "codex".chars() {
                press(&mut backend, KeyCode::Char(ch));
            }
            let request_id = backend
                .state()
                .pending_attached_controls
                .iter()
                .find(|(_, request)| matches!(request.reply, AttachedReply::LaunchableAgents))
                .map(|(&id, _)| id)
                .unwrap();
            let argv = vec!["codex".into(), "--model".into(), "fresh".into()];
            backend
                .dispatch(Msg::SessionAttachedControlResult {
                    epoch,
                    request_id,
                    response: ControlResponse::ok(LaunchableAgentList {
                        agents: vec![
                            LaunchableAgent {
                                id: "claude".into(),
                                label: "Claude Code".into(),
                                argv: Some(vec!["claude".into()]),
                                command: None,
                            },
                            LaunchableAgent {
                                argv: Some(argv.clone()),
                                ..stale
                            },
                        ],
                    }),
                })
                .unwrap();
            backend.render();
            let project = if cfg!(windows) {
                "C:/work/my project"
            } else {
                "/work/my project"
            };
            backend
                .send_key(KeyEvent::new(KeyCode::Char('p'), KeyMods::CTRL))
                .unwrap();
            backend.render();
            for ch in project.chars() {
                press(&mut backend, KeyCode::Char(ch));
            }
            press(&mut backend, KeyCode::Enter);
            let picker = backend.state().launcher_picker.as_ref().unwrap();
            assert_eq!(picker.query, "codex");
            assert_eq!(picker.cwd.as_deref(), Some(project));
            assert_eq!(picker.projects[0].0, project);
            backend
                .send_key(KeyEvent::new(KeyCode::Char('p'), KeyMods::CTRL))
                .unwrap();
            backend.render();
            press(&mut backend, KeyCode::Esc);
            assert_eq!(backend.state().active_workspace_ref().panes.len(), 1);
            press(&mut backend, KeyCode::Enter);
            assert!(backend.state().launcher_picker.is_none());
            let panes = &backend.state().active_workspace_ref().panes;
            assert_eq!(panes.len(), 2);
            let launch = panes
                .iter()
                .find_map(|pane| pane.identity.launch.as_ref())
                .unwrap();
            assert_eq!(launch.argv(), Some(argv.as_slice()));
            assert!(
                panes
                    .iter()
                    .any(|pane| pane.identity.cwd.as_deref() == Some(project))
            );
        });
    }

    #[test]
    fn launcher_picker_edits_only_the_highlighted_match_and_restores_the_filter() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(AppRoot::default());
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 60,
                h: 18,
            });
            let (client, _outbound) = crate::session::client::SessionClient::test_channel();
            backend.state_mut().current_mut().session_client = Some(client);
            backend
                .dispatch(Msg::RunAction(Action::OpenAgentPane))
                .unwrap();
            let config = &mut backend.state_mut().config;
            config.command_shell = Some(vec!["sh".into(), "-c".into()]);
            config
                .agent_launch
                .args
                .insert("codex".into(), vec!["two words; $HOME".into()]);
            let picker = backend.state_mut().launcher_picker.as_mut().unwrap();
            picker.agents = Some(
                ["claude", "codex"]
                    .map(|id| LaunchableAgent {
                        id: id.into(),
                        label: id.into(),
                        argv: Some(if id == "codex" {
                            vec![id.into(), "two words; $HOME".into()]
                        } else {
                            vec![id.into()]
                        }),
                        command: None,
                    })
                    .to_vec(),
            );
            backend.render();
            let press = |backend: &mut TestBackend<AppRoot>, code, mods| {
                backend.send_key(KeyEvent::new(code, mods)).unwrap();
                backend.render();
            };
            for ch in "codex".chars() {
                press(&mut backend, KeyCode::Char(ch), KeyMods::NONE);
            }
            press(&mut backend, KeyCode::Char('e'), KeyMods::CTRL);
            assert!(
                matches!(&backend.state().launcher_editor.as_ref().unwrap().field,
                LauncherField::Arguments { id, .. } if id == "codex")
            );
            press(&mut backend, KeyCode::Esc, KeyMods::NONE);
            assert_eq!(
                backend.state().launcher_picker.as_ref().unwrap().query,
                "codex"
            );
            press(&mut backend, KeyCode::Char('d'), KeyMods::CTRL);
            let draft = backend.state().launcher_editor.as_ref().unwrap();
            assert!(
                matches!(&draft.field, LauncherField::Custom { original: None, name, .. } if name.text() == "codex copy")
            );
            assert_eq!(draft.input.text(), "codex 'two words; $HOME'");
            press(&mut backend, KeyCode::Esc, KeyMods::NONE);
            press(&mut backend, KeyCode::Char('z'), KeyMods::NONE);
            press(&mut backend, KeyCode::Char('e'), KeyMods::CTRL);
            assert!(backend.state().launcher_editor.is_none());
            press(&mut backend, KeyCode::Char('n'), KeyMods::CTRL);
            assert!(matches!(
                backend.state().launcher_editor.as_ref().unwrap().field,
                LauncherField::Custom { original: None, .. }
            ));
        });
    }

    #[test]
    fn launcher_picker_can_create_a_command_before_any_agent_is_installed() {
        crate::test_support::on_large_stack(|| {
            let _guard = crate::test_support::lock_config_file();
            let path = crate::config::config_path();
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let initial = "[animations]\nenabled = false\n";
            std::fs::write(&path, initial).unwrap();
            let mut backend = TestBackend::new(AppRoot::default());
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 42,
                h: 16,
            });
            backend.state_mut().config.animations.enabled = false;
            let (client, _outbound) = crate::session::client::SessionClient::test_channel();
            backend.state_mut().current_mut().session_client = Some(client);
            backend
                .dispatch(Msg::RunAction(Action::OpenAgentPane))
                .unwrap();
            backend.state_mut().launcher_picker.as_mut().unwrap().agents = Some(Vec::new());
            backend.state_mut().current_mut().remote_host = Some("workbox".into());
            assert!(!can_add(backend.state()));
            backend.state_mut().current_mut().remote_host = None;
            backend.render();
            backend
                .send_key(KeyEvent::new(KeyCode::Char('n'), KeyMods::CTRL))
                .unwrap();
            backend.render();
            let command = "claude --model opus '/review'";
            assert_eq!(
                backend.focused_key().map(|key| key.as_ref()),
                Some(NAME_KEY)
            );
            backend
                .send_key(KeyEvent::new(KeyCode::Enter, KeyMods::NONE))
                .unwrap();
            backend.render();
            let screen = backend.capture_frame().plain_text();
            for text in [
                "Name",
                "printable characters",
                "Command",
                "single-line shell command",
                "save",
            ] {
                assert!(screen.contains(text), "missing {text:?} in {screen}");
            }
            let type_text = |backend: &mut TestBackend<AppRoot>, value: &str| {
                for ch in value.chars() {
                    backend
                        .send_key(KeyEvent::new(KeyCode::Char(ch), KeyMods::NONE))
                        .unwrap();
                    backend.render();
                }
            };
            type_text(&mut backend, "Review");
            backend
                .send_key(KeyEvent::new(KeyCode::Tab, KeyMods::NONE))
                .unwrap();
            backend.render();
            assert_eq!(
                backend.focused_key().map(|key| key.as_ref()),
                Some(COMMAND_KEY)
            );
            let screen = backend.capture_frame().plain_text();
            assert!(screen.contains("› Command"), "{screen}");
            type_text(&mut backend, command);
            backend
                .send_key(KeyEvent::new(KeyCode::BackTab, KeyMods::SHIFT))
                .unwrap();
            backend.render();
            assert_eq!(
                backend.focused_key().map(|key| key.as_ref()),
                Some(NAME_KEY)
            );
            assert_eq!(std::fs::read_to_string(&path).unwrap(), initial);
            backend
                .send_key(KeyEvent::new(KeyCode::Enter, KeyMods::NONE))
                .unwrap();
            backend.render();
            let state = backend.state();
            assert_eq!(state.config.agent_launch.custom[0].command, command);
            assert_eq!(
                state.launcher_picker.as_ref().unwrap().reveal.as_deref(),
                Some("custom:Review")
            );
            assert_eq!(state.active_workspace_ref().panes.len(), 1);

            let request_id = state
                .pending_attached_controls
                .iter()
                .find(|(_, request)| matches!(request.reply, AttachedReply::LaunchableAgents))
                .map(|(&id, _)| id)
                .unwrap();
            let epoch = state.runtime_epoch;
            backend
                .dispatch(Msg::SessionAttachedControlResult {
                    epoch,
                    request_id,
                    response: ControlResponse::ok(LaunchableAgentList {
                        agents: vec![LaunchableAgent {
                            id: "custom:Review".into(),
                            label: "Review".into(),
                            argv: None,
                            command: Some(command.into()),
                        }],
                    }),
                })
                .unwrap();
            backend.render();
            let press = |backend: &mut TestBackend<AppRoot>, code, mods| {
                backend.send_key(KeyEvent::new(code, mods)).unwrap();
                backend.render();
            };
            press(&mut backend, KeyCode::Char('d'), KeyMods::CTRL);
            let draft = backend.state().launcher_editor.as_ref().unwrap();
            assert!(
                matches!(&draft.field, LauncherField::Custom { original: None, name, .. } if name.text() == "Review copy")
            );
            assert_eq!(draft.input.text(), command);
            press(&mut backend, KeyCode::Esc, KeyMods::NONE);
            press(&mut backend, KeyCode::Char('k'), KeyMods::CTRL);
            let screen = backend.capture_frame().plain_text();
            assert!(
                screen.contains("again to delete"),
                "{screen}\narmed: {:?}",
                backend
                    .state()
                    .launcher_picker
                    .as_ref()
                    .and_then(|p| p.pending_delete)
            );
            let epoch = backend.state().confirm_epoch;
            backend.dispatch(Msg::ConfirmationExpired(epoch)).unwrap();
            backend.render();
            press(&mut backend, KeyCode::Char('k'), KeyMods::CTRL);
            assert_eq!(backend.state().config.agent_launch.custom.len(), 1);
            press(&mut backend, KeyCode::Char('k'), KeyMods::CTRL);
            assert!(backend.state().config.agent_launch.custom.is_empty());
            assert!(!std::fs::read_to_string(&path).unwrap().contains("Review"));
            std::fs::remove_file(path).unwrap();
        });
    }

    #[test]
    fn launcher_editor_preserves_literal_arguments() {
        let args = [
            "--model",
            "a b",
            "a'b\"c",
            "",
            "文",
            r"C:\Program Files\",
            "$VAR",
        ]
        .map(String::from);
        assert_eq!(
            crate::ops::config::quoted_words(&arguments_text(&args)),
            (args.to_vec(), None)
        );
    }

    /// The local launcher is editable through its menu. An unfinished quote must leave
    /// the editor focused and the config untouched. A remote host must never edit this file.
    #[test]
    fn launcher_editor_saves_only_local_arguments_after_valid_input() {
        crate::test_support::on_large_stack(|| {
            let _guard = crate::test_support::lock_config_file();
            let path = crate::config::config_path();
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "").unwrap();
            let mut backend = TestBackend::new(AppRoot::default());
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 80,
                h: 24,
            });
            let id = backend.state().focused_pane().unwrap();
            let (client, _outbound) = crate::session::client::SessionClient::test_channel();
            backend.state_mut().current_mut().session_client = Some(client);
            let agent = LaunchableAgent {
                id: "claude".into(),
                label: "Claude Code".into(),
                argv: Some(vec!["/opt/bin/claude".into()]),
                command: None,
            };
            backend.state_mut().current_mut().launchable_agents = vec![agent.clone()];
            backend.state_mut().current_mut().remote_host = Some("workbox".into());
            assert!(!editable(backend.state(), &agent));
            backend.state_mut().current_mut().remote_host = None;
            backend.render();
            backend
                .dispatch(Msg::ContextMenu(ContextMenuMsg::Pane {
                    id,
                    anchor: (2, 2),
                }))
                .unwrap();
            backend
                .dispatch(Msg::ContextMenu(ContextMenuMsg::Activate(
                    "agent:edit:0".into(),
                )))
                .unwrap();
            backend.render();
            assert_eq!(
                backend.focused_key().map(|key| key.as_ref()),
                Some(EDITOR_KEY)
            );
            let press = |backend: &mut TestBackend<AppRoot>, code| {
                backend
                    .send_key(KeyEvent::new(code, KeyMods::NONE))
                    .unwrap();
                backend.render();
            };
            for ch in "--model 'a b".chars() {
                press(&mut backend, KeyCode::Char(ch));
            }
            press(&mut backend, KeyCode::Enter);
            assert!(
                backend
                    .state()
                    .launcher_editor
                    .as_ref()
                    .unwrap()
                    .error
                    .is_some()
            );
            assert_eq!(std::fs::read_to_string(&path).unwrap(), "");
            let (client, _parked_outbound) = crate::session::client::SessionClient::test_channel();
            let mut parked = crate::state::Attachment::new();
            parked.session_client = Some(client);
            parked.launchable_agents = vec![agent.clone()];
            let mut remote = crate::state::Attachment::new();
            remote.remote_host = Some("workbox".into());
            remote.launchable_agents = vec![agent.clone()];
            let state = backend.state_mut();
            let parked_id = state.mint_attachment_id();
            state.background.insert(parked_id, parked);
            let remote_id = state.mint_attachment_id();
            state.background.insert(remote_id, remote);
            state.pending_attached_controls.insert(
                u64::MAX,
                crate::state::PendingAttachedControl {
                    epoch: parked_id,
                    reply: AttachedReply::LaunchableAgents,
                    caller: None,
                },
            );
            press(&mut backend, KeyCode::Char('\''));
            press(&mut backend, KeyCode::Enter);
            assert!(backend.state().launcher_editor.is_none());
            assert_eq!(
                backend.state().config.agent_launch.args["claude"],
                ["--model", "a b"]
            );
            assert!(backend.state().current().launchable_agents.is_empty());
            let state = backend.state();
            assert!(state.background[&parked_id].launchable_agents.is_empty());
            assert_eq!(state.background[&remote_id].launchable_agents.len(), 1);
            assert!(!state.pending_attached_controls.contains_key(&u64::MAX));
            assert!(state.pending_attached_controls.values().any(|request| {
                request.epoch == parked_id
                    && matches!(request.reply, AttachedReply::LaunchableAgents)
            }));
            std::fs::remove_file(path).unwrap();
        });
    }
}
