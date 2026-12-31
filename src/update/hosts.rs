use tui_lipan::prelude::*;

use crate::session::discovery::{DiscoveredSession, retain_busy_agent_summaries};
use crate::session::remote::RemoteTarget;
use crate::{AppRoot, Msg};

/// Reconcile explicit connection intent with independent metadata workers. Saved hosts stay idle.
pub(crate) fn sync(ctx: &mut Context<AppRoot>) {
    let Some(link) = ctx.state.command_link.clone() else {
        return;
    };
    let held = crate::ops::session::discovery::held_host_targets(&ctx.state);
    if held
        .iter()
        .any(|(target, _)| ctx.state.remote.hosts.get(target).is_none())
    {
        crate::ops::session::seed_host_registry(ctx);
    }
    let mut targets: Vec<_> = ctx
        .state
        .remote
        .hosts
        .iter()
        .filter(|host| {
            matches!(
                host.probe,
                crate::state::HostProbe::Reached
                    | crate::state::HostProbe::Failed(_)
                    | crate::state::HostProbe::InFlight
            )
        })
        .filter(|host| {
            // The user's own connection reports first; the monitor starts once it has.
            !ctx.state.remote.is_connecting(&host.target)
        })
        .map(|host| host.target.clone())
        .collect();
    for (target, _) in held {
        if ctx.state.remote.is_connecting(&target) {
            continue;
        }
        if !targets.contains(&target) {
            targets.push(target);
        }
    }
    ctx.state
        .remote
        .monitors
        .retain(|monitor| targets.contains(&monitor.target));
    ctx.state
        .agent_pull_requests
        .hosts
        .retain(|host, _| host.as_ref().is_none_or(|target| targets.contains(target)));
    sync_peer_bridges(ctx, &targets);
    for target in targets {
        if ctx
            .state
            .remote
            .monitors
            .iter()
            .any(|monitor| monitor.target == target)
        {
            continue;
        }
        ctx.state.remote.monitor_generation = ctx.state.remote.monitor_generation.wrapping_add(1);
        let generation = ctx.state.remote.monitor_generation;
        let destination = target.clone();
        let link = link.clone();
        let monitor = crate::session::remote::monitor::start(
            target,
            generation,
            ctx.state.config.remote.clone(),
            move |snapshot| {
                let (rows, agents, projects) = match snapshot {
                    Ok(snapshot) => {
                        link.send(Msg::PullRequests {
                            target: Some(destination.clone()),
                            generation: Some(generation),
                            repositories: snapshot.pull_requests,
                        });
                        (Ok(snapshot.rows), snapshot.agents, snapshot.projects)
                    }
                    Err(error) => (Err(error), Vec::new(), Vec::new()),
                };
                link.send(Msg::HostMetadata {
                    target: destination.clone(),
                    generation,
                    rows,
                    agents,
                    projects,
                });
            },
        );
        ctx.state.remote.monitors.push(monitor);
    }
}

/// Reconcile reverse peer bridges against currently connected hosts and `[remote]` peer config.
///
/// A bridge is opened only when `[remote] identity` is set AND a connected host explicitly matches
/// a `[remote.peers.<id>]` entry with `bridge = true`. Disconnecting the host, editing or clearing
/// the peer entry, or quitting tears down the bridge immediately.
fn sync_peer_bridges(ctx: &mut Context<AppRoot>, connected_targets: &[RemoteTarget]) {
    let desired: Vec<(RemoteTarget, String, String)> =
        match ctx.state.config.remote.identity.as_ref() {
            Some(local_identity) => connected_targets
                .iter()
                .filter_map(|target| {
                    let (peer_id, _) = ctx.state.config.remote.peers.iter().find(|(_, peer)| {
                        peer.bridge
                            && crate::session::remote::parse_remote_target(&peer.remote)
                                .is_ok_and(|parsed| parsed == *target)
                    })?;
                    Some((target.clone(), peer_id.clone(), local_identity.clone()))
                })
                .collect(),
            None => Vec::new(),
        };
    ctx.state.remote.peer_bridges.retain(|bridge| {
        desired.iter().any(|(target, peer_id, local_identity)| {
            bridge.target == *target
                && bridge.peer_id == *peer_id
                && bridge.local_identity == *local_identity
        })
    });
    for (target, peer_id, local_identity) in desired {
        if ctx.state.remote.peer_bridges.iter().any(|bridge| {
            bridge.target == target
                && bridge.peer_id == peer_id
                && bridge.local_identity == local_identity
        }) {
            continue;
        }
        let link_for_bridge = ctx.state.command_link.clone();
        let bridge = crate::session::remote::peer_bridge::PeerBridge::start(
            target,
            peer_id,
            local_identity,
            ctx.state.config.remote.clone(),
            move || {
                if let Some(link) = link_for_bridge.as_ref() {
                    link.send(Msg::Peers(crate::ops::peers::PeerMsg::BridgeStatusChanged));
                }
            },
        );
        ctx.state.remote.peer_bridges.push(bridge);
    }
}

pub(crate) fn apply(
    ctx: &mut Context<AppRoot>,
    target: RemoteTarget,
    generation: u64,
    rows: std::result::Result<Vec<DiscoveredSession>, String>,
    mut agents: Vec<crate::session::protocol::AgentSummary>,
    mut projects: Vec<crate::session::protocol::ProjectSummary>,
) -> Update {
    if !ctx
        .state
        .remote
        .monitors
        .iter()
        .any(|monitor| monitor.target == target && monitor.generation == generation)
    {
        return Update::none();
    }
    let reached = rows.is_ok();
    ctx.state
        .remote
        .live_sessions
        .retain(|row| row.remote_target.as_ref() != Some(&target));
    match rows {
        Ok(rows) => {
            crate::ops::session::remotes::remember_reached_host(ctx, &target);
            if let Some(previous) = ctx.state.remote.agents.get(&target) {
                retain_busy_agent_summaries(&rows, &mut agents, previous);
            }
            if let Some(previous) = ctx.state.remote.projects.get(&target) {
                crate::session::discovery::retain_busy_project_summaries(
                    &rows,
                    &mut projects,
                    previous,
                );
            }
            ctx.state.remote.projects.insert(target.clone(), projects);
            apply_agents(ctx, &target, agents);
            let cached = crate::ops::session::discovery::cached_sessions_for_target(&rows, &target);
            if crate::session::host_sessions_for(&ctx.state.remote.session_cache, &target)
                != Some(cached.as_slice())
            {
                crate::session::record_host_sessions(&target, cached.clone());
                crate::session::set_cached_host_sessions(
                    &mut ctx.state.remote.session_cache,
                    &target,
                    cached,
                );
            }
            ctx.state.remote.live_sessions.extend(rows);
            if let Some(host) = ctx.state.remote.hosts.get_mut(&target) {
                host.probe = crate::state::HostProbe::Reached;
            }
            ctx.state.settle_lost_sessions(&target);
        }
        Err(error) => {
            // The snapshot that would have refreshed these never arrived, and a remembered agent
            // state is worse than none: the sidebar's cached rows already say "last seen", and a
            // `blocked` token beside one would claim a live prompt on a machine nothing can reach.
            ctx.state.remote.agents.remove(&target);
            ctx.state.remote.projects.remove(&target);
            ctx.state
                .agent_pull_requests
                .hosts
                .remove(&Some(target.clone()));
            // What this client had seen of the host's agents goes with them, so the snapshot that
            // arrives on reconnecting is a baseline again rather than a diff against a stale count.
            ctx.state.prune_agent_attention();
            if let Some(host) = ctx.state.remote.hosts.get_mut(&target) {
                host.probe = crate::state::HostProbe::Failed(error);
            }
            // Once the host is back, the sessions this client holds there get another try.
            for attachment in
                std::iter::once(&mut ctx.state.attachment).chain(ctx.state.background.values_mut())
            {
                if attachment.remote_target.as_ref() == Some(&target) {
                    attachment.auto_reconnect_at = None;
                }
            }
        }
    }
    let reconnecting = crate::ops::session::reconnect_dropped_sessions(ctx, &target);
    publish_rows(ctx, &target);
    if reached
        && let Some(update) = crate::ops::session::remotes::resume_startup_session(ctx, &target)
    {
        return update.merge(reconnecting);
    }
    Update::full().merge(reconnecting)
}

/// Show what is now known about `target`'s sessions in the sidebar and an open Sessions picker:
/// its live rows, the ones this client holds, and the remembered ones where nothing newer exists.
pub(crate) fn publish_rows(ctx: &mut Context<AppRoot>, target: &RemoteTarget) {
    ctx.state
        .sidebar
        .sessions
        .retain(|row| row.remote_target.as_ref() != Some(target));
    for row in crate::ops::session::attached_session_rows(&ctx.state)
        .into_iter()
        .chain(ctx.state.remote.live_sessions.clone())
    {
        crate::ops::session::discovery::merge_current_session_row(
            &mut ctx.state.sidebar.sessions,
            row,
        );
    }
    crate::ops::session::discovery::push_cached_known_remote_rows(
        &mut ctx.state.sidebar.sessions,
        &ctx.state.remote.hosts,
        &ctx.state.remote.session_cache,
        &[],
    );
    crate::ops::session::discovery::sort_session_rows(&mut ctx.state.sidebar.sessions);
    if ctx.state.show_session_picker
        && let Some(picker) = ctx.state.session_picker.as_ref()
    {
        // Local discovery belongs to the asynchronous picker watcher. A host push only
        // replaces that host's rows, preserving the last good local and other-host snapshots.
        let mut rows: Vec<_> = picker
            .entries
            .iter()
            .filter(|row| row.remote_target.as_ref() != Some(target))
            .cloned()
            .collect();
        rows.extend(
            ctx.state
                .sidebar
                .sessions
                .iter()
                .filter(|row| row.remote_target.as_ref() == Some(target))
                .cloned(),
        );
        crate::ops::session::discovery::sort_session_rows(&mut rows);
        // The host's tab may have had nothing to highlight until now.
        let first_look =
            picker.tab.remote_target() == Some(target) && picker.selected_entry().is_none();
        crate::ops::session::discovery::replace_picker_rows(ctx, rows);
        if first_look {
            crate::ops::session::remotes::highlight_likely_session(ctx, Some(target));
            crate::ops::session::remotes::keep_highlight_visible(ctx);
        }
    }
}

/// Fold a host monitor's semantic agent snapshot into app state, alerting for anything that
/// reached a state wanting attention while nothing here was watching it.
///
/// The first snapshot for a host only seeds the baseline. A machine that has been sitting on a
/// permission prompt since yesterday is not news that just arrived — the user learned it by
/// connecting, and announcing every standing prompt across a fleet at connect time is exactly how
/// ambient awareness turns into noise.
fn apply_agents(
    ctx: &mut Context<AppRoot>,
    target: &RemoteTarget,
    agents: Vec<crate::session::protocol::AgentSummary>,
) {
    let previous = ctx
        .state
        .remote
        .agents
        .insert(target.clone(), agents.clone());
    let sighting = if previous.is_some() {
        crate::state::FirstSighting::New
    } else {
        crate::state::FirstSighting::Baseline
    };
    ctx.state
        .agent_attention
        .observe_summaries(&agents, sighting);
    let Some(previous) = previous else {
        return;
    };
    if ctx.state.do_not_disturb {
        return;
    }
    let host = target.display_label();
    let mut blocked_any = false;
    let mut finished_any = false;
    let mut failed_any = false;
    for agent in &agents {
        // A session this client holds reports its own pane status over the session protocol, and
        // that path owns the attendance rules. A monitor alert would double every one of them.
        if ctx
            .state
            .attachment_by_identity(&agent.session, Some(target))
            .is_some()
        {
            continue;
        }
        let before = previous.iter().find(|earlier| earlier.same_agent(agent));
        let mut edges = crate::update::session::status::summary_edges(before, agent);
        edges.claim(&agent.reference.pane);
        crate::pane::pty_events::maybe_notify_session_agent(
            ctx,
            Some(&host),
            &agent.session,
            &agent.label,
            &edges,
        );
        blocked_any |= edges.became_blocked;
        finished_any |= edges.finished;
        failed_any |= edges.failed;
    }
    // One cue per snapshot, not per agent: a host that reconnects with four finished runs should
    // sound like an event, not like a rattle.
    if blocked_any {
        crate::ops::sound::cue(ctx, crate::platform::sound::Cue::Blocked);
    }
    if failed_any {
        crate::ops::sound::cue(ctx, crate::platform::sound::Cue::Error);
    }
    if finished_any {
        crate::ops::sound::cue(ctx, crate::platform::sound::Cue::Done);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::remote::monitor::Monitor;

    #[test]
    fn metadata_survives_closed_sidebar_and_disconnected_generations_are_ignored() {
        crate::test_support::on_large_stack(|| {
            let mut backend = tui_lipan::TestBackend::new(AppRoot::default());
            let target = RemoteTarget::Alias("monitor-test.invalid".into());
            {
                let state = backend.state_mut();
                state.command_link = None;
                state.sidebar.hide_all();
                state.remote.hosts.seed(
                    &state.config.remote,
                    std::slice::from_ref(&target),
                    &[],
                    &[],
                );
                state.remote.hosts.get_mut(&target).unwrap().probe =
                    crate::state::HostProbe::Reached;
                state
                    .remote
                    .monitors
                    .push(Monitor::dormant(target.clone(), 7));
            }
            let row = DiscoveredSession {
                name: "dev".into(),
                origin: Default::default(),
                host: Some(target.display_label()),
                remote_target: Some(target.clone()),
                ephemeral: false,
                status: crate::session::discovery::DiscoveredSessionStatus::Running {
                    terminal_engine: None,
                    panes: 2,
                    clients: 0,
                    has_layout: false,
                    effective_protocol: None,
                    rozi_version: None,
                },
            };
            backend
                .dispatch(Msg::HostMetadata {
                    projects: Vec::new(),
                    agents: Vec::new(),
                    target: target.clone(),
                    generation: 7,
                    rows: Ok(vec![row.clone()]),
                })
                .unwrap();
            assert_eq!(backend.state().remote.live_sessions, vec![row.clone()]);
            assert!(!backend.state().sidebar_shown());
            backend
                .dispatch(Msg::HostMetadata {
                    projects: Vec::new(),
                    agents: Vec::new(),
                    target: target.clone(),
                    generation: 7,
                    rows: Err("offline".into()),
                })
                .unwrap();
            assert!(backend.state().remote.live_sessions.is_empty());
            assert!(backend.state().sidebar.sessions.iter().any(|row| matches!(
                row.status,
                crate::session::discovery::DiscoveredSessionStatus::LastSeen { panes: 2 }
            )));
            backend.state_mut().remote.monitors.clear();
            backend
                .state_mut()
                .remote
                .hosts
                .get_mut(&target)
                .unwrap()
                .probe = crate::state::HostProbe::Idle;
            backend
                .dispatch(Msg::HostMetadata {
                    projects: Vec::new(),
                    agents: Vec::new(),
                    target: target.clone(),
                    generation: 7,
                    rows: Ok(vec![row]),
                })
                .unwrap();
            assert!(backend.state().remote.live_sessions.is_empty());
            assert_eq!(
                backend.state().remote.hosts.get(&target).unwrap().probe,
                crate::state::HostProbe::Idle
            );
        });
    }

    #[test]
    fn host_push_refreshes_shared_sessions_and_disarms_changed_rows() {
        crate::test_support::on_large_stack(|| {
            crate::test_support::isolate_user_dirs();
            let _persist = crate::test_support::lock_persisted_state();
            let mut backend = tui_lipan::TestBackend::new(AppRoot::default());
            let target = RemoteTarget::Alias("push-test.invalid".into());
            let row = |name: &str| DiscoveredSession {
                name: name.into(),
                origin: Default::default(),
                host: Some(target.display_label()),
                remote_target: Some(target.clone()),
                ephemeral: false,
                status: crate::session::discovery::DiscoveredSessionStatus::Running {
                    terminal_engine: None,
                    panes: 2,
                    clients: 0,
                    has_layout: true,
                    effective_protocol: None,
                    rozi_version: None,
                },
            };
            let selected = row("dev");
            // These snapshots exist only in the picker, not in discovery or host caches.
            let mut local = row("local-snapshot");
            local.remote_target = None;
            local.host = None;
            let mut other = row("other-host-snapshot");
            let other_target = RemoteTarget::Alias("untouched.invalid".into());
            other.host = Some(other_target.display_label());
            other.remote_target = Some(other_target);
            {
                let state = backend.state_mut();
                state.command_link = None;
                state.remote.added_hosts.push(target.clone());
                state.remote.hosts.seed(
                    &state.config.remote,
                    std::slice::from_ref(&target),
                    &[],
                    &[],
                );
                state
                    .remote
                    .monitors
                    .push(Monitor::dormant(target.clone(), 7));
                state.show_session_picker = true;
                let mut picker = crate::state::SessionPickerState::new(vec![
                    selected.clone(),
                    local.clone(),
                    other.clone(),
                ])
                .on_tab(Some(target.clone()));
                picker.input.set_text("dev");
                picker.pending_kill = Some(0);
                picker.pending_restart = Some(0);
                state.session_picker = Some(picker);
            }
            backend
                .update_level(Msg::HostMetadata {
                    projects: Vec::new(),
                    target: target.clone(),
                    generation: 7,
                    rows: Ok(vec![row("aaa"), selected]),
                    agents: Vec::new(),
                })
                .unwrap();
            let picker = backend.state().session_picker.as_ref().unwrap();
            assert_eq!(picker.entries[picker.selected].name, "dev");
            assert_eq!(picker.input.text(), "dev");
            assert_eq!(picker.tab.remote_target(), Some(&target));
            assert!(picker.pending_kill.is_none() && picker.pending_restart.is_none());
            assert!(picker.entries.iter().any(|row| row.name == "aaa"));
            assert!(picker.entries.contains(&local));
            assert!(picker.entries.contains(&other));
            backend
                .update_level(Msg::HostMetadata {
                    projects: Vec::new(),
                    target: target.clone(),
                    generation: 7,
                    rows: Err("offline".into()),
                    agents: Vec::new(),
                })
                .unwrap();
            let picker = backend.state().session_picker.as_ref().unwrap();
            let selected = &picker.entries[picker.selected];
            assert_eq!(selected.name, "dev");
            assert!(
                crate::ops::session::session_row_is_last_seen(selected),
                "{selected:?}; monitors {}",
                backend.state().remote.monitors.len()
            );
            assert!(picker.entries.contains(&local));
            assert!(picker.entries.contains(&other));
            backend
                .update_level(Msg::HostMetadata {
                    projects: Vec::new(),
                    target: target.clone(),
                    generation: 7,
                    rows: Ok(Vec::new()),
                    agents: Vec::new(),
                })
                .unwrap();
            let picker = backend.state().session_picker.as_ref().unwrap();
            assert_eq!(picker.entries.len(), 2);
            assert!(picker.entries.contains(&local));
            assert!(picker.entries.contains(&other));
            assert_eq!(picker.input.text(), "dev");
            assert_eq!(picker.tab.remote_target(), Some(&target));
        });
    }

    fn summary(session: &str, state: &str) -> crate::session::protocol::AgentSummary {
        crate::session::protocol::AgentSummary {
            reference: crate::session::protocol::AgentRef::for_test(1, 0, None),
            session: session.into(),
            agent: "codex".into(),
            label: "Codex".into(),
            state: crate::session::protocol::AgentState::from_status(state),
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
        }
    }

    /// Losing a host forgets what was seen of its agents, so the snapshot that comes back on
    /// reconnecting is a baseline: runs that finished while nothing here was watching are not
    /// presented as news, by the inbox or by a notification.
    #[test]
    fn reconnecting_a_host_does_not_resurrect_finishes_from_while_it_was_gone() {
        crate::test_support::on_large_stack(|| {
            let mut backend = tui_lipan::TestBackend::new(AppRoot::default());
            let target = RemoteTarget::Alias("reconnect-test.invalid".into());
            {
                let state = backend.state_mut();
                state.command_link = None;
                state.sidebar.hide_all();
                state.remote.hosts.seed(
                    &state.config.remote,
                    std::slice::from_ref(&target),
                    &[],
                    &[],
                );
                state.remote.hosts.get_mut(&target).unwrap().probe =
                    crate::state::HostProbe::Reached;
                state
                    .remote
                    .monitors
                    .push(Monitor::dormant(target.clone(), 3));
            }
            let finished = |completions| {
                let mut agent = summary("dev", "idle");
                agent.completions = completions;
                agent
            };
            let metadata = |rows: std::result::Result<Vec<DiscoveredSession>, String>, agents| {
                Msg::HostMetadata {
                    projects: Vec::new(),
                    agents,
                    target: target.clone(),
                    generation: 3,
                    rows,
                }
            };
            backend
                .dispatch(metadata(Ok(Vec::new()), vec![finished(1)]))
                .unwrap();
            backend
                .dispatch(metadata(Err("offline".into()), Vec::new()))
                .unwrap();
            // The same agent, which finished twice more while the host was unreachable.
            backend
                .dispatch(metadata(Ok(Vec::new()), vec![finished(3)]))
                .unwrap();
            assert!(
                !backend
                    .state()
                    .agent_attention
                    .summary_finished_unseen(&finished(3))
            );
            // A run that finishes after reconnecting is news again.
            backend
                .dispatch(metadata(Ok(Vec::new()), vec![finished(4)]))
                .unwrap();
            assert!(
                backend
                    .state()
                    .agent_attention
                    .summary_finished_unseen(&finished(4))
            );
        });
    }

    /// The monitor's agent snapshot is state a row reads, not an event stream — so a poll that
    /// repeats what the last one said changes nothing, and a poll that fails must not leave a
    /// remembered `blocked` beside a host nothing can reach.
    #[test]
    fn agent_snapshots_replace_wholesale_and_a_failed_poll_forgets_them() {
        crate::test_support::on_large_stack(|| {
            let mut backend = tui_lipan::TestBackend::new(AppRoot::default());
            let target = RemoteTarget::Alias("agents-test.invalid".into());
            {
                let state = backend.state_mut();
                state.command_link = None;
                state.remote.hosts.seed(
                    &state.config.remote,
                    std::slice::from_ref(&target),
                    &[],
                    &[],
                );
                state.remote.hosts.get_mut(&target).unwrap().probe =
                    crate::state::HostProbe::Reached;
                state
                    .remote
                    .monitors
                    .push(Monitor::dormant(target.clone(), 3));
            }
            let metadata =
                |agents: Vec<crate::session::protocol::AgentSummary>,
                 rows: std::result::Result<Vec<DiscoveredSession>, String>| {
                    Msg::HostMetadata {
                        projects: Vec::new(),
                        agents,
                        target: target.clone(),
                        generation: 3,
                        rows,
                    }
                };

            backend
                .dispatch(metadata(vec![summary("dev", "working")], Ok(Vec::new())))
                .unwrap();
            assert_eq!(
                backend.state().remote.agents[&target],
                vec![summary("dev", "working")]
            );

            backend
                .dispatch(metadata(
                    Vec::new(),
                    Ok(vec![DiscoveredSession {
                        name: "dev".into(),
                        status: crate::session::discovery::DiscoveredSessionStatus::Busy,
                        origin: Default::default(),
                        ephemeral: false,
                        host: Some(target.display_label()),
                        remote_target: Some(target.clone()),
                    }]),
                ))
                .unwrap();
            assert_eq!(
                backend.state().remote.agents[&target],
                vec![summary("dev", "working")]
            );

            // Once the endpoint answers again, its new state replaces the retained summary.
            backend
                .dispatch(metadata(vec![summary("dev", "blocked")], Ok(Vec::new())))
                .unwrap();
            assert_eq!(
                backend.state().remote.agents[&target],
                vec![summary("dev", "blocked")]
            );

            backend
                .dispatch(metadata(Vec::new(), Err("offline".into())))
                .unwrap();
            assert!(!backend.state().remote.agents.contains_key(&target));
        });
    }
}
