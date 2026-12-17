//! The corner tray of minimized floating panes: one pill per pane, in the bottom-right corner of the
//! workspace. Pinned panes, which follow every workspace switch, get their own row above the
//! workspace's own. Clicking a pill restores its pane.

use tui_lipan::prelude::*;

use crate::AppRoot;
use crate::msg::Msg;
use crate::pane::id::PaneId;
use crate::state::Pane;

/// Columns kept clear between the tray and the right edge, matching the toast stack's margin.
const RIGHT_MARGIN: u16 = 2;
/// How far a resting pill's accent fill is blended toward the backdrop.
const PILL_TINT: f32 = 0.35;
/// The longest title a pill shows before it is cut short.
const TITLE_MAX: usize = 24;

/// Where the tray and each of its pills sit, worked out before any element is built, so a pane
/// moving into the tray or out of it can aim at its own slot.
struct TrayLayout<'a> {
    rect: Rect,
    /// Top to bottom; only the rows that fit.
    rows: Vec<RowLayout<'a>>,
}

struct RowLayout<'a> {
    width: u16,
    /// Oldest first; they collapse into the `+N` count at the row's start.
    hidden: Vec<&'a Pane>,
    shown: Vec<(&'a Pane, u16)>,
}

fn layout<'a>(ctx: &'a Context<AppRoot>, area: Rect) -> Option<TrayLayout<'a>> {
    let workspace = ctx.state.active_workspace_ref();
    let mut slotted: Vec<&Pane> = workspace
        .panes
        .iter()
        .filter(|pane| {
            !pane.closing
                && (pane.minimized || super::animation::minimize_progress(ctx, pane) > 0.0)
        })
        .collect();
    slotted.sort_by_key(|pane| (pane.minimized_seq, pane.id));
    let (pinned, own): (Vec<&Pane>, Vec<&Pane>) = slotted.into_iter().partition(|pane| pane.pinned);
    let available = area.w.saturating_sub(RIGHT_MARGIN);
    let rows: Vec<RowLayout> = [pinned, own]
        .into_iter()
        .filter(|row| !row.is_empty())
        .map(|row| row_layout(ctx, row, available))
        .collect();
    let height = (rows.len() as u16).min(area.h);
    let width = rows.iter().map(|row| row.width).max().unwrap_or(0);
    if width == 0 || height == 0 {
        return None;
    }
    // The workspace's own row stays when only one fits.
    let skip = rows.len() - usize::from(height);
    Some(TrayLayout {
        rect: Rect {
            x: area.x + (available - width) as i16,
            y: area.y + area.h.saturating_sub(height) as i16,
            w: width,
            h: height,
        },
        rows: rows.into_iter().skip(skip).collect(),
    })
}

/// One row's pills and width. When they do not all fit in `available` columns, the oldest give way
/// to a `+N` count.
fn row_layout<'a>(ctx: &Context<AppRoot>, panes: Vec<&'a Pane>, available: u16) -> RowLayout<'a> {
    let widths: Vec<u16> = panes
        .iter()
        .map(|pane| label_width(&pill_label(ctx, pane)))
        .collect();
    let row_width = |shown: usize| -> u16 {
        let pills_width: u16 =
            widths[widths.len() - shown..].iter().sum::<u16>() + shown.saturating_sub(1) as u16;
        match hidden_label(widths.len() - shown) {
            Some(label) => pills_width + label_width(&label) + u16::from(shown > 0),
            None => pills_width,
        }
    };
    let mut shown = panes.len();
    while shown > 0 && row_width(shown) > available {
        shown -= 1;
    }
    let width = row_width(shown).min(available);
    let hidden = panes.len() - shown;
    let mut panes = panes;
    let shown_panes = panes.split_off(hidden);
    RowLayout {
        width,
        hidden: panes,
        shown: shown_panes
            .into_iter()
            .zip(widths[hidden..].iter().copied())
            .collect(),
    }
}

/// Where pane `id`'s pill sits in the tray of the active workspace, in root space: its own pill, or
/// the `+N` count it is folded into. `None` when it has no slot, as when its row does not fit.
pub(super) fn slot_rect(ctx: &Context<AppRoot>, area: Rect, id: PaneId) -> Option<Rect> {
    let layout = layout(ctx, area)?;
    for (index, row) in layout.rows.iter().enumerate() {
        let y = layout.rect.y + index as i16;
        let mut x = layout.rect.x + (layout.rect.w - row.width) as i16;
        if let Some(label) = hidden_label(row.hidden.len()) {
            let w = label_width(&label);
            if row.hidden.iter().any(|pane| pane.id == id) {
                return Some(Rect { x, y, w, h: 1 });
            }
            x += (w + u16::from(!row.shown.is_empty())) as i16;
        }
        for (pane, w) in &row.shown {
            if pane.id == id {
                return Some(Rect { x, y, w: *w, h: 1 });
            }
            x += (*w + 1) as i16;
        }
    }
    None
}

/// The tray for the active workspace, placed against the bottom-right corner of `area` (root
/// space), or `None` when nothing is minimized there. It is only as wide as its widest row, so
/// clicks beside the pills reach the panes underneath. A pane still moving into its slot, or back
/// out of it, leaves the slot empty: the pane itself is drawn there.
pub(super) fn tray(ctx: &Context<AppRoot>, area: Rect) -> Option<(Rect, Element)> {
    let layout = layout(ctx, area)?;
    let width = layout.rect.w;
    let mut column = VStack::new()
        .width(Length::Px(width))
        .height(Length::Px(layout.rect.h));
    for row in &layout.rows {
        column = column.child(
            HStack::new()
                .width(Length::Px(width))
                .height(Length::Px(1))
                .child(Spacer::new().width(Length::Px(width - row.width)))
                .child(tray_row(ctx, row)),
        );
    }
    Some((layout.rect, column.into()))
}

fn tray_row(ctx: &Context<AppRoot>, layout: &RowLayout<'_>) -> Element {
    let mut row = HStack::new()
        .width(Length::Px(layout.width))
        .height(Length::Px(1));
    if let Some(label) = hidden_label(layout.hidden.len()) {
        row = row.child(overflow_count(ctx, &label));
        if !layout.shown.is_empty() {
            row = row.child(gap());
        }
    }
    for (index, (pane, width)) in layout.shown.iter().enumerate() {
        if index > 0 {
            row = row.child(gap());
        }
        let arrived = pane.minimized && super::animation::minimize_progress(ctx, pane) >= 1.0;
        row = row.child(if arrived {
            pill(ctx, pane).1
        } else {
            Spacer::new()
                .width(Length::Px(*width))
                .height(Length::Px(1))
                .into()
        });
    }
    row.into()
}

fn hidden_label(hidden: usize) -> Option<String> {
    (hidden > 0).then(|| format!(" +{hidden} "))
}

fn label_width(label: &str) -> u16 {
    unicode_width::UnicodeWidthStr::width(label) as u16
}

fn gap() -> Element {
    Spacer::new()
        .width(Length::Px(1))
        .height(Length::Px(1))
        .into()
}

/// The pill's text: the pane's icon when Nerd Font icons are on, then its title, padded.
pub(crate) fn pill_label(ctx: &Context<AppRoot>, pane: &Pane) -> String {
    let icon = ctx.state.config.pane_title_icon(false, true, pane.pinned);
    let title = truncate(&super::sidebar::pane_identity(pane), TITLE_MAX);
    if icon.is_empty() {
        format!(" {title} ")
    } else {
        format!(" {icon} {title} ")
    }
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        let mut cut: String = text.chars().take(max.saturating_sub(1)).collect();
        cut.push('…');
        cut
    }
}

/// One pane's pill, and its width. A pane that wants the user - an agent waiting, a failure, or
/// news not yet seen - wears its alert colour, the same one its frame would.
fn pill(ctx: &Context<AppRoot>, pane: &Pane) -> (u16, Element) {
    let theme = &ctx.state.theme;
    let label = pill_label(ctx, pane);
    let width = label_width(&label);
    let alert = super::pane::pane_alert(
        pane,
        false,
        &ctx.state.active_pane_config(),
        &ctx.state.agent_attention,
    );
    // A resting pill is a soft tint of the accent, the colour of rozi's own chrome, toned down
    // so a row of them stays quieter than the active pane's border and the workbar's accent badges,
    // and an alert's full colour still stands out. Its label is the darker of the theme's
    // background and text colours: black on the tint in a dark theme, dark on the pastel it becomes
    // in a light one. The contrast policy is off so it stays dark: on this mid-tone fill a
    // black-or-white choice would flip it to white.
    let (fill, text, contrast) = match alert {
        Some((_, color)) => {
            let fill = crate::ops::theme::badge_role_color(theme, color);
            (
                fill,
                crate::ops::theme::chrome_label_fg(theme, fill),
                ContrastPolicy::BlackOrWhite,
            )
        }
        None => {
            let foreground = theme
                .primary
                .fg
                .map_or(theme.surface.backdrop, |paint| paint.color());
            // A theme whose text is coloured, or whose backdrop is the terminal's own, may have
            // no dark colour to offer: then plain black.
            let dark = [theme.surface.backdrop, foreground]
                .into_iter()
                .filter(|color| color.to_rgb().is_some() && color.is_dark())
                .min_by(|a, b| a.luminance().total_cmp(&b.luminance()))
                .unwrap_or(Color::Rgb(0, 0, 0));
            (
                theme
                    .border_active
                    .blend_toward(theme.surface.backdrop, PILL_TINT),
                dark,
                ContrastPolicy::Off,
            )
        }
    };
    let cap_style = ctx
        .state
        .config
        .effective_cap_style(ctx.state.config.pane.workbar_badge_style);
    let caps = cap_style.chars().is_some();
    let id = pane.id;
    let badge = Badge::new(label)
        .child(Spacer::new().width(Length::Px(width)).height(Length::Px(1)))
        .position(BadgePosition::TopStart)
        .style(Style::new().bg(fill))
        .text_style(Style::new().fg(text).bold().contrast_policy(contrast))
        .width(Length::Auto)
        .height(Length::Px(1))
        .cap(cap_style)
        .cap_behind(theme.surface.backdrop);
    let body = Frame::new()
        .border(false)
        .padding(0)
        .width(Length::Px(width))
        .height(Length::Px(1))
        .child(badge);
    // The caps stand in for the label's padding cells, so they sit inside `width`.
    let region =
        MouseRegion::new().on_click(ctx.link().callback(move |_| Msg::RestoreMinimizedPane(id)));
    let element = super::workbar::lift_badge_on_hover(region, width, caps, caps, caps)
        .child(body)
        .pointer_shape(tui_lipan::PointerShape::Pointer)
        .semantic_name(format!("Restore {}", super::sidebar::pane_identity(pane)))
        .key(format!("rozi-minimized-pill-{id}"));
    (width, element)
}

/// The count of pills that did not fit, in muted text. Restoring a pane frees room for them.
fn overflow_count(ctx: &Context<AppRoot>, label: &str) -> Element {
    Text::new(label.to_string())
        .style(super::fg_only(&ctx.state.theme.muted).bg(ctx.state.theme.surface.panel))
        .width(Length::Px(label_width(label)))
        .height(Length::Px(1))
        .into()
}
