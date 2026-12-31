//! Rows `config.toml` and extensions add to the right-click menus: what a menu shows when it opens,
//! and running the one chosen.

use tui_lipan::prelude::*;

use crate::AppRoot;
use crate::config::{LinkAction, MenuContent, MenuTarget, UserCommandAction};
use crate::ops::links::{Machine, handler_machine};
use crate::pane::id::PaneId;
use crate::state::{ContextMenuTarget, ContributedMenu, ContributedRow, State};

/// Every contributed row's action id starts with this, which no built-in entry's does.
pub(crate) const PREFIX: &str = "contributed:";
/// The selection travels in an environment variable, and Windows bounds the whole block to 32 KiB
/// characters.
const MAX_SELECTION_BYTES: usize = 8 * 1024;

fn menu_target(target: &ContextMenuTarget) -> Option<MenuTarget> {
    match target {
        ContextMenuTarget::Pane { .. } => Some(MenuTarget::Pane),
        ContextMenuTarget::EmptyWorkspace(_) | ContextMenuTarget::SpatialCanvas(..) => {
            Some(MenuTarget::EmptyWorkspace)
        }
        ContextMenuTarget::SidebarFile(file) => match (file.tab.as_str(), file.directory) {
            ("files", false) => Some(MenuTarget::File),
            ("files", true) => Some(MenuTarget::Directory),
            ("git", false) => Some(MenuTarget::GitFile),
            _ => None,
        },
        _ => None,
    }
}

/// The contributed menus for `target`, as they are now.
pub(crate) fn menus(state: &State, target: &ContextMenuTarget) -> Vec<ContributedMenu> {
    let Some(target) = menu_target(target) else {
        return Vec::new();
    };
    state
        .config
        .context_menus
        .iter()
        .filter(|menu| !menu.hidden && menu.on.contains(&target))
        .filter_map(|menu| {
            let row = |label: &str, action: &LinkAction| {
                applies(state, action, target).then(|| ContributedRow {
                    label: label.to_string(),
                    detail: None,
                    disabled: resolved(state, action).is_none(),
                    action: action.clone(),
                    entry: None,
                })
            };
            let (submenu, rows) = match &menu.content {
                MenuContent::Action(action) => {
                    (false, row(&menu.label, action).into_iter().collect())
                }
                MenuContent::Entries(entries) => (
                    true,
                    entries
                        .iter()
                        .filter_map(|entry| row(&entry.label, &entry.action))
                        .collect::<Vec<_>>(),
                ),
                MenuContent::Stream { command } => {
                    let action = LinkAction::Command(command.clone());
                    let rows = if applies(state, &action, target) {
                        crate::ops::menu_streams::visible_rows(state, &menu.id)
                            .map(|(producer, spec)| ContributedRow {
                                label: spec.label.clone(),
                                detail: spec.detail.clone(),
                                disabled: spec.disabled || resolved(state, &action).is_none(),
                                action: action.clone(),
                                entry: Some((producer.to_string(), spec.id.clone())),
                            })
                            .collect()
                    } else {
                        Vec::new()
                    };
                    (true, rows)
                }
            };
            (!rows.is_empty()).then(|| ContributedMenu {
                id: menu.id.clone(),
                label: menu.label.clone(),
                submenu,
                rows,
            })
        })
        .collect()
}

fn resolved<'a>(state: &'a State, action: &'a LinkAction) -> Option<&'a UserCommandAction> {
    match action {
        LinkAction::Inline(action) => Some(action),
        LinkAction::Command(id) => state
            .config
            .commands
            .iter()
            .find(|command| &command.id == id)
            .map(|command| &command.action),
    }
}

fn applies(state: &State, action: &LinkAction, target: MenuTarget) -> bool {
    if target != MenuTarget::Pane
        && matches!(resolved(state, action), Some(UserCommandAction::Send(_)))
    {
        return false;
    }
    if target.is_file() {
        // A remote launcher can replay a deferred PTY command on another host, even
        // though the current attachment has no remote fields yet.
        if state.active_launcher_scope().is_some() {
            return false;
        }
        // The scratchpad is local even with a remote session on screen. Only a local
        // session can safely use its directory for every kind of file command.
        let remote =
            state.current().remote_host.is_some() || state.current().remote_target.is_some();
        return !remote
            || (!state.scratch_visible && handler_machine(state, action) == Machine::SessionHost);
    }
    match action {
        LinkAction::Command(id) => {
            !state.scratch_visible || crate::ops::placement::placed_command(state, id).is_none()
        }
        LinkAction::Inline(_) => true,
    }
}

/// The action id of row `row` of menu `menu`.
pub(crate) fn action_id(menu: usize, row: usize) -> String {
    format!("{PREFIX}{menu}:{row}")
}

/// Run the row `entry` names among those the menu opened with, if it still exists unchanged.
pub(crate) fn activate(
    ctx: &mut Context<AppRoot>,
    target: &ContextMenuTarget,
    opened: &[ContributedMenu],
    entry: &str,
    selection: Option<&str>,
) -> Update {
    let Some((menu, row)) = entry
        .strip_prefix(PREFIX)
        .and_then(|entry| entry.split_once(':'))
        .and_then(|(menu, row)| {
            let menu = opened.get(menu.parse::<usize>().ok()?)?;
            Some((menu, menu.rows.get(row.parse::<usize>().ok()?)?))
        })
    else {
        return Update::full();
    };
    let Some(kind) = menu_target(target) else {
        return Update::full();
    };
    let current = menus(&ctx.state, target);
    let unchanged = current
        .iter()
        .any(|live| live.id == menu.id && live.rows.contains(row));
    if !unchanged || row.disabled {
        return Update::full();
    }
    run(ctx, kind, target, row, selection)
}

fn run(
    ctx: &mut Context<AppRoot>,
    kind: MenuTarget,
    target: &ContextMenuTarget,
    row: &ContributedRow,
    selection: Option<&str>,
) -> Update {
    // Only a clicked pane overrides the launch directory. Trees follow focus, including
    // its scratch/shared namespace when the two have a pane with the same id.
    let pane = match target {
        ContextMenuTarget::Pane { id, .. } => Some(*id),
        _ => None,
    };
    let mut env = environment(&ctx.state, kind, pane, row, selection);
    if let ContextMenuTarget::SidebarFile(file) = target {
        env.push(("ROZI_FILE".into(), file.path.to_string()));
    }
    let action = match &row.action {
        LinkAction::Inline(action) => action.clone(),
        LinkAction::Command(id) => {
            let Some(command) = ctx
                .state
                .config
                .commands
                .iter()
                .find(|command| &command.id == id)
                .cloned()
            else {
                return Update::full();
            };
            if let Some((placements, placed)) =
                crate::ops::placement::placed_command(&ctx.state, id)
            {
                return crate::ops::placement::run_command_from_pane(
                    ctx, &command, placements, &placed, env, pane,
                );
            }
            env.splice(0..0, command.env);
            command.action
        }
    };
    crate::ops::user_command::execute_with_env_from_pane(ctx, &action, env, pane)
}

fn environment(
    state: &State,
    kind: MenuTarget,
    pane: Option<PaneId>,
    row: &ContributedRow,
    selection: Option<&str>,
) -> Vec<(String, String)> {
    let pane = if kind.is_file() {
        state.focused_pane()
    } else {
        pane
    };
    let source = pane.map(|id| id.to_string()).unwrap_or_default();
    let mut env: Vec<(String, String)> = [
        ("ROZI_MENU_TARGET", kind.as_str().to_string()),
        (
            "ROZI_MENU_ENTRY",
            row.entry
                .as_ref()
                .map(|(_, id)| id.clone())
                .unwrap_or_default(),
        ),
        ("ROZI_SELECTION", bounded_selection(selection)),
        ("ROZI_SOURCE_PANE", source.clone()),
        (
            "ROZI_SOURCE_SESSION",
            state
                .current()
                .session_instance
                .as_ref()
                .map(|instance| instance.as_str().to_string())
                .unwrap_or_default(),
        ),
        (
            "ROZI_REMOTE_HOST",
            state.current().remote_host.clone().unwrap_or_default(),
        ),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_string(), value))
    .collect();
    // A `run` or `popup` command is a pane of its own, with its own `ROZI_PANE`.
    if pane.is_some()
        && matches!(
            resolved(state, &row.action),
            Some(UserCommandAction::Exec { .. } | UserCommandAction::ExecDirect { .. })
        )
    {
        env.push(("ROZI_PANE".to_string(), source));
    }
    env
}

/// The selected text as an environment variable can hold it.
fn bounded_selection(selection: Option<&str>) -> String {
    let text = selection.unwrap_or_default();
    let mut end = text.len().min(MAX_SELECTION_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].replace('\0', "")
}
