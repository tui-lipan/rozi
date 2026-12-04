use tui_lipan::FileTreeExplorerFocusOrigin;
use tui_lipan::prelude::*;

use crate::AppRoot;
use crate::update::sidebar::polling::{arm_agent_tick, refresh_active_tabs};

/// Re-aim keyboard focus at the active tab's body after the previous one unmounted. A no-op unless
/// the sidebar already had the keyboard — switching tabs with the mouse must not steal it.
pub(crate) fn refocus_body(ctx: &mut Context<AppRoot>) {
    if !ctx.state.sidebar.focused {
        return;
    }
    let key = crate::view::sidebar_focus_key(ctx);
    ctx.request_focus(key);
}

pub(crate) fn visibility_changed(ctx: &mut Context<AppRoot>) -> Update {
    ctx.state.sidebar.layout_epoch = ctx.state.sidebar.layout_epoch.wrapping_add(1);
    ctx.state.sidebar.width_drag_side = None;
    // Hiding the sidebar unmounts the body, so hand the keyboard back before it disappears rather
    // than leaving focus on a widget that is about to stop existing.
    if ctx.state.sidebar.focused
        && !ctx
            .state
            .sidebar_panel_visible(ctx.state.sidebar.active_panel_index())
    {
        if ctx.state.sidebar.any_shown() {
            ctx.state.sidebar.select_shown_panel();
            refocus_body(ctx);
        } else {
            ctx.state.sidebar.focused = false;
            release_focus(ctx);
        }
    }
    if !ctx.state.sidebar_shown() {
        ctx.state.sidebar.width_preview = None;
        ctx.state.sidebar.right_width_preview = None;
        ctx.state.sidebar.tab_drag = None;
    }
    ctx.state.sidebar.invalidate_sessions();
    ctx.state.sidebar.invalidate_commands();
    arm_agent_tick(ctx);
    refresh_active_tabs(ctx)
}

/// `focus-sidebar`: restore like the global toggle if hidden, then focus a shown panel.
/// Sidebar targets opt out of Tab and their parent rejects pointer focus, so an explicit keyed
/// request is the only way in.
pub(crate) fn focus_body(ctx: &mut Context<AppRoot>) -> Update {
    let previous_shown = ctx.state.sidebar.shown;
    if !ctx.state.sidebar.any_shown() {
        ctx.state.sidebar.show_restored();
    }
    ctx.state.sidebar.select_shown_panel();
    let revealed = if previous_shown != ctx.state.sidebar.shown {
        visibility_changed(ctx)
    } else {
        Update::none()
    };
    // Resolves after reconciliation, so requesting it in the same pass that reveals the sidebar is
    // fine even though the body has not mounted yet.
    let key = crate::view::sidebar_focus_key(ctx);
    ctx.request_focus(key);
    // The request resolves after reconciliation, so record command-entered sidebar modality now.
    // Pointer-entered explorer focus deliberately does not set this product-level state.
    ctx.state.sidebar.focused = true;
    if let Some(panel) = ctx.state.sidebar.active_panel_mut() {
        panel.suppress_row_hover = true;
    }
    ctx.state.commands_dirty = true;
    Update::full().merge(revealed)
}

/// Escape from the sidebar or a pointer-focused explorer: give the keyboard back to the focused
/// pane.
pub(crate) fn blur_body(ctx: &mut Context<AppRoot>) -> Update {
    ctx.state.sidebar.focused = false;
    ctx.state.sidebar.explorer_entered_from_tree = false;
    ctx.state.commands_dirty = true;
    release_focus(ctx);
    Update::full()
}

pub(crate) fn explorer_focus(
    ctx: &mut Context<AppRoot>,
    origin: Option<FileTreeExplorerFocusOrigin>,
) -> Update {
    ctx.state.sidebar.explorer_entered_from_tree =
        origin == Some(FileTreeExplorerFocusOrigin::Tree);
    Update::none()
}

/// The explorer committed its query with Enter and returned focus to the tree. This is a real
/// sidebar-mode entry, unlike a pointer click into the explorer, so restore the sidebar cursor and
/// its keyboard ownership before the next key arrives.
pub(crate) fn tree_focused(ctx: &mut Context<AppRoot>) -> Update {
    ctx.state.sidebar.focused = true;
    ctx.state.sidebar.explorer_entered_from_tree = false;
    if let Some(panel) = ctx.state.sidebar.active_panel_mut() {
        panel.suppress_row_hover = true;
    }
    ctx.state.commands_dirty = true;
    Update::full()
}

/// Drop focus from the sidebar body and hand it to the focused pane when there is one to hand it
/// to. The unconditional `blur` matters: a pane whose terminal has not come up yet refuses focus,
/// and without this the sidebar would keep the keyboard with no way out.
pub(crate) fn release_focus(ctx: &mut Context<AppRoot>) {
    ctx.blur();
    crate::ops::focus::request_current_pane_focus(ctx);
}

/// Tab / Shift-Tab while the body has focus. Cycling remounts the body under a new key, so focus
/// has to be re-requested for the tab the user just landed on.
pub(crate) fn cycle_tab(ctx: &mut Context<AppRoot>, forward: bool) -> Update {
    if !ctx.state.sidebar_shown() {
        return Update::none();
    }
    ctx.state.sidebar.select_shown_panel();
    let panel = ctx.state.sidebar.active_panel_index();
    ctx.state.sidebar.layout_epoch = ctx.state.sidebar.layout_epoch.wrapping_add(1);
    ctx.state.sidebar.cycle(panel, forward);
    if let Some(panel) = ctx.state.sidebar.panels.get_mut(panel) {
        panel.cursor = 0;
        panel.suppress_row_hover = true;
        panel.hovered_row = None;
    }
    let update = visibility_changed(ctx);
    refocus_body(ctx);
    update
}

pub(crate) fn focus_panel(ctx: &mut Context<AppRoot>, down: bool) -> Update {
    let current = ctx.state.sidebar.active_panel_index();
    let Some(panel) = ctx.state.sidebar.panels.get(current) else {
        return Update::none();
    };
    let side = panel.dock;
    let indices: Vec<_> = ctx
        .state
        .sidebar
        .panels
        .iter()
        .enumerate()
        .filter(|(_, p)| p.dock == side)
        .map(|(i, _)| i)
        .collect();
    let at = indices.iter().position(|i| *i == current).unwrap_or(0);
    let next = indices[if down {
        (at + 1).min(indices.len() - 1)
    } else {
        at.saturating_sub(1)
    }];
    if ctx.state.sidebar.active_panel_index() == next {
        return Update::none();
    }
    ctx.state.sidebar.select_panel(next);
    if let Some(panel) = ctx.state.sidebar.active_panel_mut() {
        panel.suppress_row_hover = true;
    }
    refocus_body(ctx);
    Update::full()
}

pub(crate) fn reorder_active_tab(ctx: &mut Context<AppRoot>, right: bool) -> Update {
    let panel = ctx.state.sidebar.active_panel_index();
    let Some(panel_state) = ctx.state.sidebar.panels.get(panel) else {
        return Update::none();
    };
    let Some(active) = panel_state.active_tab.as_ref() else {
        return Update::none();
    };
    let Some(from) = panel_state.tabs.iter().position(|id| id == active) else {
        return Update::none();
    };
    let to = if right {
        (from + 1).min(panel_state.tabs.len().saturating_sub(1))
    } else {
        from.saturating_sub(1)
    };
    if !ctx.state.sidebar.reorder_tab(panel, from, to) {
        return Update::none();
    }
    crate::update::sidebar::sync_and_persist_panels(ctx);
    Update::render()
}

pub(crate) fn move_active_tab_to_panel(ctx: &mut Context<AppRoot>, down: bool) -> Update {
    let from_panel = ctx.state.sidebar.active_panel_index();
    let Some(panel) = ctx.state.sidebar.panels.get(from_panel) else {
        return Update::none();
    };
    let side = panel.dock;
    let Some(active) = panel.active_tab.clone() else {
        return Update::none();
    };
    let side_indices: Vec<usize> = ctx
        .state
        .sidebar
        .panels
        .iter()
        .enumerate()
        .filter(|(_, p)| p.dock == side)
        .map(|(i, _)| i)
        .collect();
    let Some(pos) = side_indices.iter().position(|&i| i == from_panel) else {
        return Update::none();
    };
    if down && pos + 1 == side_indices.len() {
        if ctx.state.sidebar.panels[from_panel].tabs.len() < 2
            || side_indices.len() >= crate::config::SIDEBAR_MAX_PANELS
        {
            return Update::none();
        }
        if ctx
            .state
            .config
            .sidebar
            .layout
            .place_in_new_panel(active.as_str(), side)
            .is_none()
        {
            return Update::none();
        }
        ctx.state
            .sidebar
            .apply_configured_panels(&ctx.state.config.sidebar);
        super::select_tab_panel(ctx, &active);
        super::save_layout(ctx);
        let update = visibility_changed(ctx);
        refocus_body(ctx);
        return Update::full().merge(update);
    }
    let to_panel = if down {
        side_indices[pos + 1]
    } else if pos > 0 {
        side_indices[pos - 1]
    } else {
        return Update::none();
    };
    let Some(from) = ctx.state.sidebar.panels[from_panel]
        .tabs
        .iter()
        .position(|id| id == &active)
    else {
        return Update::none();
    };
    let to = ctx.state.sidebar.panels[to_panel].tabs.len();
    if !ctx
        .state
        .sidebar
        .transfer_tab(from_panel, to_panel, from, to)
    {
        return Update::none();
    }
    ctx.state.sidebar.layout_epoch = ctx.state.sidebar.layout_epoch.wrapping_add(1);
    ctx.state.sidebar.select_panel(to_panel);
    crate::update::sidebar::sync_and_persist_panels(ctx);
    super::select_tab_panel(ctx, &active);
    let update = visibility_changed(ctx);
    refocus_body(ctx);
    Update::full().merge(update)
}

/// A real pointer move ends keyboard modality and lets row hover follow the pointer again.
pub(crate) fn pointer_moved(ctx: &mut Context<AppRoot>, panel: usize) -> Update {
    let Some(panel) = ctx.state.sidebar.panels.get_mut(panel) else {
        return Update::none();
    };
    if !panel.suppress_row_hover {
        return Update::none();
    }
    panel.suppress_row_hover = false;
    // Re-enabling the rows' hover effects changes how the row list describes itself, so the view has
    // to run - but the description is the same shape, so reconciling it is enough.
    Update::render()
}

/// The pointer entered or left a row, which is what reveals that row's ✕.
///
/// A leave only clears when it is still this row's, so a stale leave queued while the pointer moves
/// directly between rows cannot clear the newer row's hover.
pub(crate) fn row_hover(
    ctx: &mut Context<AppRoot>,
    panel: usize,
    index: usize,
    hovered: bool,
) -> Update {
    let Some(panel) = ctx.state.sidebar.panels.get_mut(panel) else {
        return Update::none();
    };
    let next = if hovered {
        Some(index)
    } else if panel.hovered_row == Some(index) {
        None
    } else {
        return Update::none();
    };
    if panel.hovered_row == next {
        return Update::none();
    }
    panel.hovered_row = next;
    if panel.hovered_close != next {
        panel.hovered_close = None;
    }
    // A click-only region does not repaint on a hover transition by itself, and the ✕ appearing is
    // exactly what the transition has to show — so the view has to run. `layout` rather than `full`:
    // the row list is described the same way either side of the transition, one glyph aside, so
    // re-running the view and reconciling is enough without rebuilding the whole element tree.
    Update::render()
}

/// The pointer entered or left a row's ✕. Like [`row_hover`], a leave only clears its own row.
pub(crate) fn close_hover(
    ctx: &mut Context<AppRoot>,
    panel: usize,
    index: usize,
    hovered: bool,
) -> Update {
    let Some(panel) = ctx.state.sidebar.panels.get_mut(panel) else {
        return Update::none();
    };
    let next = if hovered {
        Some(index)
    } else if panel.hovered_close == Some(index) {
        None
    } else {
        return Update::none();
    };
    if panel.hovered_close == next {
        return Update::none();
    }
    panel.hovered_close = next;
    Update::render()
}

pub(crate) fn other_dock(ctx: &mut Context<AppRoot>, transfer: bool) -> Update {
    let from_side = super::active_side(ctx);
    let side = from_side.toggled();
    let index = usize::from(side == crate::config::SidebarPosition::Right);
    if !ctx.state.sidebar.shown[index] {
        return Update::none();
    }
    let from_pos = ctx
        .state
        .sidebar
        .active_panel()
        .and_then(|active| {
            ctx.state
                .sidebar
                .panels
                .iter()
                .filter(|p| p.dock == from_side)
                .position(|p| p.home == active.home)
        })
        .unwrap_or(0);
    let other_indices: Vec<usize> = ctx
        .state
        .sidebar
        .panels
        .iter()
        .enumerate()
        .filter(|(_, p)| p.dock == side)
        .map(|(i, _)| i)
        .collect();
    if !transfer {
        let Some(&target) = other_indices.get(from_pos.min(other_indices.len().saturating_sub(1)))
        else {
            return Update::none();
        };
        ctx.state.sidebar.select_panel(target);
        let update = visibility_changed(ctx);
        if !ctx.state.sidebar.focused {
            ctx.state.sidebar.focused = true;
        }
        refocus_body(ctx);
        return update;
    }
    let Some(id) = ctx.state.sidebar.active_tab().cloned() else {
        return Update::none();
    };
    let dest_home = other_indices
        .get(from_pos.min(other_indices.len().saturating_sub(1)))
        .map(|&target| ctx.state.sidebar.panels[target].home)
        .unwrap_or(0);
    ctx.state
        .config
        .sidebar
        .layout
        .place(id.as_str(), side, dest_home);
    // Enter the destination at its inner edge: first on the right, last on the left.
    if side == crate::config::SidebarPosition::Right {
        let tabs = &mut ctx.state.config.sidebar.layout.dock_mut(side).panels[dest_home].tabs;
        tabs.retain(|tab| tab != id.as_str());
        tabs.insert(0, id.as_str().to_string());
    }
    ctx.state.config.sidebar.layout.prune_empty_panels();
    ctx.state
        .sidebar
        .apply_configured_panels(&ctx.state.config.sidebar);
    super::select_tab_panel(ctx, &id);
    super::save_layout(ctx);
    let update = visibility_changed(ctx);
    if !ctx.state.sidebar.focused {
        ctx.state.sidebar.focused = true;
    }
    refocus_body(ctx);
    Update::full().merge(update)
}

/// Directional focus never opens a disabled dock or wraps away from the requested direction.
pub(crate) fn focus_dock(ctx: &mut Context<AppRoot>, right: bool) -> Update {
    if (super::active_side(ctx) == crate::config::SidebarPosition::Right) == right {
        return Update::none();
    }
    other_dock(ctx, false)
}

/// Arrange tabs horizontally; at the inner edge, continue into the other visible dock.
pub(crate) fn move_tab_horizontal(ctx: &mut Context<AppRoot>, right: bool) -> Update {
    let Some(panel) = ctx.state.sidebar.active_panel() else {
        return Update::none();
    };
    let Some(at) = panel
        .tabs
        .iter()
        .position(|id| Some(id) == panel.active_tab.as_ref())
    else {
        return Update::none();
    };
    if (right && at + 1 < panel.tabs.len()) || (!right && at > 0) {
        return reorder_active_tab(ctx, right);
    }
    if (panel.dock == crate::config::SidebarPosition::Right) == right {
        return Update::none();
    }
    other_dock(ctx, true)
}
