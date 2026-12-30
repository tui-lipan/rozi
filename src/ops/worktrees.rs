//! Worktree picker actions. Paths received from a remote server remain opaque strings here.

use tui_lipan::prelude::*;

use crate::git::worktrees::BranchOutcome;
use crate::session::discovery::DiscoveredSession;
use crate::session::protocol::{WorktreeRequest, WorktreeResult};
use crate::state::{
    PendingWorktreeRemove, PendingWorktreeRemoveKind, WorktreeFormField, WorktreeFormState,
    WorktreeOperation, WorktreeOperationKind, WorktreePickerState,
};
use crate::{AppRoot, Msg};

pub(crate) fn request_id(ctx: &mut Context<AppRoot>) -> u64 {
    let id = ctx.state.next_worktree_request_id;
    ctx.state.next_worktree_request_id = id.wrapping_add(1).max(1);
    id
}

fn writable(ctx: &Context<AppRoot>) -> bool {
    ctx.state
        .current()
        .shared
        .as_ref()
        .is_none_or(|shared| !shared.read_only)
}

/// Start a create, remove, or unlock on the current session's host. It runs once every operation
/// started before it has finished, so the user can go on to the next one without waiting.
fn enqueue(
    ctx: &mut Context<AppRoot>,
    cwd: String,
    kind: WorktreeOperationKind,
    open_when_done: bool,
    request: WorktreeRequest,
) -> Update {
    let Some(client) = ctx.state.current().session_client.clone() else {
        return Update::none();
    };
    let operation = WorktreeOperation {
        request_id: request_id(ctx),
        epoch: ctx.state.runtime_epoch,
        connection: client.connection_token(),
        cwd,
        kind,
        queued: Some(request),
        open_when_done,
    };
    ctx.state.worktree_operations.push_back(operation);
    advance_operations(ctx);
    Update::full()
}

/// Send the oldest operation if it is still waiting. One whose attachment has gone, or has
/// reconnected, can never be answered: its Git work may still have finished on the host, so it is
/// retired with a note to look, rather than holding back every later operation. Returns whether
/// any was retired.
pub(crate) fn advance_operations(ctx: &mut Context<AppRoot>) -> bool {
    let mut retired = false;
    while let Some(operation) = ctx.state.worktree_operations.front() {
        if ctx.state.worktree_operation_reachable(operation) {
            let client = ctx
                .state
                .worktree_operation_attachment(operation)
                .and_then(|attachment| attachment.session_client.clone());
            if let Some(operation) = ctx.state.worktree_operations.front_mut()
                && let Some(request) = operation.queued.take()
                && let Some(client) = client
            {
                client.worktree(operation.request_id, request);
            }
            break;
        }
        let Some(operation) = ctx.state.worktree_operations.pop_front() else {
            break;
        };
        retired = true;
        let what = match operation.kind {
            WorktreeOperationKind::Create { branch } => format!("creating `{branch}`"),
            WorktreeOperationKind::Remove { path, .. } => format!("removing {path}"),
            WorktreeOperationKind::Unlock { path } => format!("unlocking {path}"),
        };
        crate::pane::pty_events::notify_info(
            ctx,
            if operation.queued.is_some() {
                format!("Lost the session before {what}")
            } else {
                format!("Lost the session that was {what}; refresh Worktrees to see the result")
            },
        );
    }
    retired
}

/// Whether the picker's selected checkout is being removed, or is queued to be.
fn selected_removing(state: &crate::state::State) -> bool {
    state.worktree_picker.as_ref().is_some_and(|picker| {
        picker
            .selected_entry()
            .is_some_and(|tree| state.worktree_removing(&tree.path, picker.target.as_ref()))
    })
}

/// Whether the picker's selected checkout has a removal or an unlock running or queued.
fn selected_changing(state: &crate::state::State) -> bool {
    state.worktree_picker.as_ref().is_some_and(|picker| {
        picker
            .selected_entry()
            .is_some_and(|tree| state.worktree_changing(&tree.path, picker.target.as_ref()))
    })
}

/// The repository Worktrees acts on: the focused pane's project root, on the session's host.
///
/// A pane whose shell has moved to a nested SSH host is refused: the session server cannot run
/// Git there.
pub(crate) fn repository_scope(
    state: &crate::state::State,
) -> std::result::Result<(String, Option<crate::session::remote::RemoteTarget>), &'static str> {
    repository_scope_ref(state).map(|(cwd, target)| (cwd.to_string(), target.cloned()))
}

/// Whether the focused pane's repository is not known *yet*, as opposed to known to be absent: no
/// session is connected, an attach has not delivered its panes, or the pane has not reported where
/// it is. A session that has just opened passes through this for a moment before its first pane
/// reports.
///
/// No focused pane on an attached session is an answer, not a gap: closing the last pane leaves
/// no repository to list, and holding the previous one would show checkouts nothing points at.
pub(crate) fn repository_scope_pending(state: &crate::state::State) -> bool {
    if state.current().session_client.is_none() {
        return true;
    }
    let Some(pane) = state
        .focused_pane()
        .and_then(|id| crate::pane::lifecycle::find_pane(state, id))
    else {
        return state.current().pending_session_attach.is_some();
    };
    pane.terminal.cwd.is_none() || pane.terminal.runtime_sequence == 0
}

/// [`repository_scope`] by borrow, for the checks that run after every message.
pub(crate) fn repository_scope_ref(
    state: &crate::state::State,
) -> std::result::Result<(&str, Option<&crate::session::remote::RemoteTarget>), &'static str> {
    let pane = state
        .focused_pane()
        .and_then(|id| crate::pane::lifecycle::find_pane(state, id))
        .ok_or("Focus a pane in a Git repository")?;
    if pane.terminal.cwd_host.is_some() {
        return Err("Pane is on a nested remote host");
    }
    let cwd = pane
        .terminal
        .project_root
        .as_deref()
        .ok_or("Not in a Git repository")?;
    if state.current().session_client.is_none() {
        return Err("Attach to a session first");
    }
    Ok((cwd, state.current().remote_target.as_ref()))
}

fn repository_display_root(state: &crate::state::State, cwd: &str) -> String {
    state
        .focused_pane()
        .and_then(|id| crate::pane::lifecycle::find_pane(state, id))
        .filter(|pane| pane.terminal.project_root.as_deref() == Some(cwd))
        .and_then(|pane| pane.terminal.repository.clone())
        .unwrap_or_else(|| cwd.to_string())
}

pub(crate) fn open(ctx: &mut Context<AppRoot>) -> Update {
    let (cwd, target) = match repository_scope(&ctx.state) {
        Ok(scope) => scope,
        Err(reason) => {
            crate::pane::pty_events::notify_error(ctx, "Worktrees unavailable", reason);
            return Update::full();
        }
    };
    let Some(client) = ctx.state.current().session_client.clone() else {
        return Update::none();
    };
    advance_operations(ctx);
    let mut picker = WorktreePickerState::new(cwd.clone(), target.clone());
    picker.repository = repository_display_root(&ctx.state, &cwd);
    picker.statuses = ctx.state.worktree_statuses.get(target.as_ref(), &cwd);
    // Open with the last list for this repository and refresh it in place: Git answers quickly,
    // but an empty "loading" frame that then grows into the real list reads as a delay.
    if let Some(cached) = ctx
        .state
        .worktree_lists
        .get_repository(target.as_ref(), &cwd)
    {
        picker.entries = cached.to_vec();
        picker.selected = cached.iter().position(|tree| tree.path == cwd).unwrap_or(0);
    }
    picker.sessions = crate::ops::session::discovery::immediate_picker_rows(ctx)
        .into_iter()
        .filter(|row| !row.ephemeral && row.remote_target == target)
        .collect();
    let id = request_id(ctx);
    picker.pending_list = Some(id);
    ctx.state.sidebar.pending_row_close = None;
    ctx.state.worktree_picker = Some(picker);
    ctx.state.show_palette = false;
    ctx.state.mode = crate::state::Mode::Normal;
    crate::ops::focus::request_worktree_picker_focus(ctx);
    client.worktree(id, WorktreeRequest::List { cwd });
    request_status(ctx, false);
    Update::full()
}

pub(crate) fn close(ctx: &mut Context<AppRoot>) -> Update {
    ctx.state.worktree_picker = None;
    crate::ops::focus::request_current_pane_focus(ctx);
    Update::full()
}

pub(crate) fn query_changed(ctx: &mut Context<AppRoot>, query: String) -> Update {
    if let Some(picker) = ctx.state.worktree_picker.as_mut() {
        picker.input.set_text(query.clone());
        picker.input.set_cursor(query.len());
        picker.input.set_anchor(None);
        picker.selected = 0;
        picker.pending_remove = None;
    }
    Update::full()
}

pub(crate) fn select(ctx: &mut Context<AppRoot>, index: usize) -> Update {
    // The palette reports its selection again as it redraws; only a move disarms a removal.
    if let Some(picker) = ctx.state.worktree_picker.as_mut()
        && picker.selected != index
    {
        picker.selected = index;
        picker.pending_remove = None;
    }
    Update::full()
}

pub(crate) fn refresh(ctx: &mut Context<AppRoot>) -> Update {
    if let Some(picker) = ctx.state.worktree_picker.as_mut() {
        picker.pending_remove = None;
    }
    relist(ctx)
}

/// Ask for the picker's list and statuses again. Unlike a manual refresh, a removal the user has
/// armed on another row meanwhile stays armed.
fn relist(ctx: &mut Context<AppRoot>) -> Update {
    let Some((client, cwd)) = ctx.state.worktree_picker.as_ref().and_then(|picker| {
        Some((
            ctx.state.current().session_client.clone()?,
            picker.cwd.clone(),
        ))
    }) else {
        return Update::none();
    };
    if ctx
        .state
        .worktree_picker
        .as_ref()
        .is_some_and(|picker| picker.pending_list.is_some())
    {
        request_status(ctx, true);
        return Update::none();
    }
    let id = request_id(ctx);
    if let Some(picker) = ctx.state.worktree_picker.as_mut() {
        picker.list_refresh = Default::default();
        picker.status_refresh = Default::default();
        picker.pending_list = Some(id);
        picker.error = None;
    }
    client.worktree(id, WorktreeRequest::List { cwd });
    request_status(ctx, true);
    Update::full()
}

fn request_status(ctx: &mut Context<AppRoot>, refresh: bool) {
    let Some(picker) = ctx.state.worktree_picker.as_mut() else {
        return;
    };
    if picker.standalone_form {
        return;
    }
    if picker.pending_status.is_some() {
        picker.forced_status_refresh |= refresh;
        return;
    }
    let cwd = picker.cwd.clone();
    let target = picker.target.clone();
    let Some(client) = ctx.state.current().session_client.clone() else {
        return;
    };
    let shared = &ctx.state.sidebar.worktrees;
    let pending = shared
        .source
        .as_ref()
        .filter(|(host, root)| {
            *host == target && (*root == cwd || shared.entries.iter().any(|tree| tree.path == cwd))
        })
        .and(shared.pending_status);
    let id = pending.unwrap_or_else(|| request_id(ctx));
    let picker = ctx.state.worktree_picker.as_mut().unwrap();
    picker.pending_status = Some(id);
    picker.forced_status_refresh = refresh && pending.is_some();
    if pending.is_none() {
        client.worktree(id, WorktreeRequest::Status { cwd, refresh });
    }
}

fn reads_visible(ctx: &Context<AppRoot>) -> bool {
    ctx.state
        .worktree_picker
        .as_ref()
        .is_some_and(|picker| !picker.standalone_form)
        || crate::update::sidebar::worktrees::worktrees_active(ctx)
}

pub(crate) fn ensure_tick(ctx: &mut Context<AppRoot>) {
    if !ctx.state.worktree_tick_armed
        && (reads_visible(ctx) || !ctx.state.worktree_operations.is_empty())
        && let Some(link) = ctx.state.command_link.as_ref()
    {
        ctx.state.worktree_tick_armed = true;
        link.send(Msg::WorktreeTick);
    }
}

pub(crate) fn tick(ctx: &mut Context<AppRoot>) -> Update {
    // A queued operation must not wait on a session that went away while nothing was looking.
    let retired = advance_operations(ctx);
    if !reads_visible(ctx) && ctx.state.worktree_operations.is_empty() {
        ctx.state.worktree_tick_armed = false;
        return if retired {
            Update::full()
        } else {
            Update::none()
        };
    }
    if ctx.state.worktree_picker.as_ref().is_some_and(|picker| {
        !picker.standalone_form && picker.list_refresh.ready() && picker.pending_list.is_none()
    }) {
        // Retry only reads: never replay a create, remove, or unlock.
        if let Some(client) = ctx.state.current().session_client.clone() {
            let id = request_id(ctx);
            let picker = ctx.state.worktree_picker.as_mut().unwrap();
            picker.pending_list = Some(id);
            client.worktree(
                id,
                WorktreeRequest::List {
                    cwd: picker.cwd.clone(),
                },
            );
        }
    }
    if ctx
        .state
        .worktree_picker
        .as_ref()
        .is_some_and(|picker| picker.status_refresh.ready())
    {
        request_status(ctx, false);
    }
    if crate::update::sidebar::worktrees::worktrees_active(ctx) {
        let listing = &ctx.state.sidebar.worktrees;
        if (listing.list_refresh.ready() && listing.pending.is_none())
            || (listing.status_refresh.ready() && listing.pending_status.is_none())
        {
            crate::update::sidebar::worktrees::request_list(ctx);
        }
    }
    let again = ctx
        .link()
        .command_after(std::time::Duration::from_secs(1), |link| {
            link.send(Msg::WorktreeTick)
        });
    if retired {
        Update::full_with_command(again)
    } else {
        Update::command_only(again)
    }
}

pub(crate) fn copy_path(ctx: &mut Context<AppRoot>) -> Update {
    let Some(path) = ctx
        .state
        .worktree_picker
        .as_ref()
        .and_then(WorktreePickerState::selected_entry)
        .map(|tree| tree.path.clone())
    else {
        return Update::none();
    };
    match ctx.clipboard().copy(&path) {
        Ok(()) => crate::pane::pty_events::notify_info(ctx, "Copied worktree path"),
        Err(error) => crate::pane::pty_events::notify_error(ctx, "Copy failed", error.to_string()),
    };
    Update::full()
}

/// Sessions among `sessions` that record the checkout at `path` on `target` as their origin.
fn sessions_for_checkout(
    sessions: &[DiscoveredSession],
    target: Option<&crate::session::remote::RemoteTarget>,
    path: &str,
) -> Vec<DiscoveredSession> {
    sessions
        .iter()
        .filter(|row| {
            row.remote_target.as_ref() == target
                && row
                    .origin
                    .worktree
                    .as_ref()
                    .is_some_and(|tree| tree.path == path)
        })
        .cloned()
        .collect()
}

fn new_session_name(
    ctx: &Context<AppRoot>,
    branch: Option<&str>,
    path: &str,
    target: Option<&crate::session::remote::RemoteTarget>,
    known: &[DiscoveredSession],
) -> String {
    let base = crate::session::worktrees::session_name_base(branch, path);
    crate::session::worktrees::unused_session_name(&base, |name| {
        known.iter().any(|row| row.name == name)
            || crate::ops::session::lifecycle::session_name_already_running(ctx, name, target)
    })
    .unwrap_or_else(|| format!("{base}-{}", ctx.state.next_worktree_request_id))
}

/// Open a checkout: switch to the one session recording it as its origin, let the user choose
/// among several, or create a named session whose first shell starts in it.
///
/// `known` is the discovered sessions to match against and avoid names from; `checkouts` are the
/// repository's worktrees, which a `[worktrees] profile` is rebased from. Whatever overlay led
/// here is closed first.
fn enter_checkout(
    ctx: &mut Context<AppRoot>,
    tree: crate::git::worktrees::WorktreeInfo,
    target: Option<crate::session::remote::RemoteTarget>,
    mut checkouts: Vec<String>,
    known: Vec<DiscoveredSession>,
) -> Update {
    ctx.state.worktree_picker = None;
    let mut matches = sessions_for_checkout(&known, target.as_ref(), &tree.path);
    if matches.len() == 1 {
        return crate::ops::session::activate_discovered_session(ctx, matches.remove(0));
    }
    if matches.len() > 1 {
        ctx.state.session_picker =
            Some(crate::state::SessionPickerState::new(matches).on_tab(target));
        ctx.state.show_session_picker = true;
        crate::ops::focus::request_session_picker_focus(ctx);
        return Update::full();
    }
    let name = new_session_name(
        ctx,
        tree.branch.as_deref(),
        &tree.path,
        target.as_ref(),
        &known,
    );
    if !checkouts.contains(&tree.path) {
        checkouts.push(tree.path.clone());
    }
    crate::ops::session::open::open_named_target(
        ctx,
        name,
        crate::ops::session::open::OpenNamedIntent::CreateInWorktree {
            path: tree.path,
            checkouts,
        },
        target,
    )
}

fn enter_tree(ctx: &mut Context<AppRoot>, tree: crate::git::worktrees::WorktreeInfo) -> Update {
    let Some(picker) = ctx.state.worktree_picker.as_ref() else {
        return Update::none();
    };
    let target = picker.target.clone();
    let checkouts = picker
        .entries
        .iter()
        .map(|entry| entry.path.clone())
        .collect();
    let known = picker.sessions.clone();
    enter_checkout(ctx, tree, target, checkouts, known)
}

/// Discovered sessions to match a checkout against, on the host the sidebar lists. Discovery runs
/// here, at the moment of the click, rather than on every refresh of the tab.
fn discovered_sessions(
    ctx: &mut Context<AppRoot>,
    target: Option<&crate::session::remote::RemoteTarget>,
) -> Vec<DiscoveredSession> {
    crate::ops::session::discovery::immediate_picker_rows(ctx)
        .into_iter()
        .filter(|row| !row.ephemeral && row.remote_target.as_ref() == target)
        .collect()
}

/// A checkout row in the Worktrees tab was activated.
pub(crate) fn open_from_sidebar(
    ctx: &mut Context<AppRoot>,
    path: String,
    alternate: bool,
) -> Update {
    let open = ctx.state.config.worktrees.sidebar_open;
    let open = if alternate { open.other() } else { open };
    open_from_sidebar_as(ctx, path, open)
}

pub(crate) fn open_from_sidebar_as(
    ctx: &mut Context<AppRoot>,
    path: String,
    open: crate::config::WorktreeOpen,
) -> Update {
    let listing = &ctx.state.sidebar.worktrees;
    let Some((target, _)) = listing.source.clone() else {
        return Update::none();
    };
    if ctx.state.worktree_removing(&path, target.as_ref()) {
        return Update::none();
    }
    let listing = &ctx.state.sidebar.worktrees;
    let Some(tree) = listing
        .entries
        .iter()
        .find(|tree| tree.path == path)
        .cloned()
    else {
        return Update::none();
    };
    if open == crate::config::WorktreeOpen::Pane {
        return open_pane_from_sidebar(ctx, tree, target);
    }
    let checkouts = listing
        .entries
        .iter()
        .map(|tree| tree.path.clone())
        .collect();
    let known = discovered_sessions(ctx, target.as_ref());
    enter_checkout(ctx, tree, target, checkouts, known)
}

/// Open a shell in a sidebar checkout as a new pane of the current session.
fn open_pane_from_sidebar(
    ctx: &mut Context<AppRoot>,
    tree: crate::git::worktrees::WorktreeInfo,
    target: Option<crate::session::remote::RemoteTarget>,
) -> Update {
    if target != ctx.state.current().remote_target || tree.bare {
        return Update::none();
    }
    if tree.prunable {
        crate::pane::pty_events::notify_error(ctx, "Open failed", "The checkout is missing");
        return Update::full();
    }
    if !can_spawn_pane(&ctx.state) {
        crate::pane::pty_events::notify_error(
            ctx,
            "Open failed",
            "A pane cannot be opened in this session",
        );
        return Update::full();
    }
    spawn_pane_at(ctx, tree.path, None)
}

/// The Worktrees tab's "New worktree" row: the new-worktree form on its own, with no list behind
/// it. Submitting it opens the new checkout once Git has made it.
pub(crate) fn open_form_from_sidebar(ctx: &mut Context<AppRoot>) -> Update {
    if !writable(ctx) {
        crate::pane::pty_events::notify_error(ctx, "Create failed", "Client is read-only");
        return Update::full();
    }
    let Some((_, cwd)) = ctx.state.sidebar.worktrees.source.clone() else {
        return Update::none();
    };
    let target = ctx.state.current().remote_target.clone();
    let mut picker = WorktreePickerState::new(cwd.clone(), target);
    picker.repository = repository_display_root(&ctx.state, &cwd);
    picker.standalone_form = true;
    picker.form = Some(WorktreeFormState::new());
    ctx.state.worktree_picker = Some(picker);
    ctx.state.show_palette = false;
    ctx.state.mode = crate::state::Mode::Normal;
    crate::ops::focus::request_worktree_form_focus(ctx);
    Update::full()
}

pub(crate) fn open_selected(ctx: &mut Context<AppRoot>) -> Update {
    // A session started in a checkout that is being removed would outlive the directory.
    if selected_removing(&ctx.state) {
        return Update::none();
    }
    let tree = ctx
        .state
        .worktree_picker
        .as_ref()
        .and_then(WorktreePickerState::selected_entry)
        .cloned();
    tree.map_or(Update::none(), |tree| enter_tree(ctx, tree))
}

/// Whether this client may add a pane to the session it shows.
pub(crate) fn can_spawn_pane(state: &crate::state::State) -> bool {
    state.is_controller()
        && !state.scratch_visible
        && state.current().session_client.is_some()
        && state
            .current()
            .shared
            .as_ref()
            .is_none_or(|shared| !shared.read_only)
}

pub(crate) fn can_open_pane(state: &crate::state::State) -> bool {
    can_spawn_pane(state)
        && state.worktree_picker.as_ref().is_some_and(|picker| {
            picker.form.is_none()
                && picker.target == state.current().remote_target
                && picker
                    .selected_entry()
                    .is_some_and(|tree| !tree.bare && !tree.prunable)
        })
}

/// Open an ordinary interactive pane in this session; host paths pass unchanged to its server.
pub(crate) fn open_pane(ctx: &mut Context<AppRoot>) -> Update {
    if !can_open_pane(&ctx.state) || selected_removing(&ctx.state) {
        return Update::none();
    }
    let picker = ctx.state.worktree_picker.as_ref().unwrap();
    let path = picker.entries[picker.selected].path.clone();
    spawn_pane_at(ctx, path, None)
}

pub(crate) fn can_open_launcher(state: &crate::state::State) -> bool {
    can_open_pane(state)
        && crate::commands::command_available(crate::input::Action::OpenAgentPane, state)
}

pub(crate) fn open_launcher(ctx: &mut Context<AppRoot>) -> Update {
    if !can_open_launcher(&ctx.state) || selected_removing(&ctx.state) {
        return Update::none();
    }
    let picker = ctx.state.worktree_picker.as_mut().unwrap();
    picker.pending_remove = None;
    let tree = picker.entries[picker.selected].clone();
    crate::ops::context_menu::agents::open_picker_for(ctx, Some(tree))
}

/// A refresh while choosing a launcher could have moved the selection to another checkout.
pub(crate) fn launch_at(
    ctx: &mut Context<AppRoot>,
    tree: crate::git::worktrees::WorktreeInfo,
    launch: crate::pane::launch::PaneLaunch,
) -> Update {
    if !can_open_launcher(&ctx.state)
        || selected_removing(&ctx.state)
        || ctx
            .state
            .worktree_picker
            .as_ref()
            .and_then(WorktreePickerState::selected_entry)
            .is_none_or(|current| current.path != tree.path || current.branch != tree.branch)
    {
        crate::pane::pty_events::notify_error(
            ctx,
            "Open failed",
            "Check the selected worktree and layout control",
        );
        return Update::full();
    }
    spawn_pane_at(ctx, tree.path, Some(launch))
}

/// Spawn an ordinary interactive pane in `path`, a path on the session's host.
fn spawn_pane_at(
    ctx: &mut Context<AppRoot>,
    path: String,
    launch: Option<crate::pane::launch::PaneLaunch>,
) -> Update {
    let workspace = ctx.state.current().active_workspace;
    let source = ctx.state.current().workspaces[workspace].focused_pane;
    ctx.state.worktree_picker = None;
    ctx.state.current_mut().engaged = true;
    crate::pane::lifecycle::spawn_interactive_pane(
        ctx,
        workspace,
        source,
        crate::state::PaneIdentity {
            cwd: Some(path),
            launch,
            ..Default::default()
        },
    )
    .1
}

pub(crate) fn activate(ctx: &mut Context<AppRoot>, index: usize) -> Update {
    select(ctx, index);
    open_selected(ctx)
}

pub(crate) fn open_form(ctx: &mut Context<AppRoot>) -> Update {
    if !writable(ctx) {
        crate::pane::pty_events::notify_error(ctx, "Create failed", "Client is read-only");
        return Update::full();
    }
    if let Some(picker) = ctx.state.worktree_picker.as_mut() {
        picker.form = Some(WorktreeFormState::new());
        crate::ops::focus::request_worktree_form_focus(ctx);
    }
    Update::full()
}

pub(crate) fn branches_open(ctx: &mut Context<AppRoot>) -> Update {
    let Some(client) = ctx.state.current().session_client.clone() else {
        return Update::none();
    };
    let id = request_id(ctx);
    let Some(picker) = ctx.state.worktree_picker.as_mut() else {
        return Update::none();
    };
    let Some(form) = picker.form.as_mut() else {
        return Update::none();
    };
    if form.pending_branches.is_some() {
        return Update::none();
    }
    form.choosing_branch = true;
    form.pending_branches = Some(id);
    form.branch_query.set_text(form.branch.text().to_string());
    form.branch_selected = 0;
    form.error = None;
    client.worktree(
        id,
        WorktreeRequest::Branches {
            cwd: picker.cwd.clone(),
        },
    );
    crate::ops::focus::request_worktree_picker_focus(ctx);
    Update::full()
}

pub(crate) fn branches_close(ctx: &mut Context<AppRoot>) -> Update {
    if let Some(form) = ctx
        .state
        .worktree_picker
        .as_mut()
        .and_then(|picker| picker.form.as_mut())
    {
        form.choosing_branch = false;
        form.pending_branches = None;
        form.error = None;
    }
    crate::ops::focus::request_worktree_form_focus(ctx);
    Update::full()
}

pub(crate) fn branch_query(ctx: &mut Context<AppRoot>, query: String) -> Update {
    if let Some(form) = ctx
        .state
        .worktree_picker
        .as_mut()
        .and_then(|picker| picker.form.as_mut())
    {
        form.branch_query.set_text(query);
        form.branch_selected = 0;
    }
    Update::full()
}

pub(crate) fn branch_select(ctx: &mut Context<AppRoot>, index: usize) -> Update {
    if let Some(form) = ctx
        .state
        .worktree_picker
        .as_mut()
        .and_then(|picker| picker.form.as_mut())
    {
        form.branch_selected = index;
    }
    Update::full()
}

pub(crate) fn branch_activate(ctx: &mut Context<AppRoot>, index: usize) -> Update {
    let Some(form) = ctx
        .state
        .worktree_picker
        .as_mut()
        .and_then(|picker| picker.form.as_mut())
    else {
        return Update::none();
    };
    let branch = if index == form.branches.len() {
        let name = form.branch_query.text().trim();
        if name.is_empty() || form.branches.iter().any(|branch| branch.name == name) {
            return Update::none();
        }
        name.to_string()
    } else {
        let Some(branch) = form.branches.get(index) else {
            return Update::none();
        };
        if branch.checkout.is_some() {
            return Update::none();
        }
        branch.name.clone()
    };
    form.branch.set_text(branch);
    form.preview_revision = form.preview_revision.wrapping_add(1);
    let revision = form.preview_revision;
    branches_close(ctx);
    // Selecting an existing branch previews the same default path as typing its name.
    preview_tick(ctx, ctx.state.runtime_epoch, revision);
    Update::full()
}

pub(crate) fn close_form(ctx: &mut Context<AppRoot>) -> Update {
    if ctx
        .state
        .worktree_picker
        .as_ref()
        .is_some_and(|picker| picker.standalone_form)
    {
        return close(ctx);
    }
    if let Some(picker) = ctx.state.worktree_picker.as_mut() {
        picker.form = None;
    }
    crate::ops::focus::request_worktree_picker_focus(ctx);
    Update::full()
}

pub(crate) fn form_changed(
    ctx: &mut Context<AppRoot>,
    field: WorktreeFormField,
    event: InputEvent,
) -> Update {
    let Some(form) = ctx
        .state
        .worktree_picker
        .as_mut()
        .and_then(|picker| picker.form.as_mut())
    else {
        return Update::none();
    };
    form.focus = field;
    event.apply_to(form.input_mut(field));
    form.error = None;
    if field == WorktreeFormField::Path {
        form.path_edited = true;
        // The warning described the previewed path, not this one; a create still reports it.
        form.unignored = None;
    }
    if field == WorktreeFormField::Branch && !form.path_edited {
        form.preview_revision = form.preview_revision.wrapping_add(1);
        form.pending_preview = None;
        let revision = form.preview_revision;
        let epoch = ctx.state.runtime_epoch;
        return Update::full_with_command(ctx.link().command_after(
            std::time::Duration::from_millis(250),
            move |link: CommandLink<Msg>| {
                link.send(Msg::WorktreePreviewTick { epoch, revision });
            },
        ));
    }
    Update::full()
}

pub(crate) fn form_cycle(ctx: &mut Context<AppRoot>, forward: bool) -> Update {
    if let Some(form) = ctx
        .state
        .worktree_picker
        .as_mut()
        .and_then(|picker| picker.form.as_mut())
    {
        form.cycle_focus(forward);
        crate::ops::focus::request_worktree_form_focus(ctx);
    }
    Update::full()
}

pub(crate) fn preview_tick(ctx: &mut Context<AppRoot>, epoch: u64, revision: u64) -> Update {
    if epoch != ctx.state.runtime_epoch {
        return Update::none();
    }
    let Some((cwd, branch)) = ctx.state.worktree_picker.as_ref().and_then(|picker| {
        let form = picker.form.as_ref()?;
        (form.preview_revision == revision
            && !form.path_edited
            && !form.branch.text().trim().is_empty())
        .then(|| (picker.cwd.clone(), form.branch.text().trim().to_string()))
    }) else {
        return Update::none();
    };
    let Some(client) = ctx.state.current().session_client.clone() else {
        return Update::none();
    };
    let id = request_id(ctx);
    if let Some(form) = ctx
        .state
        .worktree_picker
        .as_mut()
        .and_then(|picker| picker.form.as_mut())
    {
        form.pending_preview = Some(id);
    }
    client.worktree(id, WorktreeRequest::Preview { cwd, branch });
    Update::none()
}

pub(crate) fn submit_form(ctx: &mut Context<AppRoot>) -> Update {
    if !writable(ctx) {
        return Update::none();
    }
    let Some((cwd, branch, base, path)) = ctx.state.worktree_picker.as_ref().and_then(|picker| {
        let form = picker.form.as_ref()?;
        Some((
            picker.cwd.clone(),
            form.branch.text().trim().to_string(),
            form.base.text().trim().to_string(),
            form.path.text().trim().to_string(),
        ))
    }) else {
        return Update::none();
    };
    if branch.is_empty() || base.is_empty() {
        if let Some(form) = ctx
            .state
            .worktree_picker
            .as_mut()
            .and_then(|picker| picker.form.as_mut())
        {
            form.error = Some("Branch and base are required".into());
        }
        return Update::full();
    }
    if ctx.state.current().session_client.is_none() {
        return Update::none();
    }
    let standalone = ctx
        .state
        .worktree_picker
        .as_ref()
        .is_some_and(|picker| picker.standalone_form);
    if standalone {
        // Nothing stays open for the result: the Worktrees tab shows the checkout being created,
        // and its session opens when Git is done.
        ctx.state.worktree_picker = None;
        crate::ops::focus::request_current_pane_focus(ctx);
    } else {
        if let Some(picker) = ctx.state.worktree_picker.as_mut() {
            picker.form = None;
        }
        crate::ops::focus::request_worktree_picker_focus(ctx);
    }
    enqueue(
        ctx,
        cwd.clone(),
        WorktreeOperationKind::Create {
            branch: branch.clone(),
        },
        standalone,
        WorktreeRequest::Create {
            cwd,
            branch,
            base,
            path: (!path.is_empty()).then_some(path),
        },
    )
}

/// Show the files at risk when returning to a skipped row, even if the
/// original toast expired while the rest of the queue ran.
pub(crate) fn remind_removal_warning(ctx: &mut Context<AppRoot>, path: &str) {
    if let Some(warning) = ctx.state.worktree_warnings.get(path) {
        removal_notice(ctx, path, warning.message.clone());
    }
}

fn removal_notice(ctx: &mut Context<AppRoot>, path: &str, message: String) {
    crate::pane::pty_events::notify_warning(
        ctx,
        format!("Kept {}", crate::state::projects::path_name(path)),
        crate::pane::pty_events::ToastBody::verbatim(message),
    );
}

/// Ctrl+K in the picker. The first press arms, like every other destructive picker action, and
/// the second removes; a stale lock arms as such, so the lift is a step the user sees, and a
/// checkout refused for uncommitted changes or ignored files re-arms as forced.
pub(crate) fn remove_selected(ctx: &mut Context<AppRoot>) -> Update {
    let Some((cwd, tree, armed)) = ctx.state.worktree_picker.as_ref().and_then(|picker| {
        let tree = picker.selected_entry()?.clone();
        let armed = picker
            .pending_remove
            .as_ref()
            .filter(|pending| pending.path == tree.path)
            .map(|pending| pending.kind);
        Some((picker.cwd.clone(), tree, armed))
    }) else {
        return Update::none();
    };
    let stale = tree.lock.as_ref().is_some_and(|lock| lock.stale);
    let force = ctx.state.worktree_needs_force(&cwd, &tree);
    let armed = armed.filter(|kind| (*kind == PendingWorktreeRemoveKind::Force) == force);
    // A checkout that cannot be removed skips the arming and goes straight to the refusal toast.
    let removable = tree.linked && !tree.bare && (tree.lock.is_none() || stale);
    if armed.is_none() && removable && writable(ctx) && !selected_changing(&ctx.state) {
        if force {
            remind_removal_warning(ctx, &tree.path);
        }
        if let Some(picker) = ctx.state.worktree_picker.as_mut() {
            picker.pending_remove = Some(PendingWorktreeRemove {
                path: tree.path,
                kind: if force {
                    PendingWorktreeRemoveKind::Force
                } else if stale {
                    PendingWorktreeRemoveKind::StaleLock
                } else {
                    PendingWorktreeRemoveKind::Clean
                },
            });
        }
        return crate::ops::confirm::arm(ctx);
    }
    start_remove(
        ctx,
        cwd,
        tree,
        armed == Some(PendingWorktreeRemoveKind::Force),
    )
}

/// Ctrl+U in the picker: lift the selected checkout's lock, stale or not.
pub(crate) fn unlock_selected(ctx: &mut Context<AppRoot>) -> Update {
    let Some((cwd, tree)) = ctx
        .state
        .worktree_picker
        .as_ref()
        .and_then(|picker| Some((picker.cwd.clone(), picker.selected_entry()?.clone())))
    else {
        return Update::none();
    };
    start_unlock(ctx, cwd, tree)
}

/// A locked checkout's unlock glyph in the Worktrees tab was clicked.
pub(crate) fn unlock_from_sidebar(ctx: &mut Context<AppRoot>, path: String) -> Update {
    let Some((cwd, tree)) = sidebar_checkout(ctx, &path) else {
        return Update::none();
    };
    start_unlock(ctx, cwd, tree)
}

/// The Worktrees tab's checkout at `path`, and the repository it lists, when an action on it would
/// reach that repository's host. While a newly attached session has not reported its repository,
/// the tab keeps the previous one on screen, and an action there would go through the wrong client.
fn sidebar_checkout(
    ctx: &Context<AppRoot>,
    path: &str,
) -> Option<(String, crate::git::worktrees::WorktreeInfo)> {
    if !crate::update::sidebar::worktrees::source_is_current(ctx) {
        return None;
    }
    let listing = &ctx.state.sidebar.worktrees;
    let (_, cwd) = listing.source.as_ref()?;
    let tree = listing.entries.iter().find(|tree| tree.path == path)?;
    Some((cwd.clone(), tree.clone()))
}

/// Ask the session host to lift a checkout's lock, stale or not.
fn start_unlock(
    ctx: &mut Context<AppRoot>,
    cwd: String,
    tree: crate::git::worktrees::WorktreeInfo,
) -> Update {
    if !writable(ctx) {
        crate::pane::pty_events::notify_error(ctx, "Unlock failed", "Client is read-only");
        return Update::full();
    }
    let target = ctx.state.current().remote_target.clone();
    if tree.lock.is_none() || ctx.state.worktree_changing(&tree.path, target.as_ref()) {
        return Update::none();
    }
    if let Some(picker) = ctx.state.worktree_picker.as_mut() {
        picker.pending_remove = None;
    }
    enqueue(
        ctx,
        cwd.clone(),
        WorktreeOperationKind::Unlock {
            path: tree.path.clone(),
        },
        false,
        WorktreeRequest::Unlock {
            cwd,
            path: tree.path,
        },
    )
}

/// A checkout's ✕ in the Worktrees tab was confirmed.
pub(crate) fn remove_from_sidebar(ctx: &mut Context<AppRoot>, path: String, force: bool) -> Update {
    let Some((cwd, tree)) = sidebar_checkout(ctx, &path) else {
        return Update::none();
    };
    start_remove(ctx, cwd, tree, force)
}

/// Ask the session host to remove a linked checkout. The host refuses a checkout any session
/// records as its origin. `force` allows removing uncommitted changes and ignored files, never a
/// lock; a stale lock is lifted on the way, once the host has confirmed for itself that its owner
/// is gone.
fn start_remove(
    ctx: &mut Context<AppRoot>,
    cwd: String,
    tree: crate::git::worktrees::WorktreeInfo,
    force: bool,
) -> Update {
    if !writable(ctx) {
        crate::pane::pty_events::notify_error(ctx, "Remove failed", "Client is read-only");
        return Update::full();
    }
    let target = ctx.state.current().remote_target.clone();
    if ctx.state.worktree_changing(&tree.path, target.as_ref()) {
        return Update::none();
    }
    let stale = tree.lock.as_ref().is_some_and(|lock| lock.stale);
    if !tree.linked || tree.bare {
        crate::pane::pty_events::notify_error(
            ctx,
            "Remove failed",
            "The primary worktree cannot be removed",
        );
        return Update::full();
    }
    if tree.lock.is_some() && !stale {
        crate::pane::pty_events::notify_error(
            ctx,
            "Remove failed",
            "Worktree is locked; unlock it first",
        );
        return Update::full();
    }
    if let Some(picker) = ctx.state.worktree_picker.as_mut() {
        picker.pending_remove = None;
    }
    ctx.state.worktree_warnings.remove(&tree.path);
    let Some(client) = ctx.state.current().session_client.clone() else {
        return Update::none();
    };
    // Older hosts keep the extra confirmation. Never substitute --force for this option.
    let allow_ignored = ctx.state.config.worktrees.skip_ignored_confirmation
        && client.supports(crate::session::protocol::Capability::WorktreeRemoveIgnored);
    // The head is checked by removal itself. Look ahead only when there is
    // other work to wait for, and never delay a mutation for this reply.
    let mut check = None;
    if !force
        && ctx
            .state
            .worktree_operations
            .iter()
            .any(|op| ctx.state.worktree_operation_reachable(op))
        && client.supports(crate::session::protocol::Capability::WorktreeRemovalCheck)
    {
        let id = request_id(ctx);
        client.worktree(
            id,
            WorktreeRequest::CheckRemove {
                allow_ignored,
                cwd: cwd.clone(),
                path: tree.path.clone(),
            },
        );
        check = Some(id);
    }
    let delete_branch = ctx.state.config.worktrees.delete_branch;
    enqueue(
        ctx,
        cwd.clone(),
        WorktreeOperationKind::Remove {
            path: tree.path.clone(),
            force,
            check,
            branch: tree.branch,
            confirm_epoch: ctx.state.confirm_epoch,
        },
        false,
        WorktreeRequest::Remove {
            cwd,
            path: tree.path,
            force,
            unlock_stale: stale,
            allow_ignored,
            delete_branch,
        },
    )
}

fn clear_lock(entries: &mut [crate::git::worktrees::WorktreeInfo], path: &str) {
    if let Some(tree) = entries.iter_mut().find(|tree| tree.path == path) {
        tree.lock = None;
    }
}

pub(crate) fn apply_result(
    ctx: &mut Context<AppRoot>,
    epoch: u64,
    request_id: u64,
    result: WorktreeResult,
) -> Update {
    // A create or remove belongs to the attachment that sent it, which may since have moved to the
    // background: its reply is matched and reported wherever it comes from, or the operation
    // would stay "in progress" forever.
    // Only a positive check for a still waiting removal takes it out of the
    // queue. A late check cannot finish a mutation or affect a retry.
    let warning = matches!(&result, WorktreeResult::RemovalChecked { warning: Some(_) });
    let operation = ctx
        .state
        .worktree_operations
        .iter()
        .position(|op| {
            if op.epoch != epoch {
                return false;
            }
            if op.queued.is_none() {
                return op.request_id == request_id;
            }
            warning
                && matches!(op.kind, WorktreeOperationKind::Remove { check: Some(id), .. } if id == request_id)
                && ctx.state.worktree_operation_reachable(op)
        })
        .and_then(|index| ctx.state.worktree_operations.remove(index));
    if let Some(operation) = operation {
        // The next one starts before this result can switch sessions or return.
        advance_operations(ctx);
        let foreground =
            epoch == ctx.state.runtime_epoch && ctx.state.worktree_operation_reachable(&operation);
        let picker_here = foreground
            && ctx
                .state
                .worktree_picker
                .as_ref()
                .is_some_and(|picker| picker.cwd == operation.cwd);
        let sidebar_here = foreground
            && ctx
                .state
                .sidebar
                .worktrees
                .source
                .as_ref()
                .is_some_and(|(_, cwd)| *cwd == operation.cwd);
        // The listing outlives the tab being on screen; only a visible row stands in for a toast.
        let sidebar_shown =
            sidebar_here && crate::update::sidebar::worktrees::worktrees_active(ctx);
        if sidebar_here && !warning {
            // The checkout list changed on the host; show it without waiting for the next tick.
            crate::update::sidebar::worktrees::request_list(ctx);
        }
        match (operation.kind, result) {
            (
                WorktreeOperationKind::Create { .. },
                WorktreeResult::Created {
                    worktree,
                    unignored,
                },
            ) => {
                if let Some(directory) = unignored {
                    warn_unignored(ctx, &directory);
                }
                // The user has moved on to another create: a form they are filling in, or one
                // already queued. This checkout is announced rather than opened over it.
                let superseded = ctx
                    .state
                    .worktree_picker
                    .as_ref()
                    .is_some_and(|picker| picker.form.is_some())
                    || ctx
                        .state
                        .worktree_operations
                        .iter()
                        .any(|op| matches!(op.kind, WorktreeOperationKind::Create { .. }));
                if picker_here && superseded {
                    relist(ctx);
                } else if picker_here {
                    return enter_tree(ctx, worktree);
                }
                if operation.open_when_done && foreground && !superseded {
                    let target = ctx.state.current().remote_target.clone();
                    let checkouts = ctx
                        .state
                        .worktree_lists
                        .get(target.as_ref(), &operation.cwd)
                        .map(|trees| trees.iter().map(|tree| tree.path.clone()).collect())
                        .unwrap_or_default();
                    let known = discovered_sessions(ctx, target.as_ref());
                    return enter_checkout(ctx, worktree, target, checkouts, known);
                }
                crate::pane::pty_events::notify_path_info(
                    ctx,
                    "Created worktree",
                    worktree.path.clone(),
                    worktree.path,
                );
            }
            (WorktreeOperationKind::Remove { .. }, WorktreeResult::Removed { path, branches }) => {
                // Drop the row now: the list asked for below waits on the host behind whatever
                // operation is queued next, and until then the checkout would look usable.
                if sidebar_here {
                    let listing = &mut ctx.state.sidebar.worktrees;
                    listing.entries.retain(|tree| tree.path != path);
                }
                if picker_here && let Some(picker) = ctx.state.worktree_picker.as_mut() {
                    let selected = picker
                        .entries
                        .get(picker.selected)
                        .map(|tree| tree.path.clone());
                    picker.entries.retain(|tree| tree.path != path);
                    picker.selected = selected
                        .and_then(|path| picker.entries.iter().position(|tree| tree.path == path))
                        .unwrap_or(picker.selected)
                        .min(picker.entries.len().saturating_sub(1));
                }
                for outcome in &branches {
                    if let BranchOutcome::Kept { reason, .. } = outcome {
                        // The branch outlived its checkout, which the list alone does not show.
                        crate::pane::pty_events::notify_info(
                            ctx,
                            format!("Kept {}: {reason}", outcome.subject()),
                        );
                    }
                }
                if picker_here {
                    return relist(ctx);
                }
                // The sidebar row disappearing is the feedback; a toast would repeat it.
                if !sidebar_shown {
                    let deleted: Vec<_> = branches
                        .iter()
                        .filter(|outcome| matches!(outcome, BranchOutcome::Deleted { .. }))
                        .map(BranchOutcome::subject)
                        .collect();
                    let message = if deleted.is_empty() {
                        format!("Removed worktree {path}")
                    } else {
                        format!("Removed worktree {path} and {}", deleted.join(" and "))
                    };
                    crate::pane::pty_events::notify_info(ctx, message);
                }
            }
            (WorktreeOperationKind::Unlock { .. }, WorktreeResult::Unlocked { path }) => {
                // Clear the lock now, as a removal drops its row: until the list asked for above
                // arrives, the row would show the lock again. The row changing is the feedback, so
                // only an unlock nothing on screen shows is announced.
                if sidebar_here {
                    clear_lock(&mut ctx.state.sidebar.worktrees.entries, &path);
                }
                if picker_here {
                    if let Some(picker) = ctx.state.worktree_picker.as_mut() {
                        clear_lock(&mut picker.entries, &path);
                    }
                    return relist(ctx);
                }
                if !sidebar_shown {
                    crate::pane::pty_events::notify_info(
                        ctx,
                        format!("Unlocked worktree `{path}`"),
                    );
                }
            }
            (
                WorktreeOperationKind::Remove {
                    path,
                    force: false,
                    branch,
                    confirm_epoch,
                    ..
                },
                WorktreeResult::RemovalChecked {
                    warning: Some(message),
                }
                | WorktreeResult::Failed { message },
            ) => {
                // Older hosts only report a Git/ignored-file refusal at removal time.
                if !warning && !message.contains("--force") {
                    crate::pane::pty_events::notify_error(ctx, "Remove failed", message);
                    return Update::full();
                }
                let message = message
                    .strip_suffix(". Move them out or use --force")
                    .unwrap_or(&message);
                let latest = confirm_epoch == ctx.state.confirm_epoch;
                // Older rows can show the warning in place, without a stack
                // of toasts covering the row the user is confirming now.
                if latest || !(picker_here || sidebar_shown) {
                    removal_notice(ctx, &path, message.into());
                }
                if foreground {
                    ctx.state.worktree_warnings.insert(
                        path.clone(),
                        crate::state::WorktreeRemovalWarning {
                            message: message.into(),
                            cwd: operation.cwd,
                            branch,
                            connection: operation.connection,
                        },
                    );
                }
                if picker_here && let Some(picker) = ctx.state.worktree_picker.as_mut() {
                    if latest
                        && picker.form.is_none()
                        && picker
                            .selected_entry()
                            .is_some_and(|tree| tree.path == path)
                    {
                        picker.pending_remove = Some(PendingWorktreeRemove {
                            path,
                            kind: PendingWorktreeRemoveKind::Force,
                        });
                        return crate::ops::confirm::arm(ctx);
                    }
                } else if latest && sidebar_shown && ctx.state.worktree_picker.is_none() {
                    ctx.state.sidebar.pending_row_close =
                        Some(crate::state::SidebarClose::Worktree { path, force: true });
                    return crate::ops::confirm::arm(ctx);
                }
            }
            (_, WorktreeResult::Failed { message }) => {
                crate::pane::pty_events::notify_error(ctx, "Worktree operation failed", message);
            }
            _ => {}
        }
        return Update::full();
    }
    // List and preview replies only ever feed what is on screen.
    if epoch != ctx.state.runtime_epoch {
        return Update::none();
    }
    let sidebar_status = ctx.state.sidebar.worktrees.pending_status == Some(request_id);
    let picker_status = ctx
        .state
        .worktree_picker
        .as_ref()
        .is_some_and(|picker| picker.pending_status == Some(request_id));
    if sidebar_status || picker_status {
        let (target, cwd) = if sidebar_status {
            ctx.state.sidebar.worktrees.pending_status = None;
            let Some(source) = ctx.state.sidebar.worktrees.source.clone() else {
                return Update::none();
            };
            source
        } else {
            let picker = ctx.state.worktree_picker.as_mut().unwrap();
            picker.pending_status = None;
            (picker.target.clone(), picker.cwd.clone())
        };
        let mut statuses = match result {
            WorktreeResult::Statuses { statuses } => statuses,
            WorktreeResult::Failed { message } => crate::git::pull_requests::WorktreeStatuses {
                unavailable: true,
                retryable: crate::git::pull_requests::transient_error(&message),
                error: Some(message),
                ..Default::default()
            },
            _ => return Update::none(),
        };
        if statuses.unavailable && statuses.checkouts.is_empty() {
            statuses.checkouts = ctx
                .state
                .worktree_statuses
                .get(target.as_ref(), &cwd)
                .checkouts;
        }
        if let Some(picker) = ctx.state.worktree_picker.as_mut()
            && picker.pending_status == Some(request_id)
        {
            picker.pending_status = None;
        }
        if ctx.state.sidebar.worktrees.pending_status == Some(request_id) {
            ctx.state.sidebar.worktrees.pending_status = None;
        }
        let same_repository = |entries: &[crate::git::worktrees::WorktreeInfo]| {
            entries.iter().any(|tree| tree.path == cwd)
        };
        let mut changed = false;
        if let Some(picker) = ctx.state.worktree_picker.as_mut()
            && picker.target == target
            && (picker.cwd == cwd || same_repository(&picker.entries))
            && picker.pending_status.is_none_or(|id| id <= request_id)
        {
            picker
                .status_refresh
                .completed(statuses.unavailable, statuses.retryable);
            changed |= picker.statuses != statuses;
            picker.statuses = statuses.clone();
        }
        let sidebar = &mut ctx.state.sidebar.worktrees;
        if sidebar.source.as_ref().is_some_and(|(host, root)| {
            *host == target && (*root == cwd || same_repository(&sidebar.entries))
        }) && sidebar.pending_status.is_none_or(|id| id <= request_id)
        {
            sidebar
                .status_refresh
                .completed(statuses.unavailable, statuses.retryable);
            changed |= sidebar.statuses != statuses;
            sidebar.statuses = statuses.clone();
        }
        if changed
            && statuses.unavailable
            && !statuses.retryable
            && let Some(error) = statuses.error.as_deref()
        {
            crate::pane::pty_events::notify_error(ctx, "PR status unavailable", error.to_string());
        }
        ctx.state.worktree_statuses.put(target, cwd, statuses);
        if picker_status
            && ctx
                .state
                .worktree_picker
                .as_ref()
                .is_some_and(|picker| picker.forced_status_refresh)
        {
            request_status(ctx, true);
        }
        return if changed {
            Update::full()
        } else {
            Update::none()
        };
    }
    if ctx.state.sidebar.worktrees.pending == Some(request_id) {
        return crate::update::sidebar::worktrees::listed(ctx, result);
    }
    let Some(picker) = ctx.state.worktree_picker.as_mut() else {
        return Update::none();
    };
    if picker.pending_list == Some(request_id) {
        picker.pending_list = None;
        match result {
            WorktreeResult::Listed { worktrees, .. } => {
                let selected_path = picker
                    .entries
                    .get(picker.selected)
                    .map(|tree| tree.path.clone());
                picker.selected = selected_path
                    .and_then(|path| worktrees.iter().position(|tree| tree.path == path))
                    .unwrap_or_else(|| {
                        if picker.entries.is_empty() {
                            worktrees
                                .iter()
                                .position(|tree| tree.path == picker.cwd)
                                .unwrap_or(0)
                        } else {
                            picker.selected.min(worktrees.len().saturating_sub(1))
                        }
                    });
                picker.entries = worktrees;
                picker.list_refresh.completed(false, false);
                picker.error = None;
                let (target, cwd, list) = (
                    picker.target.clone(),
                    picker.cwd.clone(),
                    picker.entries.clone(),
                );
                ctx.state.refresh_worktree_warnings(&cwd, &list);
                ctx.state.worktree_lists.put(target, cwd, list);
            }
            WorktreeResult::Failed { message } => {
                picker
                    .list_refresh
                    .completed(true, crate::git::pull_requests::transient_error(&message));
                picker.error = Some(message);
            }
            _ => {}
        }
        return Update::full();
    }
    if let Some(form) = picker.form.as_mut()
        && form.pending_branches == Some(request_id)
    {
        form.pending_branches = None;
        match result {
            WorktreeResult::Branches { branches } => {
                form.branches = branches;
                form.error = None;
            }
            WorktreeResult::Failed { message } => form.error = Some(message),
            _ => {}
        }
        return Update::full();
    }
    if let Some(form) = picker.form.as_mut()
        && form.pending_preview == Some(request_id)
    {
        form.pending_preview = None;
        match result {
            WorktreeResult::Previewed { path, unignored } if !form.path_edited => {
                form.path.set_text(path);
                form.unignored = unignored;
            }
            WorktreeResult::Failed { message } => form.error = Some(message),
            _ => {}
        }
        return Update::full();
    }
    if let Some(form) = picker.form.as_mut()
        && form.pending_exclude == Some(request_id)
    {
        form.pending_exclude = None;
        match result {
            WorktreeResult::Excluded { directory } => {
                form.unignored = None;
                crate::pane::pty_events::notify_info(
                    ctx,
                    format!("Added `{directory}/` to .git/info/exclude"),
                );
            }
            WorktreeResult::Failed { message } => form.error = Some(message),
            _ => {}
        }
        return Update::full();
    }
    Update::none()
}

/// A checkout inside the repository that Git does not ignore shows up in `git status` and is swept
/// up by `git add -A`. Said once it exists; the fix stays the user's call.
fn warn_unignored(ctx: &mut Context<AppRoot>, directory: &str) {
    crate::pane::pty_events::notify_warning(
        ctx,
        "Worktree not ignored by Git",
        format!(
            "`{directory}/` shows in git status. Add it to .git/info/exclude with Ctrl+E in New \
             worktree, or `rozi worktrees exclude`."
        ),
    );
}

/// Add the directory the new-worktree form warned about to the repository's `.git/info/exclude`.
/// Only on request: creating a checkout never edits Git's ignore rules by itself.
pub(crate) fn exclude_from_form(ctx: &mut Context<AppRoot>) -> Update {
    if !writable(ctx) {
        crate::pane::pty_events::notify_error(ctx, "Exclude failed", "Client is read-only");
        return Update::full();
    }
    let Some((cwd, directory)) = ctx.state.worktree_picker.as_ref().and_then(|picker| {
        let form = picker.form.as_ref()?;
        Some((picker.cwd.clone(), form.unignored.clone()?))
    }) else {
        return Update::none();
    };
    let Some(client) = ctx.state.current().session_client.clone() else {
        return Update::none();
    };
    let id = request_id(ctx);
    if let Some(form) = ctx
        .state
        .worktree_picker
        .as_mut()
        .and_then(|picker| picker.form.as_mut())
    {
        form.pending_exclude = Some(id);
    }
    client.worktree(id, WorktreeRequest::Exclude { cwd, directory });
    Update::full()
}

#[cfg(test)]
mod tests {
    use tui_lipan::TestBackend;

    use crate::session::client::SessionClient;
    use crate::session::protocol::WorktreeResult;
    use crate::state::{WorktreeOperation, WorktreeOperationKind, WorktreePickerState};
    use crate::{AppRoot, Msg};

    #[test]
    fn refreshed_worktree_lists_keep_the_nearest_visible_selection() {
        crate::test_support::on_large_stack(|| {
            crate::test_support::isolate_user_dirs();
            for (query, selected, removed, expected) in [
                ("", 3, Some(3), Some("keep/c")),
                ("", 4, Some(4), Some("keep/b")),
                ("keep", 3, Some(3), Some("keep/c")),
                ("keep", 4, Some(4), Some("keep/b")),
                ("keep", 3, None, Some("keep/b")),
                ("no matches", 3, Some(3), None),
            ] {
                let mut backend = TestBackend::new(AppRoot::default());
                let mut picker = WorktreePickerState::new("/src/hidden".into(), None);
                picker.entries = ["hidden", "keep/a", "hidden-other", "keep/b", "keep/c"]
                    .into_iter()
                    .map(|branch| crate::git::worktrees::WorktreeInfo {
                        path: format!("/src/{branch}"),
                        branch: Some(branch.into()),
                        detached: false,
                        bare: false,
                        prunable: false,
                        linked: true,
                        lock: None,
                    })
                    .collect();
                picker.selected = selected;
                picker.input.set_text(query);
                picker.pending_list = Some(41);
                let mut refreshed = picker.entries.clone();
                if let Some(index) = removed {
                    refreshed.remove(index);
                } else {
                    refreshed.reverse();
                }
                let state = backend.state_mut();
                state.config.animations.enabled = false;
                state.config.animations.picker = crate::layout::anim::PickerAnimationStyle::Off;
                state.worktree_picker = Some(picker);
                let epoch = state.runtime_epoch;
                backend.render();
                backend
                    .dispatch(Msg::SessionWorktreeResult {
                        epoch,
                        request_id: 41,
                        result: WorktreeResult::Listed {
                            worktrees: refreshed,
                            sessions: Default::default(),
                        },
                    })
                    .unwrap();
                backend.render();
                let picker = backend.state().worktree_picker.as_ref().unwrap();
                assert_eq!(
                    picker
                        .selected_entry()
                        .and_then(|tree| tree.branch.as_deref()),
                    expected,
                    "{query}: {selected}"
                );
                assert!(picker.pending_list.is_none());
            }
        });
    }

    #[test]
    fn hybrid_path_matches_support_open_remove_and_unlock() {
        crate::test_support::on_large_stack(|| {
            use crate::git::worktrees::{WorktreeInfo, WorktreeLock};
            use crate::session::client::ClientOutbound;
            use crate::session::discovery::{DiscoveredSession, DiscoveredSessionStatus};
            use crate::session::origin::{SessionOrigin, WorktreeOrigin};
            use crate::session::protocol::{ClientMessage, WorktreeRequest};
            use tui_lipan::{KeyCode, KeyEvent, KeyMods};

            crate::test_support::isolate_user_dirs();
            for action in ["open", "remove", "unlock"] {
                for query in ["repo feature", "114"] {
                    let mut backend = TestBackend::new(AppRoot::default());
                    let (client, outbound) = SessionClient::test_channel();
                    let state = backend.state_mut();
                    state.config.animations.enabled = false;
                    state.config.animations.picker = crate::layout::anim::PickerAnimationStyle::Off;
                    state.current_mut().session_client = Some(client);
                    let path = "C:\\code\\repo-worktrees\\feature";
                    let mut picker = WorktreePickerState::new("C:\\code\\repo".into(), None);
                    picker.entries.push(WorktreeInfo {
                        path: path.into(),
                        branch: Some("feat/worktrees".into()),
                        detached: false,
                        bare: false,
                        prunable: false,
                        linked: true,
                        lock: (action == "unlock").then(|| WorktreeLock {
                            reason: "review".into(),
                            stale: false,
                        }),
                    });
                    picker.statuses.checkouts.insert(
                        path.into(),
                        crate::git::pull_requests::PullRequestStatus {
                            number: 114,
                            status: crate::git::pull_requests::WorkStatus::Open,
                        },
                    );
                    picker.sessions = ["one", "two"]
                        .into_iter()
                        .map(|name| DiscoveredSession {
                            name: name.into(),
                            origin: SessionOrigin {
                                worktree: Some(WorktreeOrigin { path: path.into() }),
                                ..Default::default()
                            },
                            ephemeral: false,
                            host: None,
                            remote_target: None,
                            status: DiscoveredSessionStatus::Restorable,
                        })
                        .collect();
                    picker.input.set_text(query);
                    state.worktree_picker = Some(picker);
                    backend.render();
                    assert!(
                        backend
                            .capture_frame()
                            .plain_text()
                            .contains("feat/worktrees")
                    );
                    assert!(backend.focus_key(&"rozi-worktree-picker".into()));
                    let key = match action {
                        "open" => KeyEvent::new(KeyCode::Enter, KeyMods::NONE),
                        "remove" => KeyEvent::new(KeyCode::Char('k'), KeyMods::CTRL),
                        _ => KeyEvent::new(KeyCode::Char('u'), KeyMods::CTRL),
                    };
                    backend.send_key(key).unwrap();
                    if action == "open" {
                        assert!(backend.state().worktree_picker.is_none(), "{query}");
                        assert!(backend.state().show_session_picker);
                        assert_eq!(
                            backend
                                .state()
                                .session_picker
                                .as_ref()
                                .unwrap()
                                .entries
                                .len(),
                            2
                        );
                    } else {
                        if action == "remove" {
                            assert_eq!(
                                backend
                                    .state()
                                    .worktree_picker
                                    .as_ref()
                                    .unwrap()
                                    .pending_remove
                                    .as_ref()
                                    .unwrap()
                                    .path,
                                path
                            );
                            backend.send_key(key).unwrap();
                        }
                        let requests: Vec<_> = outbound
                            .try_iter()
                            .filter_map(|message| match message {
                                ClientOutbound::Control(ClientMessage::Worktree {
                                    request,
                                    ..
                                }) => Some(request),
                                _ => None,
                            })
                            .collect();
                        assert!(
                            requests.iter().any(|request| match request {
                                WorktreeRequest::Remove { path: selected, .. } =>
                                    action == "remove" && selected == path,
                                WorktreeRequest::Unlock { path: selected, .. } =>
                                    action == "unlock" && selected == path,
                                _ => false,
                            }),
                            "{action}: {query}: {requests:?}"
                        );
                    }
                }
            }
        });
    }

    #[test]
    fn pane_action_keeps_the_session_and_passes_host_paths_to_its_server() {
        crate::test_support::on_large_stack(|| {
            use crate::session::client::ClientOutbound;
            use crate::session::protocol::ClientMessage;
            use crate::session::remote::RemoteTarget;
            use tui_lipan::core::event::{MouseButton, MouseEvent, MouseKind};
            use tui_lipan::{KeyCode, KeyEvent, KeyMods};

            crate::test_support::isolate_user_dirs();
            for (remote, action) in [
                (false, "pane"),
                (true, "pane"),
                (true, "click"),
                (false, "launcher"),
                (true, "launcher"),
                (true, "replaced"),
            ] {
                let mut backend = TestBackend::new(AppRoot::default());
                let (client, outbound) = SessionClient::test_channel();
                let target = remote.then(|| RemoteTarget::Alias("workbox".into()));
                let path = if remote {
                    "C:\\code\\worktrees\\feature with spaces"
                } else {
                    "/src/repo-worktrees/feature with spaces"
                };
                let state = backend.state_mut();
                state.config.animations.picker = crate::layout::anim::PickerAnimationStyle::Off;
                state.config.animations.enabled = false;
                let current = state.current_mut();
                current.session_client = Some(client);
                current.session_attached = true;
                let mut shared = crate::state::SharedSessionState::new(1);
                shared.controller = Some(1);
                current.shared = Some(shared);
                current.session_name = Some("dev".into());
                current.remote_target = target.clone();
                current.remote_host = remote.then(|| "workbox".into());
                current.active_workspace = 1;
                let mut picker = WorktreePickerState::new("/src/repo".into(), target);
                picker.entries.push(crate::git::worktrees::WorktreeInfo {
                    path: path.into(),
                    branch: Some("feat/worktree-pane".into()),
                    detached: false,
                    bare: false,
                    prunable: false,
                    linked: true,
                    lock: None,
                });
                state.worktree_picker = Some(picker);
                let epoch = state.runtime_epoch;
                backend.render();
                let frame = backend.capture_frame().plain_text();
                assert!(frame.contains("pane Ctrl+Enter"), "{frame}");
                // Optional visual artifact from the same attached-session fixture that
                // verifies the action, rather than a disconnected picker sketch.
                #[cfg(feature = "ui-snapshot")]
                if !remote && let Ok(path) = std::env::var("ROZI_TEST_WORKTREE_PANE_CAPTURE") {
                    let png = backend.capture_ui_snapshot().to_png_default().unwrap();
                    std::fs::write(path, png).unwrap();
                }
                assert!(backend.focus_key(&"rozi-worktree-picker".into()));
                let argv = vec![String::from("codex"), String::from("two words")];
                if matches!(action, "launcher" | "replaced") {
                    assert!(frame.contains("launcher Ctrl+L"), "{frame}");
                    let launcher_key = KeyEvent::new(KeyCode::Char('l'), KeyMods::CTRL);
                    backend.send_key(launcher_key).unwrap();
                    backend.render();
                    assert!(
                        backend
                            .capture_frame()
                            .plain_text()
                            .contains("Launch pane · feat/worktree-pane")
                    );
                    backend
                        .send_key(KeyEvent::new(KeyCode::Esc, KeyMods::NONE))
                        .unwrap();
                    backend.render();
                    assert!(backend.state().launcher_picker.is_none());
                    assert!(backend.state().worktree_picker.is_some());
                    backend.send_key(launcher_key).unwrap();
                    backend.render();
                    let picker = backend.state_mut().launcher_picker.as_mut().unwrap();
                    picker.agents = Some(vec![crate::control::LaunchableAgent {
                        id: "codex".into(),
                        label: "Codex".into(),
                        argv: Some(argv.clone()),
                        command: None,
                    }]);
                    if action == "replaced" {
                        // A pending Git refresh replaced the selected row while the launcher was open.
                        backend
                            .state_mut()
                            .worktree_picker
                            .as_mut()
                            .unwrap()
                            .entries[0]
                            .path = "/src/different".into();
                    }
                    backend.render();
                    backend
                        .send_key(KeyEvent::new(KeyCode::Enter, KeyMods::NONE))
                        .unwrap();
                    if action == "replaced" {
                        assert!(backend.state().worktree_picker.is_some());
                        assert!(!outbound.try_iter().any(|message| matches!(
                            message,
                            ClientOutbound::Control(ClientMessage::SpawnPane { .. })
                        )));
                        continue;
                    }
                } else if action == "click" {
                    let lines = backend.capture_frame().to_fixed_grid_lines();
                    let (y, x) = lines
                        .iter()
                        .enumerate()
                        .rev()
                        .find_map(|(y, line)| {
                            let byte = line.find("pane Ctrl+Enter")?;
                            Some((y as u16, line[..byte].chars().count() as u16))
                        })
                        .unwrap();
                    for kind in [
                        MouseKind::Down(MouseButton::Left),
                        MouseKind::Up(MouseButton::Left),
                    ] {
                        backend
                            .send_mouse(MouseEvent {
                                x,
                                y,
                                kind,
                                mods: KeyMods::NONE,
                            })
                            .unwrap();
                    }
                } else {
                    backend
                        .send_key(KeyEvent::new(KeyCode::Enter, KeyMods::CTRL))
                        .unwrap();
                }
                let state = backend.state();
                assert!(state.worktree_picker.is_none());
                assert_eq!(state.runtime_epoch, epoch);
                assert_eq!(state.current().session_name.as_deref(), Some("dev"));
                assert_eq!(state.current().active_workspace, 1);
                let workspace = &state.current().workspaces[1];
                let pane = workspace.panes.last().unwrap();
                assert_eq!(pane.identity.cwd.as_deref(), Some(path));
                assert_eq!(workspace.focused_pane, Some(pane.id));
                assert!(state.current().engaged);
                let spawns: Vec<_> = outbound
                    .try_iter()
                    .filter_map(|message| match message {
                        ClientOutbound::Control(ClientMessage::SpawnPane {
                            cwd,
                            local,
                            launch,
                            ..
                        }) => Some((cwd, local, launch)),
                        _ => None,
                    })
                    .collect();
                assert_eq!(spawns.len(), 1);
                assert_eq!(spawns[0].0.as_deref(), Some(path));
                assert!(!spawns[0].1);
                let expected = (action == "launcher")
                    .then_some(crate::pane::launch::PaneLaunch::Direct { argv });
                assert_eq!(spawns[0].2, expected);
            }
        });
    }

    #[test]
    fn worktree_panes_require_layout_control_on_the_same_host() {
        crate::test_support::on_large_stack(|| {
            crate::test_support::isolate_user_dirs();
            for denied in [
                "read-only",
                "follower",
                "other-host",
                "bare",
                "prunable",
                "scratch",
            ] {
                let mut backend = TestBackend::new(AppRoot::default());
                let (client, outbound) = SessionClient::test_channel();
                let state = backend.state_mut();
                state.current_mut().session_client = Some(client);
                let mut shared = crate::state::SharedSessionState::new(1);
                shared.controller = Some(if denied == "follower" { 2 } else { 1 });
                shared.read_only = denied == "read-only";
                state.current_mut().shared = Some(shared);
                state.scratch_visible = denied == "scratch";
                let target = (denied == "other-host")
                    .then(|| crate::session::remote::RemoteTarget::Alias("elsewhere".into()));
                let mut picker = WorktreePickerState::new("/src/repo".into(), target);
                picker.entries.push(crate::git::worktrees::WorktreeInfo {
                    path: "/src/worktree".into(),
                    branch: Some("feat/pane".into()),
                    detached: false,
                    bare: denied == "bare",
                    prunable: denied == "prunable",
                    linked: true,
                    lock: None,
                });
                state.worktree_picker = Some(picker);
                let before = state.current().workspaces[0].panes.len();
                backend.dispatch(Msg::WorktreeOpenLauncher).unwrap();
                assert!(backend.state().launcher_picker.is_none(), "{denied}");
                backend.dispatch(Msg::WorktreeOpenPane).unwrap();
                assert_eq!(
                    backend.state().current().workspaces[0].panes.len(),
                    before,
                    "{denied}"
                );
                assert!(backend.state().worktree_picker.is_some(), "{denied}");
                assert!(
                    !outbound.try_iter().any(|message| matches!(
                        message,
                        crate::session::client::ClientOutbound::Control(
                            crate::session::protocol::ClientMessage::SpawnPane { .. }
                        )
                    )),
                    "{denied}"
                );
            }
        });
    }

    /// Start a create on the foreground attachment's connection.
    fn start_create(backend: &mut TestBackend<AppRoot>, client: &SessionClient) -> u64 {
        let state = backend.state_mut();
        state.current_mut().session_client = Some(client.clone());
        state.worktree_operations.push_back(WorktreeOperation {
            request_id: 41,
            epoch: state.runtime_epoch,
            connection: client.connection_token(),
            cwd: "/src/repo".into(),
            kind: WorktreeOperationKind::Create {
                branch: "feat/x".into(),
            },
            queued: None,
            open_when_done: false,
        });
        state.runtime_epoch
    }

    #[test]
    fn a_create_finishing_after_a_session_switch_still_completes() {
        crate::test_support::on_large_stack(|| {
            crate::test_support::isolate_user_dirs();
            let mut backend = TestBackend::new(AppRoot::default());
            let (client, _outbound) = SessionClient::test_channel();
            let origin = start_create(&mut backend, &client);
            {
                // Switching sessions parks the attachment that sent the create.
                let state = backend.state_mut();
                state.park_current(origin, crate::state::Attachment::new());
                state.runtime_epoch = origin + 100;
            }
            let state = backend.state();
            assert!(state.worktree_operation_reachable(&state.worktree_operations[0]));

            backend
                .dispatch(Msg::SessionWorktreeResult {
                    epoch: origin,
                    request_id: 41,
                    result: WorktreeResult::Created {
                        worktree: crate::git::worktrees::WorktreeInfo {
                            path: "/src/repo-worktrees/feat-x".into(),
                            branch: Some("feat/x".into()),
                            detached: false,
                            bare: false,
                            prunable: false,
                            linked: true,
                            lock: None,
                        },
                        unignored: None,
                    },
                })
                .unwrap();
            assert!(
                backend.state().worktree_operations.is_empty(),
                "a background completion must retire the operation"
            );
        });
    }

    /// A create finishing must not close the form the user is filling in for the next one.
    #[test]
    fn a_create_finishing_leaves_a_newer_create_form_open() {
        crate::test_support::on_large_stack(|| {
            use crate::state::WorktreeFormField;
            let (mut backend, outbound) = reads_backend();
            let fill = |backend: &mut TestBackend<AppRoot>, branch: &str| {
                backend.dispatch(Msg::WorktreeNew).unwrap();
                let picker = backend.state_mut().worktree_picker.as_mut().unwrap();
                let form = picker.form.as_mut().unwrap();
                form.input_mut(WorktreeFormField::Branch).set_text(branch);
                form.input_mut(WorktreeFormField::Base).set_text("main");
            };
            fill(&mut backend, "feat/a");
            backend.dispatch(Msg::WorktreeFormSubmit).unwrap();
            let sent = requests(&outbound);
            let (id, _) = sent
                .iter()
                .find(|(_, request)| {
                    matches!(
                        request,
                        crate::session::protocol::WorktreeRequest::Create { .. }
                    )
                })
                .unwrap();
            fill(&mut backend, "feat/b");

            let epoch = backend.state().runtime_epoch;
            let mut created = backend.state().worktree_picker.as_ref().unwrap().entries[0].clone();
            created.path = "/src/repo-worktrees/feat-a".into();
            backend
                .dispatch(Msg::SessionWorktreeResult {
                    epoch,
                    request_id: *id,
                    result: WorktreeResult::Created {
                        worktree: created,
                        unignored: None,
                    },
                })
                .unwrap();
            let state = backend.state();
            assert_eq!(state.runtime_epoch, epoch, "no session was opened");
            let form = state.worktree_picker.as_ref().unwrap().form.as_ref();
            assert_eq!(form.unwrap().branch.text(), "feat/b");
        });
    }

    /// An operation whose attachment reconnected can never be answered. It must not hold back
    /// the ones queued behind it.
    #[test]
    fn an_operation_whose_connection_is_gone_lets_the_queue_move_on() {
        crate::test_support::on_large_stack(|| {
            let (mut backend, outbound) = reads_backend();
            let (sent_on, _old_outbound) = SessionClient::test_channel();
            let state = backend.state_mut();
            state.worktree_operations.push_back(WorktreeOperation {
                request_id: 41,
                epoch: state.runtime_epoch,
                connection: sent_on.connection_token(),
                cwd: "/src/repo".into(),
                kind: WorktreeOperationKind::Create {
                    branch: "feat/x".into(),
                },
                queued: None,
                open_when_done: false,
            });

            backend.dispatch(Msg::WorktreeRemoveSelected).unwrap();
            backend.dispatch(Msg::WorktreeRemoveSelected).unwrap();
            let state = backend.state();
            assert_eq!(state.worktree_operations.len(), 1);
            assert!(matches!(
                requests(&outbound).as_slice(),
                [(_, crate::session::protocol::WorktreeRequest::Remove { .. })]
            ));
        });
    }

    fn reads_backend() -> (
        TestBackend<AppRoot>,
        std::sync::mpsc::Receiver<crate::session::client::ClientOutbound>,
    ) {
        crate::test_support::isolate_user_dirs();
        let mut backend = TestBackend::new(AppRoot::default());
        let (client, outbound) = SessionClient::test_channel();
        let state = backend.state_mut();
        state.config.animations.enabled = false;
        state.config.animations.picker = crate::layout::anim::PickerAnimationStyle::Off;
        state.current_mut().session_client = Some(client);
        let pane = state.focused_pane().unwrap();
        let terminal = &mut crate::pane::lifecycle::find_pane_mut(state, pane)
            .unwrap()
            .terminal;
        terminal.cwd = Some("/src/repo".into());
        terminal.project_root = Some("/src/repo".into());
        terminal.runtime_sequence = 1;
        let mut picker = WorktreePickerState::new("/src/repo".into(), None);
        picker.entries = vec![crate::git::worktrees::WorktreeInfo {
            path: "/src/repo-worktrees/feat".into(),
            branch: Some("feat".into()),
            linked: true,
            bare: false,
            detached: false,
            prunable: false,
            lock: None,
        }];
        state.worktree_picker = Some(picker);
        (backend, outbound)
    }

    fn requests(
        outbound: &std::sync::mpsc::Receiver<crate::session::client::ClientOutbound>,
    ) -> Vec<(u64, crate::session::protocol::WorktreeRequest)> {
        outbound
            .try_iter()
            .filter_map(|message| match message {
                crate::session::client::ClientOutbound::Control(
                    crate::session::protocol::ClientMessage::Worktree {
                        request_id,
                        request,
                    },
                ) => Some((request_id, request)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn manual_status_refreshes_coalesce_and_run_after_pending_lookup() {
        crate::test_support::on_large_stack(|| {
            use crate::session::protocol::WorktreeRequest;
            for failed in [false, true] {
                for (list_pending, sidebar_pending) in [(false, false), (true, false), (true, true)]
                {
                    let (mut backend, outbound) = reads_backend();
                    let picker = backend.state_mut().worktree_picker.as_mut().unwrap();
                    picker.pending_status = (!sidebar_pending).then_some(100);
                    picker.pending_list = list_pending.then_some(101);
                    if sidebar_pending {
                        let sidebar = &mut backend.state_mut().sidebar.worktrees;
                        sidebar.source = Some((None, "/src/repo".into()));
                        sidebar.pending_status = Some(100);
                    }
                    for _ in 0..3 {
                        backend.dispatch(Msg::WorktreeRefresh).unwrap();
                    }
                    assert!(requests(&outbound).iter().all(|(_, request)| {
                        !matches!(request, WorktreeRequest::Status { .. })
                    }));
                    let epoch = backend.state().runtime_epoch;
                    backend
                        .dispatch(Msg::SessionWorktreeResult {
                            epoch,
                            request_id: 100,
                            result: if failed {
                                WorktreeResult::Failed {
                                    message: "HTTP 500: Internal Server Error".into(),
                                }
                            } else {
                                WorktreeResult::Statuses {
                                    statuses: Default::default(),
                                }
                            },
                        })
                        .unwrap();
                    let followup = requests(&outbound);
                    assert_eq!(followup.len(), 1);
                    assert!(matches!(
                        &followup[0].1,
                        WorktreeRequest::Status { cwd, refresh: true } if cwd == "/src/repo"
                    ));
                    backend
                        .dispatch(Msg::SessionWorktreeResult {
                            epoch,
                            request_id: followup[0].0,
                            result: WorktreeResult::Statuses {
                                statuses: Default::default(),
                            },
                        })
                        .unwrap();
                    assert!(requests(&outbound).is_empty());
                    let picker = backend.state().worktree_picker.as_ref().unwrap();
                    assert!(picker.pending_status.is_none());
                    assert!(!picker.forced_status_refresh);
                }
            }
        });
    }

    #[test]
    fn status_failures_schedule_retries_only_for_transient_errors() {
        crate::test_support::on_large_stack(|| {
            for (message, retryable) in [
                ("HTTP 500: Internal Server Error", true),
                ("HTTP 429", true),
                ("unexpected EOF", true),
                ("HTTP 401: Bad credentials", false),
                ("HTTP 403: Resource not accessible by integration", false),
                ("permission denied", false),
            ] {
                let (mut backend, outbound) = reads_backend();
                backend.dispatch(Msg::WorktreeRefresh).unwrap();
                requests(&outbound);
                let epoch = backend.state().runtime_epoch;
                let id = backend
                    .state()
                    .worktree_picker
                    .as_ref()
                    .unwrap()
                    .pending_status
                    .unwrap();
                backend
                    .dispatch(Msg::SessionWorktreeResult {
                        epoch,
                        request_id: id,
                        result: WorktreeResult::Failed {
                            message: message.into(),
                        },
                    })
                    .unwrap();
                let picker = backend.state_mut().worktree_picker.as_mut().unwrap();
                assert_eq!(picker.status_refresh.due.is_some(), retryable, "{message}");
                assert_eq!(picker.statuses.retryable, retryable, "{message}");
                if retryable {
                    picker.status_refresh.due = Some(std::time::Instant::now());
                }
                backend.dispatch(Msg::WorktreeTick).unwrap();
                assert_eq!(
                    requests(&outbound).len(),
                    usize::from(retryable),
                    "{message}"
                );
            }
        });
    }

    #[test]
    fn failed_reads_preserve_rows_and_status_and_retry_until_recovered() {
        crate::test_support::on_large_stack(|| {
            use crate::git::pull_requests::{PullRequestStatus, WorkStatus};
            use crate::session::protocol::WorktreeRequest;
            let (mut backend, outbound) = reads_backend();
            backend.dispatch(Msg::WorktreeRefresh).unwrap();
            let initial = requests(&outbound);
            assert_eq!(initial.len(), 2);
            let status_id = initial
                .iter()
                .find(|(_, request)| matches!(request, WorktreeRequest::Status { .. }))
                .unwrap()
                .0;
            let list_id = initial
                .iter()
                .find(|(_, request)| matches!(request, WorktreeRequest::List { .. }))
                .unwrap()
                .0;
            let epoch = backend.state().runtime_epoch;
            let mut statuses = crate::git::pull_requests::WorktreeStatuses::default();
            statuses.checkouts.insert(
                "/src/repo-worktrees/feat".into(),
                PullRequestStatus {
                    number: 42,
                    status: WorkStatus::Passed,
                },
            );
            backend
                .state_mut()
                .worktree_statuses
                .put(None, "/src/repo".into(), statuses);
            for request_id in [list_id, status_id] {
                backend
                    .dispatch(Msg::SessionWorktreeResult {
                        epoch,
                        request_id,
                        result: WorktreeResult::Failed {
                            message: "git timed out".into(),
                        },
                    })
                    .unwrap();
            }
            let picker = backend.state_mut().worktree_picker.as_mut().unwrap();
            assert_eq!(picker.entries.len(), 1);
            assert_eq!(picker.statuses.checkouts.len(), 1);
            assert!(picker.statuses.unavailable && picker.statuses.retryable);
            picker.list_refresh.due = Some(std::time::Instant::now());
            picker.status_refresh.due = Some(std::time::Instant::now());
            backend.dispatch(Msg::WorktreeTick).unwrap();
            let retry = requests(&outbound);
            assert_eq!(retry.len(), 2);
            let request_id = retry
                .iter()
                .find(|(_, request)| matches!(request, WorktreeRequest::Status { .. }))
                .unwrap()
                .0;
            backend
                .dispatch(Msg::SessionWorktreeResult {
                    epoch,
                    request_id,
                    result: WorktreeResult::Statuses {
                        statuses: Default::default(),
                    },
                })
                .unwrap();
            let picker = backend.state().worktree_picker.as_ref().unwrap();
            assert!(!picker.statuses.unavailable);
            assert!(
                picker.statuses.checkouts.is_empty(),
                "successful empty results clear old associations"
            );
            assert_eq!(picker.status_refresh.failures, 0);
            backend.dispatch(Msg::CloseWorktrees).unwrap();
            backend.dispatch(Msg::WorktreeTick).unwrap();
            assert!(
                requests(&outbound).is_empty(),
                "closed pickers do not retry"
            );
        });
    }

    #[test]
    fn picker_and_sidebar_share_one_status_request_and_both_finish() {
        crate::test_support::on_large_stack(|| {
            use crate::config::{SidebarTab, SidebarTabId};
            use crate::session::protocol::WorktreeRequest;
            let (mut backend, outbound) = reads_backend();
            let state = backend.state_mut();
            state.sidebar.shown = [true, false];
            state.config.sidebar.tabs = vec![SidebarTab::Worktrees];
            state.sidebar.panels[0].tabs = vec![SidebarTabId::new("worktrees")];
            state.sidebar.panels[0].active_tab = Some(SidebarTabId::new("worktrees"));
            backend.dispatch(Msg::WorktreeRefresh).unwrap();
            let initial = requests(&outbound);
            assert_eq!(
                initial
                    .iter()
                    .filter(|(_, request)| matches!(request, WorktreeRequest::Status { .. }))
                    .count(),
                1
            );
            let id = backend
                .state()
                .worktree_picker
                .as_ref()
                .unwrap()
                .pending_status
                .unwrap();
            assert_eq!(backend.state().sidebar.worktrees.pending_status, Some(id));
            backend.dispatch(Msg::WorktreeRefresh).unwrap();
            assert!(requests(&outbound).is_empty());
            let epoch = backend.state().runtime_epoch;
            backend
                .dispatch(Msg::SessionWorktreeResult {
                    epoch,
                    request_id: id,
                    result: WorktreeResult::Statuses {
                        statuses: Default::default(),
                    },
                })
                .unwrap();
            let followup = requests(&outbound);
            assert_eq!(followup.len(), 1);
            assert!(matches!(
                followup[0].1,
                WorktreeRequest::Status { refresh: true, .. }
            ));
            backend
                .dispatch(Msg::SessionWorktreeResult {
                    epoch,
                    request_id: followup[0].0,
                    result: WorktreeResult::Statuses {
                        statuses: Default::default(),
                    },
                })
                .unwrap();
            assert!(requests(&outbound).is_empty());
            assert!(backend.state().sidebar.worktrees.pending_status.is_none());
            assert!(
                backend
                    .state()
                    .worktree_picker
                    .as_ref()
                    .unwrap()
                    .pending_status
                    .is_none()
            );
        });
    }

    #[test]
    fn branch_chooser_rejects_checked_out_branches_and_previews_available_ones() {
        crate::test_support::on_large_stack(|| {
            use crate::git::worktrees::WorktreeBranch;
            use tui_lipan::{KeyCode, KeyEvent, KeyMods};
            let (mut backend, outbound) = reads_backend();
            backend.dispatch(Msg::WorktreeNew).unwrap();
            backend.render();
            backend
                .send_key(KeyEvent::new(KeyCode::Char('b'), KeyMods::CTRL))
                .expect("the form owns Ctrl+B while the global prefix is inactive");
            let id = backend
                .state()
                .worktree_picker
                .as_ref()
                .unwrap()
                .form
                .as_ref()
                .unwrap()
                .pending_branches
                .unwrap();
            requests(&outbound);
            let epoch = backend.state().runtime_epoch;
            backend
                .dispatch(Msg::SessionWorktreeResult {
                    epoch,
                    request_id: id,
                    result: WorktreeResult::Branches {
                        branches: vec![
                            WorktreeBranch {
                                name: "main".into(),
                                checkout: Some("/src/repo".into()),
                            },
                            WorktreeBranch {
                                name: "available".into(),
                                checkout: None,
                            },
                        ],
                    },
                })
                .unwrap();
            backend.dispatch(Msg::WorktreeBranchActivate(0)).unwrap();
            assert!(
                backend
                    .state()
                    .worktree_picker
                    .as_ref()
                    .unwrap()
                    .form
                    .as_ref()
                    .unwrap()
                    .choosing_branch
            );
            backend.dispatch(Msg::WorktreeBranchActivate(1)).unwrap();
            let form = backend
                .state()
                .worktree_picker
                .as_ref()
                .unwrap()
                .form
                .as_ref()
                .unwrap();
            assert_eq!(form.branch.text(), "available");
            assert!(!form.choosing_branch);
            assert!(form.pending_preview.is_some());
            backend.dispatch(Msg::WorktreeBranchesOpen).unwrap();
            backend
                .dispatch(Msg::WorktreeBranchQuery("feat/new".into()))
                .unwrap();
            backend.dispatch(Msg::WorktreeBranchActivate(2)).unwrap();
            assert_eq!(
                backend
                    .state()
                    .worktree_picker
                    .as_ref()
                    .unwrap()
                    .form
                    .as_ref()
                    .unwrap()
                    .branch
                    .text(),
                "feat/new"
            );
        });
    }

    #[test]
    fn queued_warnings_leave_the_next_picker_confirmation_alone() {
        crate::test_support::on_large_stack(|| {
            use crate::session::protocol::WorktreeRequest;
            let (mut backend, outbound) = reads_backend();
            let epoch = backend.state().runtime_epoch;
            let picker = backend.state_mut().worktree_picker.as_mut().unwrap();
            for branch in ["one", "two", "last"] {
                let mut tree = picker.entries[0].clone();
                tree.path = format!("/src/repo-worktrees/{branch}");
                tree.branch = Some(branch.into());
                picker.entries.push(tree);
            }
            for index in 0..4 {
                backend.dispatch(Msg::WorktreeSelect(index)).unwrap();
                backend.dispatch(Msg::WorktreeRemoveSelected).unwrap();
                if index != 3 {
                    backend.dispatch(Msg::WorktreeRemoveSelected).unwrap();
                }
            }
            let sent = requests(&outbound);
            for index in [2, 1] {
                backend
                    .dispatch(Msg::SessionWorktreeResult {
                        epoch,
                        request_id: sent[index].0,
                        result: WorktreeResult::RemovalChecked {
                            warning: Some("ignored .env".into()),
                        },
                    })
                    .unwrap();
            }
            backend.render();
            let frame = backend.capture_frame().plain_text();
            assert_eq!(frame.matches("Needs force").count(), 2, "{frame}");
            backend.dispatch(Msg::WorktreeRemoveSelected).unwrap();
            let checks = requests(&outbound);
            assert!(
                matches!(checks.as_slice(), [(_, WorktreeRequest::CheckRemove { path, .. })] if path.ends_with("/last"))
            );
            backend.dispatch(Msg::WorktreeSelect(1)).unwrap();
            backend.dispatch(Msg::WorktreeRemoveSelected).unwrap();
            let pending = backend
                .state()
                .worktree_picker
                .as_ref()
                .unwrap()
                .pending_remove
                .as_ref()
                .unwrap();
            assert_eq!(pending.kind, crate::state::PendingWorktreeRemoveKind::Force);
            assert_eq!(backend.state().worktree_operations.len(), 2);
            backend
                .dispatch(Msg::SessionWorktreeResult {
                    epoch,
                    request_id: sent[0].0,
                    result: WorktreeResult::Failed {
                        message: "dirty, use --force".into(),
                    },
                })
                .unwrap();
            assert!(
                matches!(requests(&outbound).as_slice(), [(_, WorktreeRequest::Remove { path, force: false, .. })] if path.ends_with("/last"))
            );
            assert!(
                backend
                    .state()
                    .worktree_picker
                    .as_ref()
                    .unwrap()
                    .pending_remove
                    .as_ref()
                    .unwrap()
                    .path
                    .ends_with("/one")
            );

            // The same path on a replacement connection cannot inherit force.
            let (new_client, new_requests) = SessionClient::test_channel();
            backend.state_mut().current_mut().session_client = Some(new_client);
            backend.dispatch(Msg::WorktreeRemoveSelected).unwrap();
            assert!(requests(&new_requests).is_empty());
            let picker = backend.state().worktree_picker.as_ref().unwrap();
            assert_eq!(
                picker.pending_remove.as_ref().unwrap().kind,
                crate::state::PendingWorktreeRemoveKind::Clean
            );
        });
    }

    /// Removals queue: a second one can be started, and other checkouts opened, while the first is
    /// still running, and the host is sent one at a time.
    #[test]
    fn removals_queue_and_leave_the_other_checkouts_usable() {
        crate::test_support::on_large_stack(|| {
            use crate::session::protocol::WorktreeRequest;
            let (mut backend, outbound) = reads_backend();
            backend
                .state_mut()
                .config
                .worktrees
                .skip_ignored_confirmation = true;
            let picker = backend.state_mut().worktree_picker.as_mut().unwrap();
            for branch in ["fix", "docs"] {
                let mut tree = picker.entries[0].clone();
                tree.path = format!("/src/repo-worktrees/{branch}");
                tree.branch = Some(branch.into());
                picker.entries.push(tree);
            }
            for index in [0, 1, 2] {
                backend.dispatch(Msg::WorktreeSelect(index)).unwrap();
                backend.dispatch(Msg::WorktreeRemoveSelected).unwrap();
                backend.dispatch(Msg::WorktreeRemoveSelected).unwrap();
            }
            let sent = requests(&outbound);
            assert!(
                matches!(
                    sent.as_slice(),
                    [(_, WorktreeRequest::Remove { path, force: false, allow_ignored: true, .. }),
                     (_, WorktreeRequest::CheckRemove { path: second, allow_ignored: true, .. }),
                     (_, WorktreeRequest::CheckRemove { path: third, allow_ignored: true, .. })]
                        if path == "/src/repo-worktrees/feat" && second.ends_with("/fix") && third.ends_with("/docs")
                ),
                "only the first mutation reaches the host, with both later checks: {sent:?}"
            );
            let late_check = sent[1].0;
            backend.render();
            let rows = backend.capture_frame().to_fixed_grid_lines();
            assert_eq!(
                rows.iter().filter(|row| row.contains("Removing…")).count(),
                3,
                "{rows:#?}"
            );
            let (y, row) = rows
                .iter()
                .enumerate()
                .find(|(_, row)| row.contains("Removing…"))
                .unwrap();
            let x = row[..row.find("feat").unwrap()].chars().count();
            assert_eq!(
                backend.pointer_shape_at(x as u16, y as u16),
                Some(tui_lipan::PointerShape::Default)
            );
            // A checkout that is going away cannot be opened; it stays in the picker.
            backend.dispatch(Msg::WorktreeSelect(0)).unwrap();
            backend.dispatch(Msg::WorktreeOpenSelected).unwrap();
            assert!(backend.state().worktree_picker.is_some());

            // The first one failing does not stop the second.
            let epoch = backend.state().runtime_epoch;
            backend
                .dispatch(Msg::SessionWorktreeResult {
                    epoch,
                    request_id: sent[0].0,
                    result: WorktreeResult::Failed {
                        message: "permission denied".into(),
                    },
                })
                .unwrap();
            let sent = requests(&outbound);
            assert!(
                matches!(
                    sent.as_slice(),
                    [(_, WorktreeRequest::Remove { path, .. })] if path == "/src/repo-worktrees/fix"
                ),
                "{sent:?}"
            );
            backend.render();
            assert_eq!(
                backend.pointer_shape_at(x as u16, y as u16),
                Some(tui_lipan::PointerShape::Pointer),
                "the checkout whose removal failed is usable again"
            );

            // The check lost the race. Only the actual removal can finish this row.
            backend
                .dispatch(Msg::SessionWorktreeResult {
                    epoch,
                    request_id: late_check,
                    result: WorktreeResult::RemovalChecked {
                        warning: Some("changed".into()),
                    },
                })
                .unwrap();
            assert!(requests(&outbound).is_empty());
            assert!(
                backend
                    .state()
                    .worktree_removing("/src/repo-worktrees/fix", None)
            );

            // A finished removal takes its row away at once: the list that confirms it is read
            // behind the removal that starts next.
            backend
                .dispatch(Msg::SessionWorktreeResult {
                    epoch,
                    request_id: sent[0].0,
                    result: WorktreeResult::Removed {
                        path: "/src/repo-worktrees/fix".into(),
                        branches: Vec::new(),
                    },
                })
                .unwrap();
            let paths: Vec<_> = backend
                .state()
                .worktree_picker
                .as_ref()
                .unwrap()
                .entries
                .iter()
                .map(|tree| tree.path.as_str())
                .collect();
            assert_eq!(
                paths,
                ["/src/repo-worktrees/feat", "/src/repo-worktrees/docs"]
            );

            // The remaining checkout opens while the last removal is still running.
            backend.dispatch(Msg::WorktreeSelect(0)).unwrap();
            backend.dispatch(Msg::WorktreeOpenSelected).unwrap();
            let state = backend.state();
            assert!(state.worktree_picker.is_none());
            assert_eq!(state.worktree_operations.len(), 1);
        });
    }

    #[test]
    fn authentication_failures_wait_for_manual_refresh_instead_of_retrying() {
        crate::test_support::on_large_stack(|| {
            let (mut backend, outbound) = reads_backend();
            backend.dispatch(Msg::WorktreeRefresh).unwrap();
            requests(&outbound);
            let epoch = backend.state().runtime_epoch;
            let id = backend
                .state()
                .worktree_picker
                .as_ref()
                .unwrap()
                .pending_status
                .unwrap();
            backend
                .dispatch(Msg::SessionWorktreeResult {
                    epoch,
                    request_id: id,
                    result: WorktreeResult::Statuses {
                        statuses: crate::git::pull_requests::WorktreeStatuses {
                            unavailable: true,
                            error: Some("Run gh auth login on the session host".into()),
                            ..Default::default()
                        },
                    },
                })
                .unwrap();
            assert!(
                backend
                    .state()
                    .worktree_picker
                    .as_ref()
                    .unwrap()
                    .status_refresh
                    .due
                    .is_none()
            );
            backend.dispatch(Msg::WorktreeTick).unwrap();
            assert!(requests(&outbound).is_empty());
        });
    }
}
