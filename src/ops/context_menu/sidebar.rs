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
pub(crate) const SHOW_PREFIX: &str = "show:";
pub(crate) const DOCK_PREFIX: &str = "dock:";
pub(crate) const HIDE_DOCK: &str = "hide-dock";
pub(crate) const MAX_PANELS: usize = 3;
pub(crate) const COPY_PATH: &str = "copy-path";
pub(crate) const INSERT_PATH: &str = "insert-path";
pub(crate) const TOGGLE_DIRECTORY: &str = "toggle-directory";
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

pub(crate) fn can_toggle_directory(file: &SidebarFileMenu) -> bool {
    file.tab.as_str() == "files" && file.directory && file.path.as_ref() != file.root
}

pub(crate) fn directory_expanded(state: &State, file: &SidebarFileMenu) -> bool {
    state
        .sidebar
        .tree_expanded
        .get(&file.tab)
        .is_some_and(|expanded| expanded.contains(file.path.as_ref()))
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
        TOGGLE_DIRECTORY if can_toggle_directory(&file) => {
            let expanded = directory_expanded(&ctx.state, &file);
            sidebar::tree_toggle(ctx, file.tab, file.path.to_string(), !expanded)
        }
        VIEW_DIFF if can_view_diff(&file) && ctx.state.current().session_client.is_some() => {
            view_git_diff(ctx, file)
        }
        _ => Update::none(),
    }
}

fn view_git_diff(ctx: &mut Context<AppRoot>, file: SidebarFileMenu) -> Update {
    // Git runs its own shell aliases on the session host. The path remains a single argv item
    // even for a remote checkout, and literal pathspecs keep Git from expanding glob characters.
    const DIFF_ALIAS: &str = r#"alias.rozi-view-diff=!f() {
        diff() { git --no-pager --literal-pathspecs diff --color=always --no-ext-diff --no-textconv "$@"; }
        if { test -e "$1" || test -L "$1"; } &&
            ! git --literal-pathspecs ls-files --error-unmatch -- "$1" >/dev/null 2>&1; then
            diff --no-index -- /dev/null "$1" || test "$?" -eq 1
        elif git rev-parse --verify HEAD >/dev/null 2>&1; then
            diff HEAD -- "$1"
        else
            diff --cached -- "$1" && diff -- "$1"
        fi
    }; f"#;
    let argv = vec![
        "git".to_string(),
        "-c".to_string(),
        DIFF_ALIAS.to_string(),
        "rozi-view-diff".to_string(),
        file.path.to_string(),
    ];
    let path = file
        .path
        .strip_prefix(&file.root)
        .map_or(file.path.as_ref(), |relative| {
            relative.trim_start_matches(['/', '\\'])
        });
    let result = crate::pane::launch::PaneLaunch::direct(argv).and_then(|launch| {
        crate::ops::popup::open_document(
            ctx,
            crate::state::PaneIdentity {
                launch: Some(launch),
                cwd: Some(file.root),
                keep_open: true,
                custom_title: Some(format!("Git diff · {path}")),
                ..Default::default()
            },
        )
    });
    result.unwrap_or_else(|error| {
        crate::pane::pty_events::notify_error(ctx, "Could not open diff", error);
        Update::full()
    })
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
    if let Some((side, home)) = entry.strip_prefix(MOVE_PREFIX).and_then(move_destination) {
        let layout = &mut ctx.state.config.sidebar.layout;
        if layout.location(tab_id) == Some((side, home)) {
            return Update::full();
        }
        let dock = layout.dock_mut(side);
        dock.panel_count = dock.panel_count.max(home + 1);
        layout.place(tab_id, side, home);
        if !ctx.state.sidebar.shown[usize::from(side == SidebarPosition::Right)] {
            ctx.state.sidebar.toggle_dock(side);
        }
        return apply_layout(ctx);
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
    home: usize,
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
            layout.place(id, side, home);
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
    let home = home
        .parse::<usize>()
        .ok()
        .filter(|home| *home < MAX_PANELS)?;
    Some((SidebarPosition::parse(side)?, home))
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
