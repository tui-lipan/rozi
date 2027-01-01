//! The right-click menu, drawn over everything at the point it opened. What it lists depends on
//! its target; [`crate::ops::context_menu`] carries out the chosen entry.

mod sidebar;

use std::time::Duration;

use tui_lipan::{CheckPlacement, prelude::*};

use crate::AppRoot;
use crate::input::Action;
use crate::layout::model::{LayoutKind, SplitAxis};
use crate::msg::Msg;
use crate::ops::context_menu::{
    ContextMenuMsg, agent_entries, pane_entries, session_entries, workspace_entries,
};
use crate::pane::id::PaneId;
use crate::state::{ContextMenuState, ContextMenuTarget, ContributedMenu};

pub(crate) fn context_menu_overlay(ctx: &Context<AppRoot>, menu: &ContextMenuState) -> Element {
    let entries = match &menu.target {
        ContextMenuTarget::Pane { id, sidebar, .. } => {
            let mut rows = pane_menu(ctx, *id, *sidebar, menu.pane_selection.is_some(), menu);
            if *sidebar {
                rows.insert(
                    0,
                    preview_entry(
                        ctx,
                        &crate::state::AgentLocation::Here {
                            pane: *id,
                            row: None,
                        },
                    ),
                );
            }
            rows
        }
        ContextMenuTarget::Workspace(id) => {
            crate::ops::context_menu::workspace_slot(&ctx.state, *id)
                .map(|slot| workspace_menu(ctx, slot))
                .unwrap_or_default()
        }
        ContextMenuTarget::Session { identity, sidebar } => {
            crate::ops::context_menu::session_row(&ctx.state, identity, *sidebar)
                .map(|entry| session_menu(ctx, &entry))
                .unwrap_or_default()
        }
        ContextMenuTarget::Agent { location, .. } => {
            let mut rows = agent_menu(ctx, location);
            rows.push(preview_entry(ctx, location));
            rows
        }
        ContextMenuTarget::Activity { location, .. } => vec![
            ContextMenuEntry::action(pane_entries::GO, "Go to activity"),
            preview_entry(ctx, location),
        ],
        ContextMenuTarget::EmptyWorkspace(_) | ContextMenuTarget::SpatialCanvas(..) => {
            workspace_background_menu(ctx, menu)
        }
        ContextMenuTarget::SidebarTab(id) => sidebar::tab_menu(&ctx.state, id),
        ContextMenuTarget::SidebarFile(file) => {
            let mut entries = sidebar::file_menu(&ctx.state, file);
            entries.extend(contributed_section(&menu.contributed));
            entries
        }
        ContextMenuTarget::SidebarWorktree { path, .. } => sidebar::worktree_menu(&ctx.state, path),
        ContextMenuTarget::SidebarPanel(_, _) => sidebar::panel_menu(&ctx.state),
    };
    let theme = &ctx.state.theme;
    let fg = |style: &Style| crate::view::fg_only(style);
    let selection = super::picker_selection(theme, None);
    // The selected row wears the picker's caps, so a menu matches the pickers beside it.
    let (cap_left, cap_right) = crate::view::picker_selection_cap_glyphs(&ctx.state.config);
    let view = ContextMenu::new(Text::new("").width(Length::Px(0)).height(Length::Px(0)))
        .entries(entries)
        .check_placement(CheckPlacement::Trailing)
        .symbol_column(true)
        .selection_symbol(Some(cap_left))
        .selection_symbol_right(Some(cap_right))
        .unselected_symbol(Some(""))
        .selection_symbol_style(selection.cap)
        .open(true)
        .anchor(Some(menu.anchor))
        // Below the pointer, so the tab or row it opened on stays in view.
        .offset((0, 1))
        .animation(crate::view::animation::context_menu_animation(
            ctx.state.config.animations,
        ))
        .border_style(crate::view::overlay_border_style(ctx))
        // The base foreground paints the frame; every entry carries its own text colour.
        .style(fg(&theme.border).bg(theme.surface.element))
        .selection_style(selection.row)
        .unfocused_selection_style(selection.row)
        .item_hover_style(Style::new().bg(theme.surface.element.elevate_by(0.08)))
        .separator_style(fg(&theme.border))
        .header_style(crate::view::rozi_fg(theme).bold())
        .detail_style(fg(&theme.muted))
        .active_detail_style(
            Style::new()
                .fg(theme.surface.backdrop)
                .contrast_policy(ContrastPolicy::BlackOrWhite),
        )
        .disabled_style(fg(&theme.muted))
        .destructive_style(Style::new().fg(theme.status.error))
        .submenu_indicator_style(fg(&theme.muted))
        .submenu_delay(Duration::from_millis(200))
        .item_horizontal_padding((0, 1))
        .header_horizontal_padding((0, 1))
        .on_action(
            ctx.link()
                .callback(|id| Msg::ContextMenu(ContextMenuMsg::Activate(id))),
        )
        .on_close(
            ctx.link()
                .callback(|()| Msg::ContextMenu(ContextMenuMsg::Close)),
        );
    if matches!(menu.target, ContextMenuTarget::SidebarTab(_)) {
        // The menu borrows keyboard focus from the sidebar until the tab action finishes.
        view.key(crate::view::sidebar_region_key())
    } else {
        view.into()
    }
}

/// The first live shortcut of `action`, right-aligned beside its entry.
fn with_shortcut(
    ctx: &Context<AppRoot>,
    entry: ContextMenuEntry,
    action: Action,
) -> ContextMenuEntry {
    let shortcut = action.id().and_then(|id| {
        crate::commands::command_shortcut_labels(ctx, id)
            .into_iter()
            .next()
    });
    match shortcut {
        Some(shortcut) => entry.detail(shortcut),
        None => entry,
    }
}

fn pane_menu(
    ctx: &Context<AppRoot>,
    id: PaneId,
    sidebar: bool,
    has_selection: bool,
    menu: &ContextMenuState,
) -> Vec<ContextMenuEntry> {
    use pane_entries::*;
    if sidebar && ctx.state.scratch_visible {
        return vec![ContextMenuEntry::action(GO, "Go to pane")];
    }
    let Some(pane) = crate::ops::context_menu::visible_pane(&ctx.state, id) else {
        return if sidebar {
            off_workspace_pane_menu(ctx, id)
        } else {
            Vec::new()
        };
    };
    let mut entries = Vec::new();
    let action = |entry_id: &'static str, label: &'static str, action: Action| {
        with_shortcut(ctx, ContextMenuEntry::action(entry_id, label), action)
    };
    let scratch = ctx.state.scratch_visible;
    entries.extend([
        ContextMenuEntry::action(COPY, "Copy").disabled(!has_selection),
        action(PASTE, "Paste", Action::Paste),
        action(SEARCH, "Search", Action::OpenSearch),
        ContextMenuEntry::separator(),
    ]);
    // Only Dwindle splits a pane; the other layouts place a new pane by their own order.
    if crate::ops::context_menu::pane_can_split(&ctx.state, id) {
        entries.push(action(
            SPLIT_RIGHT,
            "Split right",
            Action::Split(SplitAxis::Horizontal),
        ));
        entries.push(action(
            SPLIT_DOWN,
            "Split down",
            Action::Split(SplitAxis::Vertical),
        ));
    } else {
        entries.push(action(NEW_PANE, "New pane", Action::Spawn));
    }
    entries.extend(agents_menu(&ctx.state, &menu.agents));
    entries.push(ContextMenuEntry::separator());
    entries.push(action(RENAME, "Rename", Action::RenamePane));
    if crate::ops::session::can_restore_pane_size(&ctx.state, id) {
        entries.push(action(
            RESTORE_SIZE,
            "Restore pane size",
            Action::RestorePaneSize,
        ));
    }
    entries.push(action(
        ZOOM,
        if pane.fullscreen { "Unzoom" } else { "Zoom" },
        Action::ToggleFullscreen,
    ));
    entries.push(action(
        FLOAT,
        if pane.floating { "Tile" } else { "Float" },
        Action::ToggleFloat,
    ));
    if pane.floating && !scratch {
        entries.push(action(MINIMIZE, "Minimize", Action::MinimizePane));
    }
    if !scratch {
        entries.push(move_to_menu(ctx, ctx.state.current().active_workspace));
    }
    entries.push(ContextMenuEntry::separator());
    entries.extend(pane_details(ctx, id));
    entries.extend(contributed_section(&menu.contributed));
    entries.push(ContextMenuEntry::separator());
    entries.push(action(CLOSE, "Close", Action::Close).destructive(true));
    entries
}

fn off_workspace_pane_menu(ctx: &Context<AppRoot>, id: PaneId) -> Vec<ContextMenuEntry> {
    use pane_entries::*;
    let Some(source) = crate::ops::context_menu::sidebar_pane_workspace(&ctx.state, id) else {
        return Vec::new();
    };
    let mut entries = vec![
        ContextMenuEntry::action(GO, "Go to pane"),
        ContextMenuEntry::separator(),
        ContextMenuEntry::action(RENAME, "Rename"),
        move_to_menu(ctx, source),
        ContextMenuEntry::separator(),
    ];
    entries.extend(pane_details(ctx, id));
    entries
}

fn pane_details(ctx: &Context<AppRoot>, id: PaneId) -> [ContextMenuEntry; 2] {
    [
        ContextMenuEntry::action(pane_entries::OPEN_DIRECTORY, "Open directory")
            .disabled(crate::ops::context_menu::pane_directory(&ctx.state, id).is_none()),
        ContextMenuEntry::action(pane_entries::COPY_ID, "Copy pane ID"),
    ]
}

fn move_to_menu(ctx: &Context<AppRoot>, source: usize) -> ContextMenuEntry {
    let attachment = ctx.state.current();
    let entries = attachment
        .workspaces
        .iter()
        .enumerate()
        .filter(|(slot, _)| *slot != source)
        .map(|(slot, workspace)| {
            let label = crate::view::vocabulary::workspace_slot(slot, workspace.name.as_deref());
            let entry =
                ContextMenuEntry::action(format!("{}{slot}", pane_entries::MOVE_TO_PREFIX), label)
                    .disabled(
                        !ctx.state.shows_workspace(source) || !ctx.state.can_take_workspace(slot),
                    );
            if source == attachment.active_workspace {
                with_shortcut(ctx, entry, Action::MoveToWorkspace(slot))
            } else {
                entry
            }
        });
    ContextMenuEntry::submenu(pane_entries::MOVE_TO, "Move to workspace", entries)
}

fn workspace_menu(ctx: &Context<AppRoot>, slot: usize) -> Vec<ContextMenuEntry> {
    use workspace_entries::*;
    let attachment = ctx.state.current();
    let last = attachment.workspaces.len().saturating_sub(1);
    let empty = !attachment.workspaces[slot]
        .panes
        .iter()
        .any(|pane| !pane.closing && !pane.pinned);
    // Another window shows it: that window has the workspace's own menu.
    if !ctx.state.shows_workspace(slot) {
        return vec![ContextMenuEntry::action(SWITCH, "Show window")];
    }
    let mut windows = Vec::new();
    if ctx.state.desktop_window.is_some() {
        windows.push(
            ContextMenuEntry::action(MAIN_WINDOW, "Move to main window")
                .disabled(!crate::ops::window::can_return_workspace(&ctx.state, slot)),
        );
    }
    if ctx.host().supports_windows() {
        windows.push(
            ContextMenuEntry::action(NEW_WINDOW, "Open in new window").disabled(
                !crate::ops::window::can_tear_off_workspace(&ctx.state, slot),
            ),
        );
    }
    let mut entries = vec![
        with_shortcut(
            ctx,
            ContextMenuEntry::action(SWITCH, "Switch to"),
            Action::SwitchWorkspace(slot),
        )
        .disabled(slot == attachment.active_workspace),
        ContextMenuEntry::action(RENAME, "Rename"),
        ContextMenuEntry::separator(),
        ContextMenuEntry::action(NEW, "New pane"),
        layout_menu(ctx, attachment.workspaces[slot].layout_kind),
        ContextMenuEntry::action(SYNC, "Synchronize panes")
            .checked(attachment.workspaces[slot].synchronized),
        ContextMenuEntry::separator(),
        ContextMenuEntry::action(MOVE_LEFT, "Move left").disabled(slot == 0),
        ContextMenuEntry::action(MOVE_RIGHT, "Move right").disabled(slot >= last),
    ];
    entries.extend(windows);
    entries.extend([
        ContextMenuEntry::separator(),
        ContextMenuEntry::action(KILL, "Kill panes")
            .destructive(true)
            .disabled(empty),
    ]);
    entries
}

fn layout_menu(ctx: &Context<AppRoot>, current: LayoutKind) -> ContextMenuEntry {
    let unavailable = crate::ops::control::spatial_unavailable(&ctx.state);
    ContextMenuEntry::submenu(
        "layout",
        "Layout",
        LayoutKind::all().iter().map(|kind| {
            let reason = unavailable
                .as_deref()
                .filter(|_| *kind == LayoutKind::Spatial);
            let label = match reason {
                Some(reason) => format!("{} · {reason}", kind.title()),
                None => kind.title().to_string(),
            };
            ContextMenuEntry::action(
                format!(
                    "{}{kind}",
                    workspace_entries::LAYOUT_PREFIX,
                    kind = kind.label()
                ),
                label,
            )
            .checked(*kind == current)
            .disabled(*kind == current || reason.is_some())
        }),
    )
}

/// A literal launch option, never a guess about a running model or a custom shell command.
fn model_hint(argv: &[String]) -> Option<&str> {
    let mut args = argv.iter().skip(1).map(String::as_str);
    let mut model = None;
    while let Some(arg) = args.next() {
        if arg == "--" {
            break;
        }
        let value = if arg == "--model" {
            args.next()?
        } else if let Some(value) = arg.strip_prefix("--model=") {
            value
        } else {
            continue;
        };
        if model.is_some()
            || value.is_empty()
            || value.starts_with('-')
            || !value
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.:/".contains(&c))
        {
            return None;
        }
        model = Some(value);
    }
    model
}

// The label may come from another host's config.
pub(super) fn launcher_label(agent: &crate::control::LaunchableAgent) -> String {
    crate::config::menus::clean_label(&agent.label)
        .or_else(|| crate::config::menus::clean_label(&agent.id))
        .unwrap_or_default()
}

pub(super) fn launcher_detail(agent: &crate::control::LaunchableAgent) -> Option<&str> {
    if agent.command.is_some() {
        Some("custom")
    } else {
        agent.argv.as_deref().and_then(model_hint)
    }
}

/// The agents that can start here, or nothing when there are none.
fn agents_menu(
    state: &crate::state::State,
    agents: &[crate::control::LaunchableAgent],
) -> Option<ContextMenuEntry> {
    use crate::ops::context_menu::agents::{EDIT_PREFIX, PREFIX, editable};
    if agents.is_empty() {
        return None;
    }
    let mut rows = Vec::new();
    let mut editors = Vec::new();
    for (index, agent) in agents.iter().enumerate() {
        let label = launcher_label(agent);
        if editable(state, agent) {
            editors.push(ContextMenuEntry::action(
                format!("{EDIT_PREFIX}{index}"),
                label.clone(),
            ));
        }
        let mut row = ContextMenuEntry::action(format!("{PREFIX}{index}"), label);
        if let Some(detail) = launcher_detail(agent) {
            row = row.detail(detail);
        }
        rows.push(row);
    }
    rows.push(ContextMenuEntry::separator());
    rows.push(ContextMenuEntry::action(
        crate::ops::context_menu::agents::PROJECT_ENTRY,
        "Choose project…",
    ));
    if !editors.is_empty() {
        rows.push(ContextMenuEntry::submenu(
            "configure-agents",
            "Configure launchers",
            editors,
        ));
    }
    Some(ContextMenuEntry::submenu("agents", "Launch pane", rows))
}

/// Contributed rows as a section of their own, or nothing.
fn contributed_section(menus: &[ContributedMenu]) -> Vec<ContextMenuEntry> {
    use crate::ops::context_menu::contributed::action_id;
    if menus.is_empty() {
        return Vec::new();
    }
    let mut entries = vec![ContextMenuEntry::separator()];
    for (index, menu) in menus.iter().enumerate() {
        let rows = menu.rows.iter().enumerate().map(|(row, spec)| {
            let entry = ContextMenuEntry::action(action_id(index, row), spec.label.as_str())
                .disabled(spec.disabled);
            match &spec.detail {
                Some(detail) => entry.detail(detail.as_str()),
                None => entry,
            }
        });
        if menu.submenu {
            entries.push(ContextMenuEntry::submenu(
                format!(
                    "{}menu:{index}",
                    crate::ops::context_menu::contributed::PREFIX
                ),
                menu.label.as_str(),
                rows,
            ));
        } else {
            entries.extend(rows);
        }
    }
    entries
}

fn workspace_background_menu(
    ctx: &Context<AppRoot>,
    menu: &ContextMenuState,
) -> Vec<ContextMenuEntry> {
    let mut entries = vec![
        ContextMenuEntry::action(workspace_entries::NEW, "New pane"),
        ContextMenuEntry::action(workspace_entries::NEW_FLOAT, "New floating pane"),
    ];
    entries.extend(agents_menu(&ctx.state, &menu.agents));
    entries.push(layout_menu(
        ctx,
        ctx.state.active_workspace_ref().layout_kind,
    ));
    if matches!(menu.target, ContextMenuTarget::SpatialCanvas(..)) {
        entries.extend([
            ContextMenuEntry::separator(),
            with_shortcut(
                ctx,
                ContextMenuEntry::action(workspace_entries::OVERVIEW, "Overview")
                    .checked(ctx.state.active_workspace_ref().spatial.preview()),
                Action::SpatialOverview,
            ),
            with_shortcut(
                ctx,
                ContextMenuEntry::action(workspace_entries::BOOKMARKS, "Bookmarks…"),
                Action::SpatialBookmarks,
            ),
            with_shortcut(
                ctx,
                ContextMenuEntry::action(workspace_entries::MINIMAP, "Minimap")
                    .checked(ctx.state.active_workspace_ref().minimap),
                Action::SpatialMinimap,
            ),
            with_shortcut(
                ctx,
                ContextMenuEntry::action(workspace_entries::TIDY, "Tidy canvas"),
                Action::SpatialTidy,
            ),
        ]);
    }
    entries.extend(contributed_section(&menu.contributed));
    entries
}

fn session_menu(
    ctx: &Context<AppRoot>,
    entry: &crate::session::discovery::DiscoveredSession,
) -> Vec<ContextMenuEntry> {
    use session_entries::*;
    let killing = ctx.state.remote.session_is_killing(entry);
    let mut entries = Vec::new();
    let restorable = crate::ops::session::session_row_is_restorable(entry);
    let last_seen = crate::ops::session::session_row_is_last_seen(entry);
    if restorable {
        entries.push(ContextMenuEntry::action(OPEN, "Restore").disabled(killing));
    } else if crate::ops::session::session_row_is_current_offline(&ctx.state, entry) {
        let label = if ctx.state.current().remote_session_lost {
            "Open"
        } else {
            "Reconnect"
        };
        entries.push(ContextMenuEntry::action(OPEN, label).disabled(killing));
    } else if !crate::ops::session::session_row_is_current(&ctx.state, entry) {
        let verb = crate::view::vocabulary::session_presence_for(
            &ctx.state,
            &entry.name,
            entry.remote_target.as_ref(),
        )
        .discovered(&entry.status)
        .verb()
        .unwrap_or("attach");
        entries.push(ContextMenuEntry::action(OPEN, capitalized(verb)).disabled(killing));
    }
    if crate::ops::session::session_row_can_disconnect(&ctx.state, entry) {
        entries.push(ContextMenuEntry::action(DISCONNECT, "Disconnect").disabled(killing));
    }
    if restorable || last_seen {
        entries.push(ContextMenuEntry::action(KILL, "Forget").destructive(true));
        return entries;
    }
    // Selecting a menu item confirms it immediately.
    let action = |id, label| {
        let item = ContextMenuEntry::action(id, label);
        match ctx.state.linked_kill_warning(
            &entry.name,
            entry.remote_target.as_ref(),
            id == RESTART,
        ) {
            Some(warning) => item.detail(warning),
            None => item,
        }
    };
    entries.push(action(RESTART, "Restart").disabled(
        !crate::ops::session::can_restart_discovered_session(&ctx.state, entry),
    ));
    entries.push(
        action(KILL, "Kill")
            .destructive(true)
            .disabled(killing || !crate::ops::session::session_row_can_kill(entry)),
    );
    entries
}

fn preview_entry(
    ctx: &Context<AppRoot>,
    location: &crate::state::AgentLocation,
) -> ContextMenuEntry {
    ContextMenuEntry::action(pane_entries::PREVIEW, "Preview pane")
        .disabled(crate::state::PanePreview::new(&ctx.state, location).is_err())
}

fn agent_menu(
    ctx: &Context<AppRoot>,
    location: &crate::state::AgentLocation,
) -> Vec<ContextMenuEntry> {
    let open = ctx.state.config.sidebar.agents_config().open;
    let background = crate::ops::agents::background_conversation(&ctx.state, location).is_some();
    if !background {
        // The agent already on screen has nowhere to go.
        let on_screen = crate::view::agents::global_agent_rows(&ctx.state)
            .iter()
            .any(|row| &row.location == location && row.is_on_screen(&ctx.state));
        let label = crate::ops::agents::open_label(location, crate::config::AgentRowOpen::Switch);
        return vec![
            ContextMenuEntry::action(agent_entries::OPEN, capitalized(label)).disabled(on_screen),
        ];
    }
    vec![
        ContextMenuEntry::action(
            agent_entries::OPEN,
            capitalized(crate::ops::agents::open_label(location, open)),
        ),
        ContextMenuEntry::action(
            agent_entries::OPEN_OTHER,
            capitalized(crate::ops::agents::open_label(location, open.other())),
        ),
    ]
}

/// A footer verb (`go to`) as a menu entry (`Go to`).
pub(crate) fn capitalized(verb: &str) -> String {
    let mut chars = verb.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::model_hint;

    #[test]
    fn only_a_single_explicit_model_option_is_shown() {
        let hint = |words: &[&str]| {
            let argv = words
                .iter()
                .map(|word| word.to_string())
                .collect::<Vec<_>>();
            model_hint(&argv).map(str::to_string)
        };
        assert_eq!(hint(&["agent", "--model", "a"]).as_deref(), Some("a"));
        assert_eq!(
            hint(&["agent", "--model=provider/b"]).as_deref(),
            Some("provider/b")
        );
        assert!(hint(&["agent", "--model", "a", "--model=b"]).is_none());
        assert!(hint(&["agent", "--", "--model", "prompt"]).is_none());
        assert!(hint(&["agent", "--model", "bad\nlabel"]).is_none());
    }
}
