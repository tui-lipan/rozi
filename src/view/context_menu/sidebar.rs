use tui_lipan::prelude::*;

use crate::config::{SidebarPosition, SidebarTabId};
use crate::ops::context_menu::{sidebar::*, sidebar_tab_position};
use crate::state::{SidebarFileMenu, State};

pub(super) fn file_menu(state: &State, file: &SidebarFileMenu) -> Vec<ContextMenuEntry> {
    let mut entries = vec![
        ContextMenuEntry::action(COPY_PATH, "Copy path"),
        ContextMenuEntry::action(INSERT_PATH, "Insert path into pane")
            .disabled(state.focused_pane().is_none()),
    ];
    if can_view_diff(file) {
        let mut entry = ContextMenuEntry::action(VIEW_DIFF, "View diff");
        if let Some(reason) = crate::ops::git_diff::unavailable_reason(state) {
            entry = entry.disabled(true).detail(reason);
        }
        entries.insert(0, entry);
    }
    entries
}

pub(super) fn worktree_menu(state: &State, path: &str) -> Vec<ContextMenuEntry> {
    let Some(tree) = worktree_row(state, path) else {
        return Vec::new();
    };
    let unavailable = tree.bare || tree.prunable;
    vec![
        ContextMenuEntry::action(OPEN_SESSION, "Open session").disabled(unavailable),
        ContextMenuEntry::action(OPEN_PANE, "Open in new pane")
            .disabled(unavailable || !crate::ops::worktrees::can_spawn_pane(state)),
        ContextMenuEntry::separator(),
        ContextMenuEntry::action(COPY_PATH, "Copy checkout path"),
    ]
}

pub(super) fn tab_menu(state: &State, id: &SidebarTabId) -> Vec<ContextMenuEntry> {
    let Some((panel, index)) = sidebar_tab_position(state, id) else {
        return Vec::new();
    };
    let source = &state.sidebar.panels[panel];
    let saved_location = state.config.sidebar.layout.location(id.as_str());
    let docks = [SidebarPosition::Left, SidebarPosition::Right].map(|side| {
        let side_panels: Vec<_> = state
            .sidebar
            .panels
            .iter()
            .filter(|panel| panel.dock == side && !panel.tabs.is_empty())
            .collect();
        let mut items: Vec<_> = side_panels
            .iter()
            .enumerate()
            .map(|(visible_index, panel)| {
                ContextMenuEntry::action(
                    format!("{MOVE_PREFIX}{}:{}", side.id(), panel.home),
                    format!("Panel {}", visible_index + 1),
                )
                .disabled(saved_location == Some((side, panel.home)))
            })
            .collect();
        let is_bottom_sole = side_panels
            .last()
            .is_some_and(|panel| panel.tabs.len() == 1 && panel.tabs[0] == *id);
        if side_panels.len() < MAX_PANELS && !is_bottom_sole {
            let label = if side_panels.is_empty() {
                "Panel 1"
            } else {
                "New panel"
            };
            items.push(ContextMenuEntry::action(
                format!("{MOVE_NEW_PREFIX}{}", side.id()),
                label,
            ));
        }
        ContextMenuEntry::submenu(side.id(), format!("{} sidebar", side.label()), items)
    });
    let mut entries = vec![
        ContextMenuEntry::action(MOVE_LEFT, "Move left").disabled(index == 0),
        ContextMenuEntry::action(MOVE_RIGHT, "Move right").disabled(index + 1 == source.tabs.len()),
        ContextMenuEntry::submenu("move", "Move to", docks),
        ContextMenuEntry::separator(),
    ];
    if source.active_tab.as_ref() == Some(id)
        && state.active_sidebar_tab(panel).is_some_and(can_refresh)
    {
        entries.push(ContextMenuEntry::action(REFRESH, "Refresh"));
    }
    if crate::ops::tab_settings::tab_has_settings(state, id.as_str()) {
        entries.push(ContextMenuEntry::action(SETTINGS, "Tab settings…"));
    }
    entries.push(ContextMenuEntry::action(HIDE_TAB, "Hide tab"));
    entries
}

pub(super) fn panel_menu(state: &State) -> Vec<ContextMenuEntry> {
    let hidden = &state.config.sidebar.layout.hidden;
    let tabs: Vec<_> = state
        .config
        .sidebar
        .tabs
        .iter()
        .filter_map(|tab| {
            let id = tab.id();
            hidden.iter().any(|hidden| hidden == id.as_str()).then(|| {
                ContextMenuEntry::action(
                    format!("{SHOW_PREFIX}{}", id.as_str()),
                    tab.label().to_string(),
                )
            })
        })
        .collect();
    let docks = [SidebarPosition::Left, SidebarPosition::Right].map(|side| {
        ContextMenuEntry::action(format!("{DOCK_PREFIX}{}", side.id()), side.label())
            .checked(state.sidebar.shown[usize::from(side == SidebarPosition::Right)])
    });
    let mut entries = Vec::new();
    if !tabs.is_empty() {
        entries.push(ContextMenuEntry::submenu("show", "Show tab", tabs));
    }
    entries.extend([
        ContextMenuEntry::submenu("docks", "Visible sidebars", docks),
        ContextMenuEntry::separator(),
        ContextMenuEntry::action(SETTINGS, "Sidebar settings…"),
        ContextMenuEntry::action(HIDE_DOCK, "Hide sidebar"),
    ]);
    entries
}
