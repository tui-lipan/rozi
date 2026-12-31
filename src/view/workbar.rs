use tui_lipan::prelude::*;
use tui_lipan::{CapSides, CapStyle, DragReorderMode, PointerShape, StatusBarItemSize};

use crate::config::{BadgeColor, InputConfig, WorkbarAlertConfig, WorkbarItem, WorkbarSegment};
use crate::input::Action;
use crate::state::{AlertMode, AlertPaint, Pane, WORKBAR_HEIGHT, Workspace};
use crate::{AppRoot, Msg};

use super::animation;

pub(crate) fn workbar(ctx: &Context<AppRoot>, width: u16) -> Element {
    let state = &ctx.state;
    let workbar_cfg = &state.config.workbar;

    let panel_bg = workbar_fill(ctx);
    // `StatusBar` pins `center` to the true middle of the bar and keeps `left` and `right` flush
    // against their edges, so no spacer is needed and a mode chip appearing on the right never
    // moves the center segments.
    let mut bar = StatusBar::new()
        .width(Length::Flex(1))
        .height(Length::Px(WORKBAR_HEIGHT))
        .padding(0)
        .gap(1)
        .style(Style::new().bg(panel_bg));

    let powerline = state.config.pane.workbar_powerline;
    let center_gap = u16::from(!powerline);
    let left = configured_entries(ctx, &workbar_cfg.left);
    let center = fit_entries(
        configured_entries(ctx, &workbar_cfg.center),
        width,
        center_gap,
    );
    let center_width = entries_width(&center, center_gap);

    let mut trailing: Vec<WorkbarEntry<TrailingChip>> = transient_chips(ctx)
        .into_iter()
        .enumerate()
        .map(|(key, chip)| WorkbarEntry {
            size: chip_size(ctx, &chip, 255),
            item: chip,
            key,
        })
        .collect();
    for (key, item) in workbar_cfg.right.iter().enumerate() {
        if let Some(chip) = trailing_chip(ctx, item) {
            trailing.push(WorkbarEntry {
                size: chip_size(ctx, &chip, item.retention_priority()),
                item: chip,
                key: 1000 + key,
            });
        }
    }
    let (left, trailing) = fit_sides(left, trailing, width, center_width, powerline);
    // When the center reaches an outer edge, the decorative bar cap belongs to
    // that center pill rather than an empty side lane.
    let center_left_color = center
        .first()
        .filter(|_| width.saturating_sub(center_width) < 2)
        .map_or(panel_bg, |entry| segment_edge_color(ctx, entry.item));
    let center_right_color = center
        .last()
        .filter(|_| center_width == width)
        .map_or(panel_bg, |entry| segment_edge_color(ctx, entry.item));
    let left_cap_color = left.first().map_or(center_left_color, |entry| {
        segment_edge_color(ctx, entry.item)
    });
    let right_cap_color = trailing
        .last()
        .map_or(center_right_color, |entry| entry.item.edge_color(panel_bg));
    let pulse_right_cap = trailing.last().is_some_and(|entry| {
        matches!(
            entry.item,
            TrailingChip::Badge {
                mode_pulse: true,
                ..
            }
        )
    });
    for entry in left {
        if let Some(element) = left_segment_element(ctx, entry.item) {
            bar = bar.left(sized_workbar_element(
                element,
                entry.size.preferred,
                "left",
                entry.key,
            ));
        }
    }
    if powerline && !center.is_empty() {
        bar = bar.center(powerline_center(ctx, &center, panel_bg));
    }
    for entry in center.iter().filter(|_| !powerline) {
        if let Some(element) = center_segment_element(ctx, entry.item) {
            bar = bar.center(sized_workbar_element(
                element,
                entry.size.preferred,
                "center",
                entry.key,
            ));
        }
    }

    let badge_style = ctx
        .state
        .config
        .effective_cap_style(ctx.state.config.pane.workbar_badge_style);
    if let Some(cluster) = trailing_cluster(ctx, trailing, badge_style, powerline, panel_bg) {
        bar = bar.right(cluster);
    }

    workbar_with_caps(ctx, bar, left_cap_color, right_cap_color, pulse_right_cap)
}

fn transient_chips(ctx: &Context<AppRoot>) -> Vec<TrailingChip> {
    let state = &ctx.state;
    let theme = &state.theme;
    let badge = |label: &'static str, color| {
        TrailingChip::badge(
            label,
            crate::ops::theme::chrome_label_fg(theme, color),
            color,
        )
        .announce(label.trim())
    };
    let mut chips = Vec::new();
    if ctx.command_chord_pending() || state.shift_move_repeat {
        chips.push(badge(" PREFIX ", theme.status.warning));
    }
    if let Some((label, color)) = animation::mode_chip(state.mode, theme) {
        chips.push(TrailingChip::Badge {
            label: label.into(),
            text_fg: crate::ops::theme::chrome_label_fg(theme, color),
            bg: color,
            on_click: None,
            mode_pulse: state.mode.shows_shortcut_feedback(),
            announcement: Some(match state.mode {
                crate::state::Mode::Hint => "Visual hint mode",
                crate::state::Mode::Copy => "Copy mode",
                crate::state::Mode::Resize => "Resize mode",
                crate::state::Mode::Normal => label.trim(),
            }),
        });
    }
    for (shown, label, color) in [
        (state.sidebar.focused, " SIDEBAR ", theme.status.info),
        (
            state.active_workspace_ref().synchronized,
            " SYNC ",
            theme.status.warning,
        ),
        (state.do_not_disturb, " DND ", theme.status.warning),
    ] {
        if shown {
            chips.push(badge(label, color));
        }
    }
    if let Some((label, color)) = collaboration_status(state, theme) {
        chips.push(badge(label, color));
    }
    if let Some(label) = ui_recording_label(state)
        .filter(|_| ui_recording_chip(state) == Some(UiRecordingChip::Workbar))
    {
        chips.push(
            TrailingChip::badge(
                label,
                crate::ops::theme::chrome_label_fg(theme, theme.status.error),
                theme.status.error,
            )
            .announce("Recording the UI"),
        );
    }
    chips
}

/// One item before fitting; retained entries carry their allocated width in `preferred`.
struct WorkbarEntry<T> {
    item: T,
    size: StatusBarItemSize,
    key: usize,
}

fn configured_entries<'a>(
    ctx: &Context<AppRoot>,
    items: &'a [WorkbarItem],
) -> Vec<WorkbarEntry<&'a WorkbarItem>> {
    items
        .iter()
        .enumerate()
        .filter_map(|(key, item)| {
            let size = if matches!(item.segment, WorkbarSegment::Workspaces) {
                workspace_strip_size(ctx, item.retention_priority())
            } else {
                badge_size(
                    &segment_label(ctx, &item.segment)?,
                    item.retention_priority(),
                )
            };
            Some(WorkbarEntry { item, size, key })
        })
        .collect()
}

fn badge_size(label: &str, priority: u8) -> StatusBarItemSize {
    let preferred = RichText::from(label.to_string())
        .width()
        .min(u16::MAX as usize) as u16;
    StatusBarItemSize {
        preferred,
        minimum: preferred,
        priority,
    }
}

fn workspace_strip_size(ctx: &Context<AppRoot>, priority: u8) -> StatusBarItemSize {
    let element = workspace_tabs_element(ctx);
    let preferred = StatusBarItemSize::measure(&element, priority).preferred;
    StatusBarItemSize {
        preferred,
        minimum: preferred.min(9),
        priority,
    }
}

fn chip_size(ctx: &Context<AppRoot>, chip: &TrailingChip, priority: u8) -> StatusBarItemSize {
    match chip {
        TrailingChip::Badge { label, .. } => badge_size(label, priority),
        TrailingChip::Flex(_) => workspace_strip_size(ctx, priority),
    }
}

fn fit_entries<T>(entries: Vec<WorkbarEntry<T>>, width: u16, gap: u16) -> Vec<WorkbarEntry<T>> {
    let sizes: Vec<_> = entries.iter().map(|entry| entry.size).collect();
    let widths = StatusBar::allocate_items(&sizes, width, gap);
    apply_widths(entries, &widths)
}

fn entries_width<T>(entries: &[WorkbarEntry<T>], gap: u16) -> u16 {
    entries
        .iter()
        .fold(0u16, |sum, entry| sum.saturating_add(entry.size.preferred))
        .saturating_add(gap.saturating_mul(entries.len().saturating_sub(1) as u16))
}

fn fit_sides(
    left: Vec<WorkbarEntry<&WorkbarItem>>,
    right: Vec<WorkbarEntry<TrailingChip>>,
    width: u16,
    center_width: u16,
    powerline: bool,
) -> (
    Vec<WorkbarEntry<&WorkbarItem>>,
    Vec<WorkbarEntry<TrailingChip>>,
) {
    if center_width > 0 {
        let (left_width, right_width) = StatusBar::side_widths(width, center_width, 1);
        return (
            fit_entries(left, left_width, 1),
            fit_entries(right, right_width, u16::from(!powerline)),
        );
    }
    // Without a center, both sections share the full budget, in retention-priority order.
    let mut sizes: Vec<_> = left
        .iter()
        .map(|entry| entry.size)
        .chain(right.iter().map(|entry| entry.size))
        .collect();
    let split = left.len();
    // Reserve minimum widths in global priority order, charging a gap only when
    // another item in the same section survived. The sections themselves abut.
    let mut order: Vec<_> = (0..sizes.len()).collect();
    order.sort_by_key(|&index| std::cmp::Reverse(sizes[index].priority));
    let mut remaining = width;
    let mut retained = [false; 2];
    let gaps = [1, u16::from(!powerline)];
    let mut spacing = 0;
    for index in order {
        let section = usize::from(index >= split);
        let gap = if retained[section] { gaps[section] } else { 0 };
        let minimum = sizes[index].minimum.max(1).min(sizes[index].preferred);
        let cost = u32::from(minimum) + u32::from(gap);
        if minimum > 0 && cost <= u32::from(remaining) {
            remaining -= cost as u16;
            spacing += gap;
            retained[section] = true;
        } else {
            sizes[index].preferred = 0;
        }
    }
    // The shared allocator distributes spare cells to the retained flexible items.
    let widths = StatusBar::allocate_items(&sizes, width - spacing, 0);
    (
        apply_widths(left, &widths[..split]),
        apply_widths(right, &widths[split..]),
    )
}

fn apply_widths<T>(entries: Vec<WorkbarEntry<T>>, widths: &[u16]) -> Vec<WorkbarEntry<T>> {
    entries
        .into_iter()
        .zip(widths)
        .filter_map(|(mut entry, &width)| {
            if width == 0 {
                return None;
            }
            entry.size.preferred = width;
            Some(entry)
        })
        .collect()
}

fn sized_workbar_element(element: Element, width: u16, section: &str, key: usize) -> Element {
    Frame::new()
        .border(false)
        .padding(0)
        .width(Length::Px(width))
        .height(Length::Px(1))
        .child(element)
        .key(format!("rozi-workbar-{section}-{key}"))
}

/// Where the `● REC` that says this UI is recording itself goes: on the chrome in view that can
/// carry it, so it takes part in layout rather than covering something.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UiRecordingChip {
    /// A badge on the workbar.
    Workbar,
    /// Text at the end of this pane's title row: the pane is fullscreen and covers the workbar.
    Title(crate::pane::id::PaneId),
    /// A badge over the top-right corner, when no workbar or title can carry it.
    Overlay,
}

/// Where the UI recording indicator goes while the UI records itself.
pub(crate) fn ui_recording_chip(state: &crate::state::State) -> Option<UiRecordingChip> {
    if !crate::ops::ui_recording::shows_indicator(state) {
        return None;
    }
    let cover = super::fullscreen_pane(state.active_workspace_ref());
    Some(match cover {
        None if state.config.pane.show_workbar => UiRecordingChip::Workbar,
        Some(cover) if state.pane_config_for(cover.id).show_titles => {
            UiRecordingChip::Title(cover.id)
        }
        _ => UiRecordingChip::Overlay,
    })
}

/// The label of the chip that says this UI is recording itself, while it is: the recording dot and
/// `REC`, so the chip never relies on its color alone. The dot blinks as a pane's does, by giving way
/// to blanks of its own width, and holds steady whenever motion is off.
pub(crate) fn ui_recording_label(state: &crate::state::State) -> Option<String> {
    if !crate::ops::ui_recording::shows_indicator(state) {
        return None;
    }
    let icon = state.config.recording_icon();
    let dot = if super::recording_dot_off_phase(state) {
        " ".repeat(unicode_width::UnicodeWidthStr::width(icon))
    } else {
        icon.to_string()
    };
    Some(format!(" {dot} REC "))
}

fn workbar_fill(ctx: &Context<AppRoot>) -> Color {
    let theme = &ctx.state.theme;
    if ctx.state.config.pane.workbar_background {
        if ctx.state.config.pane.background_follows_terminal {
            theme.surface.element
        } else {
            theme.surface.panel
        }
    } else {
        theme.surface.backdrop
    }
}

fn collaboration_status(
    state: &crate::state::State,
    theme: &Theme,
) -> Option<(&'static str, Color)> {
    let shared = state.current().shared.as_ref()?;
    if shared.read_only {
        return Some((" READ ONLY ", theme.status.warning));
    }
    // Only clients actually using the session make it shared. A parked one is a background
    // connection with no view and no claim on control, and another window of this rozi-desktop is
    // this user's own, so badging CTRL/FOLLOW for either would report company that is not there.
    // A follower keeps its badge even alone: the controller it follows may only be parked.
    if company(state, true) <= 1 && shared.is_controller() {
        return None;
    }
    // A pending control request pulls the controller's badge to the warning color and appends a dot
    // so the controller notices without an intrusive prompt (the request also toasts once).
    if shared.is_controller() && shared.has_pending_control_requests() {
        return Some(if shared.input_locked {
            (" CTRL LOCK ● ", theme.status.warning)
        } else {
            (" CTRL ● ", theme.status.warning)
        });
    }
    Some(match (shared.is_controller(), shared.input_locked) {
        (true, true) => (" CTRL LOCK ", theme.status.warning),
        (true, false) => (" CTRL ", theme.status.success),
        (false, true) => (" FOLLOW LOCK ", theme.status.warning),
        (false, false) => (" FOLLOW ", theme.status.info),
    })
}

/// One element of the workbar's trailing (right-hand) cluster. `Badge` chips are colored pills
/// that chain into a powerline when badge caps are on; `Flex` wraps an opaque element (a plain
/// text segment or the workspace tabs) that just abuts its neighbors and breaks the color chain.
enum TrailingChip {
    Badge {
        label: String,
        text_fg: Color,
        bg: Color,
        on_click: Option<Action>,
        mode_pulse: bool,
        announcement: Option<&'static str>,
    },
    Flex(Box<Element>),
}

impl TrailingChip {
    fn badge(label: impl Into<String>, text_fg: Color, bg: Color) -> Self {
        Self::Badge {
            label: label.into(),
            text_fg,
            bg,
            on_click: None,
            mode_pulse: false,
            announcement: None,
        }
    }

    fn click_badge(label: impl Into<String>, text_fg: Color, bg: Color, action: Action) -> Self {
        Self::Badge {
            label: label.into(),
            text_fg,
            bg,
            on_click: Some(action),
            mode_pulse: false,
            announcement: None,
        }
    }

    fn announce(mut self, name: &'static str) -> Self {
        if let Self::Badge { announcement, .. } = &mut self {
            *announcement = Some(name);
        }
        self
    }

    /// Background this chip paints where it meets a neighbor: its own color for a badge, the panel
    /// surface for anything else.
    fn edge_color(&self, panel_bg: Color) -> Color {
        match self {
            Self::Badge { bg, .. } => *bg,
            Self::Flex(_) => panel_bg,
        }
    }
}

/// The trailing chip for a configured right-region segment, or `None` when it renders nothing.
/// Every segment that has a text label becomes a colored `Badge` chip (so it can chain into the
/// powerline); the workspace tab strip is the one non-badge entry and rides along as a `Flex` chip.
fn trailing_chip(ctx: &Context<AppRoot>, item: &WorkbarItem) -> Option<TrailingChip> {
    match &item.segment {
        WorkbarSegment::Workspaces => {
            Some(TrailingChip::Flex(Box::new(workspace_tabs_element(ctx))))
        }
        _ => {
            let label = segment_label(ctx, &item.segment)?;
            let (bg, fg) = item_colors(ctx, item);
            Some(match badge_action(&item.segment) {
                Some(action) => TrailingChip::click_badge(label, fg, bg, action),
                None => TrailingChip::badge(label, fg, bg),
            })
        }
    }
}

/// Assemble the trailing cluster. `powerline` controls chaining independently of the cap shape:
/// when off, chips stand apart with a 1-cell gap and each cap (if any) is drawn over the panel bar;
/// when on, the gap collapses to zero and each badge's cap is drawn over its left neighbor's color,
/// so the chips interlock into a powerline that flows out of the panel bar. Returns `None` when there
/// is nothing trailing. Sizes to `Auto` so the cluster only occupies its own width and stays pinned
/// to the trailing edge.
fn trailing_cluster(
    ctx: &Context<AppRoot>,
    chips: Vec<WorkbarEntry<TrailingChip>>,
    cap_style: CapStyle,
    powerline: bool,
    panel_bg: Color,
) -> Option<Element> {
    if chips.is_empty() {
        return None;
    }
    let mut cluster = HStack::new()
        .width(Length::Auto)
        .height(Length::Px(WORKBAR_HEIGHT))
        .gap(if powerline { 0 } else { 1 });
    // With powerline on, a badge's cap blends from its left neighbor's color; the first chip starts
    // from the panel bar. With it off, every cap sits over the panel bar, each badge is a full pill
    // (caps on both sides), and chips keep a gap.
    let mut prev_bg = panel_bg;
    let mut prev_was_badge = false;
    for entry in chips {
        let element = match entry.item {
            TrailingChip::Badge {
                label,
                text_fg,
                bg,
                on_click,
                mode_pulse,
                announcement,
            } => {
                let (cap_sides, same_color) = if powerline && prev_was_badge && prev_bg == bg {
                    (CapSides::Left, true)
                } else if powerline {
                    (CapSides::Left, false)
                } else {
                    (CapSides::Both, false)
                };
                let badge = workbar_badge(
                    ctx, &label, text_fg, bg, prev_bg, cap_style, cap_sides, same_color, None,
                    on_click,
                );
                let badge = if let Some(name) = announcement {
                    badge
                        .semantic_name(name)
                        .semantic_live(tui_lipan::automation::SemanticLive::Polite)
                } else {
                    badge
                };
                prev_bg = if powerline { bg } else { panel_bg };
                prev_was_badge = true;
                if mode_pulse {
                    EffectScope::new()
                        .tint_by(ctx.state.theme.surface.backdrop, animation::mode_pulse(ctx))
                        .child(badge)
                        .into()
                } else {
                    badge
                }
            }
            TrailingChip::Flex(element) => {
                prev_bg = panel_bg;
                prev_was_badge = false;
                *element
            }
        };
        cluster = cluster.child(sized_workbar_element(
            element,
            entry.size.preferred,
            "right",
            entry.key,
        ));
    }
    Some(cluster.into())
}

/// Background color a rendered workbar segment paints at the workbar's outer edge: its badge
/// background, except the workspace tab strip, which renders on the panel surface. Only called for
/// items that actually rendered, so it need not re-check visibility.
fn segment_edge_color(ctx: &Context<AppRoot>, item: &WorkbarItem) -> Color {
    match item.segment {
        WorkbarSegment::Workspaces => workbar_fill(ctx),
        _ => item_colors(ctx, item).0,
    }
}

/// The curated default badge color for a segment when the user did not override it. `title` and
/// `session` use the accent role, which paints the active border. On the Rozi theme that border
/// is the chrome rose. The rest get distinct, theme-derived hues so they read as separate chips
/// instead of one dim run.
fn curated_color(segment: &WorkbarSegment) -> BadgeColor {
    match segment {
        WorkbarSegment::Title | WorkbarSegment::Session => BadgeColor::Accent,
        WorkbarSegment::Location => BadgeColor::Info,
        WorkbarSegment::Clock => BadgeColor::Info,
        WorkbarSegment::Activity => BadgeColor::Warning,
        WorkbarSegment::Layout
        | WorkbarSegment::Text(_)
        | WorkbarSegment::Command { .. }
        | WorkbarSegment::Workspaces => BadgeColor::Neutral,
    }
}

/// Resolve a workbar item's `(bg, fg)` colors: its explicit override, else the segment's curated
/// default, mapped through the active theme.
fn item_colors(ctx: &Context<AppRoot>, item: &WorkbarItem) -> (Color, Color) {
    let color = item.color.unwrap_or_else(|| {
        if matches!(item.segment, WorkbarSegment::Location) {
            location_badge_color(&ctx.state)
        } else {
            curated_color(&item.segment)
        }
    });
    resolve_badge_color(&ctx.state.theme, color)
}

fn location_badge_color(state: &crate::state::State) -> BadgeColor {
    use crate::state::ConnectionState;
    match state.current().connection {
        ConnectionState::Reconnecting | ConnectionState::Connecting => BadgeColor::Warning,
        ConnectionState::Disconnected
        | ConnectionState::AuthRequired
        | ConnectionState::Unreachable
        | ConnectionState::Incompatible
            if state.current().remote_target.is_some() =>
        {
            BadgeColor::Error
        }
        _ if state.current().remote_target.is_some() => BadgeColor::Info,
        _ => BadgeColor::Neutral,
    }
}

/// Map a [`BadgeColor`] role to concrete `(bg, fg)` colors from the active theme. Label ink is the
/// same readable-on-fill colour workspace and picker tabs use.
fn resolve_badge_color(theme: &Theme, color: BadgeColor) -> (Color, Color) {
    let bg = crate::ops::theme::badge_role_color(theme, color);
    (bg, crate::ops::theme::chrome_label_fg(theme, bg))
}

/// Wrap the full-width workbar in end caps so the whole panel bar reads as a pill/point over the
/// backdrop, mirroring the pane titlebar and badge cap styles. A padded strip can round
/// its outer corners on desktop without changing the badges or reserving any cells.
///
/// The caps are painted over the bar's own two edge cells rather than added beside it: those cells
/// hold the outer segments' blank side padding, so - exactly like a capped titlebar dropping its
/// side padding - the cap stands in for that padding and the bar stays full width with its content
/// unshifted. Each cap is drawn in `left_color`/`right_color` - the background of the badge or
/// segment sitting on that edge - so a leading/trailing chip rounds off in its own color and a
/// plain bar edge stays panel-colored. A transparent spacer between the caps lets the panel bar
/// show through everywhere else. The `Frame` (borderless, no padding) only exists to give the
/// overlay stack the same `Flex(1)` width the bare row carried, since `ZStack` has no width
/// control of its own.
fn workbar_with_caps(
    ctx: &Context<AppRoot>,
    bar: StatusBar,
    left_color: Color,
    right_color: Color,
    pulse_right_cap: bool,
) -> Element {
    let config = &ctx.state.config;
    let caps = config
        .effective_cap_style(config.pane.workbar_style)
        .chars();
    let rounded = config.desktop_rounded_workbar
        && caps.is_none()
        && config.pane.workbar_background
        && animation::desktop_effects(ctx);
    let row = Element::from(bar.rounded(rounded).inset_ends(rounded))
        .semantic_live(tui_lipan::automation::SemanticLive::Off);
    let Some((left, right)) = caps else {
        return row;
    };
    let backdrop = ctx.state.theme.surface.backdrop;
    let cap = |glyph: char, color: Color, pulse: bool| {
        let mut style = Style::new()
            .fg(color)
            .bg(backdrop)
            .contrast_policy(ContrastPolicy::Off);
        if pulse {
            style = style.transform_fg(animation::mode_border_pulse(ctx));
        }
        Text::new(String::from(glyph))
            .style(style)
            .width(Length::Px(1))
            .height(Length::Px(WORKBAR_HEIGHT))
    };
    let caps_overlay = HStack::new()
        .width(Length::Flex(1))
        .height(Length::Px(WORKBAR_HEIGHT))
        .child(cap(left, left_color, false))
        .child(Spacer::new())
        .child(cap(right, right_color, pulse_right_cap));
    Frame::new()
        .border(false)
        .padding(0)
        .width(Length::Flex(1))
        .height(Length::Px(WORKBAR_HEIGHT))
        // passthrough: the cap overlay is purely decorative, so pointer events must fall through
        // to the interactive bar beneath it (workspace tabs, mode chips) instead of the caps/spacer
        // swallowing every hover and click over the workbar.
        .child(
            ZStack::new()
                .passthrough(true)
                .child(row)
                .child(caps_overlay),
        )
        .into()
}

/// A colored workbar chip (`label` in `text_fg` on `badge_bg`, bold) with optional caps owned by the
/// framework's `Badge` primitive. The cap replaces the label's side padding, preserving the chip's
/// footprint while allowing powerline seams to paint over the preceding background. `close_over`
/// ends a left-capped chip with a right cap over that color, in place of its trailing pad space, so
/// a chain can open over one color and close over another. A chip with an `action` answers to the
/// pointer (see [`pointer_badge`]).
#[allow(clippy::too_many_arguments)]
fn workbar_badge(
    ctx: &Context<AppRoot>,
    label: &str,
    text_fg: Color,
    badge_bg: Color,
    cap_behind: Color,
    cap_style: CapStyle,
    cap_sides: CapSides,
    same_color: bool,
    close_over: Option<Color>,
    action: Option<Action>,
) -> Element {
    let footprint = RichText::from(label.to_string()).width() as u16;
    let body = |label: &str, behind: Color, sides: CapSides, same_color: bool| {
        badge_chip(
            label, text_fg, badge_bg, behind, cap_style, sides, same_color,
        )
    };
    let closing = close_over.zip(label.strip_suffix(' '));
    let chip = match closing {
        Some((close_behind, body_label)) => HStack::new()
            .width(Length::Px(footprint))
            .height(Length::Px(1))
            .gap(0)
            .child(body(body_label, cap_behind, cap_sides, same_color))
            .child(body(" ", close_behind, CapSides::Right, false))
            .into(),
        None => body(label, cap_behind, cap_sides, same_color),
    };
    let Some(action) = action else {
        return chip.semantic_live(tui_lipan::automation::SemanticLive::Off);
    };
    let name = match action {
        Action::TogglePalette => "Commands",
        Action::OpenSessionPicker => "Sessions",
        _ => label.trim(),
    };
    // A cap glyph is drawn in the badge color over the color behind it, so the fill it shows is the
    // glyph's foreground. Same-color seams are a contrast glyph over the neighbor's fill and stay put.
    let glyphs = cap_style.chars().is_some();
    let left_cap = glyphs && !same_color && matches!(cap_sides, CapSides::Both | CapSides::Left);
    let right_cap =
        glyphs && (closing.is_some() || matches!(cap_sides, CapSides::Both | CapSides::Right));
    let left_seam = same_color && matches!(cap_sides, CapSides::Both | CapSides::Left);
    pointer_badge(
        ctx,
        chip.semantic_hidden(),
        action,
        footprint,
        left_cap || left_seam,
        left_cap,
        right_cap,
    )
    .semantic_role(tui_lipan::automation::SemanticRole::Button)
    .semantic_name(name.to_owned())
}

/// One framework `Badge` sized to `label`'s footprint, its caps standing in for the label's pad.
fn badge_chip(
    label: &str,
    text_fg: Color,
    badge_bg: Color,
    cap_behind: Color,
    cap_style: CapStyle,
    cap_sides: CapSides,
    same_color: bool,
) -> Element {
    let footprint = RichText::from(label.to_string()).width() as u16;
    let badge = Badge::new(label.to_string())
        .child(
            Spacer::new()
                .width(Length::Px(footprint))
                .height(Length::Px(1)),
        )
        .position(BadgePosition::TopStart)
        .style(Style::new().bg(badge_bg))
        .text_style(
            Style::new()
                .fg(text_fg)
                .bold()
                .contrast_policy(ContrastPolicy::BlackOrWhite),
        )
        .width(Length::Auto)
        .height(Length::Px(1))
        .cap(cap_style)
        .cap_sides(cap_sides)
        .cap_behind(cap_behind)
        .cap_same_color(same_color);
    Frame::new()
        .border(false)
        .padding(0)
        .width(Length::Px(footprint))
        .height(Length::Px(1))
        .child(badge)
        .into()
}

/// The badge label text (with its blank side padding) for a workbar segment, or `None` when the
/// segment renders nothing (`Workspaces` is the tab strip, not a badge; `Session`/`Activity` hide
/// when there is nothing to show).
fn segment_label(ctx: &Context<AppRoot>, segment: &WorkbarSegment) -> Option<String> {
    match segment {
        WorkbarSegment::Title => Some(" rozi ".to_string()),
        WorkbarSegment::Location => location_label(&ctx.state),
        WorkbarSegment::Session => {
            let name = attached_session_name(ctx)?;
            let clients = company(&ctx.state, false).max(1);
            Some(session_badge_label(
                &name,
                clients,
                ctx.state.config.named_session_icon(),
            ))
        }
        WorkbarSegment::Clock => {
            let text = format!(
                " {} ",
                chrono::Local::now().format(&ctx.state.config.workbar.clock_format)
            );
            // Record what actually reached the screen so `workbar_tick` can skip the frame while
            // the formatted string is unchanged (see `State::last_clock_text`).
            *ctx.state.last_clock_text.borrow_mut() = Some(text.clone());
            Some(text)
        }
        WorkbarSegment::Layout => Some(format!(
            " {} ",
            ctx.state.current().workspaces[ctx.state.current().active_workspace]
                .layout_kind
                .label()
        )),
        WorkbarSegment::Activity => {
            let current = ctx
                .state
                .current()
                .workspaces
                .iter()
                .map(|workspace| {
                    workspace
                        .panes
                        .iter()
                        .filter(|pane| !pane.closing && pane.activity.has_unseen_output)
                        .count()
                })
                .sum();
            // Retained background sessions keep processing output; surface their unread separately so
            // it never looks like activity in the visible view.
            let background = ctx
                .state
                .background
                .values()
                .flat_map(|attachment| attachment.workspaces.iter())
                .map(|workspace| {
                    workspace
                        .panes
                        .iter()
                        .filter(|pane| pane.activity.has_unseen_output)
                        .count()
                })
                .sum();
            match (current, background) {
                (0, 0) => None,
                (c, 0) => Some(format!(" ●{c} ")),
                (0, b) => Some(format!(" +{b} ")),
                (c, b) => Some(format!(" ●{c} +{b} ")),
            }
        }
        WorkbarSegment::Text(literal) => Some(format!(
            " {} ",
            substitute_placeholders(ctx, literal).trim()
        )),
        WorkbarSegment::Command { command, .. } => {
            let output = ctx
                .state
                .workbar
                .command_output
                .get(command)
                .map(String::as_str)
                .unwrap_or("");
            if output.is_empty() && matches!(command, crate::config::WorkbarCommand::Extension(_)) {
                return None;
            }
            Some(format!(" {output} "))
        }
        WorkbarSegment::Workspaces => None,
    }
}

fn location_label(state: &crate::state::State) -> Option<String> {
    use crate::state::ConnectionState;
    let icon = state.config.remote_host_icon();
    if let Some(host) = state.current().remote_host.as_deref() {
        let suffix = match state.current().connection {
            ConnectionState::Connecting => " · connecting",
            ConnectionState::Reconnecting => " · reconnecting",
            ConnectionState::Disconnected
            | ConnectionState::AuthRequired
            | ConnectionState::Unreachable
            | ConnectionState::Incompatible => {
                // The badge names the host, so it calls the host offline only when it is: a
                // session can end, or its connection drop, on a host that still answers.
                if state.current().remote_session_lost {
                    " · session lost"
                } else if state
                    .current()
                    .remote_target
                    .as_ref()
                    .is_some_and(|target| state.host_is_reached(target))
                {
                    " · disconnected"
                } else {
                    " · offline"
                }
            }
            ConnectionState::Connected => "",
        };
        return Some(format!(" {icon}{host}{suffix} "));
    }
    // Sessionless but scoped: the badge names where the next shell would start. No connection
    // suffix, because there is no connection to describe.
    if let Some(target) = state.active_launcher_scope() {
        return Some(format!(" {icon}{} ", target.display_label()));
    }
    let retained = state
        .background
        .values()
        .filter(|attachment| {
            attachment.remote_target.is_some()
                && !matches!(
                    attachment.connection,
                    ConnectionState::Disconnected
                        | ConnectionState::AuthRequired
                        | ConnectionState::Unreachable
                        | ConnectionState::Incompatible
                )
        })
        .count();
    (retained > 0).then(|| format!(" {icon}{retained} "))
}

/// How many clients share the session on screen: this one, and every other that is not another
/// window of this process. With `active`, parked clients do not count either.
fn company(state: &crate::state::State, active: bool) -> u32 {
    let attachment = state.current();
    let Some(shared) = attachment.shared.as_ref() else {
        return 1;
    };
    let own = attachment
        .session_name
        .as_deref()
        .map_or_else(Vec::new, |name| {
            crate::ops::window_registry::own_clients(name, attachment.remote_target.as_ref())
        });
    shared
        .clients
        .iter()
        .filter(|client| !(active && client.parked))
        .filter(|client| client.id == shared.client_id || !own.contains(&client.id))
        .count() as u32
}

fn session_badge_label(name: &str, clients: u32, icon: &str) -> String {
    if clients > 1 {
        format!(" {icon}{name} ·{clients} ")
    } else {
        format!(" {icon}{name} ")
    }
}

/// The element for a left-region workbar item: the workspace tab strip, or a colored badge. Left
/// badges cap on their right (leading pills, like the title chip) and stay gap-separated by the row
/// - powerline chaining is a trailing-cluster feature.
fn left_segment_element(ctx: &Context<AppRoot>, item: &WorkbarItem) -> Option<Element> {
    if matches!(item.segment, WorkbarSegment::Workspaces) {
        return Some(workspace_tabs_element(ctx));
    }
    let label = segment_label(ctx, &item.segment)?;
    let (bg, fg) = item_colors(ctx, item);
    Some(workbar_badge(
        ctx,
        &label,
        fg,
        bg,
        workbar_fill(ctx),
        ctx.state
            .config
            .effective_cap_style(ctx.state.config.pane.workbar_badge_style),
        CapSides::Right,
        false,
        None,
        badge_action(&item.segment),
    ))
}

/// The element for a center-region workbar item when `workbar_powerline` is off: the workspace tab
/// strip, or a standalone pill capped on both sides over the panel.
fn center_segment_element(ctx: &Context<AppRoot>, item: &WorkbarItem) -> Option<Element> {
    if matches!(item.segment, WorkbarSegment::Workspaces) {
        return Some(workspace_tabs_element(ctx));
    }
    let label = segment_label(ctx, &item.segment)?;
    let (bg, fg) = item_colors(ctx, item);
    Some(workbar_badge(
        ctx,
        &label,
        fg,
        bg,
        workbar_fill(ctx),
        ctx.state
            .config
            .effective_cap_style(ctx.state.config.pane.workbar_badge_style),
        CapSides::Both,
        false,
        None,
        badge_action(&item.segment),
    ))
}

/// The center section with `workbar_powerline` on: adjacent badges chain like the trailing cluster,
/// each opening over its left neighbor's color, and a run closes with a right cap over the panel.
/// The workspace tab strip breaks the chain.
fn powerline_center(
    ctx: &Context<AppRoot>,
    entries: &[WorkbarEntry<&WorkbarItem>],
    panel_bg: Color,
) -> Element {
    let cap_style = ctx
        .state
        .config
        .effective_cap_style(ctx.state.config.pane.workbar_badge_style);
    let is_badge = |entry: &WorkbarEntry<&WorkbarItem>| {
        !matches!(entry.item.segment, WorkbarSegment::Workspaces)
    };
    let mut row = HStack::new()
        .width(Length::Auto)
        .height(Length::Px(WORKBAR_HEIGHT))
        .gap(0);
    // The previous chip's color while it was a badge; `None` at the start of a run.
    let mut prev_bg = None;
    for (index, entry) in entries.iter().enumerate() {
        let element = if is_badge(entry) {
            let Some(label) = segment_label(ctx, &entry.item.segment) else {
                continue;
            };
            let (bg, fg) = item_colors(ctx, entry.item);
            let run_ends = !entries.get(index + 1).is_some_and(is_badge);
            let element = workbar_badge(
                ctx,
                &label,
                fg,
                bg,
                prev_bg.unwrap_or(panel_bg),
                cap_style,
                CapSides::Left,
                prev_bg == Some(bg),
                run_ends.then_some(panel_bg),
                badge_action(&entry.item.segment),
            );
            prev_bg = Some(bg);
            element
        } else {
            prev_bg = None;
            workspace_tabs_element(ctx)
        };
        row = row.child(sized_workbar_element(
            element,
            entry.size.preferred,
            "center",
            entry.key,
        ));
    }
    row.into()
}

/// What a workbar badge does when clicked, if it answers to the pointer at all.
fn badge_action(segment: &WorkbarSegment) -> Option<Action> {
    match segment {
        WorkbarSegment::Title => Some(Action::TogglePalette),
        WorkbarSegment::Location | WorkbarSegment::Session => Some(Action::OpenSessionPicker),
        _ => None,
    }
}

/// A `width`-cell badge that opens `action` on click and lifts under the pointer.
///
/// The lift is the same transform workspace tabs use. The badge paints its own fill, so an underlay
/// hover style would sit behind that fill and never show. Like a hovered tab, the body lifts its
/// background while each cap lifts its glyph: lifting a cap cell's background would brighten the
/// panel behind the pill instead of the pill's rounded end. `left_inset` skips the leading cell for
/// the body lift when a cap or seam occupies it; `left_cap`/`right_cap` lift those glyphs.
fn pointer_badge(
    ctx: &Context<AppRoot>,
    badge: Element,
    action: Action,
    width: u16,
    left_inset: bool,
    left_cap: bool,
    right_cap: bool,
) -> Element {
    let region = MouseRegion::new().on_click(ctx.link().callback(move |_| Msg::RunAction(action)));
    lift_badge_on_hover(region, width, left_inset, left_cap, right_cap)
        .child(badge)
        .pointer_shape(PointerShape::Pointer)
}

/// Add a `width`-cell capped badge's hover lift to `region`: its body lifts its background, and each
/// cap lifts its glyph, so the rounded ends brighten with the fill rather than the surface behind
/// them. `left_inset` keeps the body lift off a leading cap or seam cell.
pub(crate) fn lift_badge_on_hover(
    region: MouseRegion,
    width: u16,
    left_inset: bool,
    left_cap: bool,
    right_cap: bool,
) -> MouseRegion {
    let cell = |x: u16, w: u16, effect: VisualEffect| VisualEffect::Clipped {
        bounds: Some(Rect {
            x: x as i16,
            y: 0,
            w,
            h: 1,
        }),
        mask: None,
        inner: Box::new(effect),
    };
    let body_x = u16::from(left_inset);
    let body_w = width.saturating_sub(body_x + u16::from(right_cap));
    let mut region = region.hover_effect(cell(
        body_x,
        body_w,
        VisualEffect::transform_bg(crate::view::hover_lift()),
    ));
    if left_cap {
        region = region.hover_effect(cell(
            0,
            1,
            VisualEffect::transform_fg(crate::view::hover_lift()),
        ));
    }
    if right_cap && width > 0 {
        region = region.hover_effect(cell(
            width - 1,
            1,
            VisualEffect::transform_fg(crate::view::hover_lift()),
        ));
    }
    region
}

fn substitute_placeholders(ctx: &Context<AppRoot>, literal: &str) -> String {
    let state = &ctx.state;
    let active = &state.current().workspaces[state.current().active_workspace];
    literal
        .replace("{host}", &workbar_hostname())
        .replace(
            "{workspace}",
            &workspace_placeholder_label(active.name.as_deref(), state.current().active_workspace),
        )
        .replace("{layout}", active.layout_kind.label())
        .replace("{session}", &attached_session_name(ctx).unwrap_or_default())
}

/// Value substituted for the `{workspace}` workbar placeholder: the workspace's custom name when
/// set, otherwise its 1-based number.
fn workspace_placeholder_label(name: Option<&str>, index: usize) -> String {
    match name {
        Some(name) if !name.is_empty() => name.to_string(),
        _ => (index + 1).to_string(),
    }
}

/// The live attached session name, if any - backs the `Session` segment and `{session}` placeholder.
/// Ephemeral sessions return `None`: a bare launch is a disposable per-process session, so
/// the badge/placeholder stays empty until the session is given a real name.
fn attached_session_name(ctx: &Context<AppRoot>) -> Option<String> {
    ctx.state.named_session().map(str::to_string)
}

fn workbar_hostname() -> String {
    crate::platform::user::hostname().unwrap_or_else(|| "localhost".to_string())
}

fn workspace_tabs_element(ctx: &Context<AppRoot>) -> Element {
    // Outer workbar caps may occupy the strip's edge cells. Keep the scrolling
    // arrows inside that decoration, including when the title badge has yielded.
    Frame::new()
        .border(false)
        .padding((0, 1))
        .width(Length::Auto)
        .height(Length::Px(1))
        .child(Element::from(workspace_tabs(ctx)).semantic_name("Workspaces"))
        .into()
}

fn workspace_tabs(ctx: &Context<AppRoot>) -> DraggableTabBar {
    let state = &ctx.state;
    let theme = &ctx.state.theme;
    // Tabs are positions in `slots`; each names the workspace slot it stands for.
    let slots = workspace_tab_slots(state);
    let selected = slots
        .iter()
        .position(|&slot| slot == state.current().active_workspace)
        .unwrap_or(0);

    let tabs: Vec<DraggableTab> = slots
        .iter()
        .map(|&idx| {
            let count = state.current().workspaces[idx].visible_count();
            let workspace = &state.current().workspaces[idx];
            let marker = workspace_marker(
                workspace,
                &state.config.workbar.alert,
                &state.agent_attention,
            );
            // The number is the slot's, not the workspace's, so the bar draws it from where the
            // tab is (`position_label` below) and a drag preview renumbers the tabs it moves.
            let vacant = crate::ops::focus::workspace_is_vacant(workspace);
            let recording = workspace_tab_shows_recording(state, idx);
            let mut tab = DraggableTab::new(workspace_tab_identity(
                state.current().workspaces[idx].name.as_deref(),
                count,
            ))
            .vacant(vacant);
            // Another window shows it: the tab brings that window forward and stays in its slot.
            if !state.shows_workspace(idx) {
                // Contrast off: the bar would otherwise lift the dim label back to full strength.
                let dim = theme
                    .muted
                    .fg
                    .unwrap_or(tui_lipan::Paint::Solid(theme.border_active));
                return tab
                    .reorderable(false)
                    .icon(Span::new(state.config.other_window_icon()))
                    .style(
                        Style::new()
                            .fg(dim)
                            .italic()
                            .contrast_policy(ContrastPolicy::Off),
                    )
                    .semantic_description("in another window");
            }
            let status = [
                vacant.then_some("empty"),
                recording.then_some("recording"),
                marker.map(|marker| match marker {
                    WorkspaceMarker::Bell => "bell",
                    WorkspaceMarker::Blocked => "needs attention",
                    WorkspaceMarker::Error => "error",
                    WorkspaceMarker::Finished => "finished",
                    WorkspaceMarker::Working => "working",
                    WorkspaceMarker::Idle => "idle",
                }),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(", ");
            if !status.is_empty() {
                tab = tab.semantic_description(status);
            }
            if recording {
                // The dot blinks by giving way to blanks of its own width: the tab keeps its size
                // and the tabs beside it stay put.
                let icon = state.config.recording_icon();
                let dot = if super::recording_dot_off_phase(state) {
                    " ".repeat(unicode_width::UnicodeWidthStr::width(icon))
                } else {
                    icon.to_string()
                };
                tab = tab.icon(Span::new(dot));
            }
            // `static` colors the marked tab without moving it; only `pulse` breathes. The active
            // tab is never restyled - its solid `active_style` pill already reads as current, and
            // the pane border carries the alert on the workspace you are looking at.
            if let Some(marker) = marker
                && idx != state.current().active_workspace
            {
                let role = workspace_marker_color(marker, &state.config.pane.alert_colors);
                let paint = state.config.workbar.alert.paint;
                let animations = state.config.animations;
                let pulses = state.config.workbar.alert.mode == AlertMode::Pulse
                    && animations.enabled
                    && animations.focus_chrome
                    && crate::ops::theme::tab_alert_can_pulse(theme, role, paint);
                // A finished workspace is good news you have not read, so it breathes slower off the
                // same beat; blocked asks for an answer and an error is a failure, so both breathe
                // at the urgent rate.
                let breath = pulses
                    .then(|| animation::alert_chrome_pulse(ctx, marker.is_calm()))
                    .flatten();
                // The tab is drawn at its peak and moved toward its trough by the shared pulse,
                // which the renderer resolves on every frame: the breath never rebuilds the view.
                // The label fades on the same clock as the tint, between the contrast-correct
                // colour for the *peak* background and the bar's resting foreground.
                //
                // `ContrastPolicy::Off` is what makes that hold: left on, the renderer re-derives
                // the foreground against whatever the background holds mid-fade, so the label snaps
                // to white and then to black as the tint crosses the readability threshold. Naming
                // both endpoints ourselves turns that flip into a fade, and matches how every other
                // piece of rozi chrome already picks its own readable colours.
                let (peak_fg, peak_bg) =
                    crate::ops::theme::tab_alert_colors(theme, role, paint, false, false);
                let mut style = Style::new()
                    .fg(peak_fg)
                    .bg(peak_bg)
                    .contrast_policy(ContrastPolicy::Off);
                if let Some(amount) = breath {
                    let (trough_fg, trough_bg) =
                        crate::ops::theme::tab_alert_colors(theme, role, paint, true, true);
                    style = style
                        .transform_fg(ColorTransform::tint(trough_fg, amount))
                        .transform_bg(ColorTransform::tint(trough_bg, amount));
                }
                tab = tab.style(style);
                // A filled tab is emphasized the same way the active one is, so it earns the same
                // shaping - flat next to a capped peer reads as a rendering glitch. A text-painted
                // tab has no background to fill a cap glyph with, so it stays flat by nature.
                tab = tab.capped(paint == AlertPaint::Background);
            }
            tab
        })
        .collect();

    // The framework only caps the active/hovered tab (no powerline chaining between tabs) since
    // they are peers.
    let tab_caps = ctx
        .state
        .config
        .effective_cap_style(ctx.state.config.pane.workbar_tab_style)
        .chars();
    let fill = workbar_fill(ctx);

    let bar = super::scrolling_tab_bar(theme, fill)
        .tabs(tabs)
        .selected(selected)
        .width(Length::Auto)
        .height(Length::Px(1))
        .divider(' ')
        .caps(tab_caps)
        .show_close_buttons(false)
        // Dropping a tab moves its workspace to that slot (`move_workspace`). The bar previews the move while dragging,
        // and the workspaces themselves only move once the button is released.
        .reorder_mode(DragReorderMode::OnDrop)
        .position_label({
            let slots = slots.clone();
            move |position, identity| {
                let slot = slots.get(position).copied().unwrap_or(position);
                workspace_tab_label(slot, identity).into()
            }
        })
        // The bar already draws the dragged tab in its new slot, under its new number. The floating
        // copy is a snapshot from when the drag began, so it would sit on that slot with the old one.
        .drag_preview(false)
        .style(
            Style::new()
                .fg(crate::ops::theme::tab_strip_fg(theme, fill))
                .bg(fill),
        )
        .active_style(crate::view::active_tab_style(theme, true))
        // A relative transform, not an absolute color: an alerting tab carries its own background,
        // and `bg(panel.elevate_by(..))` would resolve to a fixed panel-derived color that overwrites
        // it, so hovering a marked tab would drop the alert. `Elevate` stacks on whatever the tab
        // already resolved to, mid-fade included, so hover lifts the alert instead of replacing it.
        // Elevate rather than Lighten: it is luminance-aware (lifting a dark tab, dimming a light
        // one) and preserves hue, so a light theme still gains contrast on hover and a hovered red
        // tab reads as brighter red rather than drifting toward pink.
        //
        // `transform_bg` rather than `elevate_by`, which would transform the foreground too: the
        // label is already contrast-picked against the tab, so lifting it as well would erode that.
        .tab_hover_style(Style::new().transform_bg(crate::view::hover_lift()))
        .on_select({
            let slots = slots.clone();
            ctx.link().callback(move |event: TabsEvent| {
                let slot = slots.get(event.index).copied().unwrap_or(event.index);
                Msg::RunAction(Action::SwitchWorkspace(slot))
            })
        })
        .on_reorder({
            let slots = slots.clone();
            ctx.link().callback(move |event: DraggableTabReorderEvent| {
                let slot = |position: usize| slots.get(position).copied().unwrap_or(position);
                Msg::RunAction(Action::MoveWorkspace(slot(event.from), slot(event.to)))
            })
        })
        // Past the window's edge, the tab goes on as a drag to another window.
        .on_drag_outside({
            let slots = slots.clone();
            ctx.link()
                .callback(move |event: tui_lipan::DraggableTabDragOutsideEvent| {
                    Msg::WorkspaceTabOutside(slots.get(event.index).copied().unwrap_or(event.index))
                })
        })
        .on_drag_end(
            ctx.link()
                .callback(|_: tui_lipan::DraggableTabDragEndEvent| Msg::WorkspaceTabDragEnded),
        );
    if !ctx.state.config.mouse.context_menus {
        return bar;
    }
    bar.on_context_menu(ctx.link().callback(
        move |(position, event): (Option<usize>, MouseEvent)| {
            let slot = position.map(|position| slots.get(position).copied().unwrap_or(position));
            Msg::ContextMenu(crate::ops::context_menu::ContextMenuMsg::WorkspaceTab {
                slot,
                anchor: (event.x, event.y),
            })
        },
    ))
}

/// Whether a workspace tab carries the recording dot: its workspace holds a recorded pane that the
/// screen does not already mark, because the workspace is not the one showing or the pane's own
/// chrome has nowhere to put the dot.
pub(crate) fn workspace_tab_shows_recording(state: &crate::state::State, index: usize) -> bool {
    let recording = state.current().workspaces[index]
        .panes
        .iter()
        .any(|pane| pane.terminal.recording && !pane.closing);
    recording
        && (index != state.current().active_workspace
            || !super::pane::pane_chrome_shows_recording(&state.workspace_pane_config()))
}

/// What a workspace tab says about its workspace: `:<name>` when a custom name is set, then a
/// ` ·<count>` suffix while it holds panes. The slot number goes in front of it, from
/// [`workspace_tab_label`].
///
/// Tab text is identity only - number, optional name, pane count. Alerts are carried entirely by the
/// tab's background color, so a workspace does not change width when an agent blocks and the tabs
/// beside it do not shift. The recording dot is the one addition, ahead of the label.
fn workspace_tab_identity(name: Option<&str>, pane_count: usize) -> String {
    let mut identity = match name {
        Some(name) if !name.is_empty() => format!(":{name}"),
        _ => String::new(),
    };
    if pane_count > 0 {
        identity.push_str(&format!(" ·{pane_count}"));
    }
    identity
}

/// The label a workspace tab draws in `slot`: `<number>` followed by its
/// [`workspace_tab_identity`].
fn workspace_tab_label(slot: usize, identity: &str) -> String {
    format!("{}{identity}", slot + 1)
}

/// Fixed sidebar-compatible workspace marker vocabulary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WorkspaceMarker {
    Bell,
    Blocked,
    Error,
    Finished,
    Working,
    Idle,
}

impl WorkspaceMarker {
    /// Whether this marker breathes at the slower calm rate. Mirrors `PaneAlert::is_calm`: only
    /// something asking for an answer, or a failure, gets the urgent rate.
    const fn is_calm(self) -> bool {
        !matches!(self, Self::Bell | Self::Blocked | Self::Error)
    }
}

fn live_pane(pane: &Pane) -> bool {
    !pane.closing && !matches!(pane.terminal.status, ManagedTerminalStatus::Exited(_))
}

/// The marker for a workspace, driven only by `[workbar.alert]`. A bell and a blocked pane are
/// actionable and therefore win, then an unseen error, finished, and the ambient working/idle markers - the same
/// order as pane alerts.
///
/// Use the same on-screen conversations as the pane alerts, even when borders are disabled.
/// A background conversation is reached through its sidebar row, not by visiting the workspace.
///
/// `mode` is checked here rather than at the call sites so `off` suppresses the glyph, its color,
/// and the pulse arming together - one switch, no surface left half-marked.
pub(crate) fn workspace_marker(
    workspace: &Workspace,
    alert: &WorkbarAlertConfig,
    attention: &crate::state::AgentAttention,
) -> Option<WorkspaceMarker> {
    if alert.mode == AlertMode::Off {
        return None;
    }
    let mut panes = workspace.panes.iter().filter(|pane| live_pane(pane));
    if alert.bell && panes.clone().any(|pane| pane.activity.bell) {
        return Some(WorkspaceMarker::Bell);
    }
    if alert.blocked
        && panes.clone().any(|pane| {
            pane.awaits_input_on_screen()
                || pane.unseen_program_status() == Some(tui_lipan::ProgramStatusState::Blocked)
        })
    {
        return Some(WorkspaceMarker::Blocked);
    }
    if alert.error && panes.clone().any(Pane::error_unseen) {
        return Some(WorkspaceMarker::Error);
    }
    if alert.finished && panes.clone().any(|pane| pane.finished_unseen(attention)) {
        return Some(WorkspaceMarker::Finished);
    }
    if alert.working && panes.clone().any(|pane| pane.terminal.is_working()) {
        return Some(WorkspaceMarker::Working);
    }
    if alert.idle && panes.any(|pane| pane.reads_idle(attention)) {
        return Some(WorkspaceMarker::Idle);
    }
    None
}

/// Background tabs alone can keep the shared pulse alive; the active workspace's solid marker
/// remains visible but its tab never breathes.
pub(crate) fn has_inactive_marked_workspace(state: &crate::state::State) -> bool {
    state
        .current()
        .workspaces
        .iter()
        .enumerate()
        .any(|(index, workspace)| {
            index != state.current().active_workspace
                && workspace_marker(
                    workspace,
                    &state.config.workbar.alert,
                    &state.agent_attention,
                )
                .is_some()
        })
}

/// The colour of a workspace marker: the `[pane.alert]` colour of the state it marks, so a tab
/// matches the border of the pane that marked it. A state whose pane alert is turned off keeps its
/// own colour on the tab, which `[workbar.alert]` still marks; a bell has no pane alert colour.
pub(crate) fn workspace_marker_color(
    marker: WorkspaceMarker,
    colors: &crate::config::PaneAlertColors,
) -> BadgeColor {
    let (configured, fallback) = match marker {
        WorkspaceMarker::Bell => (None, BadgeColor::Error),
        WorkspaceMarker::Blocked => (colors.blocked, BadgeColor::Warning),
        WorkspaceMarker::Error => (colors.error, BadgeColor::Error),
        WorkspaceMarker::Finished => (colors.finished, BadgeColor::Success),
        WorkspaceMarker::Working => (colors.working, BadgeColor::Info),
        WorkspaceMarker::Idle => (colors.idle, BadgeColor::Neutral),
    };
    configured.unwrap_or(fallback)
}

/// The workspace slots with a tab: at least the first 5, growing to include the active workspace
/// and the highest one that currently holds panes. The main view keeps a dimmed tab for a
/// workspace another window shows, so the numbers stay put; a desktop window has a tab for each
/// workspace it owns and no others.
pub(crate) fn workspace_tab_slots(state: &crate::state::State) -> Vec<usize> {
    let all = 0..state.current().workspaces.len();
    if state.desktop_window.is_some() {
        return all.filter(|&index| state.shows_workspace(index)).collect();
    }
    let occupied = state
        .current()
        .workspaces
        .iter()
        .enumerate()
        .filter(|&(idx, ws)| ws.visible_count() > 0 || !state.shows_workspace(idx))
        .map(|(idx, _)| idx + 1)
        .max()
        .unwrap_or(0);
    let count = occupied
        .max(state.current().active_workspace + 1)
        .max(5)
        .min(state.current().workspaces.len());
    (0..count).collect()
}

pub(crate) fn empty_workspace_panel(input: &InputConfig, theme: &Theme) -> Element {
    let prefix = input.prefix.label();
    let spawn_hint = if input.modifier_shortcuts {
        format!(
            "Press {}+Enter or {prefix} Enter to spawn a shell.",
            input.modifier.label(),
        )
    } else {
        format!("Press {prefix} Enter to spawn a shell.")
    };
    Frame::new()
        .title("Empty workspace")
        .title_padding(1)
        .border(true)
        .border_style(BorderStyle::Rounded)
        .style(
            Style::new()
                .fg(theme.surface.menu)
                .bg(theme.surface.backdrop),
        )
        .padding(1)
        .child(
            VStack::new()
                .gap(1)
                .child(Text::new("No panes here yet."))
                .child(Text::new(spawn_hint)),
        )
        .into()
}

/// Shown in the pane area when the client has no session at all: the startup picker was dismissed,
/// or the last session was killed. Distinct from the empty-workspace hint, which talks about
/// spawning a pane — here there is nothing to spawn a pane *into* yet, so it points at the ways
/// out: pick a session, start a shell, or leave the client.
///
/// A bare `Enter` starts the shell here (`input::routing::launcher_start_key`) because no pane is
/// competing for it; the ordinary `spawn` binding is listed beside it, since that is what works
/// everywhere else. Spawn and session-picker rows spell their default binding the prefix way:
/// `scheme_shortcuts` generates one table entry per key as both `<prefix> <key>` and
/// `<modifier>-<key>`. The leave row reads the live `quit` shortcuts, keeping only the prefix
/// chords, so overrides and unbinding remain truthful without repeating every modifier mirror.
///
/// The keys are rows rather than a sentence: `empty_workspace_rect` fixes this panel at 46x9, and a
/// prose spelling of the shortcuts does not survive the wrap. The key column is measured rather than
/// fixed so a long custom prefix still aligns.
///
/// The launcher's scope is named twice: in the header, and on the shell row itself, because that
/// row is the one thing on the card whose meaning changes with it.
pub(crate) fn launcher_panel(ctx: &Context<AppRoot>, theme: &Theme) -> Element {
    let input = &ctx.state.config.input;
    let prefix = input.prefix.label();
    // Prefer the prefix chords; a `quit` rebound to plain chords shows its first one instead.
    let shortcuts = crate::commands::command_shortcut_labels(ctx, "quit");
    let mut leave_keys: Vec<_> = shortcuts
        .iter()
        .filter(|label| label.starts_with(&prefix))
        .cloned()
        .collect();
    if leave_keys.is_empty() {
        leave_keys.extend(shortcuts.into_iter().take(1));
    }
    let leave_keys = if leave_keys.is_empty() {
        "not set".to_string()
    } else {
        leave_keys.join(" / ")
    };
    let scope = ctx
        .state
        .active_launcher_scope()
        .map(crate::session::remote::RemoteTarget::display_label);
    let (header, shell) = match scope.as_deref() {
        Some(host) => (format!("REMOTE · {host}"), format!("shell on {host}")),
        None => ("No session".to_string(), "shell".to_string()),
    };
    let rows = [
        (
            crate::view::keys_display::format_keys(&format!("enter / {prefix} enter")),
            shell.as_str(),
        ),
        (
            crate::view::keys_display::format_keys(&format!("{prefix} s")),
            "pick a session",
        ),
        (leave_keys, "leave"),
    ];
    let key_width = rows
        .iter()
        .map(|(keys, _)| keys.chars().count())
        .max()
        .unwrap_or(0)
        + 2;
    let keys = rows.iter().fold(VStack::new(), |stack, (keys, what)| {
        stack.child(Text::new(format!("{keys:<key_width$}{what}")))
    });
    Frame::new()
        .title(header)
        .title_padding(1)
        .border(true)
        .border_style(BorderStyle::Rounded)
        .style(
            Style::new()
                .fg(theme.surface.menu)
                .bg(theme.surface.backdrop),
        )
        // Two rows of padding centre the three key rows in the fixed-height card.
        .padding((2, 1, 2, 1))
        .child(keys)
        .into()
}

/// Placeholder shown in the pane area while a session attach is in flight and no panes have arrived
/// yet. A live spinner makes the wait legible — a bare "empty workspace" reads as "done, nothing
/// here" when we are actually mid-connect. The spinner animates itself (the runtime advances
/// auto-frame spinners), so it keeps moving without the app scheduling ticks.
pub(crate) fn connecting_workspace_panel(
    host: Option<&str>,
    reconnecting: bool,
    theme: &Theme,
) -> Element {
    let verb = if reconnecting {
        "Reconnecting"
    } else {
        "Connecting"
    };
    let headline = match host {
        Some(host) => format!("{verb} to {host}…"),
        None => format!("{verb}…"),
    };
    let subtext = if host.is_some() {
        "Establishing the SSH connection — this can take a moment."
    } else {
        "Attaching to the session server…"
    };
    Frame::new()
        .title("Session")
        .title_padding(1)
        .border(true)
        .border_style(BorderStyle::Rounded)
        .style(
            Style::new()
                .fg(theme.surface.menu)
                .bg(theme.surface.backdrop),
        )
        .padding(1)
        .child(
            VStack::new()
                .gap(1)
                .child(
                    Spinner::new()
                        .spinner_style(SpinnerStyle::Dots)
                        .label(headline)
                        .style(Style::new().fg(theme.status.info))
                        .label_style(super::fg_only(&theme.primary)),
                )
                .child(Text::new(subtext).style(super::fg_only(&theme.muted))),
        )
        .into()
}

/// Placeholder shown while a relaunched client brings its sessions back, until the one that was on
/// screen is back on screen.
pub(crate) fn restoring_workspace_panel(
    activity: &crate::state::RestoreActivity,
    theme: &Theme,
) -> Element {
    let (headline, detail) = match activity {
        crate::state::RestoreActivity::Attaching { done, total } => (
            "Restoring sessions…".to_string(),
            format!("{done} of {total}"),
        ),
        crate::state::RestoreActivity::Upgrading { session } => (
            format!("Upgrading {session}…"),
            "Its programs end; it reopens from its snapshot.".to_string(),
        ),
    };
    Frame::new()
        .title("Session")
        .title_padding(1)
        .border(true)
        .border_style(BorderStyle::Rounded)
        .style(
            Style::new()
                .fg(theme.surface.menu)
                .bg(theme.surface.backdrop),
        )
        .padding(1)
        .child(
            VStack::new()
                .gap(1)
                .child(
                    Spinner::new()
                        .spinner_style(SpinnerStyle::Dots)
                        .label(headline)
                        .style(Style::new().fg(theme.status.info))
                        .label_style(super::fg_only(&theme.primary)),
                )
                .child(Text::new(detail).style(super::fg_only(&theme.muted))),
        )
        .into()
}

#[cfg(test)]
mod tests {
    use super::{
        WorkspaceMarker, collaboration_status, curated_color, has_inactive_marked_workspace,
        location_label, resolve_badge_color, session_badge_label, workspace_marker,
        workspace_marker_color, workspace_placeholder_label, workspace_tab_identity,
        workspace_tab_label,
    };
    use crate::config::{BadgeColor, WorkbarAlertConfig, WorkbarSegment};
    use crate::state::{AlertMode, Pane, Workspace};
    use tui_lipan::{Color, FloatRect, Theme};

    #[test]
    fn curated_color_assigns_distinct_roles() {
        assert_eq!(curated_color(&WorkbarSegment::Title), BadgeColor::Accent);
        assert_eq!(curated_color(&WorkbarSegment::Session), BadgeColor::Accent);
        assert_eq!(curated_color(&WorkbarSegment::Location), BadgeColor::Info);
        assert_eq!(curated_color(&WorkbarSegment::Clock), BadgeColor::Info);
        assert_eq!(
            curated_color(&WorkbarSegment::Activity),
            BadgeColor::Warning
        );
        assert_eq!(curated_color(&WorkbarSegment::Layout), BadgeColor::Neutral);
        assert_eq!(
            curated_color(&WorkbarSegment::Text("hi".to_string())),
            BadgeColor::Neutral
        );
    }

    #[test]
    fn location_label_identifies_remote_and_retained_connections() {
        let mut state =
            crate::state::State::new(crate::config::Config::default(), Theme::default());
        state.current_mut().remote_host = Some("workbox".to_string());
        state.current_mut().remote_target = Some(crate::session::remote::RemoteTarget::Alias(
            "workbox".to_string(),
        ));
        state.current_mut().connection = crate::state::ConnectionState::Connected;
        assert_eq!(location_label(&state).as_deref(), Some(" 󰒍 workbox "));
        state.config.nerd_icons = false;
        assert_eq!(location_label(&state).as_deref(), Some(" ⌁ workbox "));

        // Only an unanswering host reads as offline; a dead session on a live one does not.
        let target = state.current().remote_target.clone().unwrap();
        state.current_mut().connection = crate::state::ConnectionState::Unreachable;
        assert_eq!(
            location_label(&state).as_deref(),
            Some(" ⌁ workbox · offline ")
        );
        state.remote.hosts.seed(
            &state.config.remote,
            std::slice::from_ref(&target),
            &[],
            &[],
        );
        state.remote.hosts.get_mut(&target).unwrap().probe = crate::state::HostProbe::Reached;
        assert_eq!(
            location_label(&state).as_deref(),
            Some(" ⌁ workbox · disconnected ")
        );
        state.current_mut().remote_session_lost = true;
        assert_eq!(
            location_label(&state).as_deref(),
            Some(" ⌁ workbox · session lost ")
        );
        state.current_mut().remote_session_lost = false;
        state.current_mut().connection = crate::state::ConnectionState::Connected;
        state.config.nerd_icons = true;

        state.runtime_epoch = 1;
        state.park_current(1, crate::state::Attachment::new());
        state.current_mut().connection = crate::state::ConnectionState::Connected;
        assert_eq!(location_label(&state).as_deref(), Some(" 󰒍 1 "));
        state.config.nerd_icons = false;
        assert_eq!(location_label(&state).as_deref(), Some(" ⌁ 1 "));
    }

    #[test]
    fn session_badge_label_keeps_a_standard_unicode_prefix_without_nerd_icons() {
        assert_eq!(session_badge_label("dev", 1, "󰛤 "), " 󰛤 dev ");
        assert_eq!(session_badge_label("dev", 3, "󰛤 "), " 󰛤 dev ·3 ");
        assert_eq!(session_badge_label("dev", 1, "∞ "), " ∞ dev ");
        assert_eq!(session_badge_label("dev", 3, "∞ "), " ∞ dev ·3 ");
    }

    #[test]
    fn resolve_badge_color_maps_roles_to_theme() {
        let theme = Theme::default();
        for color in [
            BadgeColor::Accent,
            BadgeColor::Info,
            BadgeColor::Success,
            BadgeColor::Warning,
            BadgeColor::Error,
            BadgeColor::Neutral,
            BadgeColor::Panel,
        ] {
            let (bg, fg) = resolve_badge_color(&theme, color);
            assert_eq!(fg, crate::ops::theme::chrome_label_fg(&theme, bg));
        }
        assert_eq!(
            resolve_badge_color(&theme, BadgeColor::Accent).0,
            theme.border_active
        );
        assert_eq!(
            resolve_badge_color(&theme, BadgeColor::Info).0,
            theme.status.info
        );
        assert_eq!(
            resolve_badge_color(&theme, BadgeColor::Success).0,
            theme.status.success
        );
        assert_eq!(
            resolve_badge_color(&theme, BadgeColor::Warning).0,
            theme.status.warning
        );
        assert_eq!(
            resolve_badge_color(&theme, BadgeColor::Error).0,
            theme.status.error
        );
        assert_eq!(
            resolve_badge_color(&theme, BadgeColor::Neutral).0,
            theme.surface.menu
        );
        assert_eq!(
            resolve_badge_color(&theme, BadgeColor::Panel).0,
            theme.surface.panel
        );
    }

    #[test]
    fn workspace_tab_label_falls_back_to_number_without_a_name() {
        let label =
            |name, slot, count| workspace_tab_label(slot, &workspace_tab_identity(name, count));
        assert_eq!(label(None, 0, 0), "1");
        assert_eq!(label(Some(""), 0, 0), "1");
        assert_eq!(label(None, 0, 3), "1 ·3");
    }

    #[test]
    fn workspace_tab_label_prefixes_the_custom_name_with_the_number() {
        let label =
            |name, slot, count| workspace_tab_label(slot, &workspace_tab_identity(name, count));
        assert_eq!(label(Some("code"), 0, 0), "1:code");
        assert_eq!(label(Some("code"), 4, 2), "5:code ·2");
    }

    fn marker_pane(id: u32) -> Pane {
        Pane::new(
            id,
            100,
            FloatRect {
                x: 0.0,
                y: 0.0,
                w: 80.0,
                h: 24.0,
            },
        )
    }

    /// Visiting the workspace should show what raised the alert. Switching conversations
    /// inside the program can reveal an unseen result without another status transition.
    #[test]
    fn workspace_alerts_follow_the_conversation_the_pane_shows() {
        use crate::session::protocol::{AgentRecord, AgentRef, PaneRuntimeState, RowKey};
        use crate::update::session::status::apply_pane_runtime_state;
        let row = |id: &str, status: &str, active: bool| {
            serde_json::from_value(serde_json::json!({
                "id": id, "publisher": "sessions", "kind": "agent", "title": id,
                "status": status, "active": active
            }))
            .unwrap()
        };
        let alert = WorkbarAlertConfig::default();
        for (status, marker, initially_active) in [
            ("done", WorkspaceMarker::Finished, false),
            ("blocked", WorkspaceMarker::Blocked, false),
            ("error", WorkspaceMarker::Error, false),
            ("error", WorkspaceMarker::Error, true),
        ] {
            let mut workspace = Workspace::new(0);
            workspace.panes.push(marker_pane(1));
            let mut attention = crate::state::AgentAttention::default();
            let key = RowKey::new("sessions", "other");
            let mut other = AgentRecord::from(AgentRef::for_test(1, 0, Some(key.clone())));
            other.reference.incarnation = 2;
            other.completions = u64::from(status == "done");
            let current = AgentRef::for_test(1, 0, Some(RowKey::new("sessions", "current")));
            for active in [initially_active, !initially_active, initially_active] {
                let pane = &mut workspace.panes[0];
                let records = vec![current.clone().into(), other.clone()];
                let runtime = PaneRuntimeState {
                    rows: vec![
                        row("current", "working", !active),
                        row("other", status, active),
                    ],
                    ..Default::default()
                };
                apply_pane_runtime_state(pane, records, runtime);
                attention.observe_records(&pane.agents, crate::state::FirstSighting::New);
                if status == "done" {
                    assert!(pane.row_finished_unseen(&key, &attention));
                }
                assert_eq!(
                    crate::view::pane_alert(pane, false, &Default::default(), &attention).is_some(),
                    active,
                    "{status}"
                );
                assert_eq!(
                    workspace_marker(&workspace, &alert, &attention),
                    active.then_some(marker),
                    "{status}"
                );
            }
        }
    }

    #[test]
    fn workspace_markers_are_precedence_ordered_and_independent_of_border_config() {
        let mut workspace = Workspace::new(0);
        let mut pane = marker_pane(1);
        pane.activity.bell = true;
        pane.terminal.error_unseen = true;
        pane.terminal.finished_unseen = true;
        workspace.panes.push(pane);
        let alert = WorkbarAlertConfig::default();
        assert_eq!(
            workspace_marker(&workspace, &alert, &Default::default()),
            Some(WorkspaceMarker::Bell)
        );

        workspace.panes[0].activity.bell = false;
        assert_eq!(
            workspace_marker(&workspace, &alert, &Default::default()),
            Some(WorkspaceMarker::Error)
        );
        assert_eq!(
            workspace_marker(
                &workspace,
                &WorkbarAlertConfig {
                    error: false,
                    ..alert
                },
                &Default::default(),
            ),
            Some(WorkspaceMarker::Finished)
        );

        workspace.panes[0].terminal.error_unseen = false;
        assert_eq!(
            workspace_marker(&workspace, &alert, &Default::default()),
            Some(WorkspaceMarker::Finished)
        );
        let mut screen = tui_lipan::TerminalScreen::new(24, 80, 100);
        screen.set_program_status_enabled(true);
        screen.process_bytes(b"\x1b]7501;state=error:app=cargo\x07");
        workspace.panes[0].terminal.program_status = screen.program_status_snapshot();
        workspace.panes[0].terminal.program_status_attention = true;
        assert_eq!(
            workspace_marker(&workspace, &alert, &Default::default()),
            Some(WorkspaceMarker::Error)
        );
        workspace.panes[0].terminal.program_status_attention = false;
        assert_eq!(
            workspace_marker(&workspace, &alert, &Default::default()),
            Some(WorkspaceMarker::Finished)
        );
        screen.process_bytes(b"\x1b]7501;state=blocked:app=cargo\x07");
        workspace.panes[0].terminal.program_status = screen.program_status_snapshot();
        workspace.panes[0].terminal.program_status_attention = true;
        assert_eq!(
            workspace_marker(&workspace, &alert, &Default::default()),
            Some(WorkspaceMarker::Blocked)
        );
        workspace.panes[0].terminal.program_status_attention = false;
        workspace.panes[0].closing = true;
        assert_eq!(
            workspace_marker(&workspace, &alert, &Default::default()),
            None
        );
        // `off` is the one switch that silences the whole surface: no glyph, so no color and
        // nothing for the pulse to arm on either.
        workspace.panes[0].closing = false;
        let off = WorkbarAlertConfig {
            mode: AlertMode::Off,
            ..alert
        };
        assert_eq!(
            workspace_marker(&workspace, &off, &Default::default()),
            None
        );
        assert_eq!(
            workspace_marker(
                &workspace,
                &WorkbarAlertConfig {
                    mode: AlertMode::Static,
                    ..alert
                },
                &Default::default(),
            ),
            Some(WorkspaceMarker::Finished),
            "static still marks; it only stops the tab from breathing"
        );
        workspace.panes[0].closing = true;
        let mut colors = crate::config::PaneAlertColors {
            blocked: Some(BadgeColor::Info),
            ..Default::default()
        };
        assert_eq!(
            workspace_marker_color(WorkspaceMarker::Blocked, &colors),
            BadgeColor::Info
        );
        colors.blocked = None;
        assert_eq!(
            workspace_marker_color(WorkspaceMarker::Blocked, &colors),
            BadgeColor::Warning
        );
        assert!(!WorkspaceMarker::Blocked.is_calm());
        assert!(!WorkspaceMarker::Error.is_calm());
        assert!(WorkspaceMarker::Finished.is_calm());

        let mut pane = marker_pane(2);
        pane.terminal.reported_status = Some(crate::session::protocol::PaneStatus {
            value: "idle".into(),
            reason: None,
            set_at: 0,
        });
        pane.terminal.detected_agent = Some(crate::session::protocol::DetectedAgent {
            blocker: None,
            agent: crate::session::protocol::AgentIdentity::new("opencode", "OpenCode").into(),
            state: crate::session::protocol::DetectedAgentState::Blocked,
        });
        let mut workspace = Workspace::new(1);
        workspace.panes.push(pane);
        assert_eq!(
            workspace_marker(
                &workspace,
                &WorkbarAlertConfig::default(),
                &Default::default()
            ),
            Some(WorkspaceMarker::Blocked)
        );
    }

    #[test]
    fn inactive_marker_scan_excludes_the_active_workspace() {
        let mut state =
            crate::state::State::new(crate::config::Config::default(), Theme::default());
        state.current_mut().workspaces[0].panes[0]
            .terminal
            .finished_unseen = true;
        assert!(!has_inactive_marked_workspace(&state));
        state.current_mut().workspaces[1].panes.push({
            let mut pane = marker_pane(2);
            pane.terminal.finished_unseen = true;
            pane
        });
        assert!(has_inactive_marked_workspace(&state));
    }

    #[test]
    fn seen_done_agent_reads_as_idle_in_workspace_and_pane_alerts_while_generic_done_does_not() {
        let mut agent_pane = marker_pane(1);
        agent_pane.terminal.detected_agent = Some(crate::session::protocol::DetectedAgent {
            blocker: None,
            agent: crate::session::protocol::AgentIdentity::new("claude", "Claude Code").into(),
            state: crate::session::protocol::DetectedAgentState::Idle,
        });
        agent_pane.terminal.reported_status = Some(crate::session::protocol::PaneStatus {
            value: "done".into(),
            reason: None,
            set_at: 1,
        });
        let mut record = crate::session::protocol::AgentRecord::from(
            crate::session::protocol::AgentRef::for_test(1, 0, None),
        );
        record.completions = 1;
        record.seen = Some(1);
        agent_pane.agents = vec![record];

        let attention = crate::state::AgentAttention::default();
        let alert = WorkbarAlertConfig {
            idle: true,
            ..Default::default()
        };
        let mut workspace = Workspace::new(0);
        workspace.panes.push(agent_pane);
        assert_eq!(
            workspace_marker(&workspace, &alert, &attention),
            Some(WorkspaceMarker::Idle)
        );

        let mut generic_pane = marker_pane(2);
        generic_pane.terminal.reported_status = Some(crate::session::protocol::PaneStatus {
            value: "done".into(),
            reason: None,
            set_at: 1,
        });
        let mut generic_ws = Workspace::new(0);
        generic_ws.panes.push(generic_pane);
        assert_eq!(workspace_marker(&generic_ws, &alert, &attention), None);
    }

    #[test]
    fn workspace_placeholder_label_prefers_the_custom_name() {
        assert_eq!(workspace_placeholder_label(None, 2), "3");
        assert_eq!(workspace_placeholder_label(Some(""), 2), "3");
        assert_eq!(workspace_placeholder_label(Some("code"), 2), "code");
    }

    #[test]
    fn collaboration_status_is_single_contextual_chip() {
        let theme = Theme::default();
        let mut state = crate::state::State::new(crate::config::Config::default(), theme.clone());
        let mut shared = crate::state::SharedSessionState::new(1);
        shared.controller = Some(1);
        shared.clients = vec![crate::session::protocol::ClientInfo {
            id: 1,
            label: "one".into(),
            read_only: false,
            requesting_control: false,
            parked: false,
            role: None,
            user: None,
        }];
        state.current_mut().shared = Some(shared);
        assert!(collaboration_status(&state, &theme).is_none());

        let shared = state.current_mut().shared.as_mut().unwrap();
        shared.clients.push(crate::session::protocol::ClientInfo {
            id: 2,
            label: "two".into(),
            read_only: false,
            requesting_control: false,
            parked: false,
            role: None,
            user: None,
        });
        assert_eq!(collaboration_status(&state, &theme).unwrap().0, " CTRL ");
        state.current_mut().shared.as_mut().unwrap().input_locked = true;
        assert_eq!(
            collaboration_status(&state, &theme).unwrap().0,
            " CTRL LOCK "
        );
        let shared = state.current_mut().shared.as_mut().unwrap();
        shared.client_id = 2;
        shared.read_only = true;
        assert_eq!(
            collaboration_status(&state, &theme).unwrap().0,
            " READ ONLY "
        );
    }

    /// Another window of this rozi-desktop is the user's own: it neither shares the session nor
    /// makes this window the controller of company.
    #[test]
    fn this_processs_other_windows_are_not_company() {
        let theme = Theme::default();
        let mut state = crate::state::State::new(crate::config::Config::default(), theme.clone());
        state.current_mut().session_name = Some("demo".into());
        let mut shared = crate::state::SharedSessionState::new(1);
        shared.controller = Some(1);
        let client = |id| crate::session::protocol::ClientInfo {
            id,
            label: String::new(),
            read_only: false,
            requesting_control: false,
            parked: false,
            role: None,
            user: None,
        };
        shared.clients = vec![client(1), client(2)];
        state.current_mut().shared = Some(shared);
        crate::ops::window_registry::pretend_window(Some((5, "demo", 2)));

        assert!(collaboration_status(&state, &theme).is_none());
        assert_eq!(super::company(&state, false), 1);

        state
            .current_mut()
            .shared
            .as_mut()
            .unwrap()
            .clients
            .push(client(3));
        assert_eq!(collaboration_status(&state, &theme).unwrap().0, " CTRL ");
        assert_eq!(super::company(&state, false), 2);
        crate::ops::window_registry::pretend_window(None);
    }

    #[test]
    fn active_tabs_and_badges_use_the_picker_ink_unless_the_theme_sets_a_label() {
        crate::test_support::on_deeper_stack(|| {
            let mut backend = attached_backend();
            let backdrop = Color::hex_u24(0x060B1E);
            let fill = Color::hex_u24(0x878CDC);
            let mut theme = backend.state().theme.clone();
            theme.surface.backdrop = backdrop;
            theme.surface.menu = Color::hex_u24(0xFFCEAD);
            theme.border_active = fill;
            let custom = Color::hex_u24(0x201030);
            for (label, expected) in [
                (None, backdrop),
                (Some(custom), custom),
                (Some(fill), Color::Rgb(0, 0, 0)),
            ] {
                backend.state_mut().theme =
                    theme.clone().with_extension(crate::state::RoziChrome {
                        label,
                        ..Default::default()
                    });
                let (width, cells) = frame_cells(&mut backend);
                for text in ["rozi", "1", "dev"] {
                    let (x, y) = find_run(&cells, width, text).expect("workbar label");
                    let cell = &cells[usize::from(y * width + x)];
                    assert_eq!((cell.fg, cell.bg), (expected, fill), "{text}");
                }
            }
        });
    }

    #[test]
    fn pointing_hands_are_limited_to_workspace_tabs_and_action_badges() {
        crate::test_support::on_deeper_stack(|| {
            use tui_lipan::PointerShape;
            let mut backend = attached_backend();
            backend.state_mut().config.workbar.right[0].segment =
                WorkbarSegment::Text("STATIC".into());
            let (width, cells) = frame_cells(&mut backend);
            for label in ["rozi", "dev", " 2 "] {
                let (x, y) = find_run(&cells, width, label).expect("clickable label");
                assert_eq!(
                    backend.pointer_shape_at(x, y),
                    Some(PointerShape::Pointer),
                    "{label}"
                );
            }
            let (x, y) = find_run(&cells, width, "STATIC").expect("plain badge");
            assert_eq!(backend.pointer_shape_at(x, y), None);
            assert_eq!(backend.pointer_shape_at(50, 0), None, "blank workbar space");
        });
    }

    #[test]
    fn title_badge_opens_the_palette_and_session_badge_opens_sessions() {
        crate::test_support::on_deeper_stack(|| {
            let mut backend = attached_backend();
            let (width, cells) = frame_cells(&mut backend);
            let (title_x, title_y) = find_run(&cells, width, "rozi").expect("title badge");
            click(&mut backend, title_x, title_y);
            assert!(backend.state().show_palette);
            assert!(!backend.state().show_session_picker);

            let mut backend = attached_backend();
            let (width, cells) = frame_cells(&mut backend);
            let (session_x, session_y) = find_run(&cells, width, "dev").expect("session badge");
            click(&mut backend, session_x, session_y);
            assert!(backend.state().show_session_picker);
            assert!(!backend.state().show_palette);
        });
    }

    #[test]
    fn hovering_title_and_session_badges_lifts_like_a_workspace_tab() {
        crate::test_support::on_deeper_stack(|| {
            let mut backend = attached_backend();
            let (width, resting) = frame_cells(&mut backend);
            let (title_x, title_y) = find_run(&resting, width, "rozi").expect("title badge");
            let (session_x, session_y) = find_run(&resting, width, "dev").expect("session badge");
            let (clock_x, clock_y) = find_run(&resting, width, ":").expect("clock badge");

            let title = cell_bg(&resting, width, title_x, title_y);
            let session = cell_bg(&resting, width, session_x, session_y);
            let clock = cell_bg(&resting, width, clock_x, clock_y);
            let lift = crate::view::HOVER_LIFT;

            hover(&mut backend, title_x, title_y);
            let hovered = frame_cells(&mut backend).1;
            assert_eq!(
                cell_bg(&hovered, width, title_x, title_y),
                title.elevate_by(lift),
                "title badge hover should elevate its own fill"
            );

            backend
                .send_key(tui_lipan::KeyEvent::new(
                    tui_lipan::KeyCode::Char('x'),
                    tui_lipan::KeyMods::NONE,
                ))
                .unwrap();
            let typing = frame_cells(&mut backend).1;
            assert_eq!(
                cell_bg(&typing, width, title_x, title_y),
                title,
                "typing clears hover even with the pointer still over the title"
            );

            hover(&mut backend, session_x, session_y);
            let hovered = frame_cells(&mut backend).1;
            assert_eq!(
                cell_bg(&hovered, width, session_x, session_y),
                session.elevate_by(lift),
                "session badge hover should elevate its own fill"
            );
            assert_eq!(
                cell_bg(&hovered, width, clock_x, clock_y),
                clock,
                "a plain badge must not lift just because the pointer is on the bar"
            );
        });
    }

    #[test]
    fn hovering_a_capped_badge_lifts_its_cap_glyph_not_the_bar_behind_it() {
        crate::test_support::on_deeper_stack(|| {
            let mut backend = attached_backend();
            let config = &mut backend.state_mut().config;
            config.nerd_icons = true;
            config.pane.workbar_badge_style = tui_lipan::CapStyle::Round;
            config.pane.workbar_powerline = false;
            let (_, right_cap) = tui_lipan::CapStyle::Round.chars().expect("round caps");
            let (width, resting) = frame_cells(&mut backend);
            let lift = crate::view::HOVER_LIFT;

            for needle in ["rozi", "dev"] {
                let (x, y) = find_run(&resting, width, needle).expect("badge label");
                let cap_x = x + needle.len() as u16;
                let cap = &resting[y as usize * width as usize + cap_x as usize];
                assert_eq!(
                    cap.symbol,
                    right_cap.to_string(),
                    "{needle} badge should end in a cap"
                );
                let body = cell_bg(&resting, width, x, y);

                hover(&mut backend, x, y);
                let hovered = frame_cells(&mut backend).1;
                let hovered_cap = &hovered[y as usize * width as usize + cap_x as usize];
                assert_eq!(cell_bg(&hovered, width, x, y), body.elevate_by(lift));
                assert_eq!(
                    hovered_cap.fg,
                    cap.fg.elevate_by(lift),
                    "{needle} cap glyph should lift with the badge fill"
                );
                assert_eq!(
                    hovered_cap.bg, cap.bg,
                    "{needle} cap should leave the bar behind it alone"
                );
            }
        });
    }

    fn attached_backend() -> tui_lipan::TestBackend<crate::AppRoot> {
        crate::test_support::isolate_user_dirs();
        let app = crate::app::desktop_client_app(&crate::config::Config::default());
        let mut backend = tui_lipan::TestBackend::new_with_app(app, crate::AppRoot::default(), ());
        backend.set_viewport(tui_lipan::Rect {
            x: 0,
            y: 0,
            w: 100,
            h: 12,
        });
        let state = backend.state_mut();
        state.config.sidebar.startup = false;
        state.sidebar.hide_all();
        state.config.workbar.right = vec![
            crate::config::WorkbarItem {
                segment: crate::config::WorkbarSegment::Clock,
                color: None,
                priority: None,
            },
            crate::config::WorkbarItem {
                segment: crate::config::WorkbarSegment::Session,
                color: None,
                priority: None,
            },
        ];
        state.current_mut().session_name = Some("dev".into());
        state.current_mut().session_attached = true;
        backend
    }

    fn frame_cells(
        backend: &mut tui_lipan::TestBackend<crate::AppRoot>,
    ) -> (u16, Vec<tui_lipan::CapturedCell>) {
        backend.render();
        let frame = backend.capture_frame();
        (frame.width, frame.cells)
    }

    fn find_run(cells: &[tui_lipan::CapturedCell], width: u16, needle: &str) -> Option<(u16, u16)> {
        let chars: Vec<char> = needle.chars().collect();
        let width = width as usize;
        if width == 0 || chars.is_empty() || cells.len() < width {
            return None;
        }
        let height = cells.len() / width;
        for y in 0..height {
            let row = &cells[y * width..(y + 1) * width];
            let last = row.len().saturating_sub(chars.len());
            for x in 0..=last {
                if chars
                    .iter()
                    .enumerate()
                    .all(|(i, ch)| row[x + i].symbol == ch.to_string())
                {
                    return Some((x as u16, y as u16));
                }
            }
        }
        None
    }

    fn cell_bg(cells: &[tui_lipan::CapturedCell], width: u16, x: u16, y: u16) -> Color {
        cells[y as usize * width as usize + x as usize].bg
    }

    fn hover(backend: &mut tui_lipan::TestBackend<crate::AppRoot>, x: u16, y: u16) {
        backend
            .send_mouse(mouse(x, y, tui_lipan::core::event::MouseKind::Moved))
            .expect("hover");
    }

    fn click(backend: &mut tui_lipan::TestBackend<crate::AppRoot>, x: u16, y: u16) {
        use tui_lipan::core::event::{MouseButton, MouseKind};
        backend
            .send_mouse(mouse(x, y, MouseKind::Down(MouseButton::Left)))
            .expect("mouse down");
        backend
            .send_mouse(mouse(x, y, MouseKind::Up(MouseButton::Left)))
            .expect("mouse up");
    }

    fn mouse(
        x: u16,
        y: u16,
        kind: tui_lipan::core::event::MouseKind,
    ) -> tui_lipan::core::event::MouseEvent {
        tui_lipan::core::event::MouseEvent {
            x,
            y,
            kind,
            mods: tui_lipan::KeyMods::NONE,
        }
    }
}
