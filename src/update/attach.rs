use tui_lipan::TerminalColorPalette;
use tui_lipan::prelude::*;

use crate::AppRoot;
use crate::pane::lifecycle::{find_pane_in_namespace_mut, pane_env};
use crate::state::State;

/// A default or a profile can select Spatial before capability negotiation. Use the same
/// fallback locally as on the wire, including for empty workspaces the server omits.
fn apply_layout_fallback(state: &mut State) {
    use crate::layout::model::LayoutKind;
    if crate::ops::control::spatial_unavailable(state).is_none() {
        return;
    }
    for workspace in &mut state.current_mut().workspaces {
        if workspace.layout_kind == LayoutKind::Spatial {
            workspace.layout_kind = LayoutKind::Grid;
            workspace.spatial = Default::default();
        }
    }
}

/// Clear all window-manager structure so the shared-layout reconciler can rebuild it from scratch
/// as pure additions. Used only on attach to a session that already carries an authoritative
/// layout (the client's throwaway local panes are discarded in favor of the server's).
pub(super) fn reset_state_for_shared_seed(state: &mut State) {
    apply_layout_fallback(state);
    for workspace in &mut state.current_mut().workspaces {
        workspace.panes.clear();
        workspace.tile_tree = None;
        workspace.focused_pane = None;
    }
    state.current_mut().focused_pane = None;
    state.current_mut().active_workspace = 0;
    state.current_mut().next_pane_id = 1;
    // The generation counter restarts, so replay inputs queued for the previous attachment's
    // panes must not survive into keys a new pane could mint.
    state.prune_replay_inputs_to_pending_spawns();
    state.current_mut().next_pty_generation = 1;
}

/// `program_titles` says the server sends the program's own title apart from the pane's name. An
/// older server sends only the title the pane shows, which may be that name.
fn apply_pane_meta(
    pane: &mut crate::state::Pane,
    meta: &crate::session::protocol::PaneMeta,
    program_titles: bool,
) {
    pane.terminal.use_server_scrollback(meta.scrollback);
    pane.opening = false;
    pane.terminal_active = true;
    pane.pty_generation = meta.generation;
    pane.link_launch = meta.runtime.link_launch;
    pane.agents.clone_from(&meta.agents);
    pane.terminal.cols = meta.cols.max(1);
    pane.terminal.rows = meta.rows.max(1);
    pane.terminal
        .bind_server_backend(meta.pane_id, meta.generation);
    let title = if program_titles {
        &meta.program_title
    } else {
        &meta.title
    };
    pane.terminal.title = title
        .as_deref()
        .filter(|t| !t.trim().is_empty())
        .map(String::from);
    pane.terminal.title_from_program = program_titles;
    pane.terminal.original_user = meta.original_user.clone();
    pane.terminal.cwd = meta.runtime.cwd.clone();
    pane.terminal.cwd_host = meta.runtime.cwd_host.clone();
    pane.terminal.display_path = meta.runtime.display_path.clone();
    pane.terminal.project_root = meta.runtime.project_root.clone();
    pane.terminal.git_branch = meta.runtime.git_branch.clone();
    pane.terminal.repository = meta.runtime.repository.clone();
    pane.terminal.foreground_program = meta.runtime.foreground_program.clone();
    pane.terminal.foreground_programs = meta.runtime.foreground_programs.to_vec();
    pane.terminal.foreground_executable = meta.runtime.foreground_executable.clone();
    pane.terminal.foreground_arguments = meta.runtime.foreground_arguments.clone();
    pane.terminal.foreground_pid = meta.runtime.foreground_pid;
    pane.terminal.reported_status = meta.runtime.status.clone();
    pane.terminal.recording = meta.runtime.recording;
    pane.terminal.detected_agent = meta.runtime.detected_agent.clone();
    pane.terminal.agent_launch = meta.runtime.agent_launch;
    pane.terminal.work_started_at = meta.runtime.work_started_at;
    pane.terminal.command = meta.runtime.command.clone();
    pane.terminal.command_unseen = false;
    pane.terminal.command_phase = meta.runtime.command_phase;
    pane.terminal.last_exit_status = meta.runtime.last_exit_status;
    pane.terminal.runtime_sequence = meta.runtime.sequence;
    pane.terminal.program_status = Default::default();
    pane.terminal.program_status_attention = false;
    pane.terminal.program_status_notified = None;
    pane.terminal.child_pid = meta.pid;
    let _ = pane.terminal.apply_rows(
        meta.runtime.rows.clone(),
        meta.runtime.integration.clone(),
        &[],
    );
    pane.logging = meta.logging;
    pane.terminal.status = meta
        .exited
        .map_or(ManagedTerminalStatus::Ready, ManagedTerminalStatus::Exited);
}

/// After the reconciler has created panes from the shared layout, bind each one's server backend at
/// the authoritative size and stamp its live metadata (title, cwd, pid) from the attach frame, so
/// replay seed frames land on a correctly sized screen.
pub(super) fn bind_attached_pane_backends(
    ctx: &mut Context<AppRoot>,
    panes: Vec<crate::session::protocol::PaneMeta>,
) {
    let program_titles = ctx
        .state
        .current()
        .session_client
        .as_ref()
        .is_some_and(|client| {
            client.supports(crate::session::protocol::Capability::PaneProgramTitle)
        });
    for meta in panes {
        if let Some(pane) = find_pane_in_namespace_mut(&mut ctx.state, meta.pane_id, false) {
            if pane.linked.is_some() {
                continue;
            }
            apply_pane_meta(pane, &meta, program_titles);
        }
        let attachment = ctx.state.current_mut();
        let borrowed = meta.fit.map(|fit| attachment.borrowed_grid(fit));
        if let Some(pane) = attachment.find_pane_mut(meta.pane_id) {
            pane.terminal.borrowed = borrowed;
        }
        ctx.state
            .agent_attention
            .observe_records(&meta.agents, crate::state::FirstSighting::Baseline);
        // The popup slot's reserved id (u32::MAX) must never feed the allocator: bumping past it
        // would pin next_pane_id at MAX and collide every later spawn with the popup slot.
        if meta.pane_id != crate::pane::id::POPUP_PANE_ID {
            let next = ctx
                .state
                .current()
                .next_pane_id
                .max(meta.pane_id.saturating_add(1));
            ctx.state.current_mut().next_pane_id = next;
        }
        let next = ctx
            .state
            .current()
            .next_pty_generation
            .max(meta.generation.saturating_add(1));
        ctx.state.current_mut().next_pty_generation = next;
    }
}

/// Open the panes a newly shown session starts with at once, already live.
///
/// They are part of the session arriving, not panes added to a layout the user was looking at, so
/// they take no open effect and make no neighbour reflow: the session reveal is the one animation
/// that says a different session took over the screen. This is the state a pane reaches when spawn
/// animations are off - open, activated, no snapshot - reached synchronously, because a zero-delay
/// timer would still leave a frame where the panes sit invisible under the reveal. Keyboard focus
/// is handed over by the caller along with the rest of the attach.
pub(crate) fn open_arriving_panes(
    ctx: &mut Context<AppRoot>,
    panes: &[(crate::pane::id::PaneId, u64)],
) {
    for &(id, generation) in panes {
        if let Some(pane) = crate::pane::lifecycle::find_pane_mut(&mut ctx.state, id)
            && pane.pty_generation == generation
            && !pane.closing
        {
            pane.opening = false;
            pane.opening_animation = None;
            pane.terminal_active = true;
        }
    }
    ctx.state.animation = crate::layout::anim::GeometryAnimation::None;
}

/// Spawn every live pane the client holds in state on a freshly attached (empty) session.
/// Used on initial attach and after detach when the new ephemeral server owns no panes yet.
/// Spawn the panes the client already holds in state onto the freshly attached session, returning
/// their `(pane_id, generation)` so the caller can schedule the open/activate reveal timers (these
/// panes start with `opening = true` and would otherwise stay invisible).
pub(crate) fn spawn_state_panes_on_session(
    ctx: &mut Context<AppRoot>,
) -> Vec<(crate::pane::id::PaneId, u64)> {
    if ctx.state.current().session_client.is_none() {
        return Vec::new();
    }
    apply_layout_fallback(&mut ctx.state);
    // Reseeding assigns fresh generations to the live launch intents below. Their old deferred
    // requests must not race those replacements. Owner-local requests use a separate namespace.
    ctx.state
        .current_mut()
        .pending_spawns
        .retain(|request| request.local);
    // Fallback palette for any pane whose screen never cached one, so the server seeds a theme
    // palette before the PTY spawns and the child's startup color queries are answered correctly.
    let fallback_palette = TerminalColorPalette::from_theme(
        &ctx.state.theme,
        crate::ops::theme::pane_frame_background(
            &ctx.state.theme,
            false,
            ctx.state.config.pane.highlight_focused_background,
        ),
    );
    // Under `--remote` the server owns its platform and shell. Our locally resolved shell argv and
    // shell-integration env carry local paths a possibly different-OS server cannot run, so send
    // empty argv (the server resolves its own default shell) and drop the integration env. Mirrors
    // the same guard in `pane_lifecycle::request_pane_spawn` for later splits.
    let is_remote = ctx.state.current().remote_host.is_some();
    let client_site = ctx.state.current().client_site();
    let (shell, integration_env, command_shell) = if is_remote {
        (Vec::new(), Vec::new(), Vec::new())
    } else {
        let shell_env = crate::platform::command::ShellEnv::from_process();
        let (shell, integration_env) =
            crate::platform::shell_integration::resolve_interactive_shell(
                ctx.state.config.shell.as_deref(),
                &shell_env,
                ctx.state.config.login_shell,
                ctx.state.config.shell_integration.mode,
                &crate::platform::shell_integration::InjectionEnv::from_process(),
            );
        let command_shell = crate::platform::command::resolve_command_shell(
            ctx.state.config.command_shell.as_deref(),
            &shell_env,
        );
        (shell.as_argv(), integration_env, command_shell.as_argv())
    };
    let mut requests = Vec::new();
    let mut targets = Vec::new();
    // The `workspaces.iter_mut()` borrow below is a whole-`State` borrow (through `current_mut()`),
    // so the loop body cannot touch `ctx.state`: hoist the generation counter and control socket
    // out, and defer replay inserts until after the loop.
    let control_socket = ctx.state.control_socket_path.clone();
    let forwarded_environment = ctx.state.config.environment.forward.clone();
    let animation_config = ctx.state.config.animations;
    let mut next_generation = ctx.state.current().next_pty_generation;
    let mut replay_inserts: Vec<((crate::pane::id::PaneId, u64), String)> = Vec::new();
    for workspace in &mut ctx.state.current_mut().workspaces {
        for pane in workspace
            .panes
            .iter_mut()
            .filter(|pane| !pane.closing && pane.linked.is_none())
        {
            if pane.opening_animation.is_none() {
                pane.begin_open_animation(animation_config);
            }
            let generation = next_generation;
            next_generation = next_generation.saturating_add(1);
            pane.pty_generation = generation;
            pane.terminal.bind_server_backend(pane.id, generation);
            // The initial pane's launch cwd is the *local* directory rozi was started in
            // (`config.cwd`), which is meaningless on a remote server: it would be sent as a spawn cwd
            // the server cannot use, and — because remote panes get no OSC 7 cwd report — displayed as
            // the pane's location indefinitely. Drop it so the pane shows/uses the server's own cwd.
            if is_remote {
                pane.identity.cwd = None;
            }
            let mut pane_integration_env = integration_env.clone();
            crate::platform::shell_integration::suppress_path_restoration_for_override(
                &mut pane_integration_env,
                &pane.identity.env,
            );
            let env = pane_integration_env
                .into_iter()
                .chain(pane_env(
                    control_socket.as_deref(),
                    pane,
                    &client_site,
                    &forwarded_environment,
                ))
                .collect::<Vec<_>>();
            // A replay command is not sent as spawn launch intent: the pane starts as a plain
            // interactive shell and the command is injected as type-ahead input once the spawn
            // succeeds (see `Attachment::pending_replay_inputs`).
            let launch = match (pane.identity.replay, pane.identity.launch.clone()) {
                (true, Some(crate::pane::launch::PaneLaunch::Shell { command })) => {
                    replay_inserts.push(((pane.id, generation), command));
                    None
                }
                (_, launch) => launch,
            };
            requests.push(crate::session::client::SpawnPaneRequest {
                placement: None,
                pane_id: pane.id,
                local: false,
                generation,
                launch,
                cwd: pane.identity.cwd.clone(),
                cols: pane.terminal.cols,
                rows: pane.terminal.rows,
                keep_open: pane.identity.keep_open,
                env,
                spawn_env: pane.identity.env.clone(),
                title: pane.identity.custom_title.clone(),
                palette: pane.terminal.last_palette.unwrap_or(fallback_palette),
                shell: shell.clone(),
                command_shell: command_shell.clone(),
                agent_resume: None,
            });
            targets.push((pane.id, generation));
        }
    }
    ctx.state.current_mut().next_pty_generation = next_generation;
    for (key, command) in replay_inserts {
        ctx.state
            .current_mut()
            .pending_replay_inputs
            .insert(key, command);
    }
    let bounds = ctx
        .state
        .canvas_bounds_from_terminal_viewport(ctx.viewport());
    if let Some(shared) = ctx.state.current_mut().shared.as_mut() {
        shared.canonical_canvas = Some((
            bounds.w.round().max(1.0) as u16,
            bounds.h.round().max(1.0) as u16,
        ));
    }
    for request in requests {
        crate::pane::lifecycle::send_pane_spawn(&mut ctx.state, request);
    }
    targets
}

/// Flush pane spawns that were queued while no client was connected (see
/// [`crate::state::State::pending_spawns`]).
pub(super) fn flush_pending_spawns(ctx: &mut Context<AppRoot>) {
    crate::pane::lifecycle::pump_shared_spawns(&mut ctx.state);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::protocol::{
        AgentIdentity, DetectedAgent, DetectedAgentState, PaneMeta, PaneRuntimeState,
    };
    use crate::update::session::status::apply_pane_runtime_state;
    use tui_lipan::FloatRect;

    fn record(completions: u64) -> crate::session::protocol::AgentRecord {
        crate::session::protocol::AgentRecord {
            reference: crate::session::protocol::AgentRef::for_test(1, 7, None),
            completions,
            answered: 0,
            held: 0,
            awaiting: 0,
            helper: false,
            follow_ups: None,
            seen: None,
            request_task: None,
            task_updated_at_unix_ms: None,
            handle: None,
        }
    }

    #[test]
    fn a_pane_name_from_the_server_is_never_the_programs_title() {
        let mut pane = crate::state::Pane::new(1, 100, FloatRect::default());
        let mut meta = PaneMeta::for_test(1, 7, 100);
        // A named pane whose program set no title: the server shows the name as its title.
        meta.title = Some("ci".to_string());
        apply_pane_meta(&mut pane, &meta, true);
        assert_eq!(pane.terminal.title(), None);
        assert!(pane.terminal.title_from_program);
        // An older server sends no program title: its title is shown, but may be the name.
        apply_pane_meta(&mut pane, &meta, false);
        assert_eq!(pane.terminal.title().as_deref(), Some("ci"));
        assert!(!pane.terminal.title_from_program);
    }

    #[test]
    fn attaching_to_a_working_agent_preserves_its_first_completion() {
        let mut pane = crate::state::Pane::new(1, 100, FloatRect::default());
        let mut runtime = PaneRuntimeState {
            agent_launch: 4,
            sequence: 10,
            detected_agent: Some(DetectedAgent {
                blocker: None,
                agent: AgentIdentity::new("pi", "Pi").into(),
                state: DetectedAgentState::Working,
            }),
            ..PaneRuntimeState::default()
        };
        apply_pane_meta(
            &mut pane,
            &PaneMeta {
                scrollback: 100,
                pane_id: 1,
                generation: 7,
                agents: vec![record(0)],
                cols: 80,
                rows: 24,
                fit: None,
                pid: Some(101),
                title: None,
                program_title: None,
                original_user: None,
                exited: None,
                logging: false,
                runtime: runtime.clone(),
            },
            true,
        );
        assert_eq!(pane.terminal.agent_launch, 4);
        assert!(pane.terminal.is_working());
        runtime.sequence += 1;
        runtime.detected_agent.as_mut().unwrap().state = DetectedAgentState::Idle;
        let mut attention = crate::state::AgentAttention::default();
        attention.observe_records(&pane.agents, crate::state::FirstSighting::Baseline);
        let applied = apply_pane_runtime_state(&mut pane, vec![record(1)], runtime);
        assert!(applied.edges.finished);
        assert!(!applied.edges.became_blocked);
        assert!(pane.finished_unseen(&attention));
    }
}

#[cfg(test)]
mod spatial_tests {
    use super::*;
    use crate::layout::model::LayoutKind;
    use crate::session::protocol::{Capabilities, Capability};

    #[test]
    fn old_servers_get_a_grid_even_if_the_default_was_spatial() {
        let mut config = crate::config::Config::default();
        config.layout.default = LayoutKind::Spatial;
        let mut state = State::new(config, Theme::default());
        let (client, _rx) = crate::session::client::SessionClient::test_channel();
        state.current_mut().session_client = Some(
            client.with_capabilities(Capabilities::current().without(Capability::SpatialLayout)),
        );
        apply_layout_fallback(&mut state);
        assert_eq!(state.config.layout.default, LayoutKind::Spatial);
        assert!(
            state
                .current()
                .workspaces
                .iter()
                .all(|ws| ws.layout_kind == LayoutKind::Grid)
        );
        let layout = crate::layout::shared::shared_layout_from_state(&state, (80, 24));
        assert!(layout.workspaces[0].panes[0].place.is_none());
    }
}
