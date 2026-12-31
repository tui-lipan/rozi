//! The global Agents view: open it, move its cursor, and land on what it points at.
//!
//! Everything the view lists is derived state: panes in the foreground and connected parked
//! sessions, and host-monitor snapshots for other sessions. There is nothing to build or refresh.
//! This module owns the one act the view exists for: turning "Codex is blocked on backend@workbox" into
//! being *there*, across an attach when the session is somewhere else.

use tui_lipan::prelude::*;
use tui_lipan::{ItemDescription, SearchMatchMode};

use crate::AppRoot;
use crate::state::{AgentLocation, AgentPickerState, AgentPickerTab, PendingAgentJump};

pub(crate) fn open_agent_picker(ctx: &mut Context<AppRoot>) -> Update {
    // Land on the agent on screen, as Sessions lands on the session on screen. The order is still
    // by what wants attention, so what needs the user is the top row, and
    // `focus-next-agent-needing-attention` goes there without opening anything.
    let selected = crate::view::agents::initial_agent_location(&ctx.state);
    ctx.state.agent_picker = Some(AgentPickerState::new(selected));
    ctx.state.commands_dirty = true;
    crate::ops::focus::request_agent_picker_focus(ctx);
    Update::full()
}

pub(crate) fn cycle_filter(ctx: &mut Context<AppRoot>) -> Update {
    let Some(picker) = ctx.state.agent_picker.as_mut() else {
        return Update::none();
    };
    picker.switch_tab(AgentPickerTab::All);
    ctx.state.agent_picker_filter = ctx.state.agent_picker_filter.next();
    ctx.state.agent_picker_filter_changed = true;
    crate::ops::focus::request_agent_picker_focus(ctx);
    Update::full()
}

pub(crate) fn select_tab(ctx: &mut Context<AppRoot>, index: usize) -> Update {
    let rows = crate::view::agents::global_agent_rows(&ctx.state);
    let tabs = crate::view::agents::picker_tabs(&ctx.state, &rows);
    let Some((tab, _)) = tabs.into_iter().nth(index) else {
        return Update::none();
    };
    let Some(picker) = ctx.state.agent_picker.as_mut() else {
        return Update::none();
    };
    picker.switch_tab(tab);
    crate::ops::focus::request_agent_picker_focus(ctx);
    Update::full()
}

/// Keep a cursor attached to a matching row in the active tab as snapshots arrive.
pub(crate) fn sync_picker_selection(state: &mut crate::state::State) -> bool {
    let Some(picker) = &state.agent_picker else {
        return false;
    };
    let items = crate::view::agents::global_agent_rows(state)
        .iter()
        .filter(|row| row.in_tab(state, &picker.tab))
        .map(|row| {
            SearchItem::new(row.label(), row.location.clone())
                .aliases(row.search_aliases(state))
                .description(ItemDescription::new().right(row.description()))
        })
        .collect::<Vec<_>>();
    let matches = tui_lipan::rank_search_palette_indices_with_mode(
        &items,
        picker.input.text(),
        SearchMatchMode::Hybrid,
        |_, _, score| score as f64,
    );
    let selected = picker
        .selected
        .as_ref()
        .filter(|selected| {
            matches
                .iter()
                .any(|index| &items[*index].value == *selected)
        })
        .cloned()
        .or_else(|| matches.first().map(|index| items[*index].value.clone()));
    if selected == picker.selected {
        return false;
    }
    state
        .agent_picker
        .as_mut()
        .expect("picker checked above")
        .selected = selected;
    true
}

pub(crate) fn close_agent_picker(ctx: &mut Context<AppRoot>) -> Update {
    if ctx.state.agent_picker.take().is_none() {
        return Update::none();
    }
    ctx.state.commands_dirty = true;
    if ctx.state.is_launcher() {
        return Update::full();
    }
    crate::ops::focus::request_current_pane_focus(ctx);
    Update::full()
}

pub(crate) fn query_changed(ctx: &mut Context<AppRoot>, query: String) -> Update {
    if let Some(picker) = ctx.state.agent_picker.as_mut() {
        picker.input.set_text(query);
    }
    Update::full()
}

pub(crate) fn select(ctx: &mut Context<AppRoot>, location: AgentLocation) -> Update {
    if let Some(picker) = ctx.state.agent_picker.as_mut() {
        picker.selected = Some(location);
    }
    Update::full()
}

/// Go to the agent this row describes, wherever it is running, or reopen it in a new pane; see
/// [`open_in_pane`]. `alternate` is Ctrl+Enter, which does what the `open` setting does not.
///
/// A pane in the session on screen is a focus change and nothing more. Anywhere else, the session
/// has to arrive first, so the destination is recorded and [`land_on_pending_agent`] finishes the
/// gesture — immediately when the session was merely parked in the background, and after the
/// attach lands otherwise.
pub(crate) fn activate(
    ctx: &mut Context<AppRoot>,
    location: AgentLocation,
    alternate: bool,
) -> Update {
    if let Some(conversation) = conversation_to_open(&ctx.state, &location, alternate) {
        // Closed first, so the focus the close hands back is not the new pane's. The spawn's own
        // update carries the timers that reveal the pane.
        let _ = close_agent_picker(ctx);
        return open_in_pane(ctx, conversation);
    }
    match location.clone() {
        AgentLocation::Here { pane, row } => {
            // Landed on before the overlay closes, so the focus the close returns to the "current"
            // pane is the pane the user just asked for rather than the one they came from.
            land_on_pane(ctx, pane, row.as_ref());
            close_agent_picker(ctx)
        }
        AgentLocation::OtherSession { .. } => jump_to_other_session(ctx, location, |ctx, _| {
            // Installing a session dismisses the pickers that led into it, so an overlay still
            // standing here means the activation refused (an incompatible server, say) and left
            // its reason on screen.
            ctx.state.agent_picker.is_some()
        }),
    }
}

/// Activate an agent row in the sidebar: [`go_to`] it, or reopen it in a new pane as [`activate`]
/// does.
pub(crate) fn activate_from_sidebar(
    ctx: &mut Context<AppRoot>,
    location: AgentLocation,
    alternate: bool,
) -> Update {
    match conversation_to_open(&ctx.state, &location, alternate) {
        Some(conversation) => open_in_pane(ctx, conversation),
        None => go_to(ctx, location),
    }
}

/// Go to the agent `location` describes. The same destination as [`activate`], from a surface that
/// stays on screen: there is no overlay to close, and none whose survival could say the attach was
/// refused.
pub(crate) fn go_to(ctx: &mut Context<AppRoot>, location: AgentLocation) -> Update {
    match location {
        AgentLocation::Here { pane, row } => {
            if land_on_pane(ctx, pane, row.as_ref()) {
                Update::full()
            } else {
                Update::none()
            }
        }
        AgentLocation::OtherSession { .. } => {
            jump_to_other_session(ctx, location, |_, entry| {
                // The one refusal `activate_discovered_session` makes before attaching: discovery
                // already found the server unable to speak to this client.
                matches!(
                    entry.status,
                    crate::session::discovery::DiscoveredSessionStatus::Unknown
                )
            })
        }
    }
}

/// The agent `focus-next-agent-needing-attention` goes to: the one after the agent on screen
/// among those that need the user, in the Agents view's order - blocked, then failed, then
/// finished runs nobody has looked at - wrapping to the first. `None` when no other agent needs
/// the user.
///
/// Stepping past the agent on screen rather than restarting from the top is what moves the user
/// on: a blocked agent stays blocked after they look at it, and would otherwise be chosen again.
pub(crate) fn next_agent_needing_attention(state: &crate::state::State) -> Option<AgentLocation> {
    let waiting: Vec<_> = crate::view::agents::global_agent_rows(state)
        .into_iter()
        .filter(crate::view::agents::GlobalAgentRow::needs_attention)
        .collect();
    let start = waiting
        .iter()
        .position(|row| row.is_on_screen(state))
        .map_or(0, |index| index + 1);
    (0..waiting.len())
        .map(|offset| &waiting[(start + offset) % waiting.len()])
        .find(|row| !row.is_on_screen(state))
        .map(|row| row.location.clone())
}

/// Every agent this client knows about, in the Agents tab's order, for `agents-overview`.
pub(crate) fn overview(state: &crate::state::State) -> Vec<crate::control::GlobalAgentInfo> {
    crate::view::agents::global_agent_rows(state)
        .into_iter()
        .map(|row| {
            let here = row.is_here();
            let state_word = row.raw_status().to_string();
            let (target, pane, slot) = match row.location {
                AgentLocation::Here { pane, row: slot } => {
                    (state.current().remote_target.clone(), pane, slot)
                }
                AgentLocation::OtherSession {
                    target,
                    pane,
                    row: slot,
                    ..
                } => (target, pane, slot),
            };
            crate::control::GlobalAgentInfo {
                location: crate::control::AgentLocationSpec {
                    host: target.map(|target| target.to_spec()),
                    session: row.session,
                    pane,
                    row: slot,
                },
                label: row.agent,
                follow_ups: row.follow_ups,
                task: row.task,
                state: state_word,
                unseen: row.finished_unseen,
                reason: row.reason,
                blocker: row.blocker,
                project: row.project,
                branch: row.branch,
                here,
            }
        })
        .collect()
}

/// The agent location a caller described, if it names a session this client knows.
pub(crate) fn location_from_spec(
    state: &crate::state::State,
    spec: &crate::control::AgentLocationSpec,
) -> std::result::Result<AgentLocation, String> {
    let target = spec
        .host
        .as_deref()
        .map(crate::session::remote::parse_remote_target)
        .transpose()?;
    let here = state.current().remote_target == target
        && state.current().session_name.as_deref() == Some(spec.session.as_str());
    if here {
        return Ok(AgentLocation::Here {
            pane: spec.pane,
            row: spec.row.clone(),
        });
    }
    if connected_parked_session(state, target.as_ref(), &spec.session).is_none()
        && session_for_agent(state, target.as_ref(), &spec.session).is_none()
    {
        return Err(match &spec.host {
            Some(host) => format!("no session `{}` on a connected host `{host}`", spec.session),
            None => format!("no running local session `{}`", spec.session),
        });
    }
    Ok(AgentLocation::OtherSession {
        target,
        session: spec.session.clone(),
        pane: spec.pane,
        row: spec.row.clone(),
    })
}

/// Open the session an agent lives in, then land on its pane once that session is on screen.
///
/// `refused` reports, after activation, whether the session is not coming. A refused destination is
/// dropped rather than left to fire on some unrelated later attach to the same name.
fn jump_to_other_session(
    ctx: &mut Context<AppRoot>,
    location: AgentLocation,
    refused: impl FnOnce(&Context<AppRoot>, &crate::session::discovery::DiscoveredSession) -> bool,
) -> Update {
    let AgentLocation::OtherSession {
        target,
        session,
        pane,
        row,
    } = location
    else {
        return Update::none();
    };
    let jump = PendingAgentJump {
        exact: None,
        target,
        session,
        pane,
        row,
    };
    // A held connection is an independent source of both the row and its destination. A host
    // monitor can fail without affecting it, so switching must not depend on discovery.
    if let Some(parked) = connected_parked_session(&ctx.state, jump.target.as_ref(), &jump.session)
    {
        ctx.state.pending_agent_jump = Some(jump);
        let update = crate::ops::session::switch_to_parked(ctx, parked);
        return finish_agent_jump(ctx, update);
    }
    let Some(entry) = session_for_agent(&ctx.state, jump.target.as_ref(), &jump.session) else {
        // An unheld session must still be reported by discovery before a new attach is attempted.
        return Update::none();
    };
    ctx.state.pending_agent_jump = Some(jump);
    let update = crate::ops::session::activate_discovered_session(ctx, entry.clone());
    if refused(ctx, &entry) {
        ctx.state.pending_agent_jump = None;
        return update;
    }
    finish_agent_jump(ctx, update)
}

fn connected_parked_session(
    state: &crate::state::State,
    target: Option<&crate::session::remote::RemoteTarget>,
    session: &str,
) -> Option<crate::state::AttachmentId> {
    state.parked_attachment_id(session, target).filter(|id| {
        state.background.get(id).is_some_and(|attachment| {
            attachment.connection == crate::state::ConnectionState::Connected
        })
    })
}

fn finish_agent_jump(ctx: &mut Context<AppRoot>, update: Update) -> Update {
    // Switching a parked session is synchronous; a fresh attach leaves the jump pending.
    if land_on_pending_agent(ctx) {
        Update::full()
    } else {
        update
    }
}

fn session_for_agent(
    state: &crate::state::State,
    target: Option<&crate::session::remote::RemoteTarget>,
    session: &str,
) -> Option<crate::session::discovery::DiscoveredSession> {
    let sessions = match target {
        Some(_) => state.remote.live_sessions.as_slice(),
        None => state
            .local_agent_snapshot
            .as_ref()
            .map(|snapshot| snapshot.sessions.as_slice())
            .unwrap_or_default(),
    };
    sessions
        .iter()
        .find(|entry| entry.name == session && entry.remote_target.as_ref() == target)
        .cloned()
}

/// Take the recorded destination if the session that owns it is now in the foreground, and land on
/// it. Reports whether it did, so callers can tell a finished jump from one still in flight.
///
/// Matched by session identity rather than by attach epoch, because switching to a parked
/// attachment installs a session without an attach ever happening and both routes have to resolve
/// the same pending jump on the same rule.
pub(crate) fn land_on_pending_agent(ctx: &mut Context<AppRoot>) -> bool {
    if !pending_agent_has_arrived(&ctx.state) {
        return false;
    }
    let Some(jump) = ctx.state.pending_agent_jump.take() else {
        return false;
    };
    if let Some(reference) = jump.exact
        && (ctx.state.current().session_instance.as_ref() != Some(&reference.session_instance)
            || crate::pane::lifecycle::find_pane_in_namespace(&ctx.state, jump.pane, false)
                .is_none_or(|pane| pane.pty_generation != reference.generation))
    {
        return false;
    }
    land_on_pane(ctx, jump.pane, jump.row.as_ref())
}

/// Whether the session the recorded destination named is the one now in the foreground.
fn pending_agent_has_arrived(state: &crate::state::State) -> bool {
    state.pending_agent_jump.as_ref().is_some_and(|jump| {
        state.current().session_name.as_deref() == Some(jump.session.as_str())
            && state.current().remote_target == jump.target
    })
}

/// Focus the pane and, for an agent that is one of several published in it, ask the program to
/// bring that row on screen.
///
/// `false` when the pane is not in this client's layout — what a summary taken by a poll before the
/// pane exited looks like from here. The session is still opened either way, which is the half of
/// the request that survives its destination going away.
/// A conversation an agent row stands for that runs in the background of its pane, as the session
/// server's resume command for its agent reopens it.
pub(crate) struct BackgroundConversation {
    /// The host of the session the row is in.
    target: Option<crate::session::remote::RemoteTarget>,
    /// Whether the pane's directory is on a machine other than its session's, as in an ssh login.
    elsewhere: bool,
    cwd: Option<String>,
    resume: crate::session::protocol::SpawnAgentResume,
}

/// The conversation activating `location` reopens in a new pane, when the `open` setting (or, for
/// `alternate`, the other choice) says to and the row is one. A row that is not a background
/// conversation has nothing to reopen and is gone to as usual: the program's own agent, the
/// conversation its pane shows, and a row whose conversation id nobody published.
fn conversation_to_open(
    state: &crate::state::State,
    location: &AgentLocation,
    alternate: bool,
) -> Option<BackgroundConversation> {
    let mut open = state.config.sidebar.agents_config().open;
    if alternate {
        open = open.other();
    }
    if open != crate::config::AgentRowOpen::Pane {
        return None;
    }
    background_conversation(state, location)
}

/// What activating `location` does when `open` applies to it, as a row or the Agents view names it.
pub(crate) fn open_label(
    location: &AgentLocation,
    open: crate::config::AgentRowOpen,
) -> &'static str {
    match open {
        crate::config::AgentRowOpen::Pane => "new pane",
        crate::config::AgentRowOpen::Switch
            if matches!(location, AgentLocation::OtherSession { .. }) =>
        {
            "open there"
        }
        crate::config::AgentRowOpen::Switch => "go to",
    }
}

/// What Ctrl+click on a sidebar row does, while Ctrl is held over it. `None` unless the row is a
/// background run, the only agent row Ctrl+click treats differently.
pub(crate) fn ctrl_hint(
    state: &crate::state::State,
    location: &AgentLocation,
) -> Option<&'static str> {
    (state.sidebar.ctrl_held
        && crate::update::sidebar::ctrl_preview_active(state)
        && background_conversation(state, location).is_some())
    .then(|| open_label(location, state.config.sidebar.agents_config().open.other()))
}

/// See [`BackgroundConversation`]. `None` for a row of a session this client holds no connection
/// to, whose panes it cannot read.
pub(crate) fn background_conversation(
    state: &crate::state::State,
    location: &AgentLocation,
) -> Option<BackgroundConversation> {
    let row = location.row()?;
    let attachment = match location {
        AgentLocation::Here { .. } => state.current(),
        AgentLocation::OtherSession {
            target, session, ..
        } => state.navigation_attachments().find(|attachment| {
            attachment.remote_target == *target
                && attachment.session_name.as_deref() == Some(session.as_str())
        })?,
    };
    let pane = attachment
        .workspaces
        .iter()
        .flat_map(|workspace| workspace.panes.iter())
        .find(|pane| pane.id == location.pane())?;
    let published =
        pane.terminal.published_rows.iter().find(|published| {
            published.has_key(row) && published.is_agent() && !published.active
        })?;
    let session = published.native_session.clone()?;
    // The agent whose definition reopens the conversation is the one running the pane, as its
    // hooks report it or detection finds it. A row's own identity is no definition when neither
    // does: it is named after the row.
    let agent = pane
        .terminal
        .agent_integration
        .as_ref()
        .map(|report| report.identity.id.clone())
        .or_else(|| {
            pane.terminal
                .detected_agent
                .as_ref()
                .map(|detected| detected.agent.id.clone())
        })?;
    let place = pane.agent_place(Some(row));
    Some(BackgroundConversation {
        target: attachment.remote_target.clone(),
        elsewhere: place.host.is_some(),
        cwd: place.cwd,
        resume: crate::session::protocol::SpawnAgentResume { agent, session },
    })
}

/// Reopen a background conversation in a new pane of the current session, beside the focused one,
/// where its agent's resume command runs it. Its own pane keeps running whatever it shows.
fn open_in_pane(ctx: &mut Context<AppRoot>, conversation: BackgroundConversation) -> Update {
    let capability = crate::session::protocol::Capability::SpawnAgentResume;
    let current = ctx.state.current();
    let refusal = if conversation.elsewhere || conversation.target != current.remote_target {
        Some("The conversation runs on another machine".to_string())
    } else if !crate::ops::worktrees::can_spawn_pane(&ctx.state) {
        Some("A pane cannot be opened in this session".to_string())
    } else {
        crate::input::capability_disabled_reason(
            Some(capability),
            current
                .session_client
                .as_ref()
                .map(|client| client.capabilities()),
        )
    };
    if let Some(reason) = refusal {
        crate::pane::pty_events::notify_error(ctx, "Open failed", &reason);
        return Update::full();
    }
    let workspace = ctx.state.current().active_workspace;
    let source = ctx.state.current().workspaces[workspace].focused_pane;
    ctx.state.current_mut().engaged = true;
    crate::pane::lifecycle::spawn_interactive_pane(
        ctx,
        workspace,
        source,
        crate::state::PaneIdentity {
            cwd: conversation.cwd,
            agent_resume: Some(conversation.resume),
            ..Default::default()
        },
    )
    .1
}

fn land_on_pane(
    ctx: &mut Context<AppRoot>,
    pane: crate::pane::id::PaneId,
    row: Option<&crate::session::protocol::RowKey>,
) -> bool {
    let Some(row) = row else {
        return crate::ops::focus::focus_pane_anywhere(ctx, pane);
    };
    if crate::pane::lifecycle::find_pane_mut(&mut ctx.state, pane).is_none() {
        return false;
    }
    crate::update::sidebar::activation::activate_published_row(ctx, pane, row.clone());
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Msg;
    use crate::layout::tiling::append_tiled_window;
    use crate::session::remote::RemoteTarget;
    use crate::state::Pane;
    use tui_lipan::FloatRect;
    use tui_lipan::TestBackend;

    fn backend_with_panes(ids: &[crate::pane::id::PaneId]) -> TestBackend<AppRoot> {
        let mut backend = TestBackend::new(AppRoot::default());
        backend.set_viewport(Rect {
            x: 0,
            y: 0,
            w: 100,
            h: 30,
        });
        let state = backend.state_mut();
        let rect = FloatRect {
            x: 0.0,
            y: 0.0,
            w: 80.0,
            h: 24.0,
        };
        for id in ids {
            state.current_mut().workspaces[0]
                .panes
                .push(Pane::new(*id, 100, rect));
            append_tiled_window(&mut state.current_mut().workspaces[0], *id);
        }
        backend
    }

    /// An agent in the session already on screen is a focus change and nothing else — no attach, no
    /// round trip, and the overlay is gone by the time the pane has the keyboard.
    /// The overview names where every agent runs in a form `agent-go` takes back, and a location
    /// naming a session this client does not know is refused rather than guessed at.
    #[test]
    fn overview_locations_resolve_back_to_where_the_agent_runs() {
        let mut state =
            crate::state::State::new(crate::config::Config::default(), Theme::default());
        state.remote.agents.insert(
            RemoteTarget::Alias("workbox".into()),
            vec![crate::session::protocol::AgentSummary {
                reference: crate::session::protocol::AgentRef::for_test(4, 0, None),
                session: "backend".into(),
                agent: "codex".into(),
                label: "Codex".into(),
                state: crate::session::protocol::AgentState::from_status("blocked"),
                reason: Some("Usage limit reached · resets 2pm".into()),
                blocker: Some(std::sync::Arc::new(
                    crate::session::protocol::AgentBlocker {
                        kind: "usage-limit".into(),
                        reset: Some("2pm".into()),
                    },
                )),
                task: None,
                screen_title: None,
                completions: 0,
                answered: 0,
                held: 0,
                awaiting: 0,
                helper: false,
                background: false,
                follow_ups: None,
                seen: None,
                changed_at: 0,
                handle: None,
                numbered: false,
            }],
        );
        state
            .remote
            .live_sessions
            .push(crate::session::discovery::DiscoveredSession {
                name: "backend".into(),
                status: crate::session::discovery::DiscoveredSessionStatus::Running {
                    terminal_engine: None,
                    panes: 1,
                    clients: 0,
                    has_layout: true,
                    effective_protocol: None,
                    rozi_version: None,
                },
                origin: Default::default(),
                ephemeral: false,
                host: Some("workbox".into()),
                remote_target: Some(RemoteTarget::Alias("workbox".into())),
            });
        let overview = overview(&state);
        assert_eq!(overview.len(), 1);
        assert_eq!(overview[0].location.host.as_deref(), Some("workbox"));
        assert_eq!(overview[0].state, "blocked");
        // An older server did not report this. The local Codex definition must not fill it in.
        assert!(
            serde_json::to_value(&overview[0])
                .unwrap()
                .get("follow_ups")
                .is_none()
        );
        assert_eq!(
            overview[0].reason.as_deref(),
            Some("Usage limit reached · resets 2pm")
        );
        assert_eq!(
            overview[0].blocker.as_deref(),
            Some(&crate::session::protocol::AgentBlocker {
                kind: "usage-limit".into(),
                reset: Some("2pm".into()),
            })
        );
        assert!(!overview[0].here);
        assert_eq!(
            location_from_spec(&state, &overview[0].location),
            Ok(AgentLocation::OtherSession {
                target: Some(RemoteTarget::Alias("workbox".into())),
                session: "backend".into(),
                pane: 4,
                row: None,
            })
        );
        let mut unknown = overview[0].location.clone();
        unknown.session = "gone".into();
        assert!(location_from_spec(&state, &unknown).is_err());

        // Live attached panes with published rows also carry the screen blocker on the active row.
        state.current_mut().session_name = Some("dev".into());
        let pane = &mut state.current_mut().workspaces[0].panes[0];
        pane.terminal.detected_agent = Some(crate::session::protocol::DetectedAgent {
            agent: crate::session::protocol::AgentIdentity::new("claude", "Claude Code").into(),
            state: crate::session::protocol::DetectedAgentState::Idle,
            blocker: Some(std::sync::Arc::new(
                crate::session::protocol::AgentBlocker {
                    kind: "usage-limit".into(),
                    reset: Some("3pm".into()),
                },
            )),
        });
        pane.terminal.published_rows = vec![
            crate::session::protocol::PublishedRow {
                id: "active".into(),
                publisher: "1/sessions".into(),
                kind: crate::session::protocol::PublisherKind::Agent,
                title: "Fix tests".into(),
                status: "blocked".into(),
                reason: None,
                active: true,
                work_started_at: None,
                cwd: None,
                project: None,
                native_session: None,
                live_session: None,
                reported: false,
            },
            crate::session::protocol::PublishedRow {
                id: "bg".into(),
                publisher: "1/sessions".into(),
                kind: crate::session::protocol::PublisherKind::Agent,
                title: "Background".into(),
                status: "idle".into(),
                reason: None,
                active: false,
                work_started_at: None,
                cwd: None,
                project: None,
                native_session: None,
                live_session: None,
                reported: false,
            },
        ];
        let live_overview = super::overview(&state);
        let active = live_overview
            .iter()
            .find(|agent| agent.here && agent.task.as_deref() == Some("Fix tests"))
            .expect("active published row in overview");
        assert_eq!(
            active.reason.as_deref(),
            Some("Usage limit reached · resets 3pm")
        );
        assert_eq!(
            active.blocker.as_deref(),
            Some(&crate::session::protocol::AgentBlocker {
                kind: "usage-limit".into(),
                reset: Some("3pm".into()),
            })
        );
        let bg = live_overview
            .iter()
            .find(|agent| agent.here && agent.task.as_deref() == Some("Background"))
            .expect("background published row in overview");
        assert_eq!(bg.blocker, None);

        // `overview` keeps the reported state and says beside it whether the finish was looked at.
        let seen_done = crate::session::protocol::AgentSummary {
            reference: crate::session::protocol::AgentRef::for_test(9, 1, None),
            session: "backend".into(),
            agent: "codex".into(),
            label: "Codex".into(),
            state: crate::session::protocol::AgentState::Done,
            reason: None,
            blocker: None,
            task: Some("Seen finish".into()),
            screen_title: None,
            completions: 1,
            answered: 0,
            held: 0,
            awaiting: 0,
            helper: false,
            background: false,
            follow_ups: None,
            seen: Some(1),
            changed_at: 0,
            handle: None,
            numbered: false,
        };
        let mut unseen_done = seen_done.clone();
        unseen_done.reference = crate::session::protocol::AgentRef::for_test(10, 1, None);
        unseen_done.state = crate::session::protocol::AgentState::Idle;
        unseen_done.task = Some("Unseen finish".into());
        unseen_done.seen = Some(0);
        state.remote.agents.insert(
            RemoteTarget::Alias("workbox".into()),
            vec![seen_done, unseen_done],
        );
        let overview = super::overview(&state);
        assert_eq!(
            overview
                .iter()
                .find(|agent| agent.task.as_deref() == Some("Seen finish"))
                .map(|agent| (agent.state.as_str(), agent.unseen)),
            Some(("done", false))
        );
        assert_eq!(
            overview
                .iter()
                .find(|agent| agent.task.as_deref() == Some("Unseen finish"))
                .map(|agent| (agent.state.as_str(), agent.unseen)),
            Some(("idle", true))
        );
    }

    #[test]
    fn a_row_in_this_session_goes_straight_to_its_pane() {
        crate::test_support::on_large_stack(|| {
            let mut backend = backend_with_panes(&[2, 3]);
            backend
                .dispatch(Msg::AgentPickerActivate(AgentLocation::Here {
                    pane: 3,
                    row: None,
                }))
                .expect("activate");
            assert_eq!(backend.state().current().focused_pane, Some(3));
            assert!(backend.state().agent_picker.is_none());
        });
    }

    /// Session rows and agent summaries arrive in the same monitor poll, so a summary with no
    /// session beside it describes something the host has stopped reporting. Nothing is opened, and
    /// nothing is left queued to fire on a later attach that happens to share the name.
    #[test]
    fn a_row_whose_session_is_gone_opens_nothing() {
        crate::test_support::on_large_stack(|| {
            let mut backend = backend_with_panes(&[]);
            backend
                .dispatch(Msg::AgentPickerActivate(AgentLocation::OtherSession {
                    target: Some(RemoteTarget::Alias("workbox".into())),
                    session: "backend".into(),
                    pane: 7,
                    row: None,
                }))
                .expect("activate");
            assert!(backend.state().pending_agent_jump.is_none());
        });
    }

    #[test]
    fn parked_rows_activate_without_any_discovery_entry() {
        for remote in [false, true] {
            for entry_point in ["projects", "agents", "picker", "spec"] {
                crate::test_support::on_large_stack(move || {
                    use crate::session::protocol::{
                        AgentIdentity, DetectedAgent, DetectedAgentState,
                    };
                    use crate::state::{Attachment, ConnectionState, RowTarget};
                    let mut backend = backend_with_panes(&[2, 3]);
                    let target = remote.then(|| RemoteTarget::Alias("workbox".into()));
                    {
                        let state = backend.state_mut();
                        state.command_link = None;
                        let current = state.current_mut();
                        current.session_name = Some("backend".into());
                        current.remote_target = target.clone();
                        current.connection = ConnectionState::Connected;
                        current.session_attached = true;
                        current.pending_session_attach = None;
                        current.focused_pane = Some(2);
                        for pane in &mut current.workspaces[0].panes {
                            pane.terminal.cwd = Some("/srv/api".into());
                            pane.terminal.project_root = Some("/srv/api".into());
                            pane.terminal.git_branch = Some("main".into());
                        }
                        current.workspaces[0]
                            .panes
                            .iter_mut()
                            .find(|pane| pane.id == 3)
                            .unwrap()
                            .terminal
                            .detected_agent = Some(DetectedAgent {
                            blocker: None,
                            agent: AgentIdentity::new("codex", "Codex").into(),
                            state: DetectedAgentState::Blocked,
                        });
                        let mut foreground = Attachment::new();
                        foreground.session_name = Some("foreground".into());
                        state.park_current(42, foreground);
                        state.remote.live_sessions.clear();
                        state.local_agent_snapshot = None;
                        state.remote.agents.clear();
                        state.remote.projects.clear();
                    }
                    let rows = overview(backend.state());
                    assert_eq!(
                        rows.len(),
                        1,
                        "the pane-backed parked agent remains visible"
                    );
                    let spec = &rows[0].location;
                    let expected = AgentLocation::OtherSession {
                        target: target.clone(),
                        session: "backend".into(),
                        pane: 3,
                        row: None,
                    };
                    assert_eq!(
                        location_from_spec(backend.state(), spec),
                        Ok(expected.clone())
                    );
                    let projects = backend.state().project_sections();
                    assert!(
                        projects
                            .iter()
                            .flat_map(|section| &section.rows)
                            .any(|row| row.target == RowTarget::Agent(expected.clone()))
                    );
                    // A retained but disconnected picture is not an independently live destination.
                    backend
                        .state_mut()
                        .background
                        .get_mut(&42)
                        .unwrap()
                        .connection = ConnectionState::Disconnected;
                    assert!(location_from_spec(backend.state(), spec).is_err());
                    backend
                        .state_mut()
                        .background
                        .get_mut(&42)
                        .unwrap()
                        .connection = ConnectionState::Connected;

                    match entry_point {
                        "projects" | "agents" => {
                            let tab = if entry_point == "projects" {
                                crate::config::SidebarTab::Projects
                            } else {
                                crate::config::SidebarTab::agents()
                            };
                            let state = backend.state_mut();
                            state.config.sidebar.tabs = vec![tab.clone()];
                            state.sidebar.panels[0].tabs = vec![tab.id()];
                            state.sidebar.panels[0].active_tab = Some(tab.id());
                            let index = state
                                .sidebar_rows(&tab)
                                .iter()
                                .position(|row| row.target == RowTarget::Agent(expected.clone()))
                                .unwrap();
                            backend
                                .update_level(Msg::SidebarRowActivate { panel: 0, index })
                                .unwrap();
                        }
                        "picker" => {
                            backend.state_mut().agent_picker =
                                Some(AgentPickerState::new(Some(expected.clone())));
                            backend
                                .update_level(Msg::AgentPickerActivate(expected))
                                .unwrap();
                        }
                        "spec" => {
                            let location = location_from_spec(backend.state(), spec).unwrap();
                            backend
                                .update_level(Msg::AgentPickerActivate(location))
                                .unwrap();
                        }
                        _ => unreachable!(),
                    }
                    let state = backend.state();
                    assert_eq!(state.current().session_name.as_deref(), Some("backend"));
                    assert_eq!(state.current().remote_target, target);
                    assert_eq!(state.runtime_epoch, 42);
                    assert_eq!(state.current().focused_pane, Some(3));
                    assert!(
                        state.current().pending_session_attach.is_none(),
                        "switch without a new attach"
                    );
                    assert!(state.pending_agent_jump.is_none());
                    assert!(state.agent_picker.is_none());
                    assert!(!state.background.contains_key(&42));
                });
            }
        }
    }

    #[test]
    fn agent_destination_uses_the_matching_local_or_remote_session() {
        let mut state =
            crate::state::State::new(crate::config::Config::default(), Theme::default());
        let target = RemoteTarget::Alias("workbox".into());
        let row = |remote_target| crate::session::discovery::DiscoveredSession {
            name: "dev".into(),
            status: crate::session::discovery::DiscoveredSessionStatus::Running {
                terminal_engine: None,
                panes: 1,
                clients: 0,
                has_layout: true,
                effective_protocol: None,
                rozi_version: None,
            },
            origin: Default::default(),
            ephemeral: false,
            host: None,
            remote_target,
        };
        state.local_agent_snapshot = Some(crate::session::discovery::LocalAgentSnapshot {
            projects: Vec::new(),
            sessions: vec![row(None)],
            agents: Vec::new(),
        });
        state.remote.live_sessions.push(row(Some(target.clone())));
        assert_eq!(
            session_for_agent(&state, None, "dev")
                .unwrap()
                .remote_target,
            None
        );
        assert_eq!(
            session_for_agent(&state, Some(&target), "dev")
                .unwrap()
                .remote_target,
            Some(target)
        );
        assert!(session_for_agent(&state, None, "missing").is_none());
    }

    /// The view's reason to exist, end to end: an agent on a machine this client is not looking at
    /// is on screen, named by host and session, with the state that makes it worth going to.
    #[test]
    fn the_overlay_lists_an_agent_on_another_machine() {
        crate::test_support::on_large_stack(|| {
            let mut backend = backend_with_panes(&[]);
            backend.state_mut().config.animations.picker =
                crate::layout::anim::PickerAnimationStyle::Off;
            backend.state_mut().remote.agents.insert(
                RemoteTarget::Alias("workbox".into()),
                vec![crate::session::protocol::AgentSummary {
                    reference: crate::session::protocol::AgentRef::for_test(4, 0, None),
                    session: "backend".into(),
                    agent: "codex".into(),
                    label: "Codex".into(),
                    state: crate::session::protocol::AgentState::from_status("blocked"),
                    reason: Some("Permission required".into()),
                    blocker: None,
                    task: None,
                    screen_title: None,
                    completions: 0,
                    answered: 0,
                    held: 0,
                    awaiting: 0,
                    helper: false,
                    background: false,
                    follow_ups: None,
                    seen: None,
                    changed_at: 0,
                    handle: None,
                    numbered: false,
                }],
            );
            backend
                .dispatch(Msg::RunAction(crate::input::Action::OpenAgentPicker))
                .expect("open the agents view");
            backend.render();
            let frame = backend.capture_frame().to_fixed_grid_lines().join("\n");
            assert!(
                frame.lines().any(|line| line.contains("Codex")
                    && line.contains("Permission required · backend@workbox")),
                "the row names who, what it is waiting on, and where:\n{frame}"
            );
        });
    }

    #[test]
    fn the_overlay_lists_an_agent_in_another_local_session() {
        crate::test_support::on_large_stack(|| {
            let mut backend = backend_with_panes(&[]);
            backend.state_mut().config.animations.picker =
                crate::layout::anim::PickerAnimationStyle::Off;
            backend.state_mut().local_agent_snapshot =
                Some(crate::session::discovery::LocalAgentSnapshot {
                    projects: Vec::new(),
                    sessions: Vec::new(),
                    agents: vec![crate::session::protocol::AgentSummary {
                        reference: crate::session::protocol::AgentRef::for_test(4, 0, None),
                        session: "backend".into(),
                        agent: "codex".into(),
                        label: "Codex".into(),
                        state: crate::session::protocol::AgentState::from_status("blocked"),
                        reason: None,
                        blocker: None,
                        task: None,
                        screen_title: None,
                        completions: 0,
                        answered: 0,
                        held: 0,
                        awaiting: 0,
                        helper: false,
                        background: false,
                        follow_ups: None,
                        seen: None,
                        changed_at: 0,
                        handle: None,
                        numbered: false,
                    }],
                });
            backend
                .dispatch(Msg::RunAction(crate::input::Action::OpenAgentPicker))
                .expect("open the agents view");
            backend.render();
            let frame = backend.capture_frame().to_fixed_grid_lines().join("\n");
            assert!(
                frame
                    .lines()
                    .any(|line| line.contains("Codex") && line.contains("backend")),
                "{frame}"
            );
        });
    }

    fn picker_tabs(state: &crate::state::State) -> Vec<AgentPickerTab> {
        let rows = crate::view::agents::global_agent_rows(state);
        crate::view::agents::picker_tabs(state, &rows)
            .into_iter()
            .map(|(tab, _)| tab)
            .collect()
    }

    fn tabbed_backend() -> TestBackend<AppRoot> {
        let mut backend = backend_with_panes(&[]);
        backend.state_mut().config.animations.picker =
            crate::layout::anim::PickerAnimationStyle::Off;
        let summary = |pane, label: &str, status: &str| crate::session::protocol::AgentSummary {
            reference: crate::session::protocol::AgentRef::for_test(pane, 0, None),
            session: "dev".into(),
            agent: "codex".into(),
            label: label.into(),
            state: crate::session::protocol::AgentState::from_status(status),
            reason: None,
            blocker: None,
            task: None,
            screen_title: None,
            completions: 0,
            answered: 0,
            held: 0,
            awaiting: 0,
            helper: false,
            background: false,
            follow_ups: None,
            seen: None,
            changed_at: 0,
            handle: None,
            numbered: false,
        };
        backend.state_mut().local_agent_snapshot =
            Some(crate::session::discovery::LocalAgentSnapshot {
                projects: Vec::new(),
                sessions: Vec::new(),
                agents: vec![summary(1, "Local Codex", "idle")],
            });
        backend.state_mut().remote.agents.insert(
            RemoteTarget::Alias("workbox".into()),
            vec![
                summary(2, "Remote Codex", "blocked"),
                summary(3, "Remote Claude", "working"),
            ],
        );
        backend
            .dispatch(Msg::RunAction(crate::input::Action::OpenAgentPicker))
            .unwrap();
        backend.render();
        backend
    }

    #[test]
    fn keyboard_tabs_scope_by_session_keep_focus_and_omit_repeated_location() {
        crate::test_support::on_large_stack(|| {
            let mut backend = tabbed_backend();
            assert_eq!(
                picker_tabs(backend.state())
                    .iter()
                    .map(|tab| tab.label(backend.state()))
                    .collect::<Vec<_>>(),
                ["dev", "dev@workbox", "All"]
            );
            assert!(matches!(
                backend.state().agent_picker.as_ref().unwrap().selected,
                Some(AgentLocation::OtherSession { pane: 2, .. })
            ));
            for (index, name) in [(0, "Local Codex"), (1, "Remote Codex")] {
                backend
                    .send_key(KeyEvent::new(KeyCode::Tab, KeyMods::NONE))
                    .unwrap();
                backend.render();
                assert_eq!(
                    backend.state().agent_picker.as_ref().unwrap().tab,
                    picker_tabs(backend.state())[index]
                );
                backend
                    .send_key(KeyEvent::new(KeyCode::Char('x'), KeyMods::NONE))
                    .unwrap();
                assert_eq!(
                    backend.state().agent_picker.as_ref().unwrap().input.text(),
                    "x"
                );
                backend
                    .send_key(KeyEvent::new(KeyCode::Backspace, KeyMods::NONE))
                    .unwrap();
                backend.render();
                let frame = backend.capture_frame().to_fixed_grid_lines().join("\n");
                let row = frame.lines().find(|line| line.contains(name)).unwrap();
                assert!(!row.contains("dev"), "session belongs in the tab: {row}");
                if index == 0 {
                    assert!(!frame.contains("Remote Codex"), "{frame}");
                } else {
                    assert!(!frame.contains("Local Codex"), "{frame}");
                }
            }
            backend
                .send_key(KeyEvent::new(KeyCode::Right, KeyMods::NONE))
                .unwrap();
            assert_eq!(
                backend.state().agent_picker.as_ref().unwrap().tab,
                AgentPickerTab::All
            );
            backend.render();
            backend
                .send_key(KeyEvent::new(
                    KeyCode::BackTab,
                    KeyMods {
                        shift: true,
                        ..KeyMods::NONE
                    },
                ))
                .unwrap();
            assert_eq!(
                backend
                    .state()
                    .agent_picker
                    .as_ref()
                    .unwrap()
                    .tab
                    .label(backend.state()),
                "dev@workbox"
            );
        });
    }

    #[test]
    fn filter_key_follows_projects_across_hosts_and_live_status_changes() {
        crate::test_support::on_large_stack(|| {
            let mut backend = tabbed_backend();
            let host = RemoteTarget::Alias("workbox".into());
            let project = |pane, root: &str| crate::session::protocol::ProjectSummary {
                session: "dev".into(),
                root: root.into(),
                repository: Some("/src/web".into()),
                branch: None,
                panes: vec![pane],
                rows: Vec::new(),
            };
            backend
                .state_mut()
                .local_agent_snapshot
                .as_mut()
                .unwrap()
                .projects = vec![project(1, "/src/web")];
            backend
                .state_mut()
                .remote
                .projects
                .insert(host.clone(), vec![project(2, "/src/web/.worktrees/fix")]);
            let cycle = KeyEvent::new(KeyCode::Char('f'), KeyMods::CTRL);
            let tab = KeyEvent::new(KeyCode::Tab, KeyMods::NONE);
            let press = |backend: &mut TestBackend<AppRoot>, key| {
                backend.send_key(key).unwrap();
                backend.render();
            };
            press(&mut backend, cycle);
            // The blocked project comes before dev, the fallback for the unplaced agent.
            let frame = backend.capture_frame().to_fixed_grid_lines().join("\n");
            assert!(
                frame.contains("● web 2") && frame.contains("dev 1"),
                "{frame}"
            );
            press(&mut backend, tab);
            let frame = backend.capture_frame().to_fixed_grid_lines().join("\n");
            assert!(
                frame.contains("Local Codex")
                    && frame.contains("Remote Codex")
                    && frame.contains("dev@workbox")
                    && !frame.contains("Remote Claude"),
                "{frame}"
            );

            for ch in "Codex".chars() {
                press(
                    &mut backend,
                    KeyEvent::new(KeyCode::Char(ch), KeyMods::NONE),
                );
            }
            press(&mut backend, cycle);
            press(&mut backend, tab);
            let picker = backend.state().agent_picker.as_ref().unwrap();
            assert_eq!(picker.input.text(), "Codex");
            assert_eq!(
                picker.tab,
                AgentPickerTab::Status(crate::state::AgentSection::NeedsYou)
            );
            assert!(matches!(
                picker.selected,
                Some(AgentLocation::OtherSession { pane: 2, .. })
            ));

            // A live report must retire the old selection even though the row still matches the query.
            backend.state_mut().remote.agents.get_mut(&host).unwrap()[0].state =
                crate::session::protocol::AgentState::Working;
            backend.dispatch(Msg::RefreshPaintLayers).unwrap();
            backend.render();
            assert_eq!(
                backend.state().agent_picker.as_ref().unwrap().selected,
                None
            );
            press(&mut backend, tab);
            assert!(matches!(
                backend.state().agent_picker.as_ref().unwrap().selected,
                Some(AgentLocation::OtherSession { pane: 2, .. })
            ));
            press(&mut backend, cycle);
            press(&mut backend, tab);
            let picker = backend.state().agent_picker.as_ref().unwrap();
            assert!(matches!(
                picker.tab,
                AgentPickerTab::Session { target: None, .. }
            ));
            assert!(matches!(
                picker.selected,
                Some(AgentLocation::OtherSession { pane: 1, .. })
            ));
        });
    }

    #[test]
    fn colliding_remote_targets_have_distinct_agent_tabs_rows_and_search() {
        crate::test_support::on_large_stack(|| {
            let mut backend = tabbed_backend();
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 180,
                h: 30,
            });
            let alias = RemoteTarget::Alias("workbox".into());
            let url = RemoteTarget::Url {
                user: None,
                host: "workbox".into(),
                port: None,
            };
            let mut agent = backend.state().remote.agents[&alias][0].clone();
            agent.label = "URL Codex".into();
            backend
                .state_mut()
                .remote
                .agents
                .insert(url.clone(), vec![agent]);
            backend.dispatch(Msg::RefreshPaintLayers).unwrap();
            let tabs = picker_tabs(backend.state());
            let labels: Vec<_> = tabs.iter().map(|tab| tab.label(backend.state())).collect();
            assert!(
                labels.contains(&"dev@workbox (workbox)".into()),
                "{labels:?}"
            );
            assert!(
                labels.contains(&"dev@workbox (ssh://workbox)".into()),
                "{labels:?}"
            );
            backend.render();
            let frame = backend.capture_frame().to_fixed_grid_lines().join("\n");
            assert!(
                frame
                    .lines()
                    .any(|line| line.contains("Remote Codex")
                        && line.contains("dev@workbox (workbox)")),
                "{frame}"
            );
            assert!(
                frame.lines().any(|line| line.contains("URL Codex")
                    && line.contains("dev@workbox (ssh://workbox)")),
                "{frame}"
            );
            for ch in "ssh://workbox".chars() {
                backend
                    .send_key(KeyEvent::new(KeyCode::Char(ch), KeyMods::NONE))
                    .unwrap();
            }
            backend.render();
            let picker = backend.state().agent_picker.as_ref().unwrap();
            assert!(
                matches!(&picker.selected, Some(AgentLocation::OtherSession { target: Some(target), .. }) if target == &url)
            );
            let frame = backend.capture_frame().to_fixed_grid_lines().join("\n");
            assert!(
                frame.contains("URL Codex") && !frame.contains("Remote Codex"),
                "{frame}"
            );
            let index = tabs.iter().position(|tab| matches!(tab, crate::state::AgentPickerTab::Session { target: Some(target), .. } if target == &url)).unwrap();
            backend.dispatch(Msg::AgentPickerTab(index)).unwrap();
            backend.render();
            assert!(
                matches!(&backend.state().agent_picker.as_ref().unwrap().selected, Some(AgentLocation::OtherSession { target: Some(target), .. }) if target == &url)
            );
        });
    }

    /// Tabs do not share a selection: All lists every row, so one carried over would land mid-list.
    #[test]
    fn each_tab_keeps_its_own_selection() {
        crate::test_support::on_large_stack(|| {
            let mut backend = tabbed_backend();
            let location = |backend: &TestBackend<AppRoot>, label: &str| {
                crate::view::agents::global_agent_rows(backend.state())
                    .into_iter()
                    .find(|row| row.label().contains(label))
                    .map(|row| row.location)
            };
            let selected = |backend: &TestBackend<AppRoot>| {
                backend
                    .state()
                    .agent_picker
                    .as_ref()
                    .unwrap()
                    .selected
                    .clone()
            };
            let local = location(&backend, "Local Codex");
            let codex = location(&backend, "Remote Codex");
            let claude = location(&backend, "Remote Claude");
            // dev, dev@workbox, All.
            let (workbox_tab, all_tab) = (1, 2);

            backend
                .dispatch(Msg::AgentPickerSelect(local.clone().unwrap()))
                .unwrap();
            backend.dispatch(Msg::AgentPickerTab(workbox_tab)).unwrap();
            assert_eq!(selected(&backend), codex, "a new tab starts on top");
            backend
                .dispatch(Msg::AgentPickerSelect(claude.clone().unwrap()))
                .unwrap();

            backend.dispatch(Msg::AgentPickerTab(all_tab)).unwrap();
            assert_eq!(selected(&backend), local, "All's own row");
            backend.dispatch(Msg::AgentPickerTab(workbox_tab)).unwrap();
            assert_eq!(selected(&backend), claude, "the session tab's own row");
        });
    }

    #[test]
    fn switching_tabs_keeps_query_and_selects_only_a_matching_agent() {
        crate::test_support::on_large_stack(|| {
            let mut backend = tabbed_backend();
            backend
                .dispatch(Msg::AgentPickerQueryChanged("Claude".into()))
                .unwrap();
            backend.dispatch(Msg::AgentPickerTab(1)).unwrap();
            let picker = backend.state().agent_picker.as_ref().unwrap();
            assert_eq!(picker.input.text(), "Claude");
            assert!(matches!(
                picker.selected,
                Some(AgentLocation::OtherSession { pane: 3, .. })
            ));
            backend.dispatch(Msg::AgentPickerTab(0)).unwrap();
            let picker = backend.state().agent_picker.as_ref().unwrap();
            assert_eq!(picker.input.text(), "Claude");
            assert_eq!(picker.selected, None);
            backend.render();
            assert_eq!(
                backend.state().agent_picker.as_ref().unwrap().selected,
                None
            );
        });
    }

    #[test]
    fn a_session_tab_keeps_its_identity_when_snapshots_change_and_can_be_empty() {
        crate::test_support::on_large_stack(|| {
            let mut backend = tabbed_backend();
            backend.dispatch(Msg::AgentPickerTab(1)).unwrap();
            let active = backend.state().agent_picker.as_ref().unwrap().tab.clone();
            let snapshot = backend.state_mut().local_agent_snapshot.as_mut().unwrap();
            let mut newcomer = snapshot.agents[0].clone();
            newcomer.session = "aaa".into();
            newcomer.reference.pane.pane_id = 7;
            snapshot.agents.push(newcomer);
            backend.dispatch(Msg::RefreshPaintLayers).unwrap();
            backend.render();
            assert_eq!(picker_tabs(backend.state())[2], active);
            assert_eq!(backend.state().agent_picker.as_ref().unwrap().tab, active);
            backend.state_mut().remote.agents.clear();
            backend.dispatch(Msg::RefreshPaintLayers).unwrap();
            backend.render();
            assert_eq!(backend.state().agent_picker.as_ref().unwrap().tab, active);
            assert!(picker_tabs(backend.state()).contains(&active));
            let frame = backend.capture_frame().to_fixed_grid_lines().join("\n");
            assert!(frame.contains("No agents in this session"), "{frame}");
            assert!(!frame.contains("Local Codex"), "{frame}");
            assert_eq!(
                backend.state().agent_picker.as_ref().unwrap().selected,
                None
            );
        });
    }

    /// Two agents of one kind in one session share a label, which a label-keyed palette folds into
    /// a single row. Every refresh then put the cursor back on the first of them.
    #[test]
    fn the_cursor_stays_on_one_of_several_identically_named_agents_across_refreshes() {
        crate::test_support::on_large_stack(|| {
            let mut backend = backend_with_panes(&[]);
            backend.state_mut().config.animations.picker =
                crate::layout::anim::PickerAnimationStyle::Off;
            let summary = |pane| crate::session::protocol::AgentSummary {
                reference: crate::session::protocol::AgentRef::for_test(pane, 0, None),
                session: "dev".into(),
                agent: "codex".into(),
                label: "Codex".into(),
                state: crate::session::protocol::AgentState::from_status("idle"),
                reason: None,
                blocker: None,
                task: None,
                screen_title: None,
                completions: 0,
                answered: 0,
                held: 0,
                awaiting: 0,
                helper: false,
                background: false,
                follow_ups: None,
                seen: None,
                changed_at: 0,
                handle: None,
                numbered: false,
            };
            backend.state_mut().local_agent_snapshot =
                Some(crate::session::discovery::LocalAgentSnapshot {
                    projects: Vec::new(),
                    sessions: Vec::new(),
                    agents: vec![summary(1), summary(2), summary(3)],
                });
            backend
                .dispatch(Msg::RunAction(crate::input::Action::OpenAgentPicker))
                .unwrap();
            backend.render();
            let down = KeyEvent::new(KeyCode::Down, KeyMods::NONE);
            let selected_pane = |backend: &TestBackend<AppRoot>| {
                backend
                    .state()
                    .agent_picker
                    .as_ref()
                    .and_then(|picker| picker.selected.as_ref())
                    .map(AgentLocation::pane)
            };
            backend.send_key(down).unwrap();
            backend.render();
            assert_eq!(selected_pane(&backend), Some(2));
            // A poll that brings another row is a refresh of the palette's items.
            backend
                .state_mut()
                .local_agent_snapshot
                .as_mut()
                .unwrap()
                .agents
                .push(summary(4));
            backend.dispatch(Msg::RefreshPaintLayers).unwrap();
            backend.render();
            backend.send_key(down).unwrap();
            backend.render();
            assert_eq!(selected_pane(&backend), Some(3));
        });
    }

    /// The rendered Agents rows for `agents` (label, session) on a 100-column screen.
    fn rendered_rows(agents: &[(&str, &str)]) -> Vec<String> {
        let agents = agents
            .iter()
            .enumerate()
            .map(
                |(pane, (label, session))| crate::session::protocol::AgentSummary {
                    reference: crate::session::protocol::AgentRef::for_test(
                        pane as crate::pane::id::PaneId + 1,
                        0,
                        None,
                    ),
                    session: (*session).into(),
                    agent: "codex".into(),
                    label: (*label).into(),
                    state: crate::session::protocol::AgentState::from_status("idle"),
                    reason: None,
                    blocker: None,
                    task: None,
                    screen_title: None,
                    completions: 0,
                    answered: 0,
                    held: 0,
                    awaiting: 0,
                    helper: false,
                    background: false,
                    follow_ups: None,
                    seen: None,
                    changed_at: 0,
                    handle: None,
                    numbered: false,
                },
            )
            .collect::<Vec<_>>();
        let mut backend = backend_with_panes(&[]);
        backend.state_mut().config.animations.picker =
            crate::layout::anim::PickerAnimationStyle::Off;
        backend.state_mut().local_agent_snapshot =
            Some(crate::session::discovery::LocalAgentSnapshot {
                projects: Vec::new(),
                sessions: Vec::new(),
                agents,
            });
        backend
            .dispatch(Msg::RunAction(crate::input::Action::OpenAgentPicker))
            .unwrap();
        backend.render();
        backend
            .capture_frame()
            .to_fixed_grid_lines()
            .into_iter()
            .filter(|line| line.contains("Codex"))
            .collect()
    }

    /// Character column of `needle` in a rendered `row`.
    fn column(row: &str, needle: &str) -> usize {
        let byte = row
            .find(needle)
            .unwrap_or_else(|| panic!("{needle:?} in {row:?}"));
        row[..byte].chars().count()
    }

    /// A short description stays right-aligned like every picker's; a long one starts two columns
    /// after the name instead of at a fixed column. When both sides are long the label gives way
    /// down to two fifths of the row, and a long label beside a short description is cut only as far
    /// as the description needs.
    #[test]
    fn row_descriptions_follow_the_name_and_share_the_row_with_long_labels() {
        crate::test_support::on_large_stack(|| {
            let long_session = "s".repeat(120);
            let long_label = format!("Codex {}", "l".repeat(120));

            let short = rendered_rows(&[("Codex", "dev")]).remove(0);
            assert!(
                column(&short, "dev") - column(&short, "Codex") > 40,
                "a short description stays at the right edge: {short}"
            );

            let long = rendered_rows(&[("Codex", &long_session)]).remove(0);
            assert!(long.contains("Codex  sss"), "{long}");
            assert!(long.contains("s… │"), "truncated at the end: {long}");

            // The label keeps two fifths of what the row draws between its borders.
            let both = rendered_rows(&[(&long_label, &long_session)]).remove(0);
            assert!(both.contains("…  sss"), "{both}");
            let row_width = column(&both, " │") - column(&both, "│ ");
            let label_width = column(&both, "…  sss") + 1 - column(&both, "Codex");
            assert!(
                (row_width * 37 / 100..=row_width * 43 / 100).contains(&label_width),
                "{label_width} of {row_width}: {both}"
            );

            let label = rendered_rows(&[(&long_label, "dev")]).remove(0);
            assert!(label.contains("…  dev │"), "{label}");
            assert!(
                column(&label, "…  dev") + 1 - column(&label, "Codex") > row_width * 43 / 100,
                "{label}"
            );
        });
    }

    /// An empty list says which machines were asked. "Nothing running" on a client watching four
    /// hosts is a different fact from the same words on a client watching none.
    #[test]
    fn an_empty_view_says_how_far_it_looked() {
        crate::test_support::on_large_stack(|| {
            let mut backend = backend_with_panes(&[]);
            backend.state_mut().config.animations.picker =
                crate::layout::anim::PickerAnimationStyle::Off;
            backend
                .dispatch(Msg::RunAction(crate::input::Action::OpenAgentPicker))
                .expect("open the agents view");
            backend.render();
            let frame = backend.capture_frame().to_fixed_grid_lines().join("\n");
            assert!(
                frame.contains("No agents running here"),
                "nothing anywhere, and nowhere else was asked:\n{frame}"
            );
        });
    }

    /// The session `dev` on screen with a detected agent in each of `agents`' panes, `(pane,
    /// agent, state)`, working in the `rozi` checkout on `master`, and pane `focused` focused.
    fn session_with_agents(
        agents: &[(
            crate::pane::id::PaneId,
            &str,
            crate::session::protocol::DetectedAgentState,
        )],
        focused: crate::pane::id::PaneId,
    ) -> TestBackend<AppRoot> {
        let ids: Vec<_> = agents.iter().map(|(pane, ..)| *pane).collect();
        let mut backend = backend_with_panes(&ids);
        let state = backend.state_mut();
        state.config.animations.picker = crate::layout::anim::PickerAnimationStyle::Off;
        state.current_mut().session_name = Some("dev".into());
        state.current_mut().focused_pane = Some(focused);
        state.current_mut().workspaces[0].focused_pane = Some(focused);
        for pane in &mut state.current_mut().workspaces[0].panes {
            let Some((_, agent, detected)) = agents.iter().find(|(id, ..)| *id == pane.id) else {
                continue;
            };
            pane.opening = false;
            pane.terminal.cwd = Some("/x/rozi".into());
            pane.terminal.project_root = Some("/x/rozi".into());
            pane.terminal.git_branch = Some("master".into());
            if !agent.is_empty() {
                pane.terminal.detected_agent = Some(crate::session::protocol::DetectedAgent {
                    blocker: None,
                    agent: crate::session::protocol::AgentIdentity::new(
                        agent.to_lowercase(),
                        *agent,
                    )
                    .into(),
                    state: *detected,
                });
            }
        }
        backend
    }

    fn open_picker(backend: &mut TestBackend<AppRoot>) -> String {
        backend.dispatch(Msg::CloseAgentPicker).unwrap();
        backend
            .dispatch(Msg::RunAction(crate::input::Action::OpenAgentPicker))
            .expect("open the agents view");
        backend.render();
        backend.capture_frame().to_fixed_grid_lines().join("\n")
    }

    fn picker_selection(backend: &TestBackend<AppRoot>) -> Option<AgentLocation> {
        backend.state().agent_picker.as_ref()?.selected.clone()
    }

    /// Shells and agents on different machines often have the same pane number. A
    /// preview must draw and repaint the selected terminal without switching sessions.
    #[test]
    fn preview_uses_the_held_agent_session_and_keeps_the_picker_filter() {
        use crate::session::protocol::DetectedAgentState::{Blocked, Idle};
        crate::test_support::on_deeper_stack(|| {
            let mut backend = session_with_agents(&[(2, "", Idle)], 2);
            let mut other = crate::state::Attachment::new();
            other.session_name = Some("dev".into());
            other.remote_target = Some(RemoteTarget::Alias("workbox".into()));
            other.connection = crate::state::ConnectionState::Connected;
            other.session_attached = true;
            other.epoch = 42;
            let mut pane = Pane::new(2, 100, FloatRect::default());
            pane.opening = false;
            pane.terminal.detected_agent = Some(crate::session::protocol::DetectedAgent {
                blocker: None,
                agent: crate::session::protocol::AgentIdentity::new("codex", "Codex").into(),
                state: Blocked,
            });
            pane.terminal.process_server_output(b"remote prompt");
            let generation = pane.pty_generation;
            other.workspaces[0].panes.push(pane);
            backend.state_mut().background.insert(42, other);
            let epoch = backend.state().runtime_epoch;
            open_picker(&mut backend);
            let press = |backend: &mut TestBackend<AppRoot>, code, mods| {
                backend.send_key(KeyEvent::new(code, mods)).unwrap();
                backend.render();
            };
            press(&mut backend, KeyCode::Char('c'), KeyMods::NONE);
            press(&mut backend, KeyCode::Char(' '), KeyMods::CTRL);
            let frame = backend.capture_frame().to_fixed_grid_lines().join("\n");
            assert!(frame.contains("remote prompt"), "{frame}");
            assert_eq!(backend.state().runtime_epoch, epoch);
            assert!(backend.state().pending_agent_jump.is_none());
            let update = backend
                .update_level(Msg::SessionOutput {
                    media: None,
                    metadata: crate::session::protocol::OutputMetadata::default(),
                    epoch: 42,
                    pane_id: 2,
                    local: false,
                    generation,
                    bytes: b" updated".to_vec(),
                })
                .unwrap();
            assert_eq!(update, tui_lipan::UpdateLevel::TerminalPaint);
            backend.render();
            let frame = backend.capture_frame().to_fixed_grid_lines().join("\n");
            assert!(frame.contains("remote prompt updated"), "{frame}");
            backend.state_mut().config.pane.hold_on_exit = false;
            let update = backend
                .update_level(Msg::SessionExited {
                    epoch: 42,
                    pane_id: 2,
                    local: false,
                    generation,
                    code: 0,
                })
                .unwrap();
            assert_eq!(update, tui_lipan::UpdateLevel::Full);
            backend.render();
            let frame = backend.capture_frame().to_fixed_grid_lines().join("\n");
            assert!(
                frame.contains("The pane closed") && !frame.contains("remote prompt"),
                "{frame}"
            );
            press(&mut backend, KeyCode::Char(' '), KeyMods::CTRL);
            assert!(backend.state().pane_preview.is_none());
            assert!(
                backend.state().background[&42].workspaces[0].panes[0]
                    .activity
                    .has_unseen_output
            );
            press(&mut backend, KeyCode::Char('o'), KeyMods::NONE);
            assert_eq!(
                backend.state().agent_picker.as_ref().unwrap().input.text(),
                "co"
            );
        });
    }

    /// Like every picker with a current item, Agents opens on it: the agent on screen, marked
    /// `Current`, with nothing for Enter to offer there. The order is still by what wants the
    /// user, so the blocked agent stays first. Every row is in the session on screen, which the
    /// header names, so the rows name their checkout instead of repeating it.
    #[test]
    fn the_picker_opens_on_the_agent_on_screen_and_names_the_session() {
        use crate::session::protocol::DetectedAgentState::{Blocked, Idle, Working};
        crate::test_support::on_large_stack(|| {
            let mut backend = session_with_agents(
                &[
                    (2, "Claude Code", Blocked),
                    (3, "Codex", Working),
                    (4, "", Idle),
                ],
                3,
            );
            let frame = open_picker(&mut backend);
            assert_eq!(
                picker_selection(&backend),
                Some(AgentLocation::Here { pane: 3, row: None })
            );
            let lines: Vec<&str> = frame.lines().collect();
            let header = lines
                .iter()
                .find(|line| line.contains("Agents"))
                .expect("the frame header");
            assert!(header.contains("dev"), "{frame}");
            let rows: Vec<&str> = lines
                .iter()
                .copied()
                .filter(|line| line.contains("Claude Code") || line.contains("Codex"))
                .collect();
            assert!(
                rows[0].contains("Claude Code") && rows[0].contains("rozi (master) │"),
                "the blocked agent leads, and names its checkout but not the session:\n{frame}"
            );
            assert!(
                rows[1].contains("Codex") && rows[1].contains("Current · rozi (master)"),
                "{frame}"
            );
            assert!(!frame.contains("go to"), "{frame}");

            backend
                .send_key(KeyEvent::new(KeyCode::Up, KeyMods::NONE))
                .unwrap();
            backend.render();
            let frame = backend.capture_frame().to_fixed_grid_lines().join("\n");
            assert_eq!(
                picker_selection(&backend),
                Some(AgentLocation::Here { pane: 2, row: None })
            );
            assert!(frame.contains("go to"), "{frame}");

            // A shell in the focused pane is no agent to open on: the top row is.
            backend.state_mut().current_mut().focused_pane = Some(4);
            let frame = open_picker(&mut backend);
            assert_eq!(
                picker_selection(&backend),
                Some(AgentLocation::Here { pane: 2, row: None })
            );
            assert!(!frame.contains("Current"), "{frame}");

            // A remote session is named as its tab names it.
            backend.state_mut().current_mut().remote_target =
                Some(RemoteTarget::Alias("workbox".into()));
            let frame = open_picker(&mut backend);
            let header = frame
                .lines()
                .find(|line| line.contains("Agents"))
                .expect("the frame header");
            assert!(header.contains("dev@workbox"), "{frame}");
        });
    }

    /// Of several runs one pane publishes, the one its program shows is the agent on screen; a run
    /// it keeps in the background never is.
    #[test]
    fn the_picker_opens_on_the_run_its_pane_shows() {
        use crate::session::protocol::DetectedAgentState::Idle;
        crate::test_support::on_large_stack(|| {
            let mut backend = session_with_agents(&[(2, "", Idle)], 2);
            let run = |id: &str, active| crate::session::protocol::PublishedRow {
                publisher: "sessions".into(),
                kind: crate::session::protocol::PublisherKind::Agent,
                live_session: None,
                reported: false,
                id: id.into(),
                title: format!("run {id}"),
                status: "idle".into(),
                reason: None,
                active,
                work_started_at: None,
                cwd: None,
                project: None,
                native_session: None,
            };
            backend.state_mut().current_mut().workspaces[0].panes[1]
                .terminal
                .published_rows = vec![run("behind", false), run("shown", true)];
            let frame = open_picker(&mut backend);
            let Some(AgentLocation::Here {
                pane: 2,
                row: Some(key),
            }) = picker_selection(&backend)
            else {
                panic!("a run in pane 2:\n{frame}");
            };
            assert_eq!(key.id, "shown", "{frame}");
            assert_eq!(
                frame
                    .lines()
                    .filter(|line| line.contains("Current"))
                    .count(),
                1,
                "{frame}"
            );
        });
    }

    /// A run its pane keeps in the background reopens in a pane of its own by the way Enter does
    /// not, through its agent's resume command on the session server. The run its pane shows has
    /// nothing to reopen, and is gone to either way.
    #[test]
    fn ctrl_enter_reopens_a_background_run_in_a_new_pane() {
        use crate::session::client::{ClientOutbound, SessionClient};
        use crate::session::protocol::ClientMessage;
        use crate::session::protocol::DetectedAgentState::Idle;
        crate::test_support::on_large_stack(|| {
            crate::test_support::isolate_user_dirs();
            let mut backend = session_with_agents(&[(2, "Claude", Idle)], 2);
            let (client, outbound) = SessionClient::test_channel();
            let run = |id: &str, active| crate::session::protocol::PublishedRow {
                publisher: "sessions".into(),
                kind: crate::session::protocol::PublisherKind::Agent,
                live_session: None,
                reported: false,
                id: id.into(),
                title: format!("run {id}"),
                status: "idle".into(),
                reason: None,
                active,
                work_started_at: None,
                cwd: Some(format!("/x/rozi-{id}")),
                project: None,
                native_session: Some(format!("conversation-{id}")),
            };
            let current = backend.state_mut().current_mut();
            current.session_client = Some(client);
            current.session_attached = true;
            let mut shared = crate::state::SharedSessionState::new(1);
            shared.controller = Some(1);
            current.shared = Some(shared);
            current.workspaces[0].panes[1].terminal.published_rows =
                vec![run("behind", false), run("shown", true)];
            let location = |id: &str| AgentLocation::Here {
                pane: 2,
                row: Some(crate::session::protocol::RowKey {
                    publisher: "sessions".into(),
                    id: id.into(),
                }),
            };
            let spawned = |backend: &mut TestBackend<AppRoot>, msg| {
                backend.dispatch(msg).unwrap();
                outbound
                    .try_iter()
                    .filter_map(|message| match message {
                        ClientOutbound::Control(ClientMessage::SpawnPane {
                            cwd,
                            agent_resume,
                            ..
                        }) => Some((cwd, agent_resume)),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            };
            assert_eq!(
                spawned(&mut backend, Msg::AgentPickerActivate(location("behind"))),
                Vec::new()
            );
            assert_eq!(
                spawned(
                    &mut backend,
                    Msg::AgentPickerActivateOther(location("shown"))
                ),
                Vec::new()
            );
            assert_eq!(
                spawned(
                    &mut backend,
                    Msg::AgentPickerActivateOther(location("behind"))
                ),
                vec![(
                    Some("/x/rozi-behind".to_string()),
                    Some(crate::session::protocol::SpawnAgentResume {
                        agent: "claude".into(),
                        session: "conversation-behind".into(),
                    })
                )]
            );
        });
    }

    /// Once any row runs elsewhere, every row names its session, except the agent on screen,
    /// which is `Current` in the session the header names.
    #[test]
    fn rows_name_their_session_once_another_session_has_agents() {
        use crate::session::protocol::DetectedAgentState::Working;
        crate::test_support::on_large_stack(|| {
            let mut backend =
                session_with_agents(&[(2, "Codex", Working), (3, "Codex", Working)], 3);
            backend.state_mut().local_agent_snapshot =
                Some(crate::session::discovery::LocalAgentSnapshot {
                    projects: Vec::new(),
                    sessions: Vec::new(),
                    agents: vec![crate::session::protocol::AgentSummary {
                        reference: crate::session::protocol::AgentRef::for_test(4, 0, None),
                        session: "backend".into(),
                        agent: "claude".into(),
                        label: "Claude Code".into(),
                        state: crate::session::protocol::AgentState::from_status("idle"),
                        reason: None,
                        blocker: None,
                        task: None,
                        screen_title: None,
                        completions: 0,
                        answered: 0,
                        held: 0,
                        awaiting: 0,
                        helper: false,
                        background: false,
                        follow_ups: None,
                        seen: None,
                        changed_at: 0,
                        handle: None,
                        numbered: false,
                    }],
                });
            let frame = open_picker(&mut backend);
            let rows: Vec<&str> = frame
                .lines()
                .filter(|line| line.contains("Claude Code") || line.contains("Codex"))
                .collect();
            assert_eq!(rows.len(), 3, "{frame}");
            assert!(
                rows.iter()
                    .any(|row| row.contains("Current · rozi (master)")),
                "{frame}"
            );
            assert!(
                rows.iter().any(|row| row.contains("dev · rozi (master)")),
                "{frame}"
            );
            assert!(
                rows.iter()
                    .any(|row| row.contains("Claude Code") && row.contains("backend │")),
                "{frame}"
            );
        });
    }

    /// A destination fires for the session it named and for no other. Without this, an attach that
    /// went somewhere else — the user changed their mind mid-connect — would drag the cursor onto
    /// whatever pane happened to share the recorded number.
    #[test]
    fn a_destination_waits_for_its_own_session() {
        let mut state =
            crate::state::State::new(crate::config::Config::default(), Theme::default());
        let target = RemoteTarget::Alias("workbox".into());
        state.pending_agent_jump = Some(PendingAgentJump {
            exact: None,
            target: Some(target.clone()),
            session: "backend".into(),
            pane: 5,
            row: None,
        });
        assert!(!pending_agent_has_arrived(&state));

        state.current_mut().session_name = Some("web".into());
        state.current_mut().remote_target = Some(target.clone());
        assert!(!pending_agent_has_arrived(&state));

        // The same name on the wrong machine is a different session, not this one.
        state.current_mut().session_name = Some("backend".into());
        state.current_mut().remote_target = None;
        assert!(!pending_agent_has_arrived(&state));

        state.current_mut().remote_target = Some(target);
        assert!(pending_agent_has_arrived(&state));
    }
}
