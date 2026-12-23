pub(crate) mod agents;
mod global_agents;
mod panes;
mod row;
mod sessions;
mod tree;
mod tree_rows;
mod user_tabs;
mod worktrees;

pub(crate) use panes::pane_identity;
pub(crate) use row::SidebarRow;

use tui_lipan::prelude::*;
use tui_lipan::{
    BorderStyle, DragOverEvent, DragReorderMode, DraggableTabDragPayload, FloatRect, PointerShape,
    SplitterPaneLimits,
};

use crate::config::SidebarTab;
use crate::state::State;
use crate::{AppRoot, Msg};

/// `width` is the panel's settled width, which is not always the width it is being drawn into: on
/// the way in and out it is clipped to however much of that the slide has handed over. It is laid
/// out at its full width regardless, so its tabs and rows keep their places and the clip cuts
/// through them - a `Flex` width would resolve against the clip and re-wrap the panel on every
/// frame of the slide instead.
pub(super) fn sidebar(
    ctx: &Context<AppRoot>,
    width: u16,
    side: crate::config::SidebarPosition,
) -> Element {
    let theme = &ctx.state.theme;
    let fill = fill_color(theme, ctx.state.config.sidebar.background_follows_canvas);
    let indices: Vec<_> = ctx
        .state
        .sidebar
        .panels
        .iter()
        .enumerate()
        .filter(|(_, p)| p.dock == side)
        .map(|(i, _)| i)
        .collect();
    let dragging = ctx.state.sidebar.tab_drag.is_some();
    let hovered_drop = ctx
        .state
        .sidebar
        .tab_drag
        .as_ref()
        .is_some_and(|drag| drag.hovered_drop_dock == Some(side));
    let content: Element = if indices.is_empty() {
        empty_dock(ctx, side, dragging, hovered_drop)
    } else {
        let homes: Vec<usize> = indices
            .iter()
            .map(|&index| ctx.state.sidebar.panels[index].home)
            .collect();
        let dock = ctx.state.config.sidebar.layout.dock(side);
        let weights = dock.displayed_weights(&homes);
        let split_id = format!("rozi-sidebar-{}-panels", side.id());
        let nonce = ctx
            .state
            .sidebar
            .splitter_nonce(&split_id, weights.iter().map(|w| w.to_bits()).collect());
        let panels: Element = if indices.len() > 1 {
            let divider_style = Style::new().fg(fill.elevate_by(0.15)).bg(fill);
            let mut splitter = Splitter::horizontal()
                .handle_pointer_shape(PointerShape::NsResize)
                .split_id(split_id)
                .weights(weights)
                .weights_nonce(nonce)
                .min_size(3)
                .handle_symbol('─')
                .handle_style(divider_style)
                .handle_hover_style(divider_style)
                .handle_active_style(Style::new().fg(theme.border_active).bg(fill).bold())
                .on_resize(crate::view::sidebar::callback(ctx, move |event| {
                    Msg::SidebarDockPanelsResized { side, event }
                }));
            for index in indices {
                splitter = splitter.child(panel(ctx, index));
            }
            splitter.into()
        } else {
            panel(ctx, indices[0])
        };
        // Overlay the bottom drop zone inside a passthrough ZStack so panels keep their exact
        // layout and NodeIds when a drag begins or ends without shifting upper tab bars.
        let mut stack = ZStack::new()
            .passthrough(true)
            .child(panels.key(format!("rozi-sidebar-{}-panels-body", side.id())));
        if show_new_panel_drop_zone(&ctx.state, side) {
            stack = stack.child(
                VStack::new()
                    .width(Length::Flex(1))
                    .height(Length::Flex(1))
                    .child(Spacer::new().height(Length::Flex(1)))
                    .child(new_panel_drop_zone(ctx, side, hovered_drop))
                    .key(format!("rozi-sidebar-{}-new-panel-overlay", side.id())),
            );
        }
        stack.into()
    };
    Frame::new()
        .border(false)
        .padding(0)
        .style(theme.primary.patch(Style::new().bg(fill)))
        .width(Length::Px(width))
        .height(Length::Flex(1))
        .child(content)
        .key(super::sidebar_region_key())
        .semantic_name(match side {
            crate::config::SidebarPosition::Left => "Left sidebar",
            crate::config::SidebarPosition::Right => "Right sidebar",
        })
        .pointer_focus(false)
}

fn show_new_panel_drop_zone(state: &State, side: crate::config::SidebarPosition) -> bool {
    let Some(drag) = &state.sidebar.tab_drag else {
        return false;
    };
    state
        .sidebar
        .can_create_panel(&state.config.sidebar, &drag.tab_id, side)
}

fn drop_zone_box(
    ctx: &Context<AppRoot>,
    side: crate::config::SidebarPosition,
    label: &str,
    height: Length,
    padding: (u16, u16),
    hovered: bool,
    key: String,
) -> Element {
    let theme = &ctx.state.theme;
    let fill = fill_color(theme, ctx.state.config.sidebar.background_follows_canvas);
    let blend_base = if fill.to_rgb().is_some() {
        fill
    } else {
        theme.surface.element
    };
    let border_fg = if hovered {
        theme.border_active
    } else {
        blend_base.elevate_by(0.26)
    };
    let text_style = if hovered {
        Style::new().fg(theme.border_active).bg(fill).bold()
    } else {
        super::fg_only(&theme.muted).bg(fill)
    };
    let box_frame = Frame::new()
        .border(true)
        .border_style(BorderStyle::LightDoubleDashed)
        .style(Style::new().fg(border_fg).bg(fill))
        .width(Length::Flex(1))
        .height(Length::Flex(1))
        .child(
            Center::new().child(
                Text::new(label.to_string())
                    .style(text_style)
                    .width(Length::Auto)
                    .height(Length::Px(1)),
            ),
        );
    let container = Frame::new()
        .border(false)
        .padding(padding)
        .style(Style::new().bg(fill))
        .width(Length::Flex(1))
        .height(height)
        .child(box_frame);
    DropTarget::new()
        .accept_group("rozi-sidebar-tabs")
        .on_drag_over(
            ctx.link()
                .callback(move |_: DragOverEvent| Msg::SidebarDropZoneHover {
                    side,
                    hovered: true,
                }),
        )
        .on_drag_leave(ctx.link().callback(move |_| Msg::SidebarDropZoneHover {
            side,
            hovered: false,
        }))
        .on_drop(ctx.link().callback(move |event: DropEvent| {
            let payload = event.payload.downcast_ref::<DraggableTabDragPayload>();
            Msg::SidebarDropZoneDropped {
                side,
                bar_id: payload.and_then(|p| p.bar_id.as_deref().map(str::to_owned)),
                index: payload.map_or(0, |p| p.index),
            }
        }))
        .child(container)
        .key(key)
}

fn new_panel_drop_zone(
    ctx: &Context<AppRoot>,
    side: crate::config::SidebarPosition,
    hovered: bool,
) -> Element {
    drop_zone_box(
        ctx,
        side,
        "New panel",
        Length::Px(3),
        (0, 1),
        hovered,
        format!("rozi-sidebar-{}-new-panel-drop", side.id()),
    )
}

fn empty_dock_body_key(side: crate::config::SidebarPosition) -> String {
    format!("{}-{}-empty", super::sidebar_body_key(), side.id())
}

fn empty_dock(
    ctx: &Context<AppRoot>,
    side: crate::config::SidebarPosition,
    dragging: bool,
    hovered: bool,
) -> Element {
    if dragging {
        return drop_zone_box(
            ctx,
            side,
            "Drop tab here",
            Length::Flex(1),
            (1, 1),
            hovered,
            format!("rozi-sidebar-{}-empty-drop", side.id()),
        );
    }
    let focus_surface = ScrollView::new()
        .focusable(true)
        .tab_stop(false)
        .scroll_keys(ScrollKeymap::NONE)
        .width(Length::Flex(1))
        .height(Length::Flex(1))
        .key(empty_dock_body_key(side));
    let label = Center::new().child(
        Text::new("Drag tabs here")
            .style(super::fg_only(&ctx.state.theme.muted))
            .width(Length::Auto)
            .height(Length::Px(1)),
    );
    let body = ZStack::new()
        .passthrough(true)
        .child(focus_surface)
        .child(label);
    let region = MouseRegion::new().child(body);
    if !ctx.state.config.mouse.context_menus {
        return region.into();
    }
    region
        .on_context_menu(callback(ctx, move |event: MouseRegionEvent| {
            Msg::ContextMenu(crate::ops::context_menu::ContextMenuMsg::SidebarPanel(
                side,
                None,
                (event.x, event.y),
            ))
        }))
        .into()
}

/// The key the app content keeps beside the docks, so docking or undocking a sidebar reuses its
/// whole subtree instead of rebuilding every pane and overlay under a new parent.
const DOCK_CONTENT_KEY: &str = "rozi-dock-content";

/// The app content between the sidebar docks. The shell is a splitter whether or not a dock is
/// shown, with the content as its keyed child, so the element tree keeps its shape as docks come
/// and go: a widget keeps its node, and with it its focus, selection, scroll, and graphics.
pub(super) fn docking_shell(
    ctx: &Context<AppRoot>,
    viewport: Rect,
    content: Element,
    dialog_dim: super::animation::Fade,
    ui_flash: Option<(Color, super::animation::Fade)>,
) -> Element {
    use crate::config::SidebarPosition::{Left, Right};
    let widths = [
        ctx.state.dock_reserved_width(viewport, Left),
        ctx.state.dock_reserved_width(viewport, Right),
    ];
    let content = content.key(DOCK_CONTENT_KEY);
    let content_limits =
        SplitterPaneLimits::min_size(crate::layout::geometry::MIN_CANVAS_COLS.min(viewport.w / 2));
    let splitter = Splitter::vertical()
        .split_id("rozi-sidebar-shell")
        .min_size(0);
    if widths == [0, 0] {
        return splitter
            .weights(vec![f32::from(viewport.w)])
            .pane_limits(vec![content_limits])
            .child(content)
            .into();
    }
    let deployed = ctx.state.dock_deployed_widths(viewport);
    let fade = super::animation::layer_fade(dialog_dim, super::animation::scrim(ctx), ui_flash);
    let divider_target = fill(ctx).blend_toward(fade.color, 1.0 - fade.opacity);
    let divider_bg = ctx.animated_color_with_frame_rate(
        "rozi-sidebar-divider",
        divider_target,
        fade.transition,
        ctx.state.runtime_frame_rate(),
    );
    let divider = Style::new()
        .fg(divider_bg)
        .bg(divider_bg)
        .transform_fg(ColorTransform::elevate(0.15));
    let mut children = Vec::new();
    let mut weights = Vec::new();
    let mut limits = Vec::new();
    let mut content = Some(content);
    for (index, side) in [Left, Right].into_iter().enumerate() {
        if side == Right {
            children.push(content.take().unwrap());
            weights.push(viewport.w.saturating_sub(widths[0] + widths[1]) as f32);
            limits.push(content_limits);
        }
        if widths[index] == 0 {
            continue;
        }
        let panel_width = deployed[index].saturating_sub(1);
        let pane_width = widths[index].saturating_sub(1);
        let clip = Canvas::new()
            .child_at(
                FloatRect {
                    x: crate::layout::anim::sidebar_slide_offset(
                        pane_width,
                        panel_width,
                        side == Right,
                    ),
                    y: 0.0,
                    w: f32::from(panel_width),
                    h: f32::from(viewport.h),
                }
                .to_rect(),
                sidebar(ctx, panel_width, side),
            )
            .key(format!("rozi-sidebar-{}-clip", side.id()));
        children.push(
            fade.apply(Animated::new(clip))
                .height(Length::Flex(1))
                .into(),
        );
        weights.push(pane_width as f32);
        // The opposite dock shares the width budget; no drag may consume the central minimum.
        let opposite = widths[1 - index];
        let progress = if side == Left {
            ctx.state.sidebar_slide.get()
        } else {
            ctx.state.sidebar.right_slide.get()
        }
        .clamp(0.0, 1.0);
        let central_min = if viewport.w > 20 {
            20
        } else {
            viewport.w - viewport.w / 2
        };
        let max_deployed =
            crate::config::SIDEBAR_MAX_WIDTH.min(viewport.w.saturating_sub(opposite + central_min));
        let min = ((f32::from(crate::config::SIDEBAR_MIN_WIDTH.min(deployed[index])) * progress)
            .round() as u16)
            .saturating_sub(1);
        let max = ((f32::from(max_deployed) * progress).round() as u16).saturating_sub(1);
        limits.push(SplitterPaneLimits::range(min, max.max(pane_width)));
    }
    let nonce = ctx.state.sidebar.splitter_nonce(
        "rozi-sidebar-shell",
        vec![
            u32::from(viewport.w),
            u32::from(widths[0]),
            u32::from(widths[1]),
        ],
    );
    let mut splitter = splitter
        .handle_pointer_shape(PointerShape::EwResize)
        .weights(weights)
        .weights_nonce(nonce)
        .pane_limits(limits)
        .handle_symbol('│')
        .handle_style(divider)
        .handle_hover_style(divider)
        .handle_active_style(
            Style::new()
                .fg(ctx.state.theme.border_active)
                .bg(divider_bg)
                .bold(),
        )
        .on_resize_live(crate::view::sidebar::callback(
            ctx,
            Msg::SidebarWidthResizing,
        ))
        .on_resize(crate::view::sidebar::callback(
            ctx,
            Msg::SidebarWidthResized,
        ));
    for child in children {
        splitter = splitter.child(child);
    }
    splitter.into()
}

fn panel(ctx: &Context<AppRoot>, panel: usize) -> Element {
    let tabs = panel_tabs(&ctx.state, panel);
    let active_id = ctx.state.sidebar.active_tab_in(panel);
    let active = active_id
        .and_then(|id| tabs.iter().position(|tab| tab.id() == *id))
        .unwrap_or(0);
    let bar_id = panel_bar_id(&ctx.state, panel);
    let strip = strip_fill(ctx);
    let theme = &ctx.state.theme;
    let hover_bg = strip.elevate_by(0.08);
    let hover_style = Style::new()
        .fg(crate::ops::theme::chrome_label_fg(theme, hover_bg))
        .bg(hover_bg);
    let tab_caps = ctx
        .state
        .config
        .effective_cap_style(ctx.state.config.sidebar.tab_style)
        .chars();
    let mut tab_bar = super::scrolling_tab_bar(theme, strip)
        .tabs(tabs.iter().map(|tab| DraggableTab::new(tab.label())))
        .selected(active)
        .bar_id(bar_id)
        .drag_group("rozi-sidebar-tabs")
        .drop_area(panel_identity(&ctx.state, panel))
        .reorder_mode(DragReorderMode::Live)
        .border(false)
        .divider(' ')
        .caps(tab_caps)
        .show_close_buttons(false)
        .height(Length::Px(1))
        // An empty bar is still a drop target for the shared drag group, so the hint lives on the
        // bar row itself rather than in the body below it. The leading space matches the pad a real
        // tab label carries, so the hint starts in the same column a tab would.
        .empty_text(" Drag tabs here")
        .empty_text_style(super::fg_only(&ctx.state.theme.muted))
        .style(
            Style::new()
                .fg(crate::ops::theme::chrome_label_fg(theme, strip))
                .bg(strip),
        )
        .active_style({
            let active_bg = theme.border_active;
            Style::new()
                .fg(crate::ops::theme::chrome_label_fg(theme, active_bg))
                .bg(active_bg)
                .bold()
        })
        .tab_hover_style(hover_style)
        .on_select(crate::view::sidebar::callback(
            ctx,
            move |event: TabsEvent| Msg::SidebarTabSelected {
                panel,
                index: event.index,
            },
        ))
        .on_reorder(crate::view::sidebar::callback(ctx, move |event| {
            Msg::SidebarTabReordered { panel, event }
        }))
        .on_transfer(crate::view::sidebar::callback(
            ctx,
            Msg::SidebarTabTransferred,
        ))
        .on_drag_start(ctx.link().callback(Msg::SidebarTabDragStarted))
        .on_drag_end(ctx.link().callback(Msg::SidebarTabDragEnded));

    if ctx.state.config.mouse.context_menus {
        let ids = tabs.iter().map(|tab| tab.id()).collect::<Vec<_>>();
        let side = ctx.state.sidebar.panels[panel].dock;
        let home = ctx.state.sidebar.panels[panel].home;
        tab_bar = tab_bar.on_context_menu(callback(
            ctx,
            move |(index, event): (Option<usize>, MouseEvent)| {
                use crate::ops::context_menu::ContextMenuMsg;
                let anchor = (event.x, event.y);
                let target = match index.and_then(|index| ids.get(index)) {
                    Some(id) => ContextMenuMsg::SidebarTab(id.clone(), anchor),
                    None => ContextMenuMsg::SidebarPanel(side, Some(home), anchor),
                };
                Msg::ContextMenu(target)
            },
        ));
    }

    let body = match tabs.get(active).copied() {
        // No tabs at all: the bar's own placeholder says it, so the body stays blank rather than
        // repeating the same fact one row lower.
        None => empty_body(ctx, panel, None),
        Some(SidebarTab::Tree { view, config }) => tree::tree_tab(ctx, panel, *view, config),
        Some(tab) => tree_rows::tab(ctx, panel, tab),
    };

    let body = match tabs.get(active) {
        Some(tab) => body.semantic_name(tab.label().to_string()),
        None => body,
    };
    VStack::new()
        .gap(u16::from(ctx.state.config.sidebar.gap))
        .width(Length::Flex(1))
        .height(Length::Flex(1))
        .child(Element::from(tab_bar).semantic_name("Sidebar tabs"))
        .child(body)
        .key(panel_identity(&ctx.state, panel))
}

fn panel_tabs(state: &crate::state::State, panel: usize) -> Vec<&SidebarTab> {
    state
        .sidebar
        .panels
        .get(panel)
        .into_iter()
        .flat_map(|panel| &panel.tabs)
        .filter_map(|id| state.config.sidebar.tabs.iter().find(|tab| tab.id() == *id))
        .collect()
}

fn panel_identity(state: &crate::state::State, panel: usize) -> String {
    let panel = &state.sidebar.panels[panel];
    format!("{}-{}", panel.dock.id(), panel.home)
}

fn panel_bar_id(state: &crate::state::State, panel: usize) -> String {
    format!("rozi-sidebar-panel-{}", panel_identity(state, panel))
}

pub(crate) fn panel_from_bar_id(state: &crate::state::State, id: &str) -> Option<usize> {
    (0..state.sidebar.panels.len()).find(|panel| panel_bar_id(state, *panel) == id)
}

/// A body with nothing to list. Stays focusable so `focus-sidebar` still has a target here.
fn empty_body(ctx: &Context<AppRoot>, panel: usize, text: Option<&str>) -> Element {
    let mut view = ScrollView::new()
        .focusable(true)
        .tab_stop(false)
        .scroll_keys(ScrollKeymap::NONE);
    if let Some(text) = text {
        view = view.child(placeholder(ctx, text));
    }
    let view = MouseRegion::new().child(view.key(body_key(ctx, panel)));
    if !ctx.state.config.mouse.context_menus {
        return view.into();
    }
    let side = ctx.state.sidebar.panels[panel].dock;
    let home = ctx.state.sidebar.panels[panel].home;
    view.on_context_menu(callback(ctx, move |event: MouseRegionEvent| {
        Msg::ContextMenu(crate::ops::context_menu::ContextMenuMsg::SidebarPanel(
            side,
            Some(home),
            (event.x, event.y),
        ))
    }))
    .into()
}

/// A workspace's custom name, if it has a usable one.
fn workspace_name(state: &crate::state::State, index: usize) -> Option<&str> {
    state
        .current()
        .workspaces
        .get(index)?
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
}

/// Compact workspace identity for a row badge: `2`, or `2:build` when named. Matches how the
/// workbar's workspace tabs spell the same thing, so a number means one thing everywhere.
pub(super) fn workspace_badge(state: &crate::state::State, index: usize) -> String {
    let number = index + 1;
    match workspace_name(state, index) {
        Some(name) => format!("{number}:{name}"),
        None => format!("{number}"),
    }
}

/// Workspace identity for a section header, where there is room to say it plainly: `Workspace 2`,
/// or `Workspace 2: mine` when named. The `Workspace N` part is always present — the number is what
/// keybindings address, so a named workspace must not hide it.
pub(super) fn workspace_heading(state: &crate::state::State, index: usize) -> String {
    let number = index + 1;
    match workspace_name(state, index) {
        Some(name) => format!("Workspace {number}: {name}"),
        None => format!("Workspace {number}"),
    }
}

/// The configured tab currently showing, resolved the same way the view resolves it.
pub(crate) fn active_tab(ctx: &Context<AppRoot>) -> Option<&SidebarTab> {
    ctx.state.sidebar.active_panel()?;
    active_tab_in(ctx, ctx.state.sidebar.active_panel_index())
}

pub(crate) fn active_tab_in(ctx: &Context<AppRoot>, panel: usize) -> Option<&SidebarTab> {
    active_tab_in_state(&ctx.state, panel)
}

pub(crate) fn active_tab_in_state(
    state: &crate::state::State,
    panel: usize,
) -> Option<&SidebarTab> {
    let id = state.sidebar.active_tab_in(panel)?;
    state.config.sidebar.tabs.iter().find(|tab| tab.id() == *id)
}

/// Every elapsed time the Agents tab is currently showing, joined — the duration tick's "is there
/// anything to advance, and did it change" input. `None` whenever nothing is showing one: the
/// sidebar is hidden, another tab is up, or every agent is idle.
pub(crate) fn agent_durations(state: &crate::state::State) -> Option<String> {
    if !state.sidebar_shown()
        || !(0..state.sidebar.panels.len())
            .filter(|panel| state.sidebar_panel_visible(*panel))
            .any(|panel| {
                matches!(
                    active_tab_in_state(state, panel),
                    Some(SidebarTab::Activity { .. } | SidebarTab::Agents { .. })
                )
            })
    {
        return None;
    }
    agents::duration_digest(state)
}

/// The element key `focus-sidebar` aims at. The file tree remounts under a root-derived key so
/// switching projects does not inherit another directory's expansion state, so the focus target has
/// to be derived from state rather than assumed constant.
pub(crate) fn body_focus_key(ctx: &Context<AppRoot>) -> String {
    let sidebar = &ctx.state.sidebar;
    if sidebar.active_shown_panel().is_some() {
        return body_focus_key_for(ctx, sidebar.active_panel_index());
    }
    empty_dock_body_key(
        sidebar
            .empty_dock_focus()
            .or_else(|| sidebar.shown_dock())
            .unwrap_or_default(),
    )
}

pub(crate) fn body_focus_key_for(ctx: &Context<AppRoot>, panel: usize) -> String {
    match active_tab_in(ctx, panel) {
        Some(SidebarTab::Tree { view, config }) => tree::tree_root(ctx, config)
            .map(|root| {
                if config.explorer {
                    tree::tree_focus_key(ctx, panel, *view, &root)
                } else {
                    tree::tree_key(ctx, panel, *view, &root)
                }
            })
            .unwrap_or_else(|| body_key(ctx, panel)),
        _ => body_key(ctx, panel),
    }
}

pub(crate) fn body_key(ctx: &Context<AppRoot>, panel: usize) -> String {
    format!(
        "{}-{}",
        super::sidebar_body_key(),
        panel_identity(&ctx.state, panel)
    )
}

/// A row tab's rows, in display order. The view draws them and update handlers resolve clicks,
/// keys, and the cursor against them, so a row index means the same row to both.
pub(crate) fn rows(state: &State, tab: &SidebarTab) -> Vec<row::SidebarRow> {
    if let Some(items) = state.tree_items(tab) {
        return tree_rows::tree_rows(state, items);
    }
    match tab {
        SidebarTab::Panes => panes::panes_rows(state),
        SidebarTab::Activity { config } => agents::agents_rows(state, config),
        SidebarTab::Agents { config } => global_agents::global_agents_rows(state, config),
        SidebarTab::Sessions => sessions::sessions_rows(state),
        SidebarTab::Worktrees => worktrees::worktrees_rows(state),
        SidebarTab::Launcher { name, entries, .. } => {
            user_tabs::launcher_rows(state, name, entries)
        }
        SidebarTab::Command { name, on_click, .. } => {
            user_tabs::command_rows(state, name, on_click.is_some())
        }
        // The file tree owns its rows inside the widget; Projects and stream tabs are listed above.
        SidebarTab::Tree { .. } | SidebarTab::Projects | SidebarTab::Stream { .. } => Vec::new(),
    }
}

/// Where the cursor actually sits: the stored index if it still points at a selectable row,
/// otherwise the nearest one.
pub(crate) fn resolve_cursor(cursor: usize, rows: &[row::SidebarRow]) -> Option<usize> {
    rows.iter()
        .enumerate()
        .filter(|(_, row)| row.selectable())
        .map(|(index, _)| index)
        .min_by_key(|index| index.abs_diff(cursor))
}

/// The message a tab shows in place of rows. Distinct from "loading" for command tabs, where an
/// absent entry means the first poll has not landed yet.
fn empty_text<'a>(ctx: &'a Context<AppRoot>, tab: &SidebarTab) -> &'a str {
    match tab {
        SidebarTab::Panes => "No panes",
        SidebarTab::Activity { .. } => {
            "Nothing running. A command shows up here after 10 seconds, or once it reports progress."
        }
        SidebarTab::Agents { .. } => "No agents",
        SidebarTab::Projects => "No sessions in Git",
        SidebarTab::Sessions => "No sessions discovered",
        // No repository to list: same one-cell inset `placeholder` uses on every other empty tab.
        SidebarTab::Worktrees => ctx
            .state
            .sidebar
            .worktrees
            .unavailable
            .as_deref()
            .unwrap_or("Not in a Git repository"),
        SidebarTab::Launcher { .. } => "No launcher entries",
        SidebarTab::Command { name, .. } => {
            if ctx.state.fresh_command_output(name).is_some() {
                "No output"
            } else {
                "Loading…"
            }
        }
        SidebarTab::Stream { .. } => "Nothing published",
        SidebarTab::Tree { .. } => "",
    }
}

/// Whether a row shows its ✕ this frame, and in which state.
///
/// Aiming is what reveals it — the pointer on the row, or the keyboard cursor while the sidebar
/// owns focus — so a resting list stays quiet and no row advertises a destructive action it is not
/// being aimed at. An *armed* row keeps it regardless: hiding a live confirmation the moment the
/// pointer drifts would leave the next click on that ✕ killing something with no warning on screen.
/// `suppress_row_hover` gates the hover case the same way the row's hover lift is gated, so
/// keyboard navigation does not leave a ✕ behind under a stale pointer; the cursor case is the
/// keyboard's own aim and is not gated by that flag.
fn close_affordance(
    ctx: &Context<AppRoot>,
    panel: usize,
    row: &row::SidebarRow,
    index: usize,
    selected: bool,
) -> Option<row::CloseAffordance> {
    let close = row.close.as_ref()?;
    let armed = ctx.state.sidebar.pending_row_close.as_ref() == Some(close);
    let panel_state = &ctx.state.sidebar.panels[panel];
    let hovered = panel_state.hovered_row == Some(index) && !panel_state.suppress_row_hover;
    (armed || hovered || selected).then_some(row::CloseAffordance {
        panel,
        index,
        armed,
        pointed: hovered && panel_state.hovered_close == Some(index),
        unlock: matches!(close, crate::state::SidebarClose::WorktreeUnlock { .. }),
    })
}

/// Scrollbar presentation shared by every scrolling surface in the sidebar, including the file
/// tree's own. A right half block sits against the panel's right edge, so the bar reads as a thin
/// rule beside the content instead of the default full-cell block.
///
/// The tab strip is deliberately excluded: it hides its scrollbar entirely (`h_scrollbar(false)`),
/// so there is no thumb to style.
pub(super) fn scrollbar_config() -> ScrollbarConfig {
    ScrollbarConfig::new().thumb('▐')
}

/// Shared hover styling for FileTree and composed Tree rows. Resolving contrast with the
/// background keeps tree guides readable in both live rendering and headless captures.
pub(super) fn row_highlight(fill: Color) -> Style {
    Style::new()
        .bg(fill.elevate_by(super::HOVER_LIFT))
        .contrast_policy(ContrastPolicy::Wcag)
}

/// How far the keyboard cursor's background leans toward the active border color.
const CURSOR_TINT: f32 = 0.25;

/// The background a row gets under the keyboard cursor while the sidebar owns the keyboard.
///
/// A hover-sized lift alone was too quiet to find: the active row already carries a smaller lift of
/// its own, and the two differed by a few shades. Tinting toward the theme's active border instead
/// reads as "selected" at a glance without becoming a solid accent fill, so each span keeps the
/// color that carries its meaning — agent status, git state, and error red stay readable.
///
/// A fill with no RGB value (a theme following the terminal background) cannot be lifted or mixed,
/// so the cursor falls back to a tint of the element surface rather than vanishing.
pub(super) fn cursor_highlight(theme: &Theme, fill: Color) -> Style {
    let base = if fill.to_rgb().is_some() {
        fill
    } else {
        theme.surface.element
    };
    Style::new().bg(base
        .elevate_by(super::HOVER_LIFT)
        .blend_toward(theme.border_active, CURSOR_TINT))
}

pub(crate) fn fill_color(theme: &Theme, follow_canvas: bool) -> Color {
    if follow_canvas {
        theme.surface.backdrop
    } else {
        theme.surface.element
    }
}

pub(super) fn fill(ctx: &Context<AppRoot>) -> Color {
    fill_color(
        &ctx.state.theme,
        ctx.state.config.sidebar.background_follows_canvas,
    )
}

fn strip_fill(ctx: &Context<AppRoot>) -> Color {
    let host = fill(ctx);
    if ctx.state.config.sidebar.background {
        super::strip_background(
            &ctx.state.theme,
            ctx.state.config.sidebar.background_follows_canvas,
            host,
        )
    } else {
        host
    }
}

/// Where an empty tab's message sits. One cell in, so a sentence never starts hard against the
/// panel edge — shared with the file tree, whose own placeholder is rendered by the widget.
pub(super) const PLACEHOLDER_PADDING: (u16, u16, u16, u16) = (0, 0, 0, 1);

pub(super) fn placeholder(ctx: &Context<AppRoot>, text: &str) -> Element {
    VStack::new()
        .padding(PLACEHOLDER_PADDING)
        .child(Text::new(text.to_string()).style(super::fg_only(&ctx.state.theme.muted)))
        .into()
}

/// Reject queued UI events from a layout that has already been replaced.
fn callback<T: Send + 'static>(
    ctx: &Context<AppRoot>,
    map: impl Fn(T) -> Msg + Send + Sync + 'static,
) -> Callback<T> {
    let epoch = ctx.state.sidebar.layout_epoch;
    ctx.link().callback(move |value| Msg::SidebarUiEvent {
        epoch,
        event: Box::new(map(value)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_labels_keep_the_number_visible_and_ignore_blank_names() {
        let mut state = crate::state::State::new(
            crate::config::Config::default(),
            tui_lipan::Theme::default(),
        );
        assert_eq!(workspace_badge(&state, 1), "2");
        assert_eq!(workspace_heading(&state, 1), "Workspace 2");

        state.current_mut().workspaces[1].name = Some("mine".into());
        assert_eq!(workspace_badge(&state, 1), "2:mine");
        assert_eq!(workspace_heading(&state, 1), "Workspace 2: mine");

        // A name that is only whitespace is not a name; it must not leave dangling separators.
        state.current_mut().workspaces[1].name = Some("   ".into());
        assert_eq!(workspace_badge(&state, 1), "2");
        assert_eq!(workspace_heading(&state, 1), "Workspace 2");

        // Out of range stays addressable rather than panicking or losing the number.
        assert_eq!(workspace_badge(&state, 99), "100");
    }

    #[test]
    fn the_cursor_stands_apart_from_hover_and_the_active_row() {
        let theme = Theme::default();
        let fill = fill_color(&theme, false);
        let cursor = cursor_highlight(&theme, fill).bg;
        assert_ne!(cursor, row_highlight(fill).bg, "cursor differs from hover");
        assert_ne!(
            cursor,
            Style::new().bg(fill.elevate_by(0.04)).bg,
            "cursor differs from the active row"
        );

        // A fill that cannot be lifted still leaves the cursor visible.
        let cursor = cursor_highlight(&theme, Color::Reset).bg;
        assert_ne!(cursor, Style::new().bg(Color::Reset).bg);
        assert_ne!(cursor, None);
    }

    #[test]
    fn fill_tracks_the_follow_canvas_flag() {
        let theme = Theme::default();
        assert_eq!(fill_color(&theme, false), theme.surface.element);
        assert_eq!(fill_color(&theme, true), theme.surface.backdrop);
        assert_eq!(
            crate::view::strip_background(&theme, false, theme.surface.element),
            theme.surface.element.elevate_by(crate::view::STRIP_LIFT)
        );
        assert_ne!(
            crate::view::strip_background(&theme, false, theme.surface.element),
            theme.surface.element
        );
        assert_eq!(
            crate::view::strip_background(&theme, true, theme.surface.backdrop),
            theme.surface.element
        );
    }
}
