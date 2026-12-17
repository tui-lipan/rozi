//! The corner tray of minimized floating panes: one pill per pane, in the bottom-right corner of the
//! workspace. Pinned panes, which follow every workspace switch, get their own row above the
//! workspace's own. Clicking a pill restores its pane.

use tui_lipan::prelude::*;

use crate::AppRoot;
use crate::msg::Msg;
use crate::state::Pane;

/// Columns kept clear between the tray and the right edge, matching the toast stack's margin.
const RIGHT_MARGIN: u16 = 2;
/// The longest title a pill shows before it is cut short.
const TITLE_MAX: usize = 24;

/// The tray for the active workspace, placed against the bottom-right corner of `area` (root
/// space), or `None` when nothing is minimized there. It is only as wide as its widest row, so
/// clicks beside the pills reach the panes underneath.
pub(super) fn tray(ctx: &Context<AppRoot>, area: Rect) -> Option<(Rect, Element)> {
    let workspace = ctx.state.active_workspace_ref();
    let (pinned, own) = crate::ops::minimize::tray_rows(workspace);
    let available = area.w.saturating_sub(RIGHT_MARGIN);
    let rows: Vec<(u16, Element)> = [pinned, own]
        .into_iter()
        .filter(|row| !row.is_empty())
        .map(|row| tray_row(ctx, &row, available))
        .collect();
    let height = (rows.len() as u16).min(area.h);
    let width = rows.iter().map(|(width, _)| *width).max().unwrap_or(0);
    if width == 0 || height == 0 {
        return None;
    }
    let mut column = VStack::new()
        .width(Length::Px(width))
        .height(Length::Px(height));
    // The workspace's own row stays when only one fits.
    for (row_width, row) in rows.into_iter().rev().take(usize::from(height)).rev() {
        column = column.child(
            HStack::new()
                .width(Length::Px(width))
                .height(Length::Px(1))
                .child(Spacer::new().width(Length::Px(width - row_width)))
                .child(row),
        );
    }
    Some((
        Rect {
            x: area.x + (available - width) as i16,
            y: area.y + area.h.saturating_sub(height) as i16,
            w: width,
            h: height,
        },
        column.into(),
    ))
}

/// One row of pills and its width. When they do not all fit in `available` columns, the oldest give
/// way to a `+N` count.
fn tray_row(ctx: &Context<AppRoot>, panes: &[&Pane], available: u16) -> (u16, Element) {
    let pills: Vec<(u16, Element)> = panes.iter().map(|pane| pill(ctx, pane)).collect();
    let row_width = |shown: usize| -> u16 {
        let pills_width: u16 = pills[pills.len() - shown..]
            .iter()
            .map(|(width, _)| *width)
            .sum::<u16>()
            + shown.saturating_sub(1) as u16;
        match hidden_label(pills.len() - shown) {
            Some(label) => pills_width + label_width(&label) + u16::from(shown > 0),
            None => pills_width,
        }
    };
    let mut shown = pills.len();
    while shown > 0 && row_width(shown) > available {
        shown -= 1;
    }
    let width = row_width(shown).min(available);
    let hidden = pills.len() - shown;
    let mut row = HStack::new().width(Length::Px(width)).height(Length::Px(1));
    if let Some(label) = hidden_label(hidden) {
        row = row.child(overflow_count(ctx, &label));
        if shown > 0 {
            row = row.child(gap());
        }
    }
    for (index, (_, pill)) in pills.into_iter().enumerate().skip(hidden) {
        if index > hidden {
            row = row.child(gap());
        }
        row = row.child(pill);
    }
    (width, row.into())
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
    let (fill, text) = match alert {
        Some((_, color)) => (
            crate::ops::theme::badge_role_color(theme, color),
            theme.surface.backdrop,
        ),
        None => (
            theme.surface.menu,
            theme
                .primary
                .fg
                .map_or(theme.surface.backdrop, |paint| paint.color()),
        ),
    };
    let id = pane.id;
    let badge = Badge::new(label)
        .child(Spacer::new().width(Length::Px(width)).height(Length::Px(1)))
        .position(BadgePosition::TopStart)
        .style(Style::new().bg(fill))
        .text_style(
            Style::new()
                .fg(text)
                .bold()
                .contrast_policy(ContrastPolicy::BlackOrWhite),
        )
        .width(Length::Auto)
        .height(Length::Px(1))
        .cap(
            ctx.state
                .config
                .effective_cap_style(ctx.state.config.pane.workbar_badge_style),
        )
        .cap_behind(theme.surface.backdrop);
    let body = Frame::new()
        .border(false)
        .padding(0)
        .width(Length::Px(width))
        .height(Length::Px(1))
        .child(badge);
    let element = MouseRegion::new()
        .on_click(ctx.link().callback(move |_| Msg::RestoreMinimizedPane(id)))
        .hover_effect(VisualEffect::transform_bg(super::hover_lift()))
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
