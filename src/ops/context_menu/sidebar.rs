use tui_lipan::prelude::*;

use crate::config::{SidebarPosition, SidebarTab, SidebarTabId, WorktreeOpen};
use crate::git::worktrees::WorktreeInfo;
use crate::state::{SettingsAction, SidebarFileMenu, State};
use crate::{AppRoot, update::sidebar};

pub(crate) const HIDE_TAB: &str = "hide-tab";
pub(crate) const SETTINGS: &str = "settings";
pub(crate) const REFRESH: &str = "refresh";
pub(crate) const MOVE_LEFT: &str = "move-left";
pub(crate) const MOVE_RIGHT: &str = "move-right";
pub(crate) const MOVE_PREFIX: &str = "move:";
pub(crate) const MOVE_NEW_PREFIX: &str = "move-new:";
pub(crate) const SHOW_PREFIX: &str = "show:";
pub(crate) const DOCK_PREFIX: &str = "dock:";
pub(crate) const HIDE_DOCK: &str = "hide-dock";
pub(crate) const COPY_PATH: &str = "copy-path";
pub(crate) const INSERT_PATH: &str = "insert-path";
pub(crate) const VIEW_DIFF: &str = "view-diff";
pub(crate) const OPEN_SESSION: &str = "open-session";
pub(crate) const OPEN_PANE: &str = "open-pane";

pub(super) fn file_live(state: &State, file: &SidebarFileMenu) -> bool {
    state.runtime_epoch == file.epoch
        && state.sidebar.config_epoch == file.config_epoch
        && super::sidebar_tab_visible(state, file.tab.as_str())
        && state.config.sidebar.tabs.iter().any(|tab| {
            matches!(tab, SidebarTab::Tree { config, .. } if tab.id() == file.tab
                && state.sidebar.tree_root(config.root) == Some(file.root.as_str()))
        })
}

pub(crate) fn can_view_diff(file: &SidebarFileMenu) -> bool {
    file.tab.as_str() == "git" && !file.directory
}

pub(super) fn file_entry(ctx: &mut Context<AppRoot>, file: SidebarFileMenu, entry: &str) -> Update {
    match entry {
        COPY_PATH => super::copy_text(ctx, Some(&file.path)),
        INSERT_PATH => {
            sidebar::tree_insert_path(ctx, file.config_epoch, file.tab, file.path.to_string())
        }
        VIEW_DIFF if can_view_diff(&file) => crate::ops::git_diff::open(ctx, file),
        _ => Update::none(),
    }
}

pub(crate) fn worktree_row<'a>(state: &'a State, path: &str) -> Option<&'a WorktreeInfo> {
    let listing = &state.sidebar.worktrees;
    let (target, _) = listing.source.as_ref()?;
    if state.worktree_removing(path, target.as_ref()) {
        return None;
    }
    listing.entries.iter().find(|tree| tree.path == path)
}

pub(super) fn worktree_entry(ctx: &mut Context<AppRoot>, path: String, entry: &str) -> Update {
    match entry {
        COPY_PATH => super::copy_text(ctx, Some(&path)),
        OPEN_SESSION => {
            crate::ops::worktrees::open_from_sidebar_as(ctx, path, WorktreeOpen::Session)
        }
        OPEN_PANE => crate::ops::worktrees::open_from_sidebar_as(ctx, path, WorktreeOpen::Pane),
        _ => Update::none(),
    }
}

pub(crate) fn can_refresh(tab: &SidebarTab) -> bool {
    matches!(
        tab,
        SidebarTab::Sessions | SidebarTab::Tree { .. } | SidebarTab::Worktrees
    )
}

pub(super) fn tab_entry(ctx: &mut Context<AppRoot>, id: SidebarTabId, entry: &str) -> Update {
    let Some((panel, index)) = super::sidebar_tab_position(&ctx.state, &id) else {
        return Update::full();
    };
    let tab_id = id.as_str();
    if let Some(side) = entry
        .strip_prefix(MOVE_NEW_PREFIX)
        .and_then(SidebarPosition::parse)
    {
        if !sidebar::place_in_new_panel(ctx, &id, side) {
            return Update::full();
        }
        if !ctx.state.sidebar.shown[usize::from(side == SidebarPosition::Right)] {
            ctx.state.sidebar.toggle_dock(side);
        }
        let update = apply_layout(ctx);
        sidebar::select_tab_panel(ctx, &id);
        return update;
    }
    if let Some((side, home)) = entry.strip_prefix(MOVE_PREFIX).and_then(move_destination) {
        let layout = &mut ctx.state.config.sidebar.layout;
        if !ctx
            .state
            .sidebar
            .panels
            .iter()
            .enumerate()
            .any(|(index, target)| {
                index != panel
                    && target.dock == side
                    && target.home == home
                    && !target.tabs.is_empty()
            })
        {
            return Update::full();
        }
        layout.place(tab_id, side, home);
        layout.prune_empty_panels();
        if !ctx.state.sidebar.shown[usize::from(side == SidebarPosition::Right)] {
            ctx.state.sidebar.toggle_dock(side);
        }
        let update = apply_layout(ctx);
        sidebar::select_tab_panel(ctx, &id);
        return update;
    }
    match entry {
        MOVE_LEFT | MOVE_RIGHT => {
            let to = if entry == MOVE_LEFT {
                index.saturating_sub(1)
            } else {
                index + 1
            };
            if ctx.state.sidebar.reorder_tab(panel, index, to) {
                sidebar::sync_and_persist_panels(ctx);
            }
        }
        HIDE_TAB => {
            ctx.state
                .config
                .sidebar
                .layout
                .hidden
                .push(tab_id.to_string());
            return apply_layout(ctx);
        }
        SETTINGS => return crate::ops::tab_settings::open(ctx, tab_id.to_string()),
        REFRESH if ctx.state.sidebar.active_tab_in(panel) == Some(&id) => {
            match ctx.state.active_sidebar_tab(panel) {
                Some(SidebarTab::Sessions) => {
                    ctx.state.sidebar.invalidate_sessions();
                    sidebar::sessions::ensure_sessions_refresh_armed(ctx);
                }
                Some(SidebarTab::Tree { .. } | SidebarTab::Worktrees) => {
                    sidebar::tree::request_repository_refresh(ctx);
                }
                _ => {}
            }
        }
        _ => {}
    }
    Update::full()
}

pub(super) fn panel_entry(
    ctx: &mut Context<AppRoot>,
    side: SidebarPosition,
    home: Option<usize>,
    entry: &str,
) -> Update {
    if let Some(id) = entry.strip_prefix(SHOW_PREFIX) {
        let layout = &mut ctx.state.config.sidebar.layout;
        if layout.hidden.iter().any(|tab| tab == id)
            && ctx
                .state
                .config
                .sidebar
                .tabs
                .iter()
                .any(|tab| tab.id().as_str() == id)
        {
            layout.hidden.retain(|tab| tab != id);
            if let Some(home) = home {
                layout.place(id, side, home);
            } else if !layout.location(id).is_some_and(|(dock, _)| dock == side) {
                layout.place_in_new_panel(id, side);
            }
            layout.prune_empty_panels();
            return apply_layout(ctx);
        }
    }
    if let Some(dock) = entry
        .strip_prefix(DOCK_PREFIX)
        .and_then(SidebarPosition::parse)
    {
        return sidebar::toggle_dock(ctx, dock);
    }
    match entry {
        HIDE_DOCK => sidebar::toggle_dock(ctx, side),
        SETTINGS => crate::actions::open_settings(ctx, SettingsAction::ToggleSidebarGap),
        _ => Update::full(),
    }
}

fn move_destination(entry: &str) -> Option<(SidebarPosition, usize)> {
    let (side, home) = entry.split_once(':')?;
    Some((SidebarPosition::parse(side)?, home.parse().ok()?))
}

fn apply_layout(ctx: &mut Context<AppRoot>) -> Update {
    ctx.state
        .sidebar
        .apply_configured_panels(&ctx.state.config.sidebar);
    sidebar::save_layout(ctx);
    let update = sidebar::visibility_changed(ctx);
    sidebar::refocus_body(ctx);
    update
}
