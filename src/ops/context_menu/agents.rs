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
        picker.agents = Some(listed.agents.clone());
        if let Some(message) = response.error {
            crate::pane::pty_events::notify_error(ctx, "Cannot list agents", message);
        }
        update = Update::full();
    }
    if let Some(attachment) = ctx.state.attachment_for_epoch_mut(epoch) {
        attachment.launchable_agents = listed.agents;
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
    launch(ctx, source, agent)
}

fn launch(ctx: &mut Context<AppRoot>, source: Option<PaneId>, agent: &LaunchableAgent) -> Update {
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

pub(crate) const PICKER_KEY: &str = "rozi-agent-launcher";
pub(crate) const CONFIGURE_KEY: &str = "rozi-configure-launchers";

pub(crate) fn open_picker(ctx: &mut Context<AppRoot>) -> Update {
    let epoch = ctx.state.runtime_epoch;
    // A previous menu request may still be in flight. Only the new list should populate the picker.
    ctx.state.pending_attached_controls.retain(|_, pending| {
        pending.epoch != epoch || !matches!(pending.reply, AttachedReply::LaunchableAgents)
    });
    ctx.state.launcher_picker = Some(crate::state::LauncherPicker {
        epoch,
        agents: None,
        configuring: false,
    });
    ctx.state.sidebar.focused = false;
    ctx.state.show_palette = false;
    ctx.request_focus(PICKER_KEY);
    refresh(ctx);
    Update::full()
}

pub(super) fn configure(ctx: &mut Context<AppRoot>) -> Update {
    if let Some(picker) = ctx.state.launcher_picker.as_mut() {
        picker.configuring = true;
        ctx.request_focus(CONFIGURE_KEY);
    }
    Update::full()
}

pub(super) fn back(ctx: &mut Context<AppRoot>) -> Update {
    if let Some(picker) = ctx.state.launcher_picker.as_mut()
        && picker.configuring
        && picker.epoch == ctx.state.runtime_epoch
    {
        picker.configuring = false;
        ctx.request_focus(PICKER_KEY);
    } else {
        ctx.state.launcher_picker = None;
        crate::ops::focus::request_current_pane_focus(ctx);
    }
    Update::full()
}

pub(super) fn choose(ctx: &mut Context<AppRoot>, index: usize) -> Update {
    let Some(picker) = ctx.state.launcher_picker.as_ref() else {
        return Update::none();
    };
    if picker.epoch != ctx.state.runtime_epoch
        || !crate::commands::command_available(Action::OpenAgentPane, &ctx.state)
    {
        ctx.state.launcher_picker = None;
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
    if picker.configuring {
        return edit(ctx, &agent);
    }
    let source = ctx.state.focused_pane();
    let closed = back(ctx);
    closed.merge(launch(ctx, source, &agent))
}

pub(crate) const EDIT_PREFIX: &str = "agent:edit:";
pub(crate) const EDITOR_KEY: &str = "rozi-launcher-args";

fn can_edit(state: &State) -> bool {
    let host = state.current();
    host.remote_host.is_none()
        && !host.is_guest_session()
        && host.shared.as_ref().is_none_or(|shared| !shared.read_only)
        && !state.scratch_visible
}

/// The list comes from the session server. Only offer to edit matching local definitions.
/// A custom shell command has no argument list, and a single-line input cannot edit newlines.
pub(crate) fn editable(state: &State, agent: &LaunchableAgent) -> bool {
    let Some(args) = agent.argv.as_deref().and_then(|argv| argv.get(1..)) else {
        return false;
    };
    can_edit(state)
        && (state.config.agents.iter().any(|a| a.id() == agent.id)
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
    let original = ctx
        .state
        .config
        .agent_launch
        .args
        .get(&agent.id)
        .cloned()
        .unwrap_or_default();
    ctx.state.launcher_editor = Some(crate::state::LauncherEditor {
        epoch: ctx.state.runtime_epoch,
        id: agent.id.clone(),
        input: TextInput::new(arguments_text(&original)),
        original,
        error: None,
    });
    ctx.state.sidebar.focused = false;
    ctx.request_focus(EDITOR_KEY);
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
        ctx.request_focus(CONFIGURE_KEY);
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
    let (args, quote) = crate::ops::config::quoted_words(editor.input.text());
    if let Some(quote) = quote {
        editor.error = Some(format!("Close the {quote} quote before saving"));
    } else if args == editor.original {
        return cancel(ctx);
    } else if let Err(error) =
        crate::config::persist_agent_launch_args(&editor.id, &editor.original, &args)
    {
        editor.error = Some(error);
    } else {
        // Parked local sessions may share this file. Discard pre-edit replies and ask
        // each host for its own list before the user switches back and opens a menu.
        let epoch = editor.epoch;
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
        let update = if let Some(picker) = ctx.state.launcher_picker.as_mut() {
            picker.agents = None;
            ctx.state.launcher_editor = None;
            back(ctx)
        } else {
            cancel(ctx)
        };
        return update.merge(crate::ops::config::reload_config_quiet(ctx));
    }
    ctx.request_focus(EDITOR_KEY);
    Update::full()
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
            press(&mut backend, KeyCode::Enter);
            assert!(backend.state().launcher_picker.is_none());
            let panes = &backend.state().active_workspace_ref().panes;
            assert_eq!(panes.len(), 2);
            let launch = panes
                .iter()
                .find_map(|pane| pane.identity.launch.as_ref())
                .unwrap();
            assert_eq!(launch.argv(), Some(argv.as_slice()));
        });
    }

    #[test]
    fn launcher_picker_configuration_is_a_shortcut_outside_the_search_results() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(AppRoot::default());
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 60,
                h: 18,
            });
            let (client, _outbound) = crate::session::client::SessionClient::test_channel();
            let state = backend.state_mut();
            state.current_mut().session_client = Some(client);
            state.launcher_picker = Some(crate::state::LauncherPicker {
                epoch: state.runtime_epoch,
                configuring: false,
                agents: Some(vec![LaunchableAgent {
                    id: "codex".into(),
                    label: "Codex".into(),
                    argv: Some(vec!["codex".into()]),
                    command: None,
                }]),
            });
            backend.render();
            for ch in "configure".chars() {
                backend
                    .send_key(KeyEvent::new(KeyCode::Char(ch), KeyMods::NONE))
                    .unwrap();
                backend.render();
            }
            backend
                .send_key(KeyEvent::new(KeyCode::Enter, KeyMods::NONE))
                .unwrap();
            backend.render();
            assert!(
                !backend
                    .state()
                    .launcher_picker
                    .as_ref()
                    .unwrap()
                    .configuring
            );
            backend
                .send_key(KeyEvent::new(KeyCode::Char('e'), KeyMods::CTRL))
                .unwrap();
            backend.render();
            assert!(
                backend
                    .state()
                    .launcher_picker
                    .as_ref()
                    .unwrap()
                    .configuring
            );
            backend
                .send_key(KeyEvent::new(KeyCode::Enter, KeyMods::NONE))
                .unwrap();
            assert_eq!(
                backend.state().launcher_editor.as_ref().unwrap().id,
                "codex"
            );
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
