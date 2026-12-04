mod manager;
pub(crate) use manager::*;
pub(crate) mod activation;
pub(crate) mod navigation;
pub(crate) mod polling;
pub(crate) mod sessions;
pub(crate) mod tree;
pub(crate) mod tree_rows;
pub(crate) mod worktrees;

#[cfg(test)]
mod tests;

pub(crate) use activation::*;
pub(crate) use navigation::*;
pub(crate) use polling::*;
pub(crate) use sessions::*;
pub(crate) use tree::*;
pub(crate) use tree_rows::{row_expanded, row_selected};
pub(crate) use worktrees::sync_worktrees_tab;

use tui_lipan::prelude::*;

use crate::AppRoot;
use crate::state::ToastChannel;

pub(crate) fn tab_selected(ctx: &mut Context<AppRoot>, panel: usize, index: usize) -> Update {
    let Some(id) = ctx
        .state
        .sidebar
        .panels
        .get(panel)
        .and_then(|panel| panel.tabs.get(index))
        .cloned()
    else {
        return Update::none();
    };
    if ctx
        .state
        .config
        .sidebar
        .tabs
        .iter()
        .any(|tab| tab.id() == id)
    {
        if ctx.state.sidebar.active_tab_in(panel) == Some(&id) {
            let changed_panel = ctx.state.sidebar.active_panel_index() != panel;
            ctx.state.sidebar.select_panel(panel);
            if changed_panel {
                refocus_body(ctx);
                return Update::full();
            }
            return Update::none();
        }
        let Some(panel_state) = ctx.state.sidebar.panels.get_mut(panel) else {
            return Update::none();
        };
        if !panel_state.tabs.contains(&id) {
            return Update::none();
        }
        ctx.state.sidebar.layout_epoch = ctx.state.sidebar.layout_epoch.wrapping_add(1);
        ctx.state.sidebar.invalidate_sessions();
        ctx.state.sidebar.invalidate_commands();
        ctx.state.sidebar.select_panel(panel);
        let panel_state = &mut ctx.state.sidebar.panels[panel];
        panel_state.active_tab = Some(id);
        // A different tab is a different row list; carrying the old index over would drop the
        // cursor somewhere arbitrary.
        panel_state.cursor = 0;
        panel_state.suppress_row_hover = true;
        panel_state.hovered_row = None;
        // Clicking the tab strip does not move focus — the strip is not focusable and the sidebar
        // is outside click-to-focus — but the body it was on unmounts, and focus goes with it. The
        // file tree feels this worst: each tree keys on its root, so even Files -> Git is a
        // remount, and without this the keyboard would be left pointing at nothing.
        refocus_body(ctx);
        arm_agent_tick(ctx);
        refresh_active_tabs(ctx)
    } else {
        Update::none()
    }
}

pub(crate) fn tab_reordered(
    ctx: &mut Context<AppRoot>,
    panel: usize,
    event: DraggableTabReorderEvent,
) -> Update {
    if !ctx.state.sidebar.reorder_tab(panel, event.from, event.to) {
        return Update::none();
    }
    sync_and_persist_panels(ctx);
    Update::render()
}

pub(crate) fn tab_transferred(
    ctx: &mut Context<AppRoot>,
    event: DraggableTabTransferEvent,
) -> Update {
    let Some(from_panel) = crate::view::sidebar::panel_from_bar_id(&ctx.state, &event.from_bar)
    else {
        return Update::none();
    };
    let Some(to_panel) = crate::view::sidebar::panel_from_bar_id(&ctx.state, &event.to_bar) else {
        return Update::none();
    };
    let moved_id = ctx
        .state
        .sidebar
        .panels
        .get(from_panel)
        .and_then(|panel| panel.tabs.get(event.from))
        .cloned();
    if !ctx
        .state
        .sidebar
        .transfer_tab(from_panel, to_panel, event.from, event.to)
    {
        return Update::none();
    }
    ctx.state.sidebar.layout_epoch = ctx.state.sidebar.layout_epoch.wrapping_add(1);
    ctx.state.sidebar.select_panel(to_panel);
    sync_and_persist_panels(ctx);
    if ctx.state.sidebar.tab_drag.is_none()
        && let Some(id) = moved_id
    {
        select_tab_panel(ctx, &id);
    }
    let update = visibility_changed(ctx);
    refocus_body(ctx);
    update
}

pub(crate) fn tab_drag_started(
    ctx: &mut Context<AppRoot>,
    event: tui_lipan::DraggableTabDragStartEvent,
) -> Update {
    let Some(bar_id) = event.bar_id.as_deref() else {
        return Update::none();
    };
    let Some(panel) = crate::view::sidebar::panel_from_bar_id(&ctx.state, bar_id) else {
        return Update::none();
    };
    let Some(tab_id) = ctx
        .state
        .sidebar
        .panels
        .get(panel)
        .and_then(|p| p.tabs.get(event.index))
        .cloned()
    else {
        return Update::none();
    };
    ctx.state.sidebar.tab_drag = Some(crate::state::SidebarTabDrag {
        tab_id,
        hovered_drop_dock: None,
    });
    Update::full()
}

pub(crate) fn tab_drop_zone_hover(
    ctx: &mut Context<AppRoot>,
    side: crate::config::SidebarPosition,
    hovered: bool,
) -> Update {
    let Some(drag) = ctx.state.sidebar.tab_drag.as_mut() else {
        return Update::none();
    };
    let next = if hovered {
        Some(side)
    } else if drag.hovered_drop_dock == Some(side) {
        None
    } else {
        return Update::none();
    };
    if drag.hovered_drop_dock == next {
        return Update::none();
    }
    drag.hovered_drop_dock = next;
    Update::render()
}

pub(crate) fn tab_drop_zone_dropped(
    ctx: &mut Context<AppRoot>,
    side: crate::config::SidebarPosition,
    bar_id: Option<&str>,
    index: usize,
) -> Update {
    let dragged = ctx.state.sidebar.tab_drag.take();
    let tab_id = bar_id
        .and_then(|bar_id| crate::view::sidebar::panel_from_bar_id(&ctx.state, bar_id))
        .and_then(|panel| ctx.state.sidebar.panels.get(panel))
        .and_then(|panel| panel.tabs.get(index))
        .cloned()
        .or_else(|| dragged.map(|d| d.tab_id));
    let Some(tab_id) = tab_id else {
        return Update::full();
    };
    place_in_new_panel(ctx, &tab_id, side);
    ctx.state.config.sidebar.layout.prune_empty_panels();
    ctx.state
        .sidebar
        .apply_configured_panels(&ctx.state.config.sidebar);
    select_tab_panel(ctx, &tab_id);
    save_layout(ctx);
    let update = visibility_changed(ctx);
    refocus_body(ctx);
    Update::full().merge(update)
}

pub(crate) fn tab_drag_ended(
    ctx: &mut Context<AppRoot>,
    _event: tui_lipan::DraggableTabDragEndEvent,
) -> Update {
    let had_drag = ctx.state.sidebar.tab_drag.take().is_some();
    if panels_need_pruning(&ctx.state) {
        let active = ctx.state.sidebar.active_tab().cloned();
        ctx.state.config.sidebar.layout.prune_empty_panels();
        ctx.state
            .sidebar
            .apply_configured_panels(&ctx.state.config.sidebar);
        if let Some(id) = active {
            select_tab_panel(ctx, &id);
        }
        save_layout(ctx);
        let update = visibility_changed(ctx);
        refocus_body(ctx);
        return Update::full().merge(update);
    }
    if had_drag {
        Update::full()
    } else {
        Update::none()
    }
}

pub(crate) fn select_tab_panel(ctx: &mut Context<AppRoot>, id: &crate::config::SidebarTabId) {
    if let Some(index) = ctx
        .state
        .sidebar
        .panels
        .iter()
        .position(|panel| panel.tabs.contains(id))
    {
        ctx.state.sidebar.panels[index].active_tab = Some(id.clone());
        ctx.state.sidebar.select_panel(index);
    }
}

pub(crate) fn dock_panels_resized(
    ctx: &mut Context<AppRoot>,
    side: crate::config::SidebarPosition,
    event: SplitterResizeEvent,
) -> Update {
    resize_weights(ctx, side, event.weights)
}

fn dock_panel_homes(ctx: &Context<AppRoot>, side: crate::config::SidebarPosition) -> Vec<usize> {
    ctx.state
        .sidebar
        .panels
        .iter()
        .filter(|panel| panel.dock == side)
        .map(|panel| panel.home)
        .collect()
}

fn resize_weights(
    ctx: &mut Context<AppRoot>,
    side: crate::config::SidebarPosition,
    weights: Vec<f32>,
) -> Update {
    let homes = dock_panel_homes(ctx, side);
    if weights.len() != homes.len() || weights.iter().any(|w| !w.is_finite() || *w <= 0.0) {
        return Update::none();
    }
    let dock = ctx.state.config.sidebar.layout.dock_mut(side);
    let visible_total: f64 = homes
        .iter()
        .map(|&home| {
            dock.panels
                .get(home)
                .map_or(1.0, |panel| f64::from(panel.weight))
        })
        .sum();
    let weight_sum: f64 = weights.iter().map(|&w| f64::from(w)).sum();
    for (&home, weight) in homes.iter().zip(&weights) {
        if let Some(panel) = dock.panels.get_mut(home) {
            panel.weight =
                ((f64::from(*weight) / weight_sum * visible_total) as f32).max(f32::MIN_POSITIVE);
        }
    }
    save_layout(ctx);
    Update::full()
}

pub(crate) fn panels_resized(ctx: &mut Context<AppRoot>, event: SplitterResizeEvent) -> Update {
    let side = active_side(ctx);
    dock_panels_resized(ctx, side, event)
}

fn widths_from_resize_event(
    ctx: &Context<AppRoot>,
    event: &SplitterResizeEvent,
) -> [Option<u16>; 2] {
    use crate::config::SidebarPosition::{Left, Right};
    let viewport = ctx.viewport();
    let visible = [
        ctx.state.dock_reserved_width(viewport, Left) > 0,
        ctx.state.dock_reserved_width(viewport, Right) > 0,
    ];
    let handles = visible.iter().filter(|v| **v).count() as u16;
    if event.weights.len() != usize::from(handles) + 1 {
        return [None, None];
    }
    let available = viewport.w.saturating_sub(handles);
    [0, 1].map(|side| {
        if !visible[side] {
            return None;
        }
        let index = if side == 0 {
            0
        } else {
            event.weights.len().checked_sub(1)?
        };
        event
            .weights
            .get(index)
            .map(|w| ((*w * f32::from(available)).round() as u16).saturating_add(1))
    })
}

fn detect_width_drag(ctx: &mut Context<AppRoot>, event: &SplitterResizeEvent) {
    if ctx.state.sidebar.width_drag_side.is_some() {
        return;
    }
    let widths = widths_from_resize_event(ctx, event);
    for (index, side) in [
        crate::config::SidebarPosition::Left,
        crate::config::SidebarPosition::Right,
    ]
    .into_iter()
    .enumerate()
    {
        if let Some(width) = widths[index]
            && width != ctx.state.dock_reserved_width(ctx.viewport(), side)
        {
            ctx.state.sidebar.width_drag_side = Some(side);
            break;
        }
    }
}

pub(crate) fn width_resizing(ctx: &mut Context<AppRoot>, event: SplitterResizeEvent) -> Update {
    detect_width_drag(ctx, &event);
    let widths = widths_from_resize_event(ctx, &event);
    ctx.state.sidebar.width_preview = widths[0];
    ctx.state.sidebar.right_width_preview = widths[1];
    Update::full()
}

pub(crate) fn width_resized(ctx: &mut Context<AppRoot>, event: SplitterResizeEvent) -> Update {
    detect_width_drag(ctx, &event);
    let changed_side = ctx.state.sidebar.width_drag_side.take();
    let widths = widths_from_resize_event(ctx, &event);
    ctx.state.sidebar.width_preview = None;
    ctx.state.sidebar.right_width_preview = None;
    for (index, side) in [
        crate::config::SidebarPosition::Left,
        crate::config::SidebarPosition::Right,
    ]
    .into_iter()
    .enumerate()
    {
        if changed_side == Some(side)
            && let Some(width) = widths[index]
        {
            ctx.state.config.sidebar.layout.dock_mut(side).width = width.clamp(
                crate::config::SIDEBAR_MIN_WIDTH,
                crate::config::SIDEBAR_MAX_WIDTH,
            );
        }
    }
    save_layout(ctx);
    Update::full()
}

pub(crate) fn save_layout(ctx: &mut Context<AppRoot>) {
    persist_sidebar_preference(
        ctx,
        crate::config::persist_sidebar_layout(
            &ctx.state.config.sidebar.layout,
            ctx.state.config.sidebar.startup,
        ),
    );
}

pub(crate) fn active_side(ctx: &Context<AppRoot>) -> crate::config::SidebarPosition {
    let sidebar = &ctx.state.sidebar;
    sidebar
        .active_shown_panel()
        .map(|p| p.dock)
        .or_else(|| sidebar.shown_dock())
        .or_else(|| sidebar.active_panel().map(|p| p.dock))
        .unwrap_or_default()
}

pub(crate) fn place_in_new_panel(
    ctx: &mut Context<AppRoot>,
    id: &crate::config::SidebarTabId,
    side: crate::config::SidebarPosition,
) -> bool {
    if !ctx
        .state
        .sidebar
        .can_create_panel(&ctx.state.config.sidebar, id, side)
    {
        return false;
    }
    ctx.state
        .config
        .sidebar
        .layout
        .place_in_new_panel(id.as_str(), side);
    true
}

pub(crate) fn sync_and_persist_panels(ctx: &mut Context<AppRoot>) {
    let layout = &mut ctx.state.config.sidebar.layout;
    for panel in &ctx.state.sidebar.panels {
        let homes = panel.saved_homes();
        for id in &panel.tabs {
            if !layout
                .location(id.as_str())
                .is_some_and(|(side, home)| side == panel.dock && homes.contains(&home))
            {
                layout.place(id.as_str(), panel.dock, panel.home);
            }
        }
        let dock = layout.dock_mut(panel.dock);
        // Keep the slots of hidden and unavailable tabs, including in saved panels
        // sharing the last visible panel.
        let mut order = panel.tabs.iter();
        for slot in dock
            .panels
            .iter_mut()
            .enumerate()
            .filter(|(home, _)| homes.contains(home))
            .flat_map(|(_, saved)| &mut saved.tabs)
        {
            if panel.tabs.iter().any(|id| id.as_str() == slot) {
                *slot = order.next().unwrap().as_str().to_string();
            }
        }
    }
    // Keep emptied panels mounted until the pointer releases a live drag.
    if ctx.state.sidebar.tab_drag.is_none() && panels_need_pruning(&ctx.state) {
        ctx.state.config.sidebar.layout.prune_empty_panels();
        ctx.state
            .sidebar
            .apply_configured_panels(&ctx.state.config.sidebar);
    }
    save_layout(ctx);
}

fn panels_need_pruning(state: &crate::state::State) -> bool {
    let layout = &state.config.sidebar.layout;
    state
        .sidebar
        .panels
        .iter()
        .any(|panel| panel.tabs.is_empty())
        || layout
            .left
            .panels
            .iter()
            .chain(&layout.right.panels)
            .any(|panel| panel.tabs.is_empty())
}

pub(crate) fn persist_sidebar_preference(
    ctx: &mut Context<AppRoot>,
    result: std::result::Result<std::path::PathBuf, String>,
) {
    if let Err(error) = result {
        crate::pane::pty_events::notify_on(
            ctx,
            ToastChannel::PreferenceSave,
            Some("Sidebar preference not saved".to_string()),
            error,
        );
    }
}

/// Runtime visibility belongs to this client and never writes preferences.
pub(crate) fn toggle_visible(ctx: &mut Context<AppRoot>) -> Update {
    ctx.state.sidebar.toggle_all();
    visibility_changed(ctx)
}

pub(crate) fn toggle_dock(
    ctx: &mut Context<AppRoot>,
    side: crate::config::SidebarPosition,
) -> Update {
    ctx.state.sidebar.toggle_dock(side);
    visibility_changed(ctx)
}

pub(crate) fn resize_width(ctx: &mut Context<AppRoot>, handle_right: bool) -> Update {
    let side = active_side(ctx);
    let wider = if side == crate::config::SidebarPosition::Left {
        handle_right
    } else {
        !handle_right
    };
    let width = ctx
        .state
        .config
        .sidebar
        .layout
        .dock(side)
        .width
        .saturating_add_signed(if wider { 2 } else { -2 });
    set_width(ctx, width)
}

pub(crate) fn set_width(ctx: &mut Context<AppRoot>, width: u16) -> Update {
    let side = active_side(ctx);
    ctx.state.config.sidebar.layout.dock_mut(side).width = width.clamp(
        crate::config::SIDEBAR_MIN_WIDTH,
        crate::config::SIDEBAR_MAX_WIDTH,
    );
    save_layout(ctx);
    Update::full()
}

pub(crate) fn resize_panel_split(ctx: &mut Context<AppRoot>, down: bool) -> Update {
    let Some(panel) = ctx.state.sidebar.active_shown_panel() else {
        return Update::none();
    };
    let side = panel.dock;
    let active_home = panel.home;
    let homes = dock_panel_homes(ctx, side);
    if homes.len() < 2 {
        return Update::none();
    }
    let pos = homes
        .iter()
        .position(|&home| home == active_home)
        .unwrap_or(0);
    let boundary = pos.min(homes.len() - 2);
    let mut weights = ctx
        .state
        .config
        .sidebar
        .layout
        .dock(side)
        .displayed_weights(&homes);
    let delta = if down {
        0.05_f32.min((weights[boundary + 1] - 0.1).max(0.0))
    } else {
        -0.05_f32.min((weights[boundary] - 0.1).max(0.0))
    };
    weights[boundary] += delta;
    weights[boundary + 1] -= delta;
    resize_weights(ctx, side, weights)
}

/// Whether the pointer or the keyboard cursor is in a tab whose rows open a second way with Ctrl:
/// checkouts in Worktrees, and background agent runs wherever agent rows are listed. There, holding
/// Ctrl makes the rows say what Ctrl+click does.
pub(crate) fn ctrl_preview_active(state: &crate::state::State) -> bool {
    use crate::config::SidebarTab;
    state.modal_overlay().is_none()
        && state
            .sidebar
            .panels
            .iter()
            .enumerate()
            .any(|(index, panel)| {
                state.sidebar_panel_visible(index)
                    && matches!(
                        state.active_sidebar_tab(index),
                        Some(
                            SidebarTab::Worktrees
                                | SidebarTab::Agents { .. }
                                | SidebarTab::Activity { .. }
                                | SidebarTab::Projects
                        )
                    )
                    && ((panel.hovered_row.is_some() && !panel.suppress_row_hover)
                        || (state.sidebar.focused && state.sidebar.active_panel_index() == index))
            })
}
