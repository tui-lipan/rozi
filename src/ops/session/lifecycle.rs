use tui_lipan::prelude::*;

use crate::AppRoot;
use crate::ops::focus::{
    request_current_pane_focus, request_rename_session_focus, request_session_picker_focus,
};
use crate::ops::session::attach::{
    attach_ephemeral_by_name, attach_session_by_name, disconnect_host, held_ephemeral_session_in,
    kill_current_session, restart_current_session, start_launcher_shell_in,
};
use crate::ops::session::control_lease::require_attached;
use crate::ops::session::discovery::{immediate_picker_rows, session_watch_command};
use crate::session::discovery::DiscoveredSession;
use crate::state::{NamingMode, SessionPickerState, SessionPickerTab, SessionRenameState, State};

/// Whether this picker row is the session currently in the foreground. Enter/switch/connect
/// hide themselves here; activating it must stay silent rather than toasting "already attached".
pub(crate) fn session_row_is_current(state: &State, entry: &DiscoveredSession) -> bool {
    state.current().session_name.as_deref() == Some(entry.name.as_str())
        && state.current().remote_target == entry.remote_target
}

/// The session on screen with its connection to a host lost and no reconnect under way. Opening
/// its row reconnects it, unlike any other row for the session already here.
pub(crate) fn session_row_is_current_offline(state: &State, entry: &DiscoveredSession) -> bool {
    session_row_is_current(state, entry)
        && entry.remote_target.is_some()
        && state.current().connection_is_down()
}

/// A row with a saved snapshot and no server: restorable, or saved in a snapshot this build cannot
/// read. Either one is forgotten rather than killed, and has no server to restart.
pub(crate) fn session_row_is_restorable(entry: &DiscoveredSession) -> bool {
    matches!(
        entry.status,
        crate::session::discovery::DiscoveredSessionStatus::Restorable
            | crate::session::discovery::DiscoveredSessionStatus::Unreadable
    )
}

/// A row this client only *remembers*: last-seen from a host nothing has reached this sweep. There
/// is no live server behind it to act on, and no way to know whether one is still there.
pub(crate) fn session_row_is_last_seen(entry: &DiscoveredSession) -> bool {
    matches!(
        entry.status,
        crate::session::discovery::DiscoveredSessionStatus::LastSeen { .. }
    )
}

/// Restart recreates a live server. A restorable snapshot has none, so the chord is omitted; a
/// last-seen row is a memory of one on a host we are not connected to, so it is omitted too.
pub(crate) fn session_row_can_restart(entry: &DiscoveredSession) -> bool {
    !session_row_is_restorable(entry) && !session_row_is_last_seen(entry)
}

/// Kill destroys a live session. It stays available against a server we cannot *speak* to — an
/// incompatible `Unknown` row is exactly the one a user needs to remove — but not against a
/// last-seen row: that chord forgets the cache entry instead. The sidebar withholds ✕ from its
/// cached rows for the same reason; the picker still offers forget.
pub(crate) fn session_row_can_kill(entry: &DiscoveredSession) -> bool {
    !session_row_is_last_seen(entry)
}

/// Disconnect closes a *background* attachment. The current session is Kill or leave; a row we
/// do not hold has nothing to drop.
pub(crate) fn session_row_can_disconnect(state: &State, entry: &DiscoveredSession) -> bool {
    !state.is_attached_to(&entry.name, entry.remote_target.as_ref())
        && state
            .parked_attachment_id(&entry.name, entry.remote_target.as_ref())
            .is_some()
}

/// Whether this client is tied to `target` at all, and so has something for a host-wide disconnect
/// to undo: the session on screen, one parked in the background, or — with nothing attached
/// anywhere — the launcher scope still pointing at that machine.
///
/// The scope counts because it is a tie the user can see and cannot otherwise cut: a launcher
/// reading `REMOTE · workbox` is where the next shell lands, and `Ctrl+X` is the key that says
/// "I am done with this host". Without it the one state the badge exists to describe would be the
/// one state that could not be left.
/// The host `Ctrl+X` disconnects: the highlighted one, or the one whose tab is showing.
pub(crate) fn session_picker_disconnect_target(
    state: &State,
) -> Option<&crate::session::remote::RemoteTarget> {
    let tab = || state.session_picker.as_ref()?.tab.remote_target();
    state.session_picker_host().or_else(tab)
}

pub(crate) fn host_can_disconnect(
    state: &State,
    target: &crate::session::remote::RemoteTarget,
) -> bool {
    state
        .remote
        .monitors
        .iter()
        .any(|monitor| &monitor.target == target)
        || state.remote.is_connecting(target)
        || state.remote.reconnect_hosts.contains(target)
        || state.current().remote_target.as_ref() == Some(target)
        || state
            .background
            .values()
            .any(|attachment| attachment.remote_target.as_ref() == Some(target))
        || state.active_launcher_scope() == Some(target)
}

/// Clear any armed session-picker kill and dismiss its confirmation toast. Called from every path
/// that abandons or resolves the arming (a confirmed kill, moving off the row, editing the query,
/// refreshing, closing, or switching sessions) so the "press again" toast never outlives the
/// confirmation. A no-op when nothing is armed.
pub(crate) fn clear_pending_kill(ctx: &mut Context<AppRoot>) {
    if let Some(picker) = ctx.state.session_picker.as_mut() {
        picker.pending_kill = None;
        picker.pending_restart = None;
        picker.pending_forget = None;
    }
}

/// Clear the session-picker kill confirmation when navigation abandons its armed row.
pub(crate) fn clear_pending_session_arms(ctx: &mut Context<AppRoot>) {
    clear_pending_kill(ctx);
}

/// The contextual destination: the foreground session's host, the launcher's selected host,
/// or Local when neither supplies a remote host.
fn contextual_session_host(state: &State) -> Option<crate::session::remote::RemoteTarget> {
    if state.is_launcher() {
        state.active_launcher_scope().cloned()
    } else {
        state.current().remote_target.clone()
    }
}

fn initial_session_picker_tab(state: &State) -> SessionPickerTab {
    match state.config.session.picker_open_on {
        crate::config::SessionPickerOpenOn::CurrentHost => {
            SessionPickerTab::Host(contextual_session_host(state))
        }
        crate::config::SessionPickerOpenOn::All => SessionPickerTab::All,
    }
}

/// The Sessions picker's tabs: **Local**, remote hosts by name, **All**, then **Hosts**. Host tabs
/// come from the open tab, explicitly opened host, foreground session, launcher scope, connected
/// hosts, and parked sessions. The other known hosts are listed under **Hosts**.
///
/// **All** is left out while it would only repeat **Local**, and **Hosts** while there are none.
pub(crate) fn session_picker_tabs(state: &State) -> Vec<SessionPickerTab> {
    let picker = state.session_picker.as_ref();
    let candidates = picker
        .and_then(|picker| picker.tab.remote_target())
        .into_iter()
        .chain(picker.and_then(|picker| picker.opened_host.as_ref()))
        .chain(
            (!state.is_launcher())
                .then(|| state.current().remote_target.as_ref())
                .flatten(),
        )
        .chain(state.active_launcher_scope())
        .chain(state.remote.reconnect_hosts.iter())
        .chain(
            state
                .remote
                .hosts
                .iter()
                .filter(|host| matches!(host.probe, crate::state::HostProbe::Reached))
                .map(|host| &host.target),
        )
        .chain(
            state
                .background
                .values()
                .filter_map(|attachment| attachment.remote_target.as_ref()),
        );
    let mut hosts: Vec<crate::session::remote::RemoteTarget> = Vec::new();
    for target in candidates {
        if !hosts.contains(target) {
            hosts.push(target.clone());
        }
    }
    hosts.sort_by_cached_key(|target| (target.display_label(), target.to_spec()));
    let open = picker.map(|picker| &picker.tab);
    let all = !hosts.is_empty() || open == Some(&SessionPickerTab::All);
    let known = !state.remote.hosts.is_empty() || open == Some(&SessionPickerTab::Hosts);
    std::iter::once(SessionPickerTab::Host(None))
        .chain(
            hosts
                .into_iter()
                .map(|host| SessionPickerTab::Host(Some(host))),
        )
        .chain(all.then_some(SessionPickerTab::All))
        .chain(known.then_some(SessionPickerTab::Hosts))
        .collect()
}

/// Show the `index`th tab. In the launcher this also moves the launcher's scope, so the card behind
/// the picker names the host the picker's keys now act on.
pub(crate) fn select_session_picker_tab(ctx: &mut Context<AppRoot>, index: usize) -> Update {
    let Some(tab) = session_picker_tabs(&ctx.state).get(index).cloned() else {
        return Update::none();
    };
    clear_pending_session_arms(ctx);
    let Some(picker) = ctx.state.session_picker.as_mut() else {
        return Update::none();
    };
    let kept = picker.switch_tab(tab.clone());
    picker.input.set_text(String::new());
    if !kept && let SessionPickerTab::Host(target) = &tab {
        super::remotes::highlight_likely_session(ctx, target.as_ref());
    }
    if ctx.state.is_launcher()
        && let SessionPickerTab::Host(target) = tab
    {
        ctx.state.launcher_scope = target;
    }
    super::remotes::keep_highlight_visible(ctx);
    request_session_picker_focus(ctx);
    Update::full()
}

pub(crate) fn open_session_picker(ctx: &mut Context<AppRoot>) -> Update {
    // Open instantly from local discovery and the last successful remote-host snapshots. The
    // recurring watcher refreshes local state only; contacting a host takes opening it.
    let rows = immediate_picker_rows(ctx);
    let mut picker = SessionPickerState::new(rows);
    let tab = initial_session_picker_tab(&ctx.state);
    picker.tab = tab.clone();
    picker.keep_selection_in_tab();
    let current = picker
        .entries
        .iter()
        .position(|entry| session_row_is_current(&ctx.state, entry));
    if let Some(index) = current {
        picker.selected = index;
    }
    ctx.state.session_picker = Some(picker);
    if current.is_none()
        && let SessionPickerTab::Host(target) = &tab
    {
        super::remotes::highlight_likely_session(ctx, target.as_ref());
    }
    ctx.state.show_session_picker = true;
    if let Some(link) = ctx.state.command_link.clone() {
        super::remotes::read_ssh_config(link);
    }
    // A new opening invalidates any in-flight watcher tick from a prior opening.
    ctx.state.session_picker_epoch = ctx.state.session_picker_epoch.wrapping_add(1);
    request_session_picker_focus(ctx);
    Update::full_with_command(session_watch_command(
        ctx.link(),
        ctx.state.session_picker_epoch,
        ctx.state.local_current_session_name().map(str::to_string),
    ))
}

/// Open the session picker at startup (nothing attached yet). Sets up the picker state and returns
/// the watcher epoch so `init` can kick off the first discovery tick. Local rows show immediately;
/// cached remote rows are immediate, while local runtime changes arrive through the watcher.
///
/// `highlight` lands the selection on a specific session — what `[session] startup = "last"` uses
/// to point at the session it remembered but could not reopen.
pub(crate) fn open_startup_session_picker(
    ctx: &mut Context<AppRoot>,
    highlight: Option<String>,
) -> u64 {
    let tab = initial_session_picker_tab(&ctx.state);
    open_startup_session_picker_tab(ctx, tab, highlight)
}

fn open_startup_session_picker_tab(
    ctx: &mut Context<AppRoot>,
    tab: SessionPickerTab,
    highlight: Option<String>,
) -> u64 {
    let rows = immediate_picker_rows(ctx);
    let mut picker = SessionPickerState::new(rows);
    picker.tab = tab.clone();
    picker.keep_selection_in_tab();
    let highlighted = highlight.and_then(|name| {
        picker
            .entries
            .iter()
            .position(|entry| entry.name == name && picker.in_tab(entry))
    });
    if let Some(index) = highlighted {
        picker.selected = index;
    }
    ctx.state.session_picker = Some(picker);
    if highlighted.is_none()
        && let SessionPickerTab::Host(target) = &tab
    {
        super::remotes::highlight_likely_session(ctx, target.as_ref());
    }
    ctx.state.show_session_picker = true;
    ctx.state.session_picker_epoch = ctx.state.session_picker_epoch.wrapping_add(1);
    ctx.state.commands_dirty = true;
    request_session_picker_focus(ctx);
    ctx.state.session_picker_epoch
}

/// Open the startup picker on `target`'s tab, on the session `highlight` names. Nothing contacts the
/// host yet; a launch that named a machine only must not look like one that did not.
pub(crate) fn open_startup_session_picker_on(
    ctx: &mut Context<AppRoot>,
    target: crate::session::remote::RemoteTarget,
    highlight: Option<String>,
) -> u64 {
    // The host's tab is what lists its remembered rows, so it exists before they are gathered.
    ctx.state.launcher_scope = Some(target.clone());
    // Listed even when nothing remembers it, so it can carry a failure to act on. Like a host typed
    // into the picker, it is saved once it is reached.
    super::seed_host_registry(ctx);
    super::remotes::list_unsaved_host(ctx, &target);
    let tab = SessionPickerTab::Host(Some(target.clone()));
    let epoch = open_startup_session_picker_tab(ctx, tab, highlight);
    if let Some(picker) = ctx.state.session_picker.as_mut() {
        picker.opened_host = Some(target);
    }
    epoch
}

/// Apply a query and keep selection and row actions on a visible match.
pub(crate) fn set_session_picker_query(ctx: &mut Context<AppRoot>, query: String) -> Update {
    if let Some(picker) = ctx.state.session_picker.as_mut() {
        let was_empty = picker.input.text().trim().is_empty();
        let is_empty = query.trim().is_empty();
        if was_empty && !is_empty {
            picker.browse_selected = picker
                .entries
                .get(picker.selected)
                .map(|entry| (entry.name.clone(), entry.remote_target.clone()));
        }
        picker.input.set_text(query);
        if is_empty {
            picker.host = None;
            if let Some((name, target)) = picker.browse_selected.take()
                && let Some(index) = picker
                    .entries
                    .iter()
                    .position(|entry| entry.name == name && entry.remote_target == target)
            {
                picker.selected = index;
            }
            picker.keep_selection_in_tab();
        }
    }
    // Keep row actions on the visible result even when filtering replaces the first row
    // without moving the palette's numeric cursor.
    super::remotes::keep_highlight_visible(ctx);
    clear_pending_session_arms(ctx);
    Update::full()
}

pub(crate) fn refresh_session_picker(ctx: &mut Context<AppRoot>) -> Update {
    // Rebuild from fast local rows in place, and let the async sweep refill. After a kill the
    // killed row is gone, so clamping keeps the highlight on the row that slid into its place
    // instead of snapping back to the top; it also keeps our `selected` in step with the
    // persistent `SearchPalette` component, which does not re-resolve its keyboard selection when
    // the entry list changes underneath it.
    let rows = immediate_picker_rows(ctx);
    clear_pending_session_arms(ctx);
    let picker = ctx
        .state
        .session_picker
        .get_or_insert_with(|| SessionPickerState::new(Vec::new()));
    picker.entries = rows;
    picker.selected = picker.selected.min(picker.entries.len().saturating_sub(1));
    picker.keep_selection_in_tab();
    Update::full_with_command(session_watch_command(
        ctx.link(),
        ctx.state.session_picker_epoch,
        ctx.state.local_current_session_name().map(str::to_string),
    ))
}

pub(crate) fn activate_selected_session(ctx: &mut Context<AppRoot>, index: usize) -> Update {
    activate_selected_session_in(ctx, index, super::SessionDestination::Here)
}

/// [`activate_selected_session`] shown at `destination`.
pub(crate) fn activate_selected_session_in(
    ctx: &mut Context<AppRoot>,
    index: usize,
    destination: super::SessionDestination,
) -> Update {
    // A kill can never be armed on the same press that resolves an open, so drop any kill arm; the
    // open arm is handled explicitly below.
    clear_pending_kill(ctx);
    let Some(entry) = ctx
        .state
        .session_picker
        .as_ref()
        .and_then(|picker| picker.entries.get(index).cloned())
    else {
        return Update::full();
    };
    activate_discovered_session_in(ctx, entry, destination)
}

/// Say that `name` cannot be restored because of `reason`, from
/// [`unrestorable_snapshot`](crate::session::server::unrestorable_snapshot) when it is known.
pub(crate) fn notify_unreadable_snapshot(
    ctx: &mut Context<AppRoot>,
    name: &str,
    reason: Option<crate::session::server::Unrestorable>,
) -> Update {
    // A remote row's reason is the host's to know; this machine only knows it was listed so.
    let (body, hint) = match reason {
        Some(reason) if reason.another_version_reads_it() => (
            reason.to_string(),
            "start it with the rozi version that saved it · Ctrl+K forgets it",
        ),
        Some(reason) => (reason.to_string(), "Ctrl+K forgets it"),
        None => (
            "its snapshot cannot be restored by rozi on its host".to_string(),
            "Ctrl+K forgets it",
        ),
    };
    crate::pane::pty_events::notify_error(
        ctx,
        "Restore failed",
        crate::pane::pty_events::ToastBody::new(format!("`{name}`: {body}")).hint(hint),
    );
    Update::full()
}

/// Activate a discovered running session without resolving it through a mutable row index. Picker
/// and sidebar callers keep separate ephemeral-discard confirmations.
pub(crate) fn activate_discovered_session(
    ctx: &mut Context<AppRoot>,
    entry: DiscoveredSession,
) -> Update {
    activate_discovered_session_in(ctx, entry, super::SessionDestination::Here)
}

/// [`activate_discovered_session`] shown at `destination`.
fn activate_discovered_session_in(
    ctx: &mut Context<AppRoot>,
    entry: DiscoveredSession,
    destination: super::SessionDestination,
) -> Update {
    if ctx.state.remote.session_is_killing(&entry) {
        return Update::none();
    }
    if session_row_is_current_offline(&ctx.state, &entry)
        && matches!(destination, super::SessionDestination::Here)
    {
        super::attach::dismiss_session_pickers(ctx);
        ctx.state.commands_dirty = true;
        // One that is gone needs a yes before it is recreated, which the overlay underneath asks
        // for.
        if ctx.state.current().remote_session_lost {
            return Update::full();
        }
        return super::reconnect_current_session(ctx);
    }
    // Already here: the picker only has to get out of the way. A click on its sidebar row has no
    // picker to close.
    if session_row_is_current(&ctx.state, &entry) {
        if ctx.state.show_session_picker && matches!(destination, super::SessionDestination::Here) {
            return close_session_picker(ctx);
        }
        return Update::none();
    }
    // The host is being asked which of these still run, and answers in a moment. A second ssh
    // would race the first, and an Enter meant for opening the host would attach unasked.
    if session_row_is_last_seen(&entry)
        && entry
            .remote_target
            .as_ref()
            .is_some_and(|target| ctx.state.remote.is_connecting(target))
    {
        return Update::none();
    }
    // Starting its server would be refused, since the server will not start over a snapshot it
    // cannot read, so say why here instead.
    if matches!(
        entry.status,
        crate::session::discovery::DiscoveredSessionStatus::Unreadable
    ) {
        let reason = match &entry.remote_target {
            Some(_) => None,
            None => crate::session::server::unrestorable_snapshot(&entry.name),
        };
        return notify_unreadable_snapshot(ctx, &entry.name, reason);
    }
    // Discovery already probed this session; an `Unknown` status means the handshake was refused
    // (an incompatible older server is the usual cause). Attaching would only fail after the connect
    // retry deadline, so reject it up front, keep the picker open, and point at the fix - restarting
    // the row (Ctrl+E) still works even against a server we can't speak to.
    if matches!(
        entry.status,
        crate::session::discovery::DiscoveredSessionStatus::Unknown
    ) {
        crate::pane::pty_events::notify_error(
            ctx,
            "Attach failed",
            crate::pane::pty_events::ToastBody::new(format!(
                "`{}` runs an incompatible version",
                entry.name
            ))
            .hint(crate::session::discovery::incompatible_session_hint(
                entry
                    .remote_target
                    .as_ref()
                    .map(|target| target.display_label())
                    .as_deref(),
            )),
        );
        return Update::full();
    }
    // Live rows must not silently recreate a server that died after discovery. A snapshot-only row
    // is deliberately different: selecting it starts the named server so resurrection can restore
    // the session.
    let autostart = matches!(
        entry.status,
        crate::session::discovery::DiscoveredSessionStatus::Restorable
    );
    super::attach::attach_session_by_name_in(
        ctx,
        entry.name,
        entry.host,
        entry.remote_target,
        autostart,
        destination,
    )
}

/// All keeps creation on the foreground/launcher host; a host page chooses its own destination.
pub(crate) fn session_picker_creation_target(
    state: &State,
) -> Option<crate::session::remote::RemoteTarget> {
    match state.session_picker.as_ref().map(|picker| &picker.tab) {
        Some(SessionPickerTab::Host(target)) => target.clone(),
        _ => contextual_session_host(state),
    }
}

/// Whether the Sessions picker may create a session where it would put one. Not on a host the last
/// attempt found down, where it would only wait out the SSH timeout again, and not on one still
/// connecting. A host never contacted is fine: creating there is the attempt. **Hosts** is a list of
/// places rather than one of them, so it creates nothing.
pub(crate) fn session_picker_can_create(state: &State) -> bool {
    // Without the picker, creation is local: the sidebar's own row.
    if state.session_picker.is_none() || !state.show_session_picker {
        return true;
    }
    if state
        .session_picker
        .as_ref()
        .is_some_and(|picker| picker.tab == SessionPickerTab::Hosts)
    {
        return false;
    }
    session_picker_creation_target(state).is_none_or(|target| {
        !matches!(
            crate::view::vocabulary::host_connection_status(state, &target, false),
            crate::state::HostStatus::Unreachable
                | crate::state::HostStatus::Offline
                | crate::state::HostStatus::Connecting
                | crate::state::HostStatus::Installing
        )
    })
}

/// The host of the Sessions picker's tab when the last attempt to reach it failed. `Enter` on that
/// tab connects it, the way the host's sidebar row does.
pub(crate) fn session_picker_unreached_host(
    state: &State,
) -> Option<crate::session::remote::RemoteTarget> {
    let target = state.session_picker.as_ref()?.tab.remote_target()?;
    matches!(
        crate::view::vocabulary::host_connection_status(state, target, false),
        crate::state::HostStatus::Unreachable | crate::state::HostStatus::Offline
    )
    .then(|| target.clone())
}

/// Go to this client's scratch session on the Sessions picker's active tab: its `Ctrl+T`, and its
/// `Enter` when both the query and the list are empty.
///
/// One key covers both directions — start the ephemeral when there is none, switch to it when there
/// already is — because from the keyboard they are the same request. Already being on it is a
/// no-op beyond closing the picker: switching somewhere you already are is not worth a toast.
///
/// A host tab fixes the creation destination. All uses the foreground or launcher host;
/// the footer names that destination.
pub(crate) fn open_ephemeral_session(ctx: &mut Context<AppRoot>) -> Update {
    if !session_picker_can_create(&ctx.state) {
        return Update::none();
    }
    clear_pending_session_arms(ctx);
    let scope = session_picker_creation_target(&ctx.state);
    // Checked before the launcher case: the session on screen being this host's scratch session
    // settles this whether or not its client is live, and re-attaching what is already attached is
    // never right.
    if ctx.state.is_ephemeral_session() && ctx.state.current().remote_target == scope {
        return close_session_picker(ctx);
    }
    // In the launcher there is nothing to park, and the panes the launch prepared are still waiting
    // to be handed to the session that starts.
    if ctx.state.needs_session_for_pty() {
        return start_launcher_shell_in(ctx, scope);
    }
    let held = held_ephemeral_session_in(&ctx.state, scope.as_ref())
        .and_then(|attachment| attachment.session_name.clone());
    match scope {
        Some(target) => {
            let name = held.unwrap_or_else(crate::session::naming::remote_ephemeral_session_name);
            attach_ephemeral_by_name(ctx, name, Some(target.display_label()), Some(target))
        }
        None => {
            let name = held.unwrap_or_else(crate::session::naming::ephemeral_session_name);
            attach_ephemeral_by_name(ctx, name, None, None)
        }
    }
}

/// Close the session picker. With a session in the foreground this just returns focus to the
/// current pane; dismissed with nothing attached it leaves the client in the launcher, which is a
/// state the app is allowed to sit in. Dismissing a picker is not a request for a session, so it
/// no longer starts an ephemeral one — the launcher says how to start one. An offline foreground
/// session is parked so dismissal shows the launcher rather than reopening its connection modal.
pub(crate) fn close_session_picker(ctx: &mut Context<AppRoot>) -> Update {
    clear_pending_session_arms(ctx);
    ctx.state.show_session_picker = false;
    ctx.state.session_picker = None;
    ctx.state.commands_dirty = true;
    if ctx.state.current().connection == crate::state::ConnectionState::Unreachable {
        // Keep the offline screens available in Sessions, but stop showing their blocking
        // connection modal when the user backs out of the picker.
        super::attach::park_current_session(ctx);
        super::attach::enter_sessionless(ctx);
    }
    if ctx.state.is_launcher() {
        return Update::full();
    }
    request_current_pane_focus(ctx);
    Update::full()
}

/// Reject the name currently in the session prompt, keeping the prompt open with the reason on it.
///
/// The rule stays inside the prompt rather than in a toast for two reasons: the prompt is modal and
/// a toast would overlap the very field being corrected, and the message is about the text still
/// sitting in that field, so it should disappear when the text does.
fn reject_session_name(ctx: &mut Context<AppRoot>, reason: impl Into<String>) {
    if let Some(rename) = ctx.state.rename_session.as_mut() {
        rename.error = Some(reason.into());
    }
    request_rename_session_focus(ctx);
}

/// Whether `name` is already taken for a create-session submit: live discovery, a held attachment,
/// or a cached remote row. Checked before the create prompt is torn down so a collision stays in
/// the modal instead of toasting over a blank, unfocused client.
pub(crate) fn session_name_already_running(
    ctx: &Context<AppRoot>,
    name: &str,
    remote_target: Option<&crate::session::remote::RemoteTarget>,
) -> bool {
    if ctx
        .state
        .attachment_by_identity(name, remote_target)
        .is_some()
    {
        return true;
    }
    match remote_target {
        None => crate::session::discovery::discover_session(name)
            .ok()
            .flatten()
            .is_some(),
        Some(target) => crate::session::host_sessions_for(&ctx.state.remote.session_cache, target)
            .is_some_and(|sessions| sessions.iter().any(|session| session.name == name)),
    }
}

/// Swap whatever overlays are open for a session naming/rename prompt and focus it. Shared by the
/// create-new, rename-in-place, and detach-and-name entry points so they raise the prompt the same
/// way.
fn enter_session_rename(ctx: &mut Context<AppRoot>, rename: SessionRenameState) -> Update {
    ctx.state.rename_session = Some(rename);
    // Raised from the session picker, cancelling returns to it rather than to the pane; the
    // branches of `apply_rename_session` that attach or detach drop the origin instead.
    ctx.state.overlay_return = crate::ops::overlay_return::picker_origin(&ctx.state);
    ctx.state.show_palette = false;
    ctx.state.keybindings = None;
    ctx.state.search = None;
    ctx.state.show_session_picker = false;
    ctx.state.session_picker = None;
    ctx.state.mode = crate::state::Mode::Normal;
    request_rename_session_focus(ctx);
    Update::full()
}

/// Raise the create-session prompt, carrying whatever was typed into the session picker. Reaching
/// `Ctrl+N` from a query that matched nothing means "then make that one", so the name comes along
/// rather than making the user type it a second time.
pub(crate) fn open_create_session(ctx: &mut Context<AppRoot>) -> Update {
    if !session_picker_can_create(&ctx.state) {
        return Update::none();
    }
    let picker = ctx
        .state
        .session_picker
        .as_ref()
        .filter(|_| ctx.state.show_session_picker);
    let seed = picker
        .map(|picker| picker.input.text().trim().to_string())
        .unwrap_or_default();
    let tab = picker.and_then(|_| session_picker_creation_target(&ctx.state));
    clear_pending_session_arms(ctx);
    let mut prompt = SessionRenameState::new_create_named(seed);
    // A remote tab creates the session on that tab's host.
    prompt.host_target = tab;
    enter_session_rename(ctx, prompt)
}

/// Raise the create-session prompt pre-targeted at a remote host ("New session on `<host>`"). The
/// named session is created on that host's server when the name is submitted.
pub(crate) fn open_create_session_on_host(
    ctx: &mut Context<AppRoot>,
    target: crate::session::remote::RemoteTarget,
) -> Update {
    clear_pending_session_arms(ctx);
    enter_session_rename(ctx, SessionRenameState::new_create_on_host(target))
}

/// Raise the leave prompt on the way out of the client, for the `temporary` temporary sessions
/// leaving would close. A temporary session has no reattachable name, so naming it (Enter) is the
/// only way to keep it: the server is renamed, kept running, and the client leaves. Submitting
/// nothing closes those sessions instead, after a second press confirms it. Cancelling (`Esc`)
/// returns to the session with nothing torn down.
pub(crate) fn open_leave_prompt(ctx: &mut Context<AppRoot>, temporary: usize) -> Update {
    enter_session_rename(ctx, SessionRenameState::for_leave(temporary))
}

/// Open the prompt to rename the *current* session in place. Unlike the picker (which switches to a
/// separate session), this keeps every live pane where it is and just changes the name the server is
/// discoverable under. Works for both ephemeral (naming it for the first time) and already-named
/// sessions.
pub(crate) fn open_rename_session(ctx: &mut Context<AppRoot>) -> Update {
    let Some(()) = require_attached(ctx) else {
        return Update::full();
    };
    if ctx.state.current().is_guest_session() {
        crate::pane::pty_events::notify_error(
            ctx,
            "Rename failed",
            "Only the session owner can rename this session",
        );
        return Update::full();
    }
    let ephemeral = ctx.state.is_ephemeral_session();
    let initial = ctx
        .state
        .session_picker
        .as_ref()
        .filter(|_| ctx.state.show_session_picker)
        .map(|picker| picker.input.text().trim())
        .filter(|query| !query.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            if ephemeral {
                String::new()
            } else {
                ctx.state.current().session_name.clone().unwrap_or_default()
            }
        });
    let mode = if ephemeral {
        NamingMode::NameEphemeralSession
    } else {
        NamingMode::RenameSession
    };
    enter_session_rename(ctx, SessionRenameState::new(initial, mode))
}

fn apply_workspace_name(ctx: &mut Context<AppRoot>, index: usize, name: String) -> Update {
    if let Some(workspace) = ctx.state.current_mut().workspaces.get_mut(index) {
        workspace.name = (!name.is_empty()).then_some(name);
    }
    ctx.state.rename_session = None;
    ctx.state.commands_dirty = true;
    crate::ops::overlay_return::finish(ctx)
}

fn apply_create_session(
    ctx: &mut Context<AppRoot>,
    name: String,
    open_ephemeral: bool,
    host_target: Option<crate::session::remote::RemoteTarget>,
    profile_seed: Option<(String, std::path::PathBuf)>,
) -> Update {
    if !open_ephemeral && !crate::session::discovery::valid_session_name(&name) {
        reject_session_name(ctx, "Use letters, numbers, _ or -");
        return Update::full();
    }
    if !open_ephemeral && session_name_already_running(ctx, &name, host_target.as_ref()) {
        reject_session_name(ctx, format!("Session `{name}` is already running"));
        return Update::full();
    }
    ctx.state.rename_session = None;
    crate::ops::overlay_return::leave(ctx);
    let intent = match profile_seed {
        Some((profile, path)) => {
            crate::ops::session::open::OpenNamedIntent::CreateFromProfile { profile, path }
        }
        None => crate::ops::session::open::OpenNamedIntent::CreateFresh,
    };
    if open_ephemeral {
        let crate::ops::session::open::OpenNamedIntent::CreateFromProfile { profile, path } =
            intent
        else {
            return Update::none();
        };
        return crate::ops::profile::load_profile_into_fresh_ephemeral(
            ctx,
            crate::config::ProfileEntry {
                name: profile,
                path,
            },
        );
    }
    crate::ops::session::open::open_named_target(ctx, name, intent, host_target)
}

fn confirm_empty_ephemeral_leave(
    ctx: &mut Context<AppRoot>,
    leave: crate::state::LeaveIntent,
) -> Update {
    if ctx.state.config.confirm.quit_ephemeral && !leave.armed {
        if let Some(rename) = ctx.state.rename_session.as_mut() {
            rename.leave = Some(crate::state::LeaveIntent {
                armed: true,
                ..leave
            });
        }
        request_rename_session_focus(ctx);
        return Update::full();
    }
    ctx.state.rename_session = None;
    crate::ops::overlay_return::leave(ctx);
    crate::ops::exit::leave_client_now(ctx, true)
}

fn apply_session_name(
    ctx: &mut Context<AppRoot>,
    name: String,
    leave: Option<crate::state::LeaveIntent>,
) -> Update {
    if ctx.state.current().is_guest_session() {
        ctx.state.rename_session = None;
        crate::pane::pty_events::notify_error(
            ctx,
            "Rename failed",
            "Only the session owner can rename this session",
        );
        return crate::ops::overlay_return::finish(ctx);
    }
    if name.is_empty()
        && let Some(leave) = leave
    {
        return confirm_empty_ephemeral_leave(ctx, leave);
    }
    if name.is_empty() || !crate::session::discovery::valid_session_name(&name) {
        reject_session_name(ctx, "Use letters, numbers, _ or -");
        return Update::full();
    }
    if session_name_already_running(ctx, &name, ctx.state.current().remote_target.as_ref())
        && ctx.state.current().session_name.as_deref() != Some(name.as_str())
    {
        reject_session_name(ctx, format!("Session `{name}` is already running"));
        return Update::full();
    }

    ctx.state.rename_session = None;
    if leave.is_some() {
        crate::ops::overlay_return::leave(ctx);
        let Some(client) = ctx.state.current().session_client.clone() else {
            crate::pane::pty_events::notify_error(ctx, "Rename failed", "Session connection lost");
            return Update::full();
        };
        crate::ops::session::flush_layout_commit(ctx);
        client.rename(name.clone());
        ctx.state.current_mut().session_name = Some(name);
        return crate::ops::exit::leave_client(ctx);
    }
    if ctx.state.current().session_name.as_deref() == Some(name.as_str()) {
        return crate::ops::overlay_return::finish(ctx);
    }
    if let Some(client) = ctx.state.current().session_client.clone() {
        client.rename(name);
    }
    crate::ops::overlay_return::finish(ctx)
}

pub(crate) fn apply_rename_session(ctx: &mut Context<AppRoot>) -> Update {
    let Some(rename_state) = ctx.state.rename_session.as_ref() else {
        return Update::none();
    };
    let name = rename_state.input.text().trim().to_string();
    let mode = rename_state.mode;
    let leave = rename_state.leave;
    let host_target = rename_state.host_target.clone();
    let profile_seed = rename_state.profile_seed.clone();

    match mode {
        NamingMode::RenameWorkspace { index } => apply_workspace_name(ctx, index, name),
        NamingMode::CreateSession | NamingMode::OpenProfileAs => {
            let open_ephemeral = mode == NamingMode::OpenProfileAs && name.is_empty();
            apply_create_session(ctx, name, open_ephemeral, host_target, profile_seed)
        }
        NamingMode::NameEphemeralSession => apply_session_name(ctx, name, leave),
        NamingMode::RenameSession => apply_session_name(ctx, name, None),
    }
}

pub(crate) fn close_rename_session(ctx: &mut Context<AppRoot>) -> Update {
    // Cancelling any session naming prompt - including the detach-and-name one - just returns to the
    // session. A detach never tears panes down: quitting (with its own confirmation) is the only
    // path that shuts an ephemeral server down.
    ctx.state.rename_session = None;
    ctx.state.commands_dirty = true;
    crate::ops::overlay_return::finish(ctx)
}

pub(crate) fn kill_selected_session(ctx: &mut Context<AppRoot>) -> Update {
    let Some(picker) = ctx.state.session_picker.as_ref() else {
        return Update::full();
    };
    let Some((index, entry)) = picker.selected_entry() else {
        return Update::full();
    };
    let entry = entry.clone();
    if ctx.state.remote.session_is_killing(&entry) {
        return Update::none();
    }
    let armed = picker.pending_kill == Some(index);
    if !armed {
        // First press arms the kill or forget: drop any stale arming, then mark this row.
        clear_pending_session_arms(ctx);
        if let Some(picker) = ctx.state.session_picker.as_mut() {
            picker.pending_kill = Some(index);
        }
        return crate::ops::confirm::arm(ctx);
    }
    kill_or_forget_session(ctx, entry)
}

/// Kill a live session or forget its saved or last-seen entry. The caller has confirmed.
pub(crate) fn kill_or_forget_session(
    ctx: &mut Context<AppRoot>,
    entry: DiscoveredSession,
) -> Update {
    if ctx.state.remote.session_is_killing(&entry) {
        return Update::none();
    }
    let last_seen = session_row_is_last_seen(&entry);
    clear_pending_session_arms(ctx);
    let update = if last_seen {
        forget_last_seen_session(ctx, &entry);
        crate::update::sidebar::request_sessions_refresh(ctx);
        Update::full()
    } else {
        kill_discovered_session(ctx, entry.clone())
    };
    // A remote kill finishes later, in the command this update carries. That includes the session
    // on screen once its connection is lost.
    if ctx.state.remote.session_is_killing(&entry) {
        return update;
    }
    // Keep the picker open with the row gone and selection clamped, even when it was the last one:
    // the empty picker still offers a new or temporary session.
    if ctx.state.show_session_picker {
        return refresh_session_picker(ctx);
    }
    update
}

/// Drop one last-seen session from this client's host-session cache. Local only: no SSH, and no
/// attempt to kill anything on the host. A later probe that still reports the session lists it
/// again — forget means "stop remembering that I saw this", not "hide it forever".
fn forget_last_seen_session(ctx: &mut Context<AppRoot>, entry: &DiscoveredSession) {
    let Some(target) = entry.remote_target.as_ref() else {
        return;
    };
    if !session_row_is_last_seen(entry) {
        return;
    }
    remove_cached_remote_session(ctx, &entry.name, target);
}

pub(crate) fn restart_selected_session(ctx: &mut Context<AppRoot>) -> Update {
    let Some(picker) = ctx.state.session_picker.as_ref() else {
        return Update::full();
    };
    let Some((index, entry)) = picker.selected_entry() else {
        return Update::full();
    };
    let entry = entry.clone();
    if !can_restart_discovered_session(&ctx.state, &entry) {
        return Update::none();
    }
    let armed = picker.pending_restart == Some(index);
    if !armed {
        clear_pending_session_arms(ctx);
        if let Some(picker) = ctx.state.session_picker.as_mut() {
            picker.pending_restart = Some(index);
        }
        return crate::ops::confirm::arm(ctx);
    }
    restart_discovered_session(ctx, entry)
}

/// Restart a discovered session: shut its server down and immediately recreate it as the active
/// session. Distinct from kill (sessionless landing) and from disconnect (server keeps running).
fn detach_parked_instance(
    ctx: &mut Context<AppRoot>,
    name: &str,
    remote_target: Option<&crate::session::remote::RemoteTarget>,
) {
    if let Some(id) = ctx.state.parked_attachment_id(name, remote_target)
        && let Some(attachment) = super::attach::remove_parked(ctx, id)
        && let Some(client) = attachment.session_client.as_ref()
    {
        client.detach();
    }
}

fn restart_session_name(state: &mut crate::state::State, entry: &DiscoveredSession) -> String {
    if !entry.ephemeral {
        return entry.name.clone();
    }
    if entry.remote_target.is_some() {
        crate::session::naming::remote_ephemeral_session_name()
    } else {
        crate::session::naming::fresh_ephemeral_session_name(state.mint_attachment_id())
    }
}

pub(crate) fn can_restart_discovered_session(state: &State, entry: &DiscoveredSession) -> bool {
    !state.remote.session_is_killing(entry) && session_row_can_restart(entry)
}

pub(crate) fn restart_discovered_session(
    ctx: &mut Context<AppRoot>,
    entry: DiscoveredSession,
) -> Update {
    // A snapshot has no live server to recreate (restore is Enter), and a last-seen row is a
    // memory of one on a host nothing has reached. Neither has anything to restart.
    if !can_restart_discovered_session(&ctx.state, &entry) {
        return Update::none();
    }
    clear_pending_session_arms(ctx);
    let is_current = ctx.state.current().session_attached
        && ctx.state.current().session_name.as_deref() == Some(entry.name.as_str())
        && ctx.state.current().remote_target == entry.remote_target;
    if is_current {
        return restart_current_session(ctx);
    }
    detach_parked_instance(ctx, &entry.name, entry.remote_target.as_ref());
    let remote_config = ctx.state.config.remote.clone();
    if let Err(err) = stop_discovered_session_for_restart(&entry, &remote_config) {
        crate::pane::pty_events::notify_error(ctx, "Restart failed", err.to_string());
        // The row was out of date, so show what is there now.
        if err.kind() == std::io::ErrorKind::NotFound {
            return refresh_session_picker(ctx);
        }
        return Update::full();
    }
    if let Some(target) = entry.remote_target.as_ref() {
        remove_cached_remote_session(ctx, &entry.name, target);
    }
    let restart_name = restart_session_name(&mut ctx.state, &entry);
    // Recreate and make it active immediately. The picker giving way to the restarted session is
    // the confirmation, so a success toast would only repeat the visible state change.
    if entry.ephemeral {
        return attach_ephemeral_by_name(
            ctx,
            restart_name,
            entry.host.clone(),
            entry.remote_target.clone(),
        );
    }
    attach_session_by_name(
        ctx,
        restart_name,
        entry.host.clone(),
        entry.remote_target.clone(),
        true,
    )
}

/// Kill a discovered session outright: shut its server down, so its PTYs die with it.
///
/// Killing the session you're attached to is fine — the UI stays up and lands on the picker or
/// launcher rather than quitting. Shared by the session picker's `Ctrl+K` and the Sessions
/// sidebar's ✕, which mean the same thing and must not drift apart.
pub(crate) fn kill_discovered_session(
    ctx: &mut Context<AppRoot>,
    entry: DiscoveredSession,
) -> Update {
    if ctx.state.current().session_attached
        && ctx.state.current().session_name.as_deref() == Some(entry.name.as_str())
        && ctx.state.current().remote_target == entry.remote_target
    {
        return kill_current_session(ctx);
    }
    if ctx.state.remote.session_is_killing(&entry) {
        return Update::none();
    }
    let remote_config = ctx.state.config.remote.clone();
    if let Some(target) = entry.remote_target.as_ref() {
        ctx.state
            .remote
            .killing_sessions
            .push((entry.name.clone(), target.clone()));
        return Update::full_with_command(ctx.link().command(
            move |link: CommandLink<crate::Msg>| {
                let result = shutdown_discovered_session(&entry, &remote_config)
                    .map_err(|error| error.to_string());
                link.send(crate::Msg::RemoteSessionKilled { entry, result });
            },
        ));
    }
    match shutdown_discovered_session(&entry, &remote_config) {
        Ok(()) => {
            // Drop any parked client attachment for the killed server so it cannot linger offline.
            detach_parked_instance(ctx, &entry.name, entry.remote_target.as_ref());
            // Drop the row now rather than waiting for the next sweep to notice, and bump the epoch
            // so the sweep re-runs against the server that is gone.
            ctx.state.sidebar.sessions.retain(|listed| {
                listed.name != entry.name || listed.remote_target != entry.remote_target
            });
            ctx.state.sidebar.sessions_epoch = ctx.state.sidebar.sessions_epoch.wrapping_add(1);
            if let Some(target) = entry.remote_target.as_ref() {
                remove_cached_remote_session(ctx, &entry.name, target);
            }
            // The row the user acted on vanished from the list above: that *is* the confirmation.
            Update::full()
        }
        Err(err) => {
            crate::pane::pty_events::notify_error(ctx, "Kill failed", err.to_string());
            Update::full()
        }
    }
}

pub(crate) fn remote_session_killed(
    ctx: &mut Context<AppRoot>,
    entry: DiscoveredSession,
    result: std::result::Result<(), String>,
) -> Update {
    ctx.state.remote.killing_sessions.retain(|(name, target)| {
        name != &entry.name || Some(target) != entry.remote_target.as_ref()
    });
    if let Err(error) = result {
        crate::pane::pty_events::notify_error(ctx, "Kill failed", error);
        return Update::full();
    }
    detach_parked_instance(ctx, &entry.name, entry.remote_target.as_ref());
    // The killed session can also be the one on screen with its connection lost: only an attached
    // one takes the `kill_current_session` path.
    let left_current = !ctx.state.current().session_attached
        && ctx.state.current().session_name.as_deref() == Some(entry.name.as_str())
        && ctx.state.current().remote_target == entry.remote_target;
    if left_current {
        super::attach::cancel_pending_reconnect(ctx);
        super::attach::enter_sessionless(ctx);
    }
    if let Some(target) = entry.remote_target.as_ref() {
        remove_killed_remote_session(ctx, &entry.name, target);
    }
    ctx.state
        .sidebar
        .sessions
        .retain(|row| row.name != entry.name || row.remote_target != entry.remote_target);
    ctx.state.sidebar.sessions_epoch = ctx.state.sidebar.sessions_epoch.wrapping_add(1);
    if ctx.state.show_session_picker {
        return refresh_session_picker(ctx);
    }
    if left_current {
        return super::attach::offer_session_picker_or_launcher(ctx);
    }
    Update::full()
}

pub(crate) fn remove_killed_remote_session(
    ctx: &mut Context<AppRoot>,
    session_name: &str,
    target: &crate::session::remote::RemoteTarget,
) {
    // A snapshot already in flight may still list this session. Cancel its monitor so queued
    // metadata fails the generation check; hosts::sync starts a fresh monitor after this update.
    ctx.state
        .remote
        .monitors
        .retain(|monitor| &monitor.target != target);
    remove_cached_remote_session(ctx, session_name, target);
}

pub(crate) fn remove_cached_remote_session(
    ctx: &mut Context<AppRoot>,
    session_name: &str,
    target: &crate::session::remote::RemoteTarget,
) {
    ctx.state
        .remote
        .live_sessions
        .retain(|row| row.name != session_name || row.remote_target.as_ref() != Some(target));
    let Some(mut sessions) =
        crate::session::host_sessions_for(&ctx.state.remote.session_cache, target)
            .map(|sessions| sessions.to_vec())
    else {
        return;
    };
    let old_len = sessions.len();
    sessions.retain(|session| session.name != session_name);
    if sessions.len() != old_len {
        crate::session::record_host_sessions(target, sessions.clone());
        crate::session::set_cached_host_sessions(
            &mut ctx.state.remote.session_cache,
            target,
            sessions,
        );
    }
}

/// Disconnect this client's attachment for the selected session, leaving its server running.
/// Targets a session retained in the background: its client connection is dropped and the
/// attachment is discarded, but the server (and any other clients) keep going. The current session
/// is left alone — disconnecting it is Kill (`Ctrl+K`) or leaving the client — and a merely-running
/// session we do not hold an attachment to has nothing to disconnect.
pub(crate) fn disconnect_selected_attachment(ctx: &mut Context<AppRoot>) -> Update {
    clear_pending_session_arms(ctx);
    let Some(picker) = ctx.state.session_picker.as_ref() else {
        return Update::full();
    };
    let Some((_, entry)) = picker.selected_entry() else {
        return Update::full();
    };
    let entry = entry.clone();
    disconnect_discovered_attachment(ctx, entry)
}

pub(crate) fn disconnect_discovered_attachment(
    ctx: &mut Context<AppRoot>,
    entry: DiscoveredSession,
) -> Update {
    if ctx.state.remote.session_is_killing(&entry)
        || !session_row_can_disconnect(&ctx.state, &entry)
    {
        return Update::none();
    }
    let Some(id) = ctx
        .state
        .parked_attachment_id(&entry.name, entry.remote_target.as_ref())
    else {
        return Update::none();
    };
    if let Some(attachment) = super::attach::remove_parked(ctx, id)
        && let Some(client) = attachment.session_client.as_ref()
    {
        client.detach();
    }
    if ctx.state.show_session_picker {
        refresh_session_picker(ctx)
    } else {
        Update::full()
    }
}

/// Disconnect the client from a remote host: close every attachment (current and retained) to the
/// browsing tab's host, leaving the remote servers running. A host-wide sibling of
/// [`disconnect_selected_attachment`]; if the current session lives on that host the UI lands on the
/// session picker or launcher. Non-destructive - the remote sessions can be reattached later.
pub(crate) fn disconnect_selected_host(ctx: &mut Context<AppRoot>) -> Update {
    clear_pending_session_arms(ctx);
    let Some(target) = session_picker_disconnect_target(&ctx.state).cloned() else {
        return Update::none();
    };
    if !host_can_disconnect(&ctx.state, &target) {
        return Update::none();
    }
    disconnect_host(ctx, &target)
}

pub(crate) fn shutdown_discovered_session(
    entry: &DiscoveredSession,
    remote_config: &crate::config::RemoteConfig,
) -> std::io::Result<()> {
    if crate::session::naming::is_shared_target(&entry.name) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("cannot kill another user's session `{}`", entry.name),
        ));
    }
    if let Some(target) = &entry.remote_target {
        return match crate::session::remote::kill_remote_session(target, &entry.name, remote_config)
        {
            // Already gone, which is what a kill is for. A local kill reports the same.
            Err(message)
                if crate::session::remote::reports_session_not_found(&message, &entry.name) =>
            {
                Ok(())
            }
            result => result.map_err(std::io::Error::other),
        };
    }
    if session_row_is_restorable(entry) {
        return crate::session::server::delete_snapshot(&entry.name);
    }
    shutdown_session(&entry.name)
}

/// Make way for a restart. A named session keeps its deployments. A remote one is restarted on its
/// host, and attaching then finds it running. A temporary session is replaced under a new name, so
/// it really does end.
fn stop_discovered_session_for_restart(
    entry: &DiscoveredSession,
    remote_config: &crate::config::RemoteConfig,
) -> std::io::Result<()> {
    if crate::session::naming::is_shared_target(&entry.name) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("cannot restart another user's session `{}`", entry.name),
        ));
    }
    if entry.ephemeral {
        return shutdown_discovered_session(entry, remote_config);
    }
    // A server this build cannot speak to is upgraded rather than restarted: the same restart from
    // its snapshot, except that a session on a *newer* rozi is refused instead of downgraded.
    if entry.status == crate::session::discovery::DiscoveredSessionStatus::Unknown {
        return upgrade_discovered_session(entry, remote_config);
    }
    if let Some(target) = &entry.remote_target {
        return crate::session::remote::restart_remote_session(
            target,
            &entry.name,
            true,
            remote_config,
        )
        .map(|_| ())
        .map_err(std::io::Error::other);
    }
    // The row may be out of date. With no server to replace there is nothing to restart, and
    // attaching would restore the session's snapshot rather than give it fresh panes.
    match crate::session::server::stop_named_session_for_restart(&entry.name)? {
        None => Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("Session `{}` is not running", entry.name),
        )),
        // The attach that follows starts the session from whatever snapshot is left. A server
        // stopped by its process still left one, which a restart with fresh panes must not reopen.
        Some(crate::session::server::StoppedForRestart::Stopped) => {
            crate::session::server::discard_snapshot_for_restart(&entry.name)
        }
        // Restored on purpose: the work in an incompatible server survives only in its snapshot.
        Some(crate::session::server::StoppedForRestart::Incompatible) => Ok(()),
    }
}

/// Stop an incompatible session's server so the attach that follows reopens it on this build from
/// its snapshot. A remote one is upgraded by its host's rozi, which then runs it again itself.
fn upgrade_discovered_session(
    entry: &DiscoveredSession,
    remote_config: &crate::config::RemoteConfig,
) -> std::io::Result<()> {
    if crate::session::naming::is_shared_target(&entry.name) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("cannot upgrade another user's session `{}`", entry.name),
        ));
    }
    if let Some(target) = &entry.remote_target {
        return crate::session::remote::upgrade_remote_session(target, &entry.name, remote_config)
            .map(|_| ())
            .map_err(std::io::Error::other);
    }
    if crate::session::server::stop_named_session_for_upgrade(&entry.name)? {
        Ok(())
    } else {
        Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("Session `{}` is not running", entry.name),
        ))
    }
}

pub(crate) fn shutdown_session(name: &str) -> std::io::Result<()> {
    crate::session::server::shutdown_named_session(name)
}
