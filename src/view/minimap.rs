//! A client-local map of the Spatial tiles and the visible part of their canvas.
use crate::{
    AppRoot, Msg,
    layout::{TileSource, geometry::workspace_tile_bounds},
    state::Workspace,
};
use tui_lipan::{FloatRect, prelude::*};

const MAX_COLS: usize = 24;
const MAX_ROWS: usize = 10;

/// Always include the viewport, even if the user has panned past the last tile.
pub(super) fn draw(
    ctx: &Context<AppRoot>,
    ws: &Workspace,
    canvas: FloatRect,
    top: u16,
) -> Option<(Rect, Element)> {
    if !ws.minimap
        || ws.spatial.overview
        || canvas.w < 44.
        || canvas.h < 15.
        || !ws.spatial_canvas_visible()
    {
        return None;
    }
    let bounds = workspace_tile_bounds(canvas, ctx.state.layout_top_gap());
    let view = ws.spatial_view(bounds);
    let (x, y) = view.origin?;
    let (x, y) = (x as f32, y as f32);
    let (w, h) = (bounds.w / view.scale, bounds.h / view.scale);
    let (mut left, mut right, mut upper, mut lower) = (x, x + w, y, y + h);
    let tiles: Vec<_> = ws
        .panes
        .iter()
        .filter(|p| !p.closing && !p.floating)
        .filter_map(|pane| Some((pane, pane.place?)))
        .collect();
    if tiles.is_empty() {
        return None;
    }
    for (_, p) in &tiles {
        left = left.min(p.x as f32);
        right = right.max(p.x as f32 + f32::from(p.cols));
        upper = upper.min(p.y as f32);
        lower = lower.max(p.y as f32 + f32::from(p.rows));
    }
    // Both grids use the same terminal cells. Fit them with one scale, centering
    // the rounding error so even a one-cell axis clicks through to its midpoint.
    let step = ((right - left) / MAX_COLS as f32).max((lower - upper) / MAX_ROWS as f32);
    let fit = |min: f32, max: f32, limit: usize| {
        let count = (((max - min) / step).round() as usize).clamp(1, limit);
        (count, (min + max - count as f32 * step) / 2.)
    };
    let (width, left) = fit(left, right, MAX_COLS);
    let (height, upper) = fit(upper, lower, MAX_ROWS);
    let project = |start: f32, span: f32, base: f32, count: usize| {
        let a = (((start - base) / step).round() as usize).min(count - 1);
        let b = (((start + span - base) / step).round() as usize).clamp(a + 1, count);
        a..b
    };
    let vx = project(x, w, left, width);
    let vy = project(y, h, upper, height);
    let theme = &ctx.state.theme;
    let accent = crate::ops::theme::pane_focus_color(theme);
    let mut cells = vec![None; width * height];
    let config = ctx.state.active_pane_config();
    for (pane, p) in tiles {
        let focused = ws.focused_pane == Some(pane.id);
        let color = super::pane::pane_alert(pane, focused, &config, &ctx.state.agent_attention)
            .map(|(_, c)| crate::ops::theme::pane_frame_alert_foreground(theme, c))
            .unwrap_or_else(|| crate::ops::theme::pane_frame_foreground(theme, focused, true));
        let cols = project(p.x as f32, p.cols.into(), left, width);
        let rows = project(p.y as f32, p.rows.into(), upper, height);
        for j in rows {
            let offset = j * width;
            cells[offset + cols.start..offset + cols.end].fill(Some((pane.id, color, focused)));
        }
    }
    let mut body = VStack::new();
    for (j, row) in cells.chunks_exact(width).enumerate() {
        let spans = row.iter().enumerate().map(|(i, cell)| {
            let inside = vx.contains(&i) && vy.contains(&j);
            let edge =
                inside && (i == vx.start || i + 1 == vx.end || j == vy.start || j + 1 == vy.end);
            let (glyph, fg) = match cell {
                Some((_, color, true)) => ("█", *color),
                Some((_, color, false)) => ("▒", *color),
                None => (" ", accent),
            };
            let bg = if inside {
                theme.surface.element
            } else {
                theme.surface.backdrop
            };
            if edge {
                let horizontal = j == vy.start || j + 1 == vy.end;
                let vertical = i == vx.start || i + 1 == vx.end;
                let line = match (horizontal, vertical) {
                    (true, true) => "◆",
                    (true, false) => "─",
                    _ => "│",
                };
                // Keep the tile visible under the outline, even on a one-row map.
                let (ink, fill) = match cell {
                    Some((_, color, true)) => (theme.surface.backdrop, *color),
                    Some((_, color, false)) => (accent, color.blend_toward(bg, 0.5)),
                    None => (accent, bg),
                };
                Span::new(line).style(Style::new().fg(ink).bg(fill))
            } else {
                Span::new(glyph).style(Style::new().fg(fg).bg(bg))
            }
        });
        body = body.child(Text::from_spans(spans.collect::<Vec<_>>()).height(Length::Px(1)));
    }
    let id = ws.id;
    let region = MouseRegion::new()
        .capture_click(true)
        .on_click(ctx.link().callback(move |e: MouseRegionEvent| {
            let i = usize::from(e.local_x).min(width - 1);
            let j = usize::from(e.local_y).min(height - 1);
            let center = (
                (left + (i as f32 + 0.5) * step - w / 2.).round() as i32,
                (upper + (j as f32 + 0.5) * step - h / 2.).round() as i32,
            );
            let target = cells[j * width + i].map(|(id, _, _)| id);
            Msg::SpatialMapClick(id, target, center)
        }))
        .child(body);
    let rect = Rect {
        x: (canvas.w as u16 - width as u16 - 3) as i16,
        y: (top + canvas.h as u16 - height as u16 - 3) as i16,
        w: width as u16 + 2,
        h: height as u16 + 2,
    };
    Some((
        rect,
        Frame::new()
            .border(true)
            .border_merge_mode(BorderMergeMode::Replace)
            .style(Style::new().bg(theme.surface.panel).fg(accent))
            .title(if width >= 3 { "Map" } else { "" })
            .child(region)
            .into(),
    ))
}
