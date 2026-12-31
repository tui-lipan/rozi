use tui_lipan::prelude::*;

use crate::AppRoot;
use crate::msg::HostMsg;
use crate::session::remote::RemoteTarget;
use crate::state::{ConnectStage, HostProbe, HostVisit, SessionPickerRow, SessionPickerTab};

/// Record only a deliberate connection that reached its host, never background reconnects.
pub(crate) fn remember_host(ctx: &mut Context<AppRoot>, target: &RemoteTarget) {
    ctx.state.remote.disarm_reconnect(target);
    if let Err(error) = crate::session::add_reconnect_host(target) {
        crate::pane::pty_events::notify_warning(ctx, "Host reconnect preference not saved", error);
    }
    if !ctx.state.remote.reconnect_hosts.contains(target) {
        ctx.state.remote.reconnect_hosts.push(target.clone());
    }
}

pub(crate) fn remember_reached_host(ctx: &mut Context<AppRoot>, target: &RemoteTarget) {
    if ctx.state.remote.remember_on_reach.contains(target) {
        remember_host(ctx, target);
    }
}

/// Stop reconnecting `target` on future launches. This client lets go of it either way; a write that
/// failed is reported, because the host would otherwise be contacted again at the next launch.
pub(crate) fn forget_reconnect_host(ctx: &mut Context<AppRoot>, target: &RemoteTarget) {
    let state = &mut ctx.state;
    state.remote.disarm_reconnect(target);
    state.remote.reconnect_hosts.retain(|entry| entry != target);
    if state
        .remote
        .startup_resume
        .as_ref()
        .is_some_and(|(host, _)| host == target)
    {
        state.remote.startup_resume = None;
    }
    if let Err(error) = crate::session::forget_reconnect_host(target) {
        crate::pane::pty_events::notify_warning(ctx, "Host reconnect preference not saved", error);
    }
}

pub(crate) fn resume_startup_session(
    ctx: &mut Context<AppRoot>,
    target: &RemoteTarget,
) -> Option<Update> {
    let (host, name) = ctx.state.remote.startup_resume.clone()?;
    if &host != target {
        return None;
    }
    ctx.state.remote.startup_resume = None;
    if !ctx.state.is_launcher()
        || ctx.state.session_picker.as_ref()?.tab.remote_target() != Some(target)
    {
        return None;
    }
    ctx.state.remote.live_sessions.iter().find(|row| {
        row.remote_target.as_ref() == Some(target)
            && row.name == name
            && matches!(
                row.status,
                crate::session::discovery::DiscoveredSessionStatus::Running { .. }
            )
    })?;
    Some(super::attach::resume_remote_session(
        ctx,
        target.clone(),
        name,
    ))
}

fn move_reconnect_host(ctx: &mut Context<AppRoot>, old: &RemoteTarget, new: &RemoteTarget) {
    let armed = ctx.state.remote.remember_on_reach.contains(old);
    ctx.state.remote.disarm_reconnect(old);
    if armed {
        ctx.state.remote.arm_reconnect(new);
    }
    for entry in &mut ctx.state.remote.reconnect_hosts {
        if entry == old {
            *entry = new.clone();
        }
    }
    let mut seen = std::collections::HashSet::new();
    ctx.state
        .remote
        .reconnect_hosts
        .retain(|entry| seen.insert(entry.clone()));
    if let Err(error) = crate::session::replace_reconnect_host(old, new) {
        crate::pane::pty_events::notify_warning(ctx, "Host reconnect preference not saved", error);
    }
}

pub(crate) fn handle(ctx: &mut Context<AppRoot>, msg: HostMsg) -> Update {
    match msg {
        HostMsg::Browse => browse_hosts(ctx),
        HostMsg::Select(target) => select_host(ctx, target),
        HostMsg::Open(target) => open_host(ctx, target),
        HostMsg::Add => open_add_host_form(ctx),
        HostMsg::Edit => open_edit_host_form(ctx),
        HostMsg::Reconnect => reconnect_host(ctx),
        HostMsg::Forget => forget_host(ctx),
        HostMsg::Disconnect => super::disconnect_selected_host(ctx),
        HostMsg::FormClicked(field) => {
            if let Some(form) = host_form_mut(ctx) {
                form.focus = field;
            }
            Update::full()
        }
        HostMsg::FormChanged(field, event) => host_form_changed(ctx, field, event),
        HostMsg::SubmitForm => submit_host_form(ctx),
        HostMsg::CloseForm => close_host_form(ctx),
        HostMsg::Advanced { epoch, stage } => {
            if ctx.state.remote.advance_connection(epoch, stage) {
                Update::full()
            } else {
                Update::none()
            }
        }
        HostMsg::Answered { epoch, rows } => apply_host_answer(ctx, epoch, rows),
        HostMsg::SshConfigRead(hosts) => {
            ctx.state.remote.ssh_config_hosts = hosts;
            keep_highlight_visible(ctx);
            Update::full()
        }
        HostMsg::TaskAdvanced { session, step } => {
            crate::ops::task_card::advanced(ctx, &session, step)
        }
        HostMsg::TaskProgressed {
            session,
            done,
            total,
        } => crate::ops::task_card::progressed(ctx, &session, done, total),
        HostMsg::TaskSettled { session } => crate::ops::task_card::settled(ctx, &session),
        HostMsg::TaskClose => crate::ops::task_card::close(ctx),
        HostMsg::Installed {
            session,
            target,
            connect_epoch,
            result,
        } => crate::ops::remote_install::finished(ctx, &session, &target, connect_epoch, result),
        HostMsg::KeyLogin {
            session,
            target,
            outcome,
        } => crate::ops::key_login::finished(ctx, &session, &target, outcome),
    }
}

/// Reach `target` and list its sessions, reporting each step as attempt `epoch`.
pub(crate) fn run_connection(
    link: CommandLink<crate::Msg>,
    epoch: u64,
    target: RemoteTarget,
    remote_config: crate::config::RemoteConfig,
) {
    std::thread::spawn(move || {
        crate::session::remote::askpass::scope_thread_to_connection(epoch);
        let advance = |stage| link.send(crate::Msg::Host(HostMsg::Advanced { epoch, stage }));
        // A rozi found on this host before answers in one command. Without one, or once it
        // stopped working, the host is probed, and offered an install when it has none.
        let known = crate::session::remote::binary::assumed(&target, &remote_config).is_some();
        let answered =
            crate::session::discovery::discover_with_assumed_binary(&target, &remote_config);
        let rows = answered
            .unwrap_or_else(|| {
                // Only a rozi that stopped working shows that ssh gets through. On a new host the
                // probe is also the first connection, which may never be made.
                if known {
                    advance(ConnectStage::FindingRozi);
                }
                crate::session::remote::ensure_remote_binary_in_ui(
                    &target,
                    &remote_config,
                    Some(epoch),
                )
                .map_err(std::io::Error::other)
                .and_then(|_| {
                    advance(ConnectStage::ListingSessions);
                    crate::ops::session::discover_remote_host_sessions(&target, &remote_config)
                })
            })
            .map_err(|error| error.to_string());
        link.send(crate::Msg::Host(HostMsg::Answered { epoch, rows }));
    });
}

/// Read the hosts `~/.ssh/config` names, off the UI thread: a home directory can be a network
/// mount. The names already known stay on offer until the answer arrives.
pub(crate) fn read_ssh_config(link: CommandLink<crate::Msg>) {
    let env = crate::platform::paths::PlatformEnv::from_process();
    let Some(home) = env
        .home
        .or_else(|| crate::platform::paths::home_directory().map(Into::into))
    else {
        return;
    };
    std::thread::spawn(move || {
        let hosts = crate::session::remote::ssh_config::hosts(&home);
        link.send(crate::Msg::Host(HostMsg::SshConfigRead(hosts)));
    });
}

/// Contact `target`, unless a connection to it is already under way. Hosts connect independently,
/// so another one being slow holds nothing up.
fn connect(ctx: &mut Context<AppRoot>, target: &RemoteTarget) -> Update {
    let Some(epoch) = ctx.state.remote.begin_connection(target, None) else {
        return Update::full();
    };
    crate::ops::session::discovery::note_remote_probe_request(target);
    let target = target.clone();
    let remote_config = ctx.state.config.remote.clone();
    Update::full_with_command(ctx.link().command(move |link: CommandLink<crate::Msg>| {
        run_connection(link, epoch, target, remote_config);
    }))
}

/// Connect a host without going anywhere: its sidebar row.
pub(crate) fn connect_host(ctx: &mut Context<AppRoot>, target: &RemoteTarget) -> Update {
    ctx.state.remote.arm_reconnect(target);
    connect(ctx, target)
}

/// Whether the Sessions picker is open on `target`'s own tab, where the connection's progress and
/// outcome are already on screen.
fn picker_shows(state: &crate::state::State, target: &RemoteTarget) -> bool {
    state.show_session_picker
        && state.session_picker.as_ref().is_some_and(|picker| {
            picker.host_form.is_none() && picker.tab.remote_target() == Some(target)
        })
}

/// Show the picker's **Hosts** tab, which contacts nothing: that takes picking a host.
pub(crate) fn browse_hosts(ctx: &mut Context<AppRoot>) -> Update {
    let update = if ctx.state.show_session_picker && ctx.state.session_picker.is_some() {
        Update::full()
    } else {
        super::open_session_picker(ctx)
    };
    let from = ctx
        .state
        .session_picker
        .as_ref()
        .and_then(|picker| picker.tab.remote_target().cloned());
    show_hosts_tab(ctx, from);
    update
}

/// Switch the open picker to **Hosts**, on `highlight` when it is listed.
fn show_hosts_tab(ctx: &mut Context<AppRoot>, highlight: Option<RemoteTarget>) {
    super::clear_pending_session_arms(ctx);
    let Some(picker) = ctx.state.session_picker.as_mut() else {
        return;
    };
    picker.switch_tab(SessionPickerTab::Hosts);
    picker.input.set_text(String::new());
    picker.host = highlight;
    keep_highlight_visible(ctx);
    crate::ops::focus::request_session_picker_focus(ctx);
}

/// Keep the picker's highlight on a row it lists: where it is, or else the first row.
pub(crate) fn keep_highlight_visible(ctx: &mut Context<AppRoot>) {
    let Some(picker) = ctx.state.session_picker.as_ref() else {
        return;
    };
    let rows = ctx.state.session_picker_rows(picker);
    let highlighted = match &picker.host {
        Some(host) => rows.iter().any(|row| row.host() == Some(host)),
        None => rows.contains(&SessionPickerRow::Session(picker.selected)),
    };
    if highlighted {
        return;
    }
    let first = rows.into_iter().next();
    let Some(picker) = ctx.state.session_picker.as_mut() else {
        return;
    };
    match first {
        Some(SessionPickerRow::Session(index)) => {
            picker.host = None;
            picker.selected = index;
        }
        Some(row) => picker.host = row.host().cloned(),
        None => picker.host = None,
    }
}

fn select_host(ctx: &mut Context<AppRoot>, target: RemoteTarget) -> Update {
    let moved = ctx
        .state
        .session_picker
        .as_ref()
        .is_some_and(|picker| picker.host.as_ref() != Some(&target));
    if moved {
        super::clear_pending_session_arms(ctx);
    }
    if let Some(picker) = ctx.state.session_picker.as_mut() {
        picker.host = Some(target);
    }
    Update::full()
}

/// List a host nobody saved, for this run. Reaching it is what saves it, so a mistyped name can be
/// retried and corrected but is gone after a restart.
pub(super) fn list_unsaved_host(ctx: &mut Context<AppRoot>, target: &RemoteTarget) {
    if ctx.state.remote.hosts.get(target).is_some() {
        return;
    }
    ctx.state.remote.added_hosts.push(target.clone());
    if !ctx.state.remote.save_on_reach.contains(target) {
        ctx.state.remote.save_on_reach.push(target.clone());
    }
    crate::ops::session::seed_host_registry(ctx);
}

fn save_reached_host(ctx: &mut Context<AppRoot>, target: &RemoteTarget) {
    let before = ctx.state.remote.save_on_reach.len();
    ctx.state
        .remote
        .save_on_reach
        .retain(|entry| entry != target);
    if ctx.state.remote.save_on_reach.len() != before
        && let Err(error) = crate::session::save_host(target)
    {
        notify_host_not_saved(ctx, target, error);
    }
}

fn notify_host_not_saved(ctx: &mut Context<AppRoot>, target: &RemoteTarget, error: String) {
    crate::pane::pty_events::notify_warning(
        ctx,
        format!("{} not saved for next time", target.display_label()),
        error,
    );
}

/// Open a host: show its sessions, connecting it first unless it is connected already. Opening
/// never attaches to a session or starts one.
pub(crate) fn open_host(ctx: &mut Context<AppRoot>, target: RemoteTarget) -> Update {
    list_unsaved_host(ctx, &target);
    let update = if host_is_connected(&ctx.state, &target) {
        remember_host(ctx, &target);
        Update::full()
    } else {
        connect_host(ctx, &target)
    };
    show_host_tab(ctx, &target);
    update
}

/// Move the open picker to `target`'s tab, remembering the view it was opened from.
fn show_host_tab(ctx: &mut Context<AppRoot>, target: &RemoteTarget) {
    super::clear_pending_session_arms(ctx);
    let Some(picker) = ctx.state.session_picker.as_mut() else {
        return;
    };
    let kept = if picker.tab.remote_target() == Some(target) {
        picker.selected_entry().is_some()
    } else {
        let visit = HostVisit {
            target: target.clone(),
            from: picker.tab.clone(),
            query: picker.input.text().to_string(),
            launcher_scope: ctx.state.launcher_scope.clone(),
        };
        let kept = picker.switch_tab(SessionPickerTab::Host(Some(target.clone())));
        picker.visit = Some(visit);
        kept
    };
    picker.input.set_text(String::new());
    picker.opened_host = Some(target.clone());
    scope_launcher_to(ctx, target);
    // Its remembered sessions had no tab to be listed on until now.
    crate::update::hosts::publish_rows(ctx, target);
    if !kept {
        highlight_likely_session(ctx, Some(target));
    }
    ctx.state.commands_dirty = true;
    crate::ops::focus::request_session_picker_focus(ctx);
}

/// Put the highlight where the user most likely wants to go on `target`, or on this machine without
/// one: the session they last used there, or else the first one running.
///
/// The sessions this client holds come before the saved one, which another client may have written.
pub(crate) fn highlight_likely_session(ctx: &mut Context<AppRoot>, target: Option<&RemoteTarget>) {
    let state = &ctx.state;
    let held = state
        .parked_by_recency()
        .into_iter()
        .filter_map(|id| state.background.get(&id));
    let last_used: Vec<String> = std::iter::once(state.current())
        .chain(held)
        .filter(|attachment| attachment.remote_target.as_ref() == target)
        .filter_map(|attachment| attachment.session_name.clone())
        .chain(crate::session::read_last_session(target))
        .collect();
    let Some(picker) = ctx.state.session_picker.as_mut() else {
        return;
    };
    let on_host = |entry: &crate::session::discovery::DiscoveredSession| {
        entry.remote_target.as_ref() == target
    };
    let index = last_used
        .iter()
        .find_map(|name| {
            picker
                .entries
                .iter()
                .position(|entry| on_host(entry) && &entry.name == name)
        })
        .or_else(|| {
            picker.entries.iter().position(|entry| {
                on_host(entry)
                    && matches!(
                        entry.status,
                        crate::session::discovery::DiscoveredSessionStatus::Running { .. }
                    )
            })
        });
    if let Some(index) = index {
        picker.selected = index;
    }
}

/// Give up on the connection under way to `target`, if there is one, and report whether there was.
/// Its prompts go with it.
pub(crate) fn cancel_host_connection(ctx: &mut Context<AppRoot>, target: &RemoteTarget) -> bool {
    let Some(epoch) = call_off(ctx, target) else {
        return false;
    };
    crate::update::cancel_connect_askpass(ctx, epoch);
    true
}

/// [`cancel_host_connection`] for a caller that settles the prompts itself, returning the
/// connection's epoch. A picker waiting on the host goes back to the view it was opened from.
pub(crate) fn call_off(ctx: &mut Context<AppRoot>, target: &RemoteTarget) -> Option<u64> {
    let epoch = ctx.state.remote.cancel_connection(target)?;
    if !picker_shows(&ctx.state, target) {
        return Some(epoch);
    }
    let visit = ctx
        .state
        .session_picker
        .as_mut()
        .and_then(|picker| picker.visit.take())
        .filter(|visit| &visit.target == target);
    match visit {
        Some(visit) => {
            super::clear_pending_session_arms(ctx);
            if let Some(picker) = ctx.state.session_picker.as_mut() {
                picker.switch_tab(visit.from);
                picker.input.set_text(visit.query);
                picker.host = Some(target.clone());
            }
            ctx.state.launcher_scope = visit.launcher_scope;
            keep_highlight_visible(ctx);
            crate::ops::focus::request_session_picker_focus(ctx);
        }
        None => {
            if ctx.state.launcher_scope.as_ref() == Some(target) {
                ctx.state.launcher_scope = None;
            }
            show_hosts_tab(ctx, Some(target.clone()));
        }
    }
    Some(epoch)
}

/// Point a *sessionless* client's launcher at `target`, so dismissing Sessions on the host tab leaves it
/// reading `REMOTE · <host>` with no active session — a real resting state, and the thing that makes
/// the launcher's `Enter` start its shell there.
///
/// Only while in the launcher. With a session on screen the picker is something the user is looking
/// *through*, and browsing a host would otherwise quietly decide where they land after killing a
/// session they have not killed yet.
fn scope_launcher_to(ctx: &mut Context<AppRoot>, target: &RemoteTarget) {
    if ctx.state.is_launcher() {
        ctx.state.launcher_scope = Some(target.clone());
    }
}

/// Whether this host is rozi's to edit: one the user saved or last reached, not one the config file
/// defines and not one that only exists because something is attached to it.
pub(crate) fn host_can_edit(state: &crate::state::State, target: &RemoteTarget) -> bool {
    state
        .remote
        .hosts
        .get(target)
        .is_some_and(|entry| entry.origin.is_user_owned())
        && !state.remote.is_connecting(target)
}

pub(crate) fn host_can_forget(state: &crate::state::State, target: &RemoteTarget) -> bool {
    let Some(entry) = state.remote.hosts.get(target) else {
        return false;
    };
    entry.origin.is_user_owned()
        && !matches!(entry.probe, crate::state::HostProbe::InFlight)
        && std::iter::once(state.current())
            .chain(state.background.values())
            .all(|attachment| {
                attachment.remote_target.as_ref() != Some(target)
                    || !matches!(
                        attachment.connection,
                        crate::state::ConnectionState::Connected
                            | crate::state::ConnectionState::Connecting
                            | crate::state::ConnectionState::Reconnecting
                            | crate::state::ConnectionState::AuthRequired
                    )
            })
}

pub(crate) fn forget_host(ctx: &mut Context<AppRoot>) -> Update {
    let Some(target) = ctx.state.session_picker_host().cloned() else {
        return Update::none();
    };
    if !host_can_forget(&ctx.state, &target) {
        return Update::none();
    }
    let armed = ctx
        .state
        .session_picker
        .as_ref()
        .is_some_and(|picker| picker.pending_forget.as_ref() == Some(&target));
    super::clear_pending_session_arms(ctx);
    if !armed {
        if let Some(picker) = ctx.state.session_picker.as_mut() {
            picker.pending_forget = Some(target);
        }
        return crate::ops::confirm::arm(ctx);
    }
    ctx.state
        .remote
        .added_hosts
        .retain(|entry| entry != &target);
    ctx.state
        .remote
        .save_on_reach
        .retain(|entry| entry != &target);
    crate::ops::ports::close_target(&mut ctx.state, &target);
    forget_reconnect_host(ctx, &target);
    crate::session::forget_saved_host(&target);
    crate::session::forget_recent_remote(&target);
    crate::session::forget_host_sessions(&target);
    crate::session::forget_last_session(Some(&target));
    crate::session::remote::key_login::forget(&target);
    if ctx.state.launcher_scope.as_ref() == Some(&target) {
        ctx.state.launcher_scope = None;
    }
    crate::session::remove_cached_host_sessions(&mut ctx.state.remote.session_cache, &target);
    // A host may be forgotten while it is still monitored, so its agent snapshot outlives its
    // registry entry. Left behind, it would be the baseline a re-added host is diffed against.
    ctx.state.remote.agents.remove(&target);
    ctx.state.remote.projects.remove(&target);
    ctx.state.prune_agent_attention();
    crate::ops::session::seed_host_registry(ctx);
    leave_host_tab(ctx, &target);
    keep_highlight_visible(ctx);
    ctx.state.sidebar.invalidate_sessions();
    Update::full()
}

/// Move the picker off the tab of a host that is no longer listed.
fn leave_host_tab(ctx: &mut Context<AppRoot>, target: &RemoteTarget) {
    let Some(picker) = ctx.state.session_picker.as_mut() else {
        return;
    };
    if picker.opened_host.as_ref() == Some(target) {
        picker.opened_host = None;
    }
    if picker.tab.remote_target() == Some(target) {
        show_hosts_tab(ctx, None);
    }
}

/// Whether `target` shows as connected on its row: a live attachment there, or a probe that reached
/// it. One predicate for the dot, the footer, and the keys, so `Enter` opens and `Ctrl+R` reconnects
/// exactly the hosts that read as connected — including one whose metadata monitor failed under a
/// session attachment that is still live.
pub(crate) fn host_is_connected(state: &crate::state::State, target: &RemoteTarget) -> bool {
    matches!(
        crate::view::vocabulary::host_connection_status(state, target, false),
        crate::state::HostStatus::Connected | crate::state::HostStatus::Reachable
    )
}

/// `Ctrl+R` on a connected host: contact it again. The way back from a host that went away under a
/// connection this client still believes in, and the refresh for a session list that has moved on.
/// A host that is not connected has only one way in, `Enter`, so this does nothing there rather
/// than offering the same connection under a second name.
fn reconnect_host(ctx: &mut Context<AppRoot>) -> Update {
    let Some(target) = ctx
        .state
        .session_picker_host()
        .filter(|target| host_is_connected(&ctx.state, target))
        .cloned()
    else {
        return Update::none();
    };
    if ctx.state.remote.is_connecting(&target) {
        return Update::none();
    }
    remember_host(ctx, &target);
    // An explicit reconnect looks the host over again, rozi installed there since included.
    crate::session::remote::binary::invalidate(&target, &ctx.state.config.remote);
    connect(ctx, &target)
}

fn apply_host_answer(
    ctx: &mut Context<AppRoot>,
    epoch: u64,
    rows: std::result::Result<Vec<crate::session::discovery::DiscoveredSession>, String>,
) -> Update {
    let answered = crate::session::remote::askpass::take_answered_secrets(epoch);
    // Nothing waits for an attempt that was called off.
    let Some(connection) = ctx.state.remote.finish_connection(epoch) else {
        return Update::none();
    };
    let target = connection.target;
    // Its tab says how the connection went, and so does the sidebar. Anywhere else a toast has to.
    let shown = picker_shows(&ctx.state, &target)
        || (!ctx.state.show_session_picker && crate::update::sidebar::sessions_active(ctx));
    match rows {
        Ok(rows) => {
            host_reached(ctx, &target, rows);
            offer_key_login(ctx, &target, answered);
            if connection.resume.is_some() {
                crate::ops::task_card::make_way(ctx);
            }
            if !shown {
                let label = target.display_label();
                crate::pane::pty_events::notify_info(ctx, format!("Connected to `{label}`"));
            }
            connection
                .resume
                .and_then(|name| resume_on_open_tab(ctx, &target, &name))
                .unwrap_or_else(Update::full)
        }
        Err(error) => {
            // Connecting stopped the old monitor. Its snapshots are no longer trustworthy, just as
            // after a monitor failure; live attachments retain their own work and agents.
            ctx.state.remote.agents.remove(&target);
            ctx.state.remote.projects.remove(&target);
            ctx.state.prune_agent_attention();
            // The host stays listed, carrying the failure. It is listed because the user said it
            // is one of their machines; a sleeping laptop, a VPN that is down, or a login typed
            // wrong is not that statement being withdrawn. `Enter` retries, `Ctrl+E` corrects,
            // `Ctrl+K` forgets, and none of those exist if the row disappears.
            if let Some(entry) = ctx.state.remote.hosts.get_mut(&target) {
                entry.probe = HostProbe::Failed(error.clone());
            }
            if !shown && !connection.failure_told {
                crate::pane::pty_events::notify_error(
                    ctx,
                    format!("Could not connect to {}", target.display_label()),
                    crate::session::discovery::probe_failure_reason(&error),
                );
            }
            Update::full()
        }
    }
}

/// Offer to replace the password just typed for `target` with an SSH key, once per run.
///
/// `answered` holds what this connection asked for. Whether one of them was this host's
/// account password takes asking `ssh`, so that happens off the UI thread.
fn offer_key_login(ctx: &Context<AppRoot>, target: &RemoteTarget, answered: Vec<String>) {
    if answered.is_empty() {
        return;
    }
    let target = target.clone();
    let config = ctx.state.config.remote.clone();
    let _ = std::thread::Builder::new()
        .name("rozi-key-login".to_string())
        .spawn(move || crate::session::remote::key_login::run(target, config, answered));
}

/// Record a host that answered with `rows`, and list them.
fn host_reached(
    ctx: &mut Context<AppRoot>,
    target: &RemoteTarget,
    mut rows: Vec<crate::session::discovery::DiscoveredSession>,
) {
    remember_reached_host(ctx, target);
    save_reached_host(ctx, target);
    for attached in crate::ops::session::attached_session_rows(&ctx.state)
        .into_iter()
        .filter(|session| session.remote_target.as_ref() == Some(target))
    {
        crate::ops::session::discovery::merge_current_session_row(&mut rows, attached);
    }
    let cached = crate::ops::session::discovery::cached_sessions_for_target(&rows, target);
    crate::session::record_host_sessions(target, cached.clone());
    crate::session::set_cached_host_sessions(&mut ctx.state.remote.session_cache, target, cached);
    crate::session::record_recent_remote(target);
    crate::ops::session::seed_host_registry(ctx);
    if let Some(entry) = ctx.state.remote.hosts.get_mut(target) {
        entry.probe = HostProbe::Reached;
    }
    // This answer is live, an empty one included, and replaces stale rows. The host's monitor
    // updates it from here.
    ctx.state
        .remote
        .live_sessions
        .retain(|row| row.remote_target.as_ref() != Some(target));
    ctx.state.remote.live_sessions.extend(rows);
    crate::update::hosts::publish_rows(ctx, target);
}

/// Reopen the session `startup = "last"` remembered, if the host still lists it and the user is
/// still where the launch put them.
fn resume_on_open_tab(
    ctx: &mut Context<AppRoot>,
    target: &RemoteTarget,
    name: &str,
) -> Option<Update> {
    if !ctx.state.is_launcher() || !picker_shows(&ctx.state, target) {
        return None;
    }
    let session = ctx
        .state
        .remote
        .live_sessions
        .iter()
        .find(|session| session.name == name && session.remote_target.as_ref() == Some(target))
        .cloned()?;
    Some(crate::ops::session::activate_discovered_session(
        ctx, session,
    ))
}

fn open_add_host_form(ctx: &mut Context<AppRoot>) -> Update {
    super::clear_pending_session_arms(ctx);
    let Some(picker) = ctx.state.session_picker.as_mut() else {
        return Update::none();
    };
    let initial = picker.input.text().trim().to_string();
    picker.host_form = Some(crate::state::HostFormState::add(initial));
    crate::ops::focus::request_host_form_focus(ctx);
    Update::full()
}

fn open_edit_host_form(ctx: &mut Context<AppRoot>) -> Update {
    let Some(target) = ctx
        .state
        .session_picker_host()
        .filter(|target| host_can_edit(&ctx.state, target))
        .cloned()
    else {
        return Update::none();
    };
    super::clear_pending_session_arms(ctx);
    if let Some(picker) = ctx.state.session_picker.as_mut() {
        picker.host_form = Some(crate::state::HostFormState::edit(&target));
    }
    crate::ops::focus::request_host_form_focus(ctx);
    Update::full()
}

fn host_form_mut(ctx: &mut Context<AppRoot>) -> Option<&mut crate::state::HostFormState> {
    ctx.state.session_picker.as_mut()?.host_form.as_mut()
}

fn host_form_changed(
    ctx: &mut Context<AppRoot>,
    field: crate::state::HostFormField,
    event: InputEvent,
) -> Update {
    if let Some(form) = host_form_mut(ctx) {
        form.focus = field;
        event.apply_to(form.input_mut(field));
        form.error = None;
    }
    Update::full()
}

/// Whether the host editor is open, and therefore owns `Tab`.
pub(crate) fn host_form_is_open(state: &crate::state::State) -> bool {
    state.show_session_picker
        && state
            .session_picker
            .as_ref()
            .is_some_and(|picker| picker.host_form.is_some())
}

/// `Tab` / `Shift+Tab` between the editor's lines.
///
/// Claimed at the root rather than left to the framework's focus ring: traversal visits this
/// dialog's three inputs in its own order, which ran host → port → username — not the order they
/// are drawn in, and not the order anyone reads them.
pub(crate) fn host_form_cycle_focus(ctx: &mut Context<AppRoot>, forward: bool) -> Update {
    if let Some(form) = host_form_mut(ctx) {
        form.cycle_focus(forward);
    }
    crate::ops::focus::request_host_form_focus(ctx);
    Update::full()
}

fn close_host_form(ctx: &mut Context<AppRoot>) -> Update {
    if let Some(picker) = ctx.state.session_picker.as_mut() {
        picker.host_form = None;
    }
    crate::ops::focus::request_session_picker_focus(ctx);
    Update::full()
}

fn reject_host_form(ctx: &mut Context<AppRoot>, error: String) -> Update {
    if let Some(form) = host_form_mut(ctx) {
        form.error = Some(error);
    }
    crate::ops::focus::request_host_form_focus(ctx);
    Update::full()
}

/// Submit the host editor.
///
/// The login line may be left empty, which is a real answer rather than a missing one:
/// `~/.ssh/config` stays the advanced layer, and rozi stores only enough to make its own targets
/// convenient.
///
/// Whatever the form describes is saved **before** a connection is attempted, and stays saved
/// however that attempt ends. Submitting from the host's own tab, which it was opened from to be
/// used, connects it; correcting a row in a list leaves the user in that list.
fn submit_host_form(ctx: &mut Context<AppRoot>) -> Update {
    let Some((mode, target)) = host_form_mut(ctx).map(|form| (form.mode.clone(), form.target()))
    else {
        return Update::none();
    };
    let target = match target {
        Ok(target) => target,
        Err(error) => return reject_host_form(ctx, error),
    };

    let connect = match &mode {
        crate::state::HostFormMode::Add => true,
        crate::state::HostFormMode::Edit(previous) => ctx
            .state
            .session_picker
            .as_ref()
            .is_some_and(|picker| picker.tab.remote_target() == Some(previous)),
    };
    let stored = match &mode {
        crate::state::HostFormMode::Edit(previous) if previous != &target => {
            replace_host(ctx, previous, &target)
        }
        // A host listed for this run only is saved by submitting it unchanged too.
        crate::state::HostFormMode::Edit(_)
            if !ctx.state.remote.save_on_reach.contains(&target) =>
        {
            Ok(())
        }
        _ => crate::session::save_host(&target),
    };
    ctx.state
        .remote
        .save_on_reach
        .retain(|entry| entry != &target);
    // Held for this run whatever the disk did, so the row exists to retry, correct, or forget even
    // when it could not be written.
    if !ctx.state.remote.added_hosts.contains(&target) {
        ctx.state.remote.added_hosts.push(target.clone());
    }
    crate::ops::session::seed_host_registry(ctx);
    if let Some(picker) = ctx.state.session_picker.as_mut() {
        picker.host_form = None;
    }
    ctx.state.sidebar.invalidate_sessions();
    if let Err(error) = stored {
        // The host is listed and usable; what it will not do is survive a restart. Saying so beats
        // both silence and refusing to continue.
        notify_host_not_saved(ctx, &target, error);
    }
    if connect {
        return open_host(ctx, target);
    }
    show_hosts_tab(ctx, Some(target));
    Update::full()
}

/// Make `previous` into `target` everywhere it is remembered.
fn replace_host(
    ctx: &mut Context<AppRoot>,
    previous: &RemoteTarget,
    target: &RemoteTarget,
) -> std::result::Result<(), String> {
    move_reconnect_host(ctx, previous, target);
    if ctx.state.launcher_scope.as_ref() == Some(previous) {
        ctx.state.launcher_scope = None;
    }
    ctx.state
        .remote
        .added_hosts
        .retain(|entry| entry != previous);
    ctx.state
        .remote
        .save_on_reach
        .retain(|entry| entry != previous);
    if let Some(picker) = ctx.state.session_picker.as_mut() {
        if picker.opened_host.as_ref() == Some(previous) {
            picker.opened_host = None;
        }
        // Its tab goes with it. What it was opened from is where the new one is opened from.
        if picker.tab.remote_target() == Some(previous) {
            let visit = picker.visit.take();
            picker.switch_tab(
                visit
                    .as_ref()
                    .map_or(SessionPickerTab::Hosts, |visit| visit.from.clone()),
            );
            picker
                .input
                .set_text(visit.map(|visit| visit.query).unwrap_or_default());
        }
    }
    // An edited host that was only a recent becomes a saved one: correcting an entry is the user
    // deliberately configuring it, and the result should outlive the MRU it came from.
    // `replace_saved_host` adds it when the old identity was never in the roster.
    let stored = crate::session::replace_saved_host(previous, target);
    crate::session::forget_recent_remote(previous);
    crate::session::forget_host_sessions(previous);
    crate::session::forget_last_session(Some(previous));
    crate::session::remote::key_login::forget(previous);
    crate::session::remove_cached_host_sessions(&mut ctx.state.remote.session_cache, previous);
    stored
}

#[cfg(test)]
mod tests {
    use super::*;
    use tui_lipan::Rect;
    use tui_lipan::TestBackend;

    use crate::{AppRoot, Msg};

    fn with_backend(body: impl FnOnce(&mut TestBackend<AppRoot>) + Send + 'static) {
        crate::test_support::on_large_stack(move || {
            crate::test_support::isolate_user_dirs();
            // Taken before anything records a host probe, which has a lock of its own.
            let _persist = crate::test_support::lock_persisted_state();
            let _restore = crate::test_support::empty_persisted_state();
            let mut backend = TestBackend::new(AppRoot::default());
            backend.state_mut().config.animations.picker =
                crate::layout::anim::PickerAnimationStyle::Off;
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 96,
                h: 40,
            });
            body(&mut backend);
        });
    }

    /// The picker as opening a known host leaves it: on the host's tab, with the connection under
    /// way. Returns the epoch its answer has to carry.
    fn open_connecting_host(backend: &mut TestBackend<AppRoot>, target: &RemoteTarget) -> u64 {
        let state = backend.state_mut();
        state.command_link = None;
        *state.current_mut() = crate::state::Attachment::new();
        state.config.remote.hosts.insert(
            target.display_label(),
            crate::config::RemoteHostConfig::default(),
        );
        state.remote.hosts.seed(&state.config.remote, &[], &[], &[]);
        backend.update_level(Msg::Host(HostMsg::Browse)).unwrap();
        open(backend, target)
    }

    fn open(backend: &mut TestBackend<AppRoot>, target: &RemoteTarget) -> u64 {
        backend
            .update_level(Msg::Host(HostMsg::Open(target.clone())))
            .unwrap();
        epoch_of(backend, target).expect("opening the host connects it")
    }

    fn epoch_of(backend: &TestBackend<AppRoot>, target: &RemoteTarget) -> Option<u64> {
        let connection = backend.state().remote.connection(target)?;
        Some(connection.epoch)
    }

    fn answer(
        backend: &mut TestBackend<AppRoot>,
        epoch: u64,
        rows: std::result::Result<Vec<crate::session::discovery::DiscoveredSession>, String>,
    ) {
        backend
            .update_level(Msg::Host(HostMsg::Answered { epoch, rows }))
            .unwrap();
    }

    fn running(target: &RemoteTarget, name: &str) -> crate::session::discovery::DiscoveredSession {
        crate::session::discovery::DiscoveredSession {
            name: name.into(),
            origin: Default::default(),
            ephemeral: false,
            host: Some(target.display_label()),
            remote_target: Some(target.clone()),
            status: crate::session::discovery::DiscoveredSessionStatus::Running {
                terminal_engine: None,
                panes: 1,
                clients: 0,
                has_layout: true,
                effective_protocol: None,
                rozi_version: None,
            },
        }
    }

    fn picker(backend: &TestBackend<AppRoot>) -> &crate::state::SessionPickerState {
        assert!(backend.state().show_session_picker);
        backend.state().session_picker.as_ref().expect("Sessions")
    }

    fn probe(backend: &TestBackend<AppRoot>, target: &RemoteTarget) -> HostProbe {
        let host = backend.state().remote.hosts.get(target);
        host.expect("the host is listed").probe.clone()
    }

    #[test]
    fn only_explicit_host_activation_records_a_probe_request() {
        with_backend(|backend| {
            let _observer = crate::ops::session::discovery::remote_probe_observer_guard();
            let target = RemoteTarget::Alias("workbox".into());
            backend.state_mut().remote.added_hosts.push(target.clone());
            let _ = crate::ops::session::discovery::take_remote_probe_requests();
            backend.update_level(Msg::Host(HostMsg::Browse)).unwrap();
            backend
                .update_level(Msg::Host(HostMsg::Select(target.clone())))
                .unwrap();
            assert!(crate::ops::session::discovery::take_remote_probe_requests().is_empty());

            open(backend, &target);
            assert_eq!(
                crate::ops::session::discovery::take_remote_probe_requests(),
                vec![target]
            );
        });
    }

    #[test]
    fn main_session_discovery_records_no_remote_probe_request() {
        let _observer = crate::ops::session::discovery::remote_probe_observer_guard();
        let _ = crate::ops::session::discovery::take_remote_probe_requests();
        let _ = crate::ops::session::discover_picker_sessions(None);
        assert!(crate::ops::session::discovery::take_remote_probe_requests().is_empty());
    }

    #[test]
    fn cached_rows_keep_the_exact_target_identity() {
        let target = RemoteTarget::Url {
            user: Some("adam".into()),
            host: "workbox".into(),
            port: Some(2222),
        };
        let mut cache = crate::session::HostSessionCache::new();
        crate::session::set_cached_host_sessions(
            &mut cache,
            &target,
            vec![crate::session::CachedHostSession {
                name: "dev".into(),
                origin: crate::session::origin::SessionOrigin {
                    worktree: Some(crate::session::origin::WorktreeOrigin {
                        path: "C:\\code\\feature".into(),
                    }),
                    ..Default::default()
                },
                ephemeral: false,
                panes: 3,
            }],
        );
        let mut hosts = crate::state::HostRegistry::default();
        hosts.seed(
            &crate::config::RemoteConfig::default(),
            std::slice::from_ref(&target),
            &[],
            &[],
        );
        let mut rows = Vec::new();
        crate::ops::session::discovery::push_cached_known_remote_rows(
            &mut rows,
            &hosts,
            &cache,
            &[],
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].host.as_deref(), Some("adam@workbox:2222"));
        assert_eq!(rows[0].remote_target.as_ref(), Some(&target));
        assert_eq!(rows[0].origin, cache[&target.to_spec()][0].origin);
    }

    #[test]
    fn shared_host_tab_restores_owned_ephemeral_without_persisting_it() {
        with_backend(|backend| {
            let target = RemoteTarget::Alias("workbox".into());
            let state = backend.state_mut();
            state.current_mut().session_name = Some("eph-owned".into());
            state.current_mut().session_attached = true;
            state.current_mut().remote_target = Some(target.clone());
            state.current_mut().remote_host = Some("workbox".into());
            crate::session::set_cached_host_sessions(
                &mut state.remote.session_cache,
                &target,
                vec![
                    crate::session::CachedHostSession {
                        name: "dev".into(),
                        origin: Default::default(),
                        ephemeral: false,
                        panes: 2,
                    },
                    crate::session::CachedHostSession {
                        name: "eph-stale".into(),
                        origin: Default::default(),
                        ephemeral: true,
                        panes: 1,
                    },
                ],
            );
            backend
                .dispatch(Msg::RunAction(crate::input::Action::OpenSessionPicker))
                .unwrap();
            let rows = &backend.state().session_picker.as_ref().unwrap().entries;
            assert!(
                rows.iter()
                    .any(|row| row.name == "dev" && row.remote_target.as_ref() == Some(&target))
            );
            assert!(rows.iter().all(|row| row.name != "eph-stale"));
            assert!(
                rows.iter()
                    .any(|row| row.name == "eph-owned" && row.ephemeral)
            );
            assert_eq!(
                crate::ops::session::discovery::cached_sessions_for_target(rows, &target),
                vec![crate::session::CachedHostSession {
                    name: "dev".into(),
                    origin: Default::default(),
                    ephemeral: false,
                    panes: 2
                }]
            );
        });
    }

    /// On All, a remote session's label is `name@host`, which easily outgrows the row. The
    /// description still says what its agents are doing, and the name keeps enough to recognise.
    #[test]
    fn a_long_remote_session_name_leaves_its_agent_state_visible() {
        with_backend(|backend| {
            backend.state_mut().config.animations.picker =
                crate::layout::anim::PickerAnimationStyle::Off;
            let target = RemoteTarget::Alias("build-host-with-a-long-alias".into());
            let name = "reviewing-the-agent-picker-cursor";
            let state = backend.state_mut();
            state
                .remote
                .live_sessions
                .push(crate::session::discovery::DiscoveredSession {
                    name: name.into(),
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
                    remote_target: Some(target.clone()),
                });
            state.remote.agents.insert(
                target.clone(),
                vec![crate::session::protocol::AgentSummary {
                    reference: crate::session::protocol::AgentRef::for_test(1, 0, None),
                    session: name.into(),
                    agent: "claude".into(),
                    label: "Claude Code".into(),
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
            );
            backend
                .dispatch(Msg::RunAction(crate::input::Action::OpenSessionPicker))
                .unwrap();
            backend.state_mut().session_picker.as_mut().unwrap().tab =
                crate::state::SessionPickerTab::All;
            backend.dispatch(Msg::RefreshPaintLayers).unwrap();
            backend.render();
            let frame = backend.capture_frame().to_fixed_grid_lines().join("\n");
            let row = frame
                .lines()
                .find(|line| line.contains("reviewing-the"))
                .unwrap_or_else(|| panic!("the session is listed:\n{frame}"));
            assert!(row.contains("Claude Code blocked"), "{row}");
            assert!(row.contains("…"), "the name gives way first: {row}");
        });
    }

    #[test]
    fn only_offline_hosts_rozi_owns_are_forgettable() {
        let saved = RemoteTarget::Alias("saved".into());
        let recent = RemoteTarget::Alias("recent".into());
        let configured = RemoteTarget::Alias("configured".into());
        let mut config = crate::config::Config::default();
        config.remote.hosts.insert(
            "configured".into(),
            crate::config::RemoteHostConfig::default(),
        );
        let mut state = crate::state::State::new(config, tui_lipan::Theme::default());
        state.remote.hosts.seed(
            &state.config.remote,
            std::slice::from_ref(&saved),
            std::slice::from_ref(&recent),
            &[],
        );
        assert!(host_can_forget(&state, &saved));
        assert!(host_can_forget(&state, &recent));
        assert!(!host_can_forget(&state, &configured));
        assert!(host_can_edit(&state, &saved));
        assert!(!host_can_edit(&state, &configured));

        state.current_mut().remote_target = Some(recent.clone());
        state.current_mut().connection = crate::state::ConnectionState::Connected;
        assert!(!host_can_forget(&state, &recent));
        state.current_mut().connection = crate::state::ConnectionState::Disconnected;
        assert!(host_can_forget(&state, &recent));

        state.remote.hosts.get_mut(&recent).unwrap().probe = crate::state::HostProbe::InFlight;
        assert!(!host_can_forget(&state, &recent));
    }

    /// A refresh from the list of hosts updates the row without navigating away.
    #[test]
    fn a_successful_reconnect_stays_on_the_hosts_tab() {
        with_backend(|backend| {
            let target = RemoteTarget::Alias("workbox".into());
            let epoch = open_connecting_host(backend, &target);
            answer(backend, epoch, Ok(Vec::new()));
            backend.update_level(Msg::Host(HostMsg::Browse)).unwrap();
            assert_eq!(picker(backend).host.as_ref(), Some(&target));

            backend.update_level(Msg::Host(HostMsg::Reconnect)).unwrap();
            assert_eq!(probe(backend, &target), HostProbe::InFlight);
            let epoch = epoch_of(backend, &target).unwrap();
            answer(backend, epoch, Ok(Vec::new()));
            assert_eq!(probe(backend, &target), HostProbe::Reached);
            assert_eq!(picker(backend).tab, SessionPickerTab::Hosts);
            assert_eq!(picker(backend).host.as_ref(), Some(&target));
        });
    }

    /// Esc on a host that is still connecting gives up on it and puts back the search it was found
    /// with. The answer that arrives anyway belongs to nothing.
    #[test]
    fn closing_a_connecting_host_returns_to_the_search_and_ignores_the_answer() {
        with_backend(|backend| {
            let target = RemoteTarget::Alias("workbox".into());
            backend.state_mut().command_link = None;
            *backend.state_mut().current_mut() = crate::state::Attachment::new();
            backend.state_mut().remote.added_hosts.push(target.clone());
            backend
                .update_level(Msg::RunAction(crate::input::Action::OpenSessionPicker))
                .unwrap();
            let from = picker(backend).tab.clone();
            assert!(backend.state().is_launcher());
            backend
                .update_level(Msg::SessionPickerQueryChanged("work".into()))
                .unwrap();
            assert_eq!(picker(backend).host.as_ref(), Some(&target));
            let epoch = open(backend, &target);
            assert_eq!(picker(backend).tab.remote_target(), Some(&target));
            assert_eq!(picker(backend).input.text(), "");

            backend.update_level(Msg::CloseSessionPicker).unwrap();
            assert_eq!(picker(backend).tab, from);
            assert_eq!(picker(backend).input.text(), "work");
            assert_eq!(picker(backend).host.as_ref(), Some(&target));
            assert_eq!(probe(backend, &target), HostProbe::Idle);
            assert_eq!(
                backend.state().active_launcher_scope(),
                None,
                "a shell started now belongs where it did before"
            );

            answer(backend, epoch, Ok(vec![running(&target, "dev")]));
            assert_eq!(probe(backend, &target), HostProbe::Idle);
            assert!(backend.state().remote.live_sessions.is_empty());
            backend.update_level(Msg::CloseSessionPicker).unwrap();
            assert!(!backend.state().show_session_picker);
        });
    }

    /// Hosts connect independently, and Enter again on one under way starts no second ssh.
    #[test]
    fn two_hosts_connect_at_once_and_each_only_once() {
        with_backend(|backend| {
            let slow = RemoteTarget::Alias("slow".into());
            let fast = RemoteTarget::Alias("fast".into());
            backend.state_mut().remote.added_hosts.push(fast.clone());
            let slow_epoch = open_connecting_host(backend, &slow);
            assert_eq!(open(backend, &slow), slow_epoch);
            let fast_epoch = open(backend, &fast);
            assert_ne!(slow_epoch, fast_epoch);

            answer(backend, fast_epoch, Ok(vec![running(&fast, "api")]));
            assert_eq!(probe(backend, &fast), HostProbe::Reached);
            assert_eq!(probe(backend, &slow), HostProbe::InFlight);
            assert_eq!(picker(backend).tab.remote_target(), Some(&fast));
            answer(backend, slow_epoch, Ok(vec![running(&slow, "dev")]));
            assert_eq!(probe(backend, &slow), HostProbe::Reached);
            assert_eq!(
                picker(backend).tab.remote_target(),
                Some(&fast),
                "a host that answers late does not take over the picker"
            );
            let (_, entry) = picker(backend).selected_entry().expect("a session");
            assert_eq!(entry.name, "api");
        });
    }

    /// The remembered row of a host being contacted is not an attach yet: a second Enter meant for
    /// opening the host would otherwise land in a session nobody chose.
    #[test]
    fn enter_on_a_remembered_session_waits_for_its_host() {
        with_backend(|backend| {
            let target = RemoteTarget::Alias("workbox".into());
            crate::session::set_cached_host_sessions(
                &mut backend.state_mut().remote.session_cache,
                &target,
                vec![crate::session::CachedHostSession {
                    name: "dev".into(),
                    origin: Default::default(),
                    ephemeral: false,
                    panes: 1,
                }],
            );
            let epoch = open_connecting_host(backend, &target);
            let (index, entry) = picker(backend).selected_entry().expect("remembered row");
            assert_eq!(entry.name, "dev");
            backend
                .update_level(Msg::SessionPickerActivate(index))
                .unwrap();
            let pending = |backend: &TestBackend<AppRoot>| {
                let attach = backend.state().current().pending_session_attach.as_ref();
                attach.map(|attach| attach.request.name.clone())
            };
            assert_eq!(pending(backend), None);

            answer(backend, epoch, Ok(vec![running(&target, "dev")]));
            assert_eq!(pending(backend), None, "nor is the key kept for later");
            let (index, _) = picker(backend).selected_entry().expect("live row");
            backend
                .update_level(Msg::SessionPickerActivate(index))
                .unwrap();
            assert_eq!(pending(backend).as_deref(), Some("dev"));
        });
    }

    #[test]
    fn host_form_skips_a_login_supplied_by_the_host_in_both_directions() {
        with_backend(|backend| {
            backend.dispatch(Msg::Host(HostMsg::Browse)).unwrap();
            backend.dispatch(Msg::Host(HostMsg::Add)).unwrap();
            backend.render();
            backend.send_text("demo@workbox").unwrap();
            backend.render();
            backend
                .send_key(KeyEvent::new(KeyCode::Tab, KeyMods::NONE))
                .unwrap();
            backend.send_text("2222").unwrap();
            backend.render();
            let form = picker(backend).host_form.as_ref().unwrap();
            assert_eq!(form.shown_user(), "demo");
            assert!(form.user.text().is_empty());
            assert_eq!(form.port.text(), "2222");
            backend
                .send_key(KeyEvent::new(KeyCode::BackTab, KeyMods::SHIFT))
                .unwrap();
            backend.render();
            assert_eq!(
                backend.focused_key().map(|key| key.as_ref()),
                Some("rozi-host-form-input")
            );
        });
    }

    #[test]
    fn an_answer_leaves_an_open_host_form_alone() {
        for edit in [false, true] {
            with_backend(move |backend| {
                let target = RemoteTarget::Alias("workbox".into());
                let other = RemoteTarget::Alias("other".into());
                backend.state_mut().remote.added_hosts.push(other.clone());
                let epoch = open_connecting_host(backend, &target);
                backend.update_level(Msg::Host(HostMsg::Browse)).unwrap();
                backend
                    .update_level(Msg::Host(HostMsg::Select(other.clone())))
                    .unwrap();
                backend
                    .update_level(Msg::Host(if edit { HostMsg::Edit } else { HostMsg::Add }))
                    .unwrap();
                let form = backend.state_mut().session_picker.as_mut().unwrap();
                let form = form.host_form.as_mut().expect("host form opened");
                form.host.set_text("unsaved-host");
                form.user.set_text("alice");

                answer(backend, epoch, Ok(vec![running(&target, "dev")]));
                assert_eq!(probe(backend, &target), HostProbe::Reached);
                let form = picker(backend).host_form.as_ref();
                let form = form.expect("the unsaved form survives");
                assert_eq!(
                    form.mode,
                    if edit {
                        crate::state::HostFormMode::Edit(other)
                    } else {
                        crate::state::HostFormMode::Add
                    }
                );
                assert_eq!(form.host.text(), "unsaved-host");
                assert_eq!(form.user.text(), "alice");
            });
        }
    }

    /// One Enter connects a host and shows its sessions as they are, not as they were remembered.
    #[test]
    fn opening_a_disconnected_host_connects_and_lists_its_sessions() {
        with_backend(|backend| {
            backend.state_mut().config.animations.enabled = false;
            let target = RemoteTarget::Alias("workbox".into());
            let epoch = open_connecting_host(backend, &target);
            backend
                .update_level(Msg::Host(HostMsg::Advanced {
                    epoch,
                    stage: ConnectStage::FindingRozi,
                }))
                .unwrap();
            backend.render();
            let frame = backend.capture_frame().plain_text();
            assert!(frame.contains("Looking for rozi…"), "{frame}");

            crate::session::record_last_session(Some(&target), "dev");
            let fresh = running(&target, "dev");
            answer(
                backend,
                epoch,
                Ok(vec![running(&target, "api"), fresh.clone()]),
            );
            let (_, selected) = picker(backend).selected_entry().expect("a session");
            assert_eq!(selected, &fresh, "the session last used there leads");
            assert!(
                backend.state().current().pending_session_attach.is_none(),
                "opening a host attaches to nothing"
            );
            backend.render();
            let frame = backend.capture_frame().plain_text();
            assert!(
                frame
                    .lines()
                    .any(|line| ["Local", "workbox", "All", "Hosts"]
                        .iter()
                        .all(|tab| line.contains(tab))),
                "{frame}"
            );

            backend.update_level(Msg::SessionPickerTab(0)).unwrap();
            let tabs = crate::ops::session::session_picker_tabs(backend.state());
            let own = tabs
                .iter()
                .position(|tab| tab.remote_target() == Some(&target));
            backend
                .update_level(Msg::SessionPickerTab(own.expect("the host keeps its tab")))
                .unwrap();
            backend
                .update_level(Msg::SessionPickerCreateFromQuery)
                .unwrap();
            let rename = backend.state().rename_session.as_ref().unwrap();
            assert_eq!(rename.host_target.as_ref(), Some(&target));
            backend.update_level(Msg::CloseRenameSession).unwrap();
            assert_eq!(picker(backend).tab.remote_target(), Some(&target));
        });
    }

    #[test]
    fn an_empty_connected_host_keeps_its_tab_after_switching_to_local() {
        with_backend(|backend| {
            let target = RemoteTarget::Alias("workbox".into());
            let epoch = open_connecting_host(backend, &target);
            answer(backend, epoch, Ok(Vec::new()));
            assert_eq!(backend.state().active_launcher_scope(), Some(&target));
            backend.update_level(Msg::SessionPickerTab(0)).unwrap();
            assert!(backend.state().active_launcher_scope().is_none());
            backend.update_level(Msg::SessionPickerTab(1)).unwrap();
            assert_eq!(backend.state().active_launcher_scope(), Some(&target));
            backend.update_level(Msg::CloseSessionPicker).unwrap();
            assert!(!backend.state().show_session_picker);
            assert_eq!(backend.state().active_launcher_scope(), Some(&target));
        });
    }

    /// `startup = "last"` under `--remote` resumes a session, it never revives one. The host's own
    /// discovery is the authority — the launch never blocks on an SSH probe before the first frame —
    /// so a session still listed is attached, and one killed while rozi was away stays dead with the
    /// user on the host tab of Sessions. Giving up on the host gives up on the session too.
    #[test]
    fn a_remembered_session_is_resumed_only_when_the_host_still_lists_it() {
        for (listed, cancelled, resumed) in [
            ("api", false, None),
            ("backend", false, Some("backend")),
            ("backend", true, None),
        ] {
            with_backend(move |backend| {
                let target = RemoteTarget::Alias("workbox".into());
                backend.state_mut().remote.added_hosts.push(target.clone());
                backend.state_mut().command_link = None;
                *backend.state_mut().current_mut() = crate::state::Attachment::new();
                let mut start = |target: RemoteTarget| {
                    let mut picker = crate::state::SessionPickerState::new(Vec::new());
                    picker.tab = SessionPickerTab::Host(Some(target.clone()));
                    backend.state_mut().session_picker = Some(picker);
                    backend.state_mut().show_session_picker = true;
                    let config = backend.state().config.remote.clone();
                    backend.state_mut().remote.hosts.seed(
                        &config,
                        std::slice::from_ref(&target),
                        &[],
                        &[],
                    );
                    let resume = Some("backend".into());
                    let remote = &mut backend.state_mut().remote;
                    remote.begin_connection(&target, resume).unwrap();
                };
                start(target.clone());
                let mut epoch = epoch_of(backend, &target).unwrap();
                if cancelled {
                    backend.update_level(Msg::CloseSessionPicker).unwrap();
                    epoch = open(backend, &target);
                }
                answer(backend, epoch, Ok(vec![running(&target, listed)]));

                let state = backend.state();
                let pending = state.current().pending_session_attach.as_ref();
                assert_eq!(
                    pending.map(|pending| pending.request.name.as_str()),
                    resumed
                );
                if resumed.is_none() {
                    assert_eq!(picker(backend).tab.remote_target(), Some(&target));
                }
            });
        }
    }

    /// A failure has to leave something behind to act on. The host stays, holding the reason, so
    /// `Enter` can retry it and `Ctrl+E` can correct it, while `Ctrl+R` is only for a host that is
    /// connected and must not become a second name for connecting.
    #[test]
    fn a_failed_connection_keeps_the_host_with_its_reason() {
        with_backend(|backend| {
            let target = RemoteTarget::Alias("workbox".into());
            let epoch = open_connecting_host(backend, &target);
            answer(
                backend,
                epoch,
                Err("Permission denied (publickey,password)".into()),
            );
            let failure = probe(backend, &target);
            assert_eq!(
                crate::session::discovery::probe_failure_reason(
                    failure.error().expect("the host carries the failure")
                ),
                "SSH login rejected"
            );
            backend.render();
            let frame = backend.capture_frame().plain_text();
            assert!(frame.contains("SSH login rejected"), "{frame}");

            backend.update_level(Msg::Host(HostMsg::Reconnect)).unwrap();
            assert_eq!(probe(backend, &target), failure);
            open(backend, &target);
            assert_eq!(probe(backend, &target), HostProbe::InFlight);
        });
    }

    /// Why an install failed is told once: on its card, or in one toast when that was put away. An
    /// attempt that was called off tells nothing.
    #[test]
    fn a_failed_install_is_told_once_and_in_full() {
        const REASON: &str = "remote install failed: No space left on device";
        for (put_away, called_off) in [(false, false), (true, false), (false, true)] {
            with_backend(move |backend| {
                let target = RemoteTarget::Alias("workbox".into());
                let epoch = open_connecting_host(backend, &target);
                backend
                    .update_level(Msg::RemoteAskpassPrompt {
                        id: 1,
                        session: "install".into(),
                        attach_epoch: None,
                        connect_epoch: Some(epoch),
                        kind: crate::session::remote::AskpassKind::Install {
                            probe_epoch: Some(epoch),
                            plan: crate::session::remote::InstallPlan { downloads: false },
                        },
                        prompt: "Host: workbox".into(),
                    })
                    .unwrap();
                backend
                    .update_level(Msg::AnswerRemoteAskpass(true))
                    .unwrap();
                assert!(backend.state().task_card.is_some());
                // Without the picker a failed connection is told in a toast, unless it was already.
                backend.state_mut().show_session_picker = false;
                if put_away {
                    backend.update_level(Msg::Host(HostMsg::TaskClose)).unwrap();
                }
                if called_off {
                    backend.state_mut().remote.cancel_connection(&target);
                }
                backend
                    .dispatch(Msg::Host(HostMsg::Installed {
                        session: "install".into(),
                        target: target.clone(),
                        connect_epoch: Some(epoch),
                        result: Err(REASON.into()),
                    }))
                    .unwrap();
                answer(backend, epoch, Err(REASON.into()));
                backend.render();
                // A toast slides in.
                backend.advance(std::time::Duration::from_millis(200));
                let frame = backend.capture_frame().plain_text();
                let told = frame.matches("No space left on device").count();
                assert_eq!(told, usize::from(!called_off), "{frame}");
                assert_eq!(
                    backend.state().task_card.is_some(),
                    !put_away && !called_off
                );
                assert!(!frame.contains("Could not connect"), "{frame}");
            });
        }
    }

    #[test]
    fn failed_manual_reconnect_invalidates_snapshots_but_keeps_live_project_work() {
        for parked in [None, Some(false), Some(true)] {
            let with_live_work = parked.is_some();
            with_backend(move |backend| {
                use crate::session::protocol::{
                    AgentRecord, AgentRef, AgentState, AgentSummary, ProjectSummary,
                };
                use crate::state::{ConnectionState, FirstSighting, HostProbe, Pane};

                let target = RemoteTarget::Alias("workbox".into());
                let first = open_connecting_host(backend, &target);
                let stale = AgentSummary {
                    session: "backend".into(),
                    reference: AgentRef::for_test(8, 1, None),
                    agent: "codex".into(),
                    label: "Codex".into(),
                    state: AgentState::Idle,
                    reason: None,
                    blocker: None,
                    task: None,
                    screen_title: None,
                    completions: 1,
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
                {
                    let state = backend.state_mut();
                    state.command_link = None;
                    state.sidebar.hide_all();
                    state.current_mut().workspaces[0].panes.clear();
                    state.current_mut().session_name = None;
                    state.remote.finish_connection(first);
                    state.remote.hosts.get_mut(&target).unwrap().probe = HostProbe::Reached;
                    state.show_session_picker = true;
                    state
                        .remote
                        .monitors
                        .push(crate::session::remote::monitor::Monitor::dormant(
                            target.clone(),
                            7,
                        ));
                    state.remote.projects.insert(
                        target.clone(),
                        vec![ProjectSummary {
                            session: "backend".into(),
                            root: "/srv/api".into(),
                            repository: None,
                            branch: Some("main".into()),
                            panes: vec![8],
                            rows: Vec::new(),
                        }],
                    );
                    state
                        .remote
                        .agents
                        .insert(target.clone(), vec![stale.clone()]);
                    state
                        .agent_attention
                        .observe(&stale.reference, 0, FirstSighting::Baseline);
                    if with_live_work {
                        let mut pane = Pane::new(41, 100, Default::default());
                        pane.terminal.detected_agent =
                            Some(crate::session::protocol::DetectedAgent {
                                blocker: None,
                                agent: crate::session::protocol::AgentIdentity::new(
                                    "codex", "Codex",
                                )
                                .into(),
                                state: crate::session::protocol::DetectedAgentState::Idle,
                            });
                        pane.terminal.cwd = Some("/srv/live".into());
                        pane.terminal.project_root = Some("/srv/live".into());
                        pane.terminal.git_branch = Some("main".into());
                        let reference = AgentRef::for_test(41, 1, None);
                        pane.agents.push(AgentRecord {
                            reference: reference.clone(),
                            completions: 1,
                            answered: 0,
                            held: 0,
                            awaiting: 0,
                            helper: false,
                            follow_ups: None,
                            seen: None,
                            request_task: None,
                            task_updated_at_unix_ms: None,
                            handle: None,
                        });
                        state
                            .agent_attention
                            .observe(&reference, 0, FirstSighting::Baseline);
                        let current = state.current_mut();
                        current.session_name = Some("attached".into());
                        current.remote_target = Some(target.clone());
                        current.connection = ConnectionState::Connected;
                        current.workspaces[0].panes.push(pane);
                        if parked == Some(true) {
                            state.park_current(42, crate::state::Attachment::new());
                        }
                    }
                }
                assert!(
                    backend
                        .state()
                        .agent_attention
                        .summary_finished_unseen(&stale)
                );
                backend.update_level(Msg::Host(HostMsg::Browse)).unwrap();
                backend
                    .update_level(Msg::Host(HostMsg::Select(target.clone())))
                    .unwrap();
                backend.update_level(Msg::Host(HostMsg::Reconnect)).unwrap();
                assert!(backend.state().remote.monitors.is_empty());
                let epoch = epoch_of(backend, &target).unwrap();
                assert_ne!(epoch, first);
                // An obsolete result must not invalidate a newer connection attempt's snapshot.
                answer(backend, first, Err("old probe failed".into()));
                assert!(backend.state().remote.projects.contains_key(&target));
                assert!(backend.state().remote.agents.contains_key(&target));

                answer(backend, epoch, Err("Connection refused".into()));

                let state = backend.state();
                assert!(!state.remote.projects.contains_key(&target));
                assert!(!state.remote.agents.contains_key(&target));
                assert!(!state.agent_attention.summary_finished_unseen(&stale));
                assert_eq!(state.agent_attention.tracked(), usize::from(with_live_work));
                assert!(matches!(
                    state.remote.hosts.get(&target).unwrap().probe,
                    HostProbe::Failed(_)
                ));
                let sections = state.project_sections();
                assert_eq!(sections.len(), 1);
                assert_eq!(sections[0].rows[0].content.label, "WORKBOX");
                let labels: Vec<_> = sections[0]
                    .rows
                    .iter()
                    .map(|row| row.content.label.as_str())
                    .collect();
                let expected = if with_live_work {
                    vec!["WORKBOX", "live", "main", "attached"]
                } else {
                    vec!["WORKBOX"]
                };
                assert_eq!(labels, expected);
                let status = if with_live_work {
                    "Connected"
                } else {
                    "Offline"
                };
                assert_eq!(
                    sections[0].rows[0].content.description.as_deref(),
                    Some(status)
                );
                let agents = crate::view::agents::global_agent_rows(state);
                assert_eq!(agents.len(), usize::from(with_live_work));
                if let Some(agent) = agents.first() {
                    assert_eq!(agent.session, "attached");
                    assert_eq!(agent.project.as_deref(), Some("live"));
                    assert!(agent.finished_unseen);
                    assert_eq!(agent.is_here(), parked == Some(false));
                }
            });
        }
    }

    /// A live attachment keeps a host connected even when its metadata monitor fails and marks the
    /// probe failed. The row still reads `connected`, so the keys follow the row: `Ctrl+R` reconnects
    /// it and `Enter` is offered as `open`, not `connect`.
    #[test]
    fn a_failed_monitor_under_a_live_attachment_still_reconnects() {
        with_backend(|backend| {
            backend.state_mut().config.animations.picker =
                crate::layout::anim::PickerAnimationStyle::Off;
            let target = RemoteTarget::Alias("workbox".into());
            let epoch = open_connecting_host(backend, &target);
            answer(backend, epoch, Err("Connection reset".into()));
            {
                let current = backend.state_mut().current_mut();
                current.remote_target = Some(target.clone());
                current.session_name = Some("backend".into());
                current.connection = crate::state::ConnectionState::Connected;
            }
            assert!(probe(backend, &target).error().is_some());
            assert!(
                host_is_connected(backend.state(), &target),
                "the row reads connected"
            );
            backend.update_level(Msg::Host(HostMsg::Browse)).unwrap();
            backend.render();
            let footer = backend.capture_frame().plain_text();
            assert!(
                footer.contains("open Enter") && footer.contains("reconnect Ctrl+R"),
                "the footer offers what the row's state allows:\n{footer}"
            );
            backend.update_level(Msg::Host(HostMsg::Reconnect)).unwrap();
            assert_eq!(probe(backend, &target), HostProbe::InFlight);
        });
    }

    /// The add flow, end to end.
    ///
    /// The entry is written *before* the connection is attempted, so a first attempt that fails
    /// leaves a row to retry rather than nothing at all. A login left empty is a real answer, and
    /// one spelled into the host line is taken from there.
    #[test]
    fn adding_a_host_saves_it_before_connecting() {
        with_backend(|backend| {
            backend.state_mut().command_link = None;
            // A bare alias with the login left empty: OpenSSH keeps deciding.
            let alias = RemoteTarget::Alias("workbox".into());
            // A host line that names a login carries it into the target on its own.
            let endpoint = crate::session::remote::parse_remote_target("dev@10.0.0.5")
                .expect("a login and a host is a valid target");
            for (typed, target) in [("workbox", &alias), ("dev@10.0.0.5", &endpoint)] {
                backend.update_level(Msg::Host(HostMsg::Browse)).unwrap();
                backend.update_level(Msg::Host(HostMsg::Add)).unwrap();
                if typed == "workbox" {
                    backend.render();
                    backend.send_paste(typed).expect("type the host");
                } else {
                    // Input would also run the ssh the first host queued.
                    let picker = backend.state_mut().session_picker.as_mut().unwrap();
                    picker.host_form.as_mut().unwrap().host.set_text(typed);
                }
                backend
                    .update_level(Msg::Host(HostMsg::SubmitForm))
                    .unwrap();
                assert!(crate::session::read_saved_hosts().contains(target));
                assert_eq!(
                    backend.state().remote.hosts.get(target).unwrap().origin,
                    crate::state::HostOrigin::Saved
                );
                assert!(epoch_of(backend, target).is_some());
                assert!(picker(backend).host_form.is_none());
                assert_eq!(picker(backend).tab.remote_target(), Some(target));
            }

            // Editing a host rozi only *remembered* is the user configuring it on purpose, so the
            // corrected entry joins the roster rather than staying an MRU byproduct.
            let remembered = RemoteTarget::Alias("scratch".into());
            let corrected = crate::session::remote::parse_remote_target("dev@scratch")
                .expect("a login and a host is a valid target");
            crate::session::replace_saved_host(&remembered, &corrected)
                .expect("promote a remembered host into the roster");
            assert!(crate::session::read_saved_hosts().contains(&corrected));
        });
    }

    /// A host typed into the search is listed for this run and saved by being reached, or by the
    /// user confirming it in the editor. A typo is retried and corrected, and never outlives rozi.
    #[test]
    fn a_typed_host_is_saved_once_it_is_reached_or_confirmed() {
        with_backend(|backend| {
            backend.state_mut().command_link = None;
            *backend.state_mut().current_mut() = crate::state::Attachment::new();
            let saved = |target: &RemoteTarget| crate::session::read_saved_hosts().contains(target);
            let type_and_open = |backend: &mut TestBackend<AppRoot>, typed: &str| {
                backend
                    .update_level(Msg::RunAction(crate::input::Action::OpenSessionPicker))
                    .unwrap();
                backend
                    .update_level(Msg::SessionPickerQueryChanged(typed.into()))
                    .unwrap();
                let target = picker(backend)
                    .host
                    .clone()
                    .expect("the address is offered");
                let epoch = open(backend, &target);
                (target, epoch)
            };

            let (reached, epoch) = type_and_open(backend, "ssh -p 2222 dev@reached.invalid");
            assert_eq!(reached.to_spec(), "ssh://dev@reached.invalid:2222");
            assert!(!saved(&reached));
            answer(backend, epoch, Ok(Vec::new()));
            assert!(saved(&reached));

            let (typo, epoch) = type_and_open(backend, "dev@typo.invalid");
            answer(backend, epoch, Err("Could not resolve hostname".into()));
            assert!(!saved(&typo));
            assert!(host_can_forget(backend.state(), &typo));
            backend.update_level(Msg::Host(HostMsg::Browse)).unwrap();
            assert_eq!(picker(backend).host.as_ref(), Some(&typo));

            // Confirming it unchanged saves it.
            backend.update_level(Msg::Host(HostMsg::Edit)).unwrap();
            backend
                .update_level(Msg::Host(HostMsg::SubmitForm))
                .unwrap();
            assert!(saved(&typo));
            assert_eq!(epoch_of(backend, &typo), None, "a row's edit only saves");
        });
    }

    /// Correcting a host from its own tab is part of getting into it, so the corrected one is
    /// opened, and Esc still leads back to where the first attempt started.
    #[test]
    fn correcting_a_host_on_its_own_tab_connects_the_corrected_one() {
        with_backend(|backend| {
            backend.state_mut().command_link = None;
            *backend.state_mut().current_mut() = crate::state::Attachment::new();
            backend
                .update_level(Msg::RunAction(crate::input::Action::OpenSessionPicker))
                .unwrap();
            let from = picker(backend).tab.clone();
            backend
                .update_level(Msg::SessionPickerQueryChanged("wrokbox".into()))
                .unwrap();
            let wrong = RemoteTarget::Alias("wrokbox".into());
            let epoch = open(backend, &wrong);
            answer(backend, epoch, Err("Could not resolve hostname".into()));

            backend.update_level(Msg::Host(HostMsg::Edit)).unwrap();
            let form = backend.state_mut().session_picker.as_mut().unwrap();
            let form = form.host_form.as_mut().expect("the editor");
            form.host.set_text("workbox");
            backend
                .update_level(Msg::Host(HostMsg::SubmitForm))
                .unwrap();
            let right = RemoteTarget::Alias("workbox".into());
            assert_eq!(picker(backend).tab.remote_target(), Some(&right));
            assert!(epoch_of(backend, &right).is_some());
            assert!(backend.state().remote.hosts.get(&wrong).is_none());

            backend.update_level(Msg::CloseSessionPicker).unwrap();
            assert_eq!(picker(backend).tab, from);
        });
    }

    #[test]
    fn forgetting_a_host_asks_twice_and_leaves_its_tab() {
        with_backend(|backend| {
            backend.state_mut().command_link = None;
            *backend.state_mut().current_mut() = crate::state::Attachment::new();
            let target = RemoteTarget::Alias("workbox".into());
            crate::session::save_host(&target).unwrap();
            backend.update_level(Msg::Host(HostMsg::Browse)).unwrap();
            let epoch = open(backend, &target);
            answer(backend, epoch, Err("Connection refused".into()));

            backend.update_level(Msg::Host(HostMsg::Forget)).unwrap();
            assert!(crate::session::read_saved_hosts().contains(&target));
            backend.update_level(Msg::Host(HostMsg::Forget)).unwrap();
            assert!(!crate::session::read_saved_hosts().contains(&target));
            assert!(backend.state().remote.hosts.get(&target).is_none());
            assert_eq!(picker(backend).tab, SessionPickerTab::Hosts);
            assert_eq!(picker(backend).host, None);
        });
    }

    /// The bug this guards: the roster is normally read back from disk, so a write that does not
    /// land — a state directory that is not private to its owner is the usual reason — took the row
    /// with it, and a host that then failed to connect left the user with nothing but a toast.
    #[test]
    fn a_host_added_this_run_is_listed_even_if_it_reached_no_disk() {
        with_backend(|backend| {
            let target = RemoteTarget::Alias("unwritable".into());
            backend.state_mut().remote.added_hosts.push(target.clone());
            backend.update_level(Msg::Host(HostMsg::Browse)).unwrap();

            let state = backend.state();
            assert_eq!(
                state.remote.hosts.get(&target).map(|entry| entry.origin),
                Some(crate::state::HostOrigin::Saved),
                "a host held for this run is listed like any other saved host"
            );
            assert!(
                host_can_forget(state, &target) && host_can_edit(state, &target),
                "and it can be retried, corrected, or forgotten like one"
            );
        });
    }

    #[test]
    fn a_last_seen_host_session_is_forgotten_locally() {
        with_backend(|backend| {
            let target = RemoteTarget::Alias("winvm".into());
            let session = crate::session::discovery::DiscoveredSession {
                name: "test".into(),
                origin: Default::default(),
                ephemeral: false,
                host: Some("winvm".into()),
                remote_target: Some(target.clone()),
                status: crate::session::discovery::DiscoveredSessionStatus::LastSeen { panes: 1 },
            };
            {
                let state = backend.state_mut();
                crate::session::set_cached_host_sessions(
                    &mut state.remote.session_cache,
                    &target,
                    vec![crate::session::CachedHostSession {
                        name: "test".into(),
                        origin: Default::default(),
                        ephemeral: false,
                        panes: 1,
                    }],
                );
                state.session_picker = Some(
                    crate::state::SessionPickerState::new(vec![session])
                        .on_tab(Some(target.clone())),
                );
                state.show_session_picker = true;
            }

            backend
                .dispatch(Msg::SessionPickerKillSelected)
                .expect("arm forget");
            backend
                .dispatch(Msg::SessionPickerKillSelected)
                .expect("confirm forget");

            let cache =
                crate::session::host_sessions_for(&backend.state().remote.session_cache, &target)
                    .unwrap_or_default();
            assert!(cache.is_empty(), "cache dropped the observation: {cache:?}");
            assert!(
                backend
                    .state()
                    .session_picker
                    .as_ref()
                    .is_none_or(|picker| picker
                        .entries
                        .iter()
                        .all(|row| row.remote_target.as_ref() != Some(&target))),
                "the forgotten row is no longer offered"
            );
        });
    }
}
