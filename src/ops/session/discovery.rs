use std::time::Duration;

use tui_lipan::prelude::*;

use crate::AppRoot;
use crate::Msg;
use crate::session::discovery::DiscoveredSession;

pub(crate) const SESSION_PICKER_REFRESH_INTERVAL: Duration = Duration::from_millis(1500);

#[cfg(test)]
static REMOTE_PROBE_REQUESTS: std::sync::Mutex<Vec<crate::session::remote::RemoteTarget>> =
    std::sync::Mutex::new(Vec::new());

#[cfg(test)]
static REMOTE_PROBE_OBSERVERS: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
thread_local! {
    static HOLDING_REMOTE_PROBE_OBSERVER: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

pub(crate) fn note_remote_probe_request(target: &crate::session::remote::RemoteTarget) {
    #[cfg(test)]
    {
        let _observer = (!HOLDING_REMOTE_PROBE_OBSERVER.with(std::cell::Cell::get))
            .then(remote_probe_observer_guard);
        REMOTE_PROBE_REQUESTS.lock().unwrap().push(target.clone());
    }
    #[cfg(not(test))]
    let _ = target;
}

#[cfg(test)]
pub(crate) fn take_remote_probe_requests() -> Vec<crate::session::remote::RemoteTarget> {
    std::mem::take(&mut *REMOTE_PROBE_REQUESTS.lock().unwrap())
}

/// Held for the whole body of any test that observes [`take_remote_probe_requests`].
///
/// The queue above is one process-wide `static`, and `cargo test` runs tests on several threads at
/// once. To a test draining the queue to prove its own code path recorded nothing, an entry pushed
/// by a *different* test is indistinguishable from the regression it is looking for. That is not
/// hypothetical: `main_session_discovery_records_no_remote_probe_request` failed in CI having seen
/// the entry `only_explicit_host_activation_records_a_probe_request` had just pushed, on a commit
/// whose other run of the same tree passed.
///
/// Serialising the observers is deliberate, where making the queue thread-local would have been
/// less code. A per-thread queue would also hide a real regression - one that moved the recording
/// off the calling thread and onto the worker `host_discovery_command` spawns - and it would hide
/// it by making the assertion vacuously true, which is the failure mode worth paying a lock to
/// avoid.
///
/// Recording itself waits on the same lock. The two observer tests are not the only producers:
/// `connect_host` records as soon as the command is built, and reconnect / add-host tests go
/// through that path without taking this guard. A drain-and-assert can still see one of those
/// pushes unless producers block while an observer is in its body. Nested recording from a test
/// that already holds the guard skips the lock so it cannot deadlock on itself.
#[cfg(test)]
pub(crate) struct RemoteProbeObserverGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
}

#[cfg(test)]
impl Drop for RemoteProbeObserverGuard {
    fn drop(&mut self) {
        HOLDING_REMOTE_PROBE_OBSERVER.with(|flag| flag.set(false));
    }
}

#[cfg(test)]
pub(crate) fn remote_probe_observer_guard() -> RemoteProbeObserverGuard {
    // A test that fails while holding this must fail on its own assertion. Poisoning would turn
    // one real failure into an unrelated panic in every test that ran after it.
    let _lock = REMOTE_PROBE_OBSERVERS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    HOLDING_REMOTE_PROBE_OBSERVER.with(|flag| flag.set(true));
    RemoteProbeObserverGuard { _lock }
}

/// Fast, local-only rows used by the picker and Sessions sidebar: local named sessions plus the
/// attached session, with no remote ssh.
pub(crate) fn local_picker_rows(ctx: &Context<AppRoot>) -> Vec<DiscoveredSession> {
    let current_name = ctx.state.local_current_session_name();
    let mut rows =
        crate::session::discovery::discover_selectable_sessions(current_name).unwrap_or_default();
    push_attached_session_rows(ctx, &mut rows);
    for row in &ctx.state.remote.live_sessions {
        merge_current_session_row(&mut rows, row.clone());
    }
    rows
}

pub(crate) fn immediate_picker_rows(ctx: &mut Context<AppRoot>) -> Vec<DiscoveredSession> {
    seed_host_registry(ctx);
    let mut rows = local_picker_rows(ctx);
    push_cached_known_remote_rows(
        &mut rows,
        &ctx.state.remote.hosts,
        &ctx.state.remote.session_cache,
        &[],
    );
    retain_tabbed_rows(&ctx.state, &mut rows);
    sort_picker_rows(&ctx.state, &mut rows);
    rows
}

/// Drop remembered (`last seen`) rows whose host has no tab in the Sessions picker. Sessions lists
/// what is reachable through its own tabs, so All is the union of them; remembered sessions of a
/// host nothing is connected to stay in the Hosts tab and the sidebar rather than reading as current
/// inventory.
#[cfg(test)]
pub(crate) fn cached_rows_for_tests(
    state: &crate::state::State,
    target: &crate::session::remote::RemoteTarget,
) -> Vec<DiscoveredSession> {
    let mut rows = Vec::new();
    push_cached_known_remote_rows(
        &mut rows,
        &state.remote.hosts,
        &state.remote.session_cache,
        &[],
    );
    rows.retain(|row| row.remote_target.as_ref() == Some(target));
    sort_session_rows(&mut rows);
    rows
}

pub(super) fn retain_tabbed_rows(state: &crate::state::State, rows: &mut Vec<DiscoveredSession>) {
    if rows.iter().all(|row| {
        !matches!(
            row.status,
            crate::session::discovery::DiscoveredSessionStatus::LastSeen { .. }
        )
    }) {
        return;
    }
    let tabs = super::session_picker_tabs(state);
    rows.retain(|row| {
        !matches!(
            row.status,
            crate::session::discovery::DiscoveredSessionStatus::LastSeen { .. }
        ) || row
            .remote_target
            .as_ref()
            .is_none_or(|target| tabs.iter().any(|tab| tab.remote_target() == Some(target)))
    });
}

/// Apply a batch of freshly discovered sessions from the auto-refresh watcher, then re-arm the next
/// tick. Ignored (stopping the loop) once the picker is closed or a newer opening supersedes this
/// `epoch`, which is how the watcher shuts itself down. Selection and the typed query are preserved
/// so a live refresh never disrupts navigation.
pub(crate) fn apply_discovered_sessions(
    ctx: &mut Context<AppRoot>,
    epoch: u64,
    mut rows: Vec<DiscoveredSession>,
    host_status: HostProbeStatus,
) -> Update {
    if !ctx.state.show_session_picker || epoch != ctx.state.session_picker_epoch {
        return Update::none();
    }
    let successful_targets: Vec<_> = host_status
        .iter()
        .filter_map(|(target, error)| error.is_none().then_some(target.clone()))
        .collect();
    for target in &successful_targets {
        let sessions = cached_sessions_for_target(&rows, target);
        let known =
            crate::session::host_cache_contains_target(&ctx.state.remote.session_cache, target);
        if (!sessions.is_empty() || known)
            && crate::session::host_sessions_for(&ctx.state.remote.session_cache, target)
                != Some(sessions.as_slice())
        {
            crate::session::record_host_sessions(target, sessions.clone());
            crate::session::set_cached_host_sessions(
                &mut ctx.state.remote.session_cache,
                target,
                sessions,
            );
        }
    }
    // Attachments first: a session this client holds is live by definition, and the cache below
    // merges by identity, so whichever row lands first is the one that survives. Cached rows are
    // marked "last seen" now, and a session on screen must never wear that.
    push_attached_session_rows(ctx, &mut rows);
    for row in &ctx.state.remote.live_sessions {
        merge_current_session_row(&mut rows, row.clone());
    }
    // A failed (or not-yet-run) host probe keeps its last successful snapshot visible. Successful
    // hosts use only the fresh rows above, including an empty result which clears stale sessions.
    push_cached_known_remote_rows(
        &mut rows,
        &ctx.state.remote.hosts,
        &ctx.state.remote.session_cache,
        &successful_targets,
    );
    sort_session_rows(&mut rows);
    replace_picker_rows(ctx, rows);
    Update::full_with_command(session_watch_command(
        ctx.link(),
        epoch,
        ctx.state.local_current_session_name().map(str::to_string),
    ))
}

/// Share selection preservation and confirmation invalidation between local sweeps and host pushes.
pub(crate) fn replace_picker_rows(ctx: &mut Context<AppRoot>, mut rows: Vec<DiscoveredSession>) {
    retain_tabbed_rows(&ctx.state, &mut rows);
    sort_picker_rows(&ctx.state, &mut rows);
    if let Some(picker) = ctx.state.session_picker.as_mut() {
        let selected_identity = picker
            .entries
            .get(picker.selected)
            .map(|entry| (entry.name.clone(), entry.remote_target.clone()));
        let old_selected = picker.selected;
        let entries_changed = picker.entries != rows;
        picker.entries = rows;
        picker.selected = selected_identity
            .and_then(|(name, target)| {
                picker
                    .entries
                    .iter()
                    .position(|entry| entry.name == name && entry.remote_target == target)
            })
            .unwrap_or_else(|| old_selected.min(picker.entries.len().saturating_sub(1)));
        picker.keep_selection_in_tab();
        // A destructive confirmation belongs to the exact list the user armed it on. A refresh
        // may insert, remove, or reorder rows, so never let a numeric index carry across a change.
        if entries_changed {
            picker.pending_kill = None;
            picker.pending_restart = None;
        }
        super::remotes::keep_highlight_visible(ctx);
    }
}

pub(crate) fn session_watch_command(
    link: &tui_lipan::Link<crate::Msg>,
    epoch: u64,
    current_name: Option<String>,
) -> Command {
    // Recurring watch: see `profile_session_watch_command` -- the wait belongs on the timer
    // thread, not on a pooled worker held open for the life of the picker.
    link.command_after(
        SESSION_PICKER_REFRESH_INTERVAL,
        move |link: CommandLink<Msg>| {
            // Discovery runs here (off the UI thread); a failed sweep simply skips this tick and lets
            // the loop stop rather than clobbering the last good list.
            if let Ok((rows, host_status)) = discover_picker_sessions(current_name.as_deref()) {
                link.send(Msg::SessionsDiscovered {
                    epoch,
                    rows,
                    host_status,
                });
            }
        },
    )
}

/// Discover sessions for the picker: exclude the currently attached one (re-added separately by
/// [`push_attached_session_rows`]) and drop *foreign* ephemeral sessions. Ephemeral sessions are
/// per-process, disposable, and self-reaping, and their `eph-…` names are reserved; another
/// process's ephemeral has no business being a selectable row (attaching would fight its owner over
/// teardown), so it is filtered out here. Our own ephemeral still appears via the current row.
pub(crate) fn discover_picker_sessions(
    current_name: Option<&str>,
) -> std::io::Result<(Vec<DiscoveredSession>, HostProbeStatus)> {
    let mut rows = crate::session::discovery::discover_selectable_sessions(current_name)?;
    sort_session_rows(&mut rows);
    Ok((rows, Vec::new()))
}

/// Per-probed-host outcome carried back from a sidebar sweep: `None` cleared the host's error,
/// `Some(msg)` records why its probe failed so it can be surfaced inline.
pub(crate) type HostProbeStatus = Vec<(crate::session::remote::RemoteTarget, Option<String>)>;

/// The result of a sidebar discovery sweep: the session rows (or a local-discovery error) plus the
/// per-host probe outcomes.
pub(crate) type SidebarDiscovery = (std::io::Result<Vec<DiscoveredSession>>, HostProbeStatus);

/// Probe exactly one remote host using the shared SSH/`sessions list` protocol path.
pub(crate) fn discover_remote_host_sessions(
    target: &crate::session::remote::RemoteTarget,
    remote_config: &crate::config::RemoteConfig,
) -> std::io::Result<Vec<DiscoveredSession>> {
    let mut rows = crate::session::discovery::discover_sessions_from(
        &crate::session::discovery::SessionSource::Remote(target.clone()),
        remote_config,
    )?;
    // Remote ephemeral sessions belong to the client that created them. The caller adds this
    // client's attached ephemeral rows back from local state.
    rows.retain(|entry| !entry.ephemeral);
    Ok(rows)
}

/// Probe `targets` for their sessions, one ssh round-trip each, in parallel, reporting each host's
/// outcome. A host's rows are returned on success; on failure the host contributes no rows but a
/// `Some(error)` outcome so the caller can surface it inline instead of the host silently going
/// empty. One down host never blocks the others.
pub(crate) fn probe_remote_targets_reporting(
    targets: &[crate::session::remote::RemoteTarget],
    remote_config: &crate::config::RemoteConfig,
) -> (Vec<DiscoveredSession>, HostProbeStatus) {
    let mut handles = Vec::with_capacity(targets.len());
    for target in targets {
        let config = remote_config.clone();
        let target = target.clone();
        handles.push(std::thread::spawn(move || {
            let outcome = discover_remote_host_sessions(&target, &config);
            (target, outcome)
        }));
    }
    let mut rows = Vec::new();
    let mut host_status = Vec::with_capacity(handles.len());
    for handle in handles {
        if let Ok((target, outcome)) = handle.join() {
            match outcome {
                Ok(mut remote_rows) => {
                    rows.append(&mut remote_rows);
                    host_status.push((target, None));
                }
                Err(error) => host_status.push((target, Some(error.to_string()))),
            }
        }
    }
    (rows, host_status)
}

/// Convert freshly discovered rows into the small per-host snapshot persisted for immediate picker
/// rendering on the next open.
pub(crate) fn cached_sessions_for_target(
    rows: &[DiscoveredSession],
    target: &crate::session::remote::RemoteTarget,
) -> Vec<crate::session::CachedHostSession> {
    rows.iter()
        .filter(|entry| !entry.ephemeral && entry.remote_target.as_ref() == Some(target))
        .map(|entry| crate::session::CachedHostSession {
            name: entry.name.clone(),
            origin: entry.origin.clone(),
            ephemeral: entry.ephemeral,
            panes: match &entry.status {
                crate::session::discovery::DiscoveredSessionStatus::Running { panes, .. }
                // Re-caching a row that itself came from the cache must be idempotent, or a host
                // that stays offline would watch its remembered pane counts decay to zero.
                | crate::session::discovery::DiscoveredSessionStatus::LastSeen { panes } => *panes,
                crate::session::discovery::DiscoveredSessionStatus::Restorable
                | crate::session::discovery::DiscoveredSessionStatus::Unreadable
                | crate::session::discovery::DiscoveredSessionStatus::Busy
                | crate::session::discovery::DiscoveredSessionStatus::Unknown => 0,
            },
        })
        .collect()
}

/// Add last-successful rows for every known host not present in `fresh_targets`. Live/local rows
/// win identity collisions, especially for an attachment whose pane/client counts are newer.
///
/// The rows land as [`DiscoveredSessionStatus::LastSeen`], never `Running`: nothing here was
/// confirmed by a handshake this sweep, so the surfaces that render them can say so.
pub(crate) fn push_cached_known_remote_rows(
    rows: &mut Vec<DiscoveredSession>,
    hosts: &crate::state::HostRegistry,
    cache: &crate::session::HostSessionCache,
    fresh_targets: &[crate::session::remote::RemoteTarget],
) {
    for target in hosts
        .iter()
        .map(|entry| entry.target.clone())
        .filter(|target| !fresh_targets.contains(target))
    {
        let label = target.display_label();
        let Some(sessions) = crate::session::host_sessions_for(cache, &target) else {
            continue;
        };
        for session in sessions.iter().filter(|session| !session.ephemeral) {
            merge_current_session_row(
                rows,
                DiscoveredSession {
                    name: session.name.clone(),
                    origin: session.origin.clone(),
                    ephemeral: session.ephemeral,
                    host: Some(label.clone()),
                    remote_target: Some(target.clone()),
                    status: crate::session::discovery::DiscoveredSessionStatus::LastSeen {
                        panes: session.panes,
                    },
                },
            );
        }
    }
}

/// Sidebar discovery (off the UI thread): local sessions always, but only the *expanded* host
/// groups in `probe_targets` are contacted over ssh. This is the on-demand default — a collapsed
/// host is never probed, so opening the Sessions tab does not fan out to every configured host.
pub(crate) fn discover_sidebar_sessions(
    current_name: Option<&str>,
    remote_config: &crate::config::RemoteConfig,
    probe_targets: Vec<crate::session::remote::RemoteTarget>,
    attached: Vec<DiscoveredSession>,
) -> SidebarDiscovery {
    let (remote_rows, host_status) = probe_remote_targets_reporting(&probe_targets, remote_config);
    let combine = |local: Vec<DiscoveredSession>,
                   remote: Vec<DiscoveredSession>,
                   attached: Vec<DiscoveredSession>| {
        let mut rows = local;
        rows.extend(remote);
        for row in attached {
            merge_current_session_row(&mut rows, row);
        }
        sort_session_rows(&mut rows);
        rows
    };
    // The local scan and the remote probes are independent, and only a total failure is worth
    // reporting as one. Bundling them meant a single transient local error — a runtime directory
    // read that lost a race, say — threw away remote rows that had just been fetched successfully,
    // so a host the user had connected listed nothing while its header still read Online.
    let rows = match crate::session::discovery::discover_selectable_sessions(current_name) {
        Ok(local) => Ok(combine(local, remote_rows, attached)),
        Err(err) if remote_rows.is_empty() && attached.is_empty() => Err(err),
        Err(_) => Ok(combine(Vec::new(), remote_rows, attached)),
    };
    (rows, host_status)
}

/// Add the attached session to `rows` unless it is already listed. Remote discovery returns the
/// attached session (the current-session exclusion only applies to the *local* scan), so both the
/// sidebar and the picker would otherwise show two `name@host • current` rows under `--remote`.
pub(crate) fn merge_current_session_row(
    rows: &mut Vec<DiscoveredSession>,
    current: DiscoveredSession,
) {
    if let Some(existing) = rows
        .iter_mut()
        .find(|row| row.name == current.name && row.remote_target == current.remote_target)
    {
        if let (
            crate::session::discovery::DiscoveredSessionStatus::Running {
                effective_protocol,
                rozi_version,
                ..
            },
            crate::session::discovery::DiscoveredSessionStatus::Running {
                effective_protocol: current_protocol,
                rozi_version: current_version,
                ..
            },
        ) = (&mut existing.status, &current.status)
        {
            if effective_protocol.is_none() {
                *effective_protocol = *current_protocol;
            }
            if rozi_version.is_none() {
                *rozi_version = current_version.clone();
            }
        }
        return;
    }
    rows.push(current);
}

/// Swap the row listed under `previous` for `renamed` in the open session picker and the sidebar's
/// Sessions list, so a confirmed rename shows at once instead of on the next discovery sweep. The
/// picker keeps its highlight on the renamed row.
pub(crate) fn relabel_listed_session(
    ctx: &mut Context<AppRoot>,
    previous: &str,
    renamed: DiscoveredSession,
) {
    let is_previous = |row: &DiscoveredSession| {
        row.name == previous && row.remote_target == renamed.remote_target
    };
    let relabel = |rows: &mut Vec<DiscoveredSession>| {
        if !rows.iter().any(is_previous) {
            return false;
        }
        rows.retain(|row| !is_previous(row));
        merge_current_session_row(rows, renamed.clone());
        sort_session_rows(rows);
        true
    };
    relabel(&mut ctx.state.sidebar.sessions);
    let Some(picker) = ctx.state.session_picker.as_ref() else {
        return;
    };
    let was_selected = picker.entries.get(picker.selected).is_some_and(is_previous);
    let mut rows = picker.entries.clone();
    if !relabel(&mut rows) {
        return;
    }
    replace_picker_rows(ctx, rows);
    if was_selected
        && let Some(picker) = ctx.state.session_picker.as_mut()
        && let Some(index) = picker
            .entries
            .iter()
            .position(|row| row.name == renamed.name && row.remote_target == renamed.remote_target)
    {
        picker.selected = index;
    }
}

pub(crate) fn sort_session_rows(rows: &mut [DiscoveredSession]) {
    rows.sort_by(|a, b| match (a.host.as_deref(), b.host.as_deref()) {
        (None, Some(_)) => std::cmp::Ordering::Less,
        (Some(_), None) => std::cmp::Ordering::Greater,
        (a_host, b_host) => a_host.cmp(&b_host).then_with(|| a.name.cmp(&b.name)),
    });
}

/// The Sessions picker's order: by how each session stands with this client, then as
/// [`sort_session_rows`] orders them. A session's standing depends on this client's attachments, so
/// this stays out of the rows shared with the sidebar and the host cache.
fn sort_picker_rows(state: &crate::state::State, rows: &mut [DiscoveredSession]) {
    sort_session_rows(rows);
    rows.sort_by_cached_key(|row| {
        crate::view::vocabulary::session_row_presence(state, row).picker_group()
    });
}

/// Append rows for every current or retained attachment. This keeps ad-hoc remotes selectable even
/// when they are not part of configured-host discovery.
pub(crate) fn push_attached_session_rows(
    ctx: &Context<AppRoot>,
    rows: &mut Vec<DiscoveredSession>,
) {
    for attached in attached_session_rows(&ctx.state) {
        merge_current_session_row(rows, attached);
    }
    sort_session_rows(rows);
}

/// `(target, alias)` for every remote host a live attachment (current or retained) targets. Feeds
/// the host registry so a host you are attached to stays listed even if configured-host discovery
/// does not cover it (an ad-hoc `--remote` target).
pub(crate) fn held_host_targets(
    state: &crate::state::State,
) -> Vec<(crate::session::remote::RemoteTarget, String)> {
    std::iter::once(state.current())
        .chain(state.background.values())
        .filter_map(|attachment| {
            if !attachment.session_attached
                && attachment.pending_session_attach.is_none()
                && !matches!(
                    attachment.connection,
                    crate::state::ConnectionState::Connected
                        | crate::state::ConnectionState::Connecting
                        | crate::state::ConnectionState::Reconnecting
                        | crate::state::ConnectionState::AuthRequired
                )
            {
                return None;
            }
            let target = attachment.remote_target.clone()?;
            let alias = attachment
                .remote_host
                .clone()
                .unwrap_or_else(|| target.display_label());
            Some((target, alias))
        })
        .collect()
}

/// Refresh the unified Sessions view's known-host registry from config, recent ad-hoc targets, and
/// live attachments. Preserves each host's expand/collapse and error state (see
/// [`crate::state::HostRegistry::seed`]).
pub(crate) fn seed_host_registry(ctx: &mut Context<AppRoot>) {
    // Disk first, then anything added this run that did not reach it. The roster the user can see
    // must not depend on a write having succeeded — see [`crate::state::RemoteRuntimeState::added_hosts`].
    let mut saved = crate::session::read_saved_hosts();
    for target in ctx
        .state
        .remote
        .added_hosts
        .iter()
        .chain(&ctx.state.remote.reconnect_hosts)
    {
        if !saved.contains(target) {
            saved.push(target.clone());
        }
    }
    let recents = crate::session::read_recent_remotes();
    let held = held_host_targets(&ctx.state);
    let remote_config = ctx.state.config.remote.clone();
    ctx.state
        .remote
        .hosts
        .seed(&remote_config, &saved, &recents, &held);
    // Load the persisted last-seen sessions once the known hosts exist, so an offline host can
    // still list its workplaces. Empty on first run or any read error.
    if ctx.state.remote.session_cache.is_empty() {
        ctx.state.remote.session_cache = crate::session::read_host_session_cache();
    }
}

pub(crate) fn attached_session_rows(state: &crate::state::State) -> Vec<DiscoveredSession> {
    std::iter::once(state.current())
        .chain(state.background.values())
        .filter_map(attachment_session_row)
        .collect()
}

pub(crate) fn attachment_session_row(
    attachment: &crate::state::Attachment,
) -> Option<DiscoveredSession> {
    let name = attachment.session_name.clone()?;
    Some(DiscoveredSession {
        name,
        origin: attachment.origin.clone(),
        ephemeral: attachment.is_ephemeral_session(),
        host: attachment.remote_host.clone(),
        remote_target: attachment.remote_target.clone(),
        status: crate::session::discovery::DiscoveredSessionStatus::Running {
            terminal_engine: None,
            // The server owns native panes. Private links get a separate count in each UI.
            panes: attachment
                .workspaces
                .iter()
                .flat_map(|ws| &ws.panes)
                .filter(|pane| pane.linked.is_none())
                .count(),
            has_layout: true,
            clients: attachment.attached_client_count(),
            effective_protocol: attachment
                .session_client
                .as_ref()
                .map(|client| client.effective_protocol()),
            rozi_version: attachment
                .session_client
                .as_ref()
                .and_then(|client| client.server_version().map(str::to_owned)),
        },
    })
}
