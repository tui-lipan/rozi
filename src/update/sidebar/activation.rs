use tui_lipan::prelude::*;

use crate::AppRoot;
use crate::config::{SidebarTab, SidebarTabId, UserCommandAction};
use crate::state::RowTarget;

/// A row's ✕ was clicked, or `x` was pressed on it while the sidebar had focus. The first gesture
/// arms a confirmation (the row strikes through and its detail line asks for the second), the
/// second commits it — within [`crate::ops::confirm::CONFIRM_WINDOW`], after which the arming
/// lapses on its own.
///
/// Deliberately confirms regardless of `[confirm]`, which gates the prefix close/kill actions.
/// Closing a row is a different gesture from `close` / `kill-session` on whatever currently has
/// focus: the target is whichever row the pointer or cursor is on, and a slip is both easy and
/// expensive, so the two do not share a switch.
pub(crate) fn row_close(ctx: &mut Context<AppRoot>, panel: usize, index: usize) -> Update {
    let Some(tab) = ctx.state.active_sidebar_tab(panel).cloned() else {
        return Update::none();
    };
    let mut items = ctx.state.sidebar_rows(&tab);
    if index >= items.len() {
        return Update::none();
    }
    close_row(ctx, items.swap_remove(index))
}

fn close_row(ctx: &mut Context<AppRoot>, row: crate::view::sidebar::SidebarRow) -> Update {
    let Some(close) = row.close else {
        return Update::none();
    };
    if let crate::state::SidebarClose::WorktreeUnlock { path } = close {
        ctx.state.sidebar.pending_row_close = None;
        return crate::ops::worktrees::unlock_from_sidebar(ctx, path);
    }
    if ctx.state.sidebar.pending_row_close.take() != Some(close.clone()) {
        if let crate::state::SidebarClose::Worktree { path, force: true } = &close {
            crate::ops::worktrees::remind_removal_warning(ctx, path);
        }
        // The narrow row keeps the second-click cue and its original hitbox.
        // Show the consequence for the same interval as the armed row.
        if let crate::state::SidebarClose::Session {
            name,
            remote_target,
        } = &close
            && let Some(message) =
                ctx.state
                    .linked_kill_warning(name, remote_target.as_ref(), false)
        {
            use crate::pane::pty_events::{ToastBody, confirm_toast, push_toast};
            let toast = confirm_toast(
                &ctx.state.theme,
                ctx.state.config.pane.toast_opacity,
                ToastBody::verbatim(message),
            );
            push_toast(ctx, toast);
        }
        ctx.state.sidebar.pending_row_close = Some(close);
        return crate::ops::confirm::arm(ctx);
    }
    match close {
        crate::state::SidebarClose::Pane(id) => {
            crate::ops::exit::clear_pending(ctx);
            crate::pane::lifecycle::close_pane(ctx, id)
        }
        // The row carries the live discovered entry the identity was built from, so the kill acts
        // on what is actually on screen rather than re-looking it up and risking a stale match.
        crate::state::SidebarClose::Session { .. } => match row.target {
            RowTarget::Session(entry) => crate::ops::session::kill_discovered_session(ctx, *entry),
            _ => Update::none(),
        },
        crate::state::SidebarClose::Host { target } => {
            crate::update::sidebar::sessions::disconnect_host(ctx, target)
        }
        crate::state::SidebarClose::Worktree { path, force } => {
            crate::ops::worktrees::remove_from_sidebar(ctx, path, force)
        }
        crate::state::SidebarClose::WorktreeUnlock { .. } => Update::none(),
        crate::state::SidebarClose::StreamAction { row, action } => {
            crate::ops::sidebar_streams::fire_action(&ctx.state, &row, &action);
            Update::full()
        }
    }
}

/// `x`: destroy whatever the row under the cursor's ✕ would — the same path a click on that ✕ takes.
pub(crate) fn close_cursor(ctx: &mut Context<AppRoot>) -> Update {
    match cursor_row(&ctx.state) {
        Some(row) => close_row(ctx, row),
        None => Update::none(),
    }
}

pub(crate) fn preview_cursor(ctx: &mut Context<AppRoot>) -> Update {
    match cursor_row(&ctx.state).and_then(|row| row.target.pane_location()) {
        Some(location) => crate::ops::pane_preview::open(ctx, location),
        None => Update::none(),
    }
}

fn cursor_row(state: &crate::state::State) -> Option<crate::view::sidebar::SidebarRow> {
    let panel = state.sidebar.active_panel_index();
    let tab = state.active_sidebar_tab(panel)?;
    let mut items = state.sidebar_rows(tab);
    let index = crate::view::sidebar::resolve_cursor(state.sidebar.panels[panel].cursor, &items)?;
    Some(items.swap_remove(index))
}

/// A row was activated by Enter or by a click. The index is resolved against a freshly rebuilt row
/// list — the same pure function of `State` the view rendered from — so both gestures land on the
/// same handler and a row list that changed underneath simply resolves to nothing.
pub(crate) fn row_activate(ctx: &mut Context<AppRoot>, panel: usize, index: usize) -> Update {
    activate(ctx, panel, index, false)
}

/// Ctrl+click or Ctrl+Enter: a checkout opens as whichever of session and pane a plain activation
/// does not, and so does a background agent conversation of switching and a new pane. Any other
/// row does what a plain activation does.
pub(crate) fn row_ctrl_activate(ctx: &mut Context<AppRoot>, panel: usize, index: usize) -> Update {
    activate(ctx, panel, index, true)
}

fn activate(ctx: &mut Context<AppRoot>, panel: usize, index: usize, alternate: bool) -> Update {
    let Some(tab) = ctx.state.active_sidebar_tab(panel).cloned() else {
        return Update::none();
    };
    let mut items = ctx.state.sidebar_rows(&tab);
    if index >= items.len() {
        return Update::none();
    }
    // Acting on anything disarms a pending confirmation.
    ctx.state.sidebar.pending_row_close = None;
    match items.swap_remove(index).target {
        RowTarget::Inert => Update::none(),
        RowTarget::Pane(id) => focus_pane(ctx, id),
        RowTarget::PublishedRow { pane_id, row } => activate_published_row(ctx, pane_id, row),
        RowTarget::Agent(location) => {
            crate::ops::agents::activate_from_sidebar(ctx, location, alternate)
        }
        RowTarget::TreeToggle(key) => {
            crate::update::sidebar::tree_rows::toggle_key(ctx, panel, key)
        }
        RowTarget::StreamRow(row) => crate::ops::sidebar_streams::activate(ctx, row),
        RowTarget::CommandTreeRow {
            config_epoch,
            tab_id,
            output_epoch,
            id,
        } => command_tree_row_activate(ctx, config_epoch, tab_id, output_epoch, id),
        RowTarget::Session(entry) => {
            crate::update::sidebar::sessions::activate_session(ctx, *entry)
        }
        RowTarget::HostConnect(target) => crate::ops::session::remotes::connect_host(ctx, &target),
        RowTarget::NewSession(None) => crate::ops::session::open_create_session(ctx),
        RowTarget::NewSession(Some(target)) => {
            crate::ops::session::open_create_session_on_host(ctx, target)
        }
        RowTarget::NewPane { workspace } => spawn_new_pane(ctx, workspace),
        RowTarget::ConnectHost => crate::ops::session::remotes::browse_hosts(ctx),
        RowTarget::Worktree(path) => crate::ops::worktrees::open_from_sidebar(ctx, path, alternate),
        RowTarget::NewWorktree => crate::ops::worktrees::open_form_from_sidebar(ctx),
        RowTarget::PaneLauncher(index) => {
            crate::ops::context_menu::agents::launch_from_sidebar(ctx, index)
        }
        RowTarget::LauncherPicker => crate::ops::context_menu::agents::open_picker(ctx),
        RowTarget::Launcher {
            config_epoch,
            tab_id,
            entry_index,
        } => launcher_activate(ctx, config_epoch, tab_id, entry_index),
        RowTarget::CommandRow {
            config_epoch,
            tab_id,
            output_epoch,
            line,
        } => command_row_activate(ctx, config_epoch, tab_id, output_epoch, line),
    }
}

pub(crate) fn launcher_activate(
    ctx: &mut Context<AppRoot>,
    config_epoch: u64,
    tab_id: SidebarTabId,
    entry_index: usize,
) -> Update {
    if config_epoch != ctx.state.sidebar.config_epoch {
        return Update::none();
    }
    let found = ctx
        .state
        .config
        .sidebar
        .tabs
        .iter()
        .find_map(|tab| match tab {
            SidebarTab::Launcher {
                name, entries, env, ..
            } if name == &tab_id => entries
                .get(entry_index)
                .map(|entry| (entry.action.clone(), env.clone())),
            _ => None,
        });
    found.map_or_else(Update::none, |(action, env)| {
        crate::ops::user_command::execute_with_env(ctx, &action, env)
    })
}

pub(crate) fn command_row_activate(
    ctx: &mut Context<AppRoot>,
    config_epoch: u64,
    tab_id: SidebarTabId,
    output_epoch: u64,
    line: String,
) -> Update {
    if config_epoch != ctx.state.sidebar.config_epoch {
        return Update::none();
    }
    // Freshness, not just identity: a click resolved against output collected in a directory the
    // pane has since left would run the wrong project's row.
    let current = ctx.state.fresh_command_output(&tab_id);
    if current.is_none_or(|output| {
        output.epoch != output_epoch || !output.rows.iter().any(|row| !row.error && row.raw == line)
    }) {
        return Update::none();
    }
    let found = ctx
        .state
        .config
        .sidebar
        .tabs
        .iter()
        .find_map(|tab| match tab {
            SidebarTab::Command {
                name,
                on_click: Some(action),
                env,
                ..
            } if name == &tab_id => Some((action.clone(), env.clone())),
            _ => None,
        });
    // A placed tab's `exec` runs on the active session's host, like its listing did.
    if let Some((placements, placed)) = crate::ops::placement::placed_tab(&ctx.state, &tab_id)
        && placed.on_click_exec.is_some()
        && let Some((UserCommandAction::Exec { .. }, env)) = &found
    {
        return crate::ops::placement::click_tab(
            ctx,
            &tab_id,
            placements,
            &placed,
            &line,
            env.clone(),
        );
    }
    found.map_or_else(Update::none, |(action, mut env)| {
        // `send` gets the row substituted as literal keystrokes. `run`/`popup`/`exec` never do — a
        // row is command output and must not compose a command line — so they receive it as
        // `$ROZI_ROW` instead, the same bargain the file tree makes with `$ROZI_FILE`.
        env.push(("ROZI_ROW".to_string(), line.clone()));
        crate::ops::user_command::execute_with_env(ctx, &resolve_row_action(&action, &line), env)
    })
}

/// A JSON command tab's row was activated: run the tab's `on_click` for it, with the row's id in
/// `$ROZI_ROW_ID` and its label as the row text.
pub(crate) fn command_tree_row_activate(
    ctx: &mut Context<AppRoot>,
    config_epoch: u64,
    tab_id: SidebarTabId,
    output_epoch: u64,
    id: String,
) -> Update {
    if config_epoch != ctx.state.sidebar.config_epoch {
        return Update::none();
    }
    let Some(label) = ctx
        .state
        .fresh_command_output(&tab_id)
        .filter(|output| output.epoch == output_epoch)
        .and_then(|output| output.tree.as_ref())
        .and_then(|rows| {
            rows.iter()
                .find(|row| row.id == id && row.disabled.is_none())
        })
        .map(|row| row.label.clone())
    else {
        return Update::none();
    };
    let found = ctx
        .state
        .config
        .sidebar
        .tabs
        .iter()
        .find_map(|tab| match tab {
            SidebarTab::Command {
                name,
                on_click: Some(action),
                env,
                ..
            } if name == &tab_id => Some((action.clone(), env.clone())),
            _ => None,
        });
    let Some((action, mut env)) = found else {
        return Update::none();
    };
    env.push(("ROZI_ROW_ID".to_string(), id));
    if let Some((placements, placed)) = crate::ops::placement::placed_tab(&ctx.state, &tab_id)
        && placed.on_click_exec.is_some()
        && matches!(action, UserCommandAction::Exec { .. })
    {
        return crate::ops::placement::click_tab(ctx, &tab_id, placements, &placed, &label, env);
    }
    env.push(("ROZI_ROW".to_string(), label.clone()));
    crate::ops::user_command::execute_with_env(ctx, &resolve_row_action(&action, &label), env)
}

pub(crate) fn resolve_row_action(action: &UserCommandAction, line: &str) -> UserCommandAction {
    substitute(action, "{line}", line)
}

pub(crate) fn substitute(
    action: &UserCommandAction,
    placeholder: &str,
    value: &str,
) -> UserCommandAction {
    match action {
        UserCommandAction::Send(text) => UserCommandAction::Send(text.replace(placeholder, value)),
        // Config validation rejects placeholders here; run/popup commands are always fixed.
        action => action.clone(),
    }
}

pub(crate) fn spawn_new_pane(ctx: &mut Context<AppRoot>, workspace: usize) -> Update {
    if workspace >= ctx.state.current().workspaces.len() {
        return Update::none();
    }
    // Another desktop window arranges that workspace, so it opens the pane there.
    if !ctx.state.shows_workspace(workspace) {
        if crate::ops::window_registry::reveal_elsewhere(
            ctx,
            workspace,
            crate::ops::window_registry::Reveal::NewPane(workspace),
        ) {
            return Update::full();
        }
        if !ctx.state.take_workspace(workspace) {
            return Update::none();
        }
    }
    if crate::ops::session::needs_session_for_pty(&ctx.state) {
        return crate::ops::session::start_launcher_shell(ctx);
    }
    let previous_focused = ctx.state.current().workspaces[workspace].focused_pane;
    let identity = crate::state::PaneIdentity {
        cwd: crate::pane::lifecycle::focused_spawn_cwd(&ctx.state),
        ..crate::state::PaneIdentity::default()
    };
    crate::pane::lifecycle::spawn_interactive_pane(ctx, workspace, previous_focused, identity).1
}

pub(crate) fn focus_pane(ctx: &mut Context<AppRoot>, id: crate::pane::id::PaneId) -> Update {
    if crate::ops::focus::focus_pane_anywhere(ctx, id) {
        Update::full()
    } else {
        Update::none()
    }
}

/// Focus a row's pane and ask its program to bring that row on screen.
///
/// The request travels back over the connection the publisher opened; a program that has since
/// stopped listening still gets its pane focused, which is the part rozi can do alone.
pub(crate) fn activate_published_row(
    ctx: &mut Context<AppRoot>,
    pane_id: crate::pane::id::PaneId,
    row: crate::session::protocol::RowKey,
) -> Update {
    let update = focus_pane(ctx, pane_id);
    // Looking at a row acknowledges its result, exactly as focusing a pane acknowledges the
    // pane's. The pane-wide chokepoint cannot do this: it does not know which row was asked for.
    let mut agent = None;
    if let Some(pane) = crate::pane::lifecycle::find_pane_mut(&mut ctx.state, pane_id) {
        if let Some(ui) = pane.terminal.published_row_ui.get_mut(&row) {
            ui.finished_unseen = false;
            ui.error_unseen = false;
        }
        agent = pane
            .agent_runtimes()
            .into_iter()
            .find(|runtime| runtime.reference.slot.as_ref() == Some(&row));
    }
    if let Some(agent) = agent {
        let noticed = agent.noticed_runs();
        ctx.state
            .agent_attention
            .acknowledge_with_seen(&agent.reference, noticed, agent.seen);
        if !crate::pane::lifecycle::pane_is_local(&ctx.state, pane_id)
            && agent.seen.is_some_and(|seen| seen < noticed)
        {
            crate::ops::focus::send_agents_seen(&ctx.state, &[(agent.reference, noticed)]);
        }
    }
    crate::ops::published_rows::request_activation(&mut ctx.state, pane_id, &row);
    update
}
