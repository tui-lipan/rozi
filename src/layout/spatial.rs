//! Shared cell geometry and client-local projection for the spatial canvas.
use serde::{Deserialize, Serialize};
use tui_lipan::FloatRect;

use super::model::ResizeCorner;

const LIMIT: i32 = 1_000_000;
const SIDE: i32 = 4096;
const AREA: i32 = 1_048_576;
const GAP: i32 = 2;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct Place {
    pub x: i32,
    pub y: i32,
    pub cols: u16,
    pub rows: u16,
}

impl Place {
    pub fn from_rect(rect: FloatRect) -> Self {
        let cols = (rect.w.round() as i32).clamp(1, SIDE);
        let rows = (rect.h.round() as i32).clamp(1, SIDE.min(AREA / cols));
        Self {
            x: (rect.x.round() as i32).clamp(-LIMIT, LIMIT - cols),
            y: (rect.y.round() as i32).clamp(-LIMIT, LIMIT - rows),
            cols: cols as u16,
            rows: rows as u16,
        }
    }

    fn right(self) -> i32 {
        self.x.saturating_add(i32::from(self.cols))
    }
    fn bottom(self) -> i32 {
        self.y.saturating_add(i32::from(self.rows))
    }

    pub fn valid(self) -> bool {
        self.x >= -LIMIT
            && self.y >= -LIMIT
            && self.right() <= LIMIT
            && self.bottom() <= LIMIT
            && (1..=SIDE).contains(&i32::from(self.cols))
            && (1..=SIDE).contains(&i32::from(self.rows))
            && i32::from(self.cols) * i32::from(self.rows) <= AREA
    }

    pub fn overlaps(self, other: Self) -> bool {
        self.x < other.right()
            && other.x < self.right()
            && self.y < other.bottom()
            && other.y < self.bottom()
    }

    /// Keep the opposite corner fixed. Sweep each moving edge up to the first obstacle,
    /// even if a single pointer event crossed the entire obstacle.
    pub fn resized(mut self, corner: ResizeCorner, dx: i32, dy: i32, others: &[Self]) -> Self {
        use ResizeCorner::*;
        let left = matches!(corner, UpperLeft | LowerLeft);
        let top = matches!(corner, UpperLeft | UpperRight);
        let max_cols = SIDE.min(AREA / i32::from(self.rows));
        let fixed = if left { self.right() } else { self.x };
        let mut edge = if left { self.x + dx } else { self.right() + dx };
        for p in others
            .iter()
            .filter(|p| p.y < self.bottom() && self.y < p.bottom())
        {
            if left && p.right() <= self.x {
                edge = edge.max(p.right());
            }
            if !left && p.x >= self.right() {
                edge = edge.min(p.x);
            }
        }
        let cols = if left { fixed - edge } else { edge - fixed };
        self.cols = cols.clamp(1, max_cols) as u16;
        if left {
            self.x = fixed - i32::from(self.cols);
        }
        let max_rows = SIDE.min(AREA / i32::from(self.cols));
        let fixed = if top { self.bottom() } else { self.y };
        let mut edge = if top { self.y + dy } else { self.bottom() + dy };
        for p in others
            .iter()
            .filter(|p| p.x < self.right() && self.x < p.right())
        {
            if top && p.bottom() <= self.y {
                edge = edge.max(p.bottom());
            }
            if !top && p.y >= self.bottom() {
                edge = edge.min(p.y);
            }
        }
        let rows = if top { fixed - edge } else { edge - fixed };
        self.rows = rows.clamp(1, max_rows) as u16;
        if top {
            self.y = fixed - i32::from(self.rows);
        }
        self
    }

    pub fn snapped(self, others: &[Self]) -> Self {
        let mut best = self;
        let mut score = i32::MAX;
        for p in others {
            let w = i32::from(self.cols);
            let h = i32::from(self.rows);
            for x in [p.x, p.right() - w, p.right() + GAP, p.x - w - GAP, self.x] {
                for y in [p.y, p.bottom() - h, p.bottom() + GAP, p.y - h - GAP, self.y] {
                    let dx = (self.x - x).abs();
                    let dy = (self.y - y).abs();
                    if dx > GAP || dy > GAP || (dx == 0 && dy == 0) {
                        continue;
                    }
                    let candidate = Self { x, y, ..self };
                    let cost = dx + dy;
                    if cost < score
                        && candidate.valid()
                        && !others.iter().any(|q| candidate.overlaps(*q))
                    {
                        score = cost;
                        best = candidate;
                    }
                }
            }
        }
        best
    }
}

/// Keep existing spatial tiles first, then fill missing places beside the requested
/// neighbour. Shared and live layouts pass their own pane order through the same search.
/// A dormant layout drops conflicting memories but defers allocating until re-entry.
pub(crate) fn fill_places<'a>(
    tiles: impl Iterator<Item = (crate::pane::id::PaneId, &'a mut Option<Place>)>,
    anchor: Option<crate::pane::id::PaneId>,
    canvas: Option<(u16, u16)>,
    requested: Option<(u16, u16)>,
) {
    let mut occupied = Vec::new();
    let mut missing = Vec::new();
    let mut neighbour = None;
    for (id, slot) in tiles {
        if let Some(place) = *slot
            && place.valid()
            && !occupied.iter().any(|&p| place.overlaps(p))
        {
            if Some(id) == anchor {
                neighbour = Some(place);
            }
            occupied.push(place);
        } else {
            *slot = None;
            missing.push(slot);
        }
    }
    let Some((cols, rows)) = canvas else {
        return;
    };
    for slot in missing {
        let mut near = neighbour
            .or_else(|| occupied.last().copied())
            .unwrap_or_else(|| {
                Place::from_rect(FloatRect {
                    x: 0.,
                    y: 0.,
                    w: cols.into(),
                    h: rows.into(),
                })
            });
        if let Some((cols, rows)) = requested {
            near.cols = cols;
            near.rows = rows;
        }
        let place = free_place(near, &occupied);
        *slot = Some(place);
        occupied.push(place);
    }
}

/// A nearest free origin lies on an obstacle boundary or on an axis through the
/// requested origin. For each candidate x, merge blocked y intervals in order.
pub fn free_place(anchor: Place, occupied: &[Place]) -> Place {
    let w = i32::from(anchor.cols);
    let h = i32::from(anchor.rows);
    let mut sorted = occupied.to_vec();
    sorted.sort_unstable_by_key(|p| p.y);
    let mut xs = vec![anchor.x];
    for p in occupied {
        xs.extend([p.right() + GAP, p.x - w - GAP]);
    }
    xs.sort_unstable();
    xs.dedup();
    let mut best = None;
    for x in xs {
        let mut low = -LIMIT;
        let mut consider = |y: i32| {
            let place = Place { x, y, ..anchor };
            if !place.valid() {
                return;
            }
            let dx = i64::from(x - anchor.x);
            let dy = i64::from(y - anchor.y);
            // Account for terminal cell aspect, breaking ties right then down.
            let score = (dx * dx + 4 * dy * dy, dx < 0, dy < 0, dy.abs());
            if best.is_none_or(|(cost, _)| score < cost) {
                best = Some((score, place));
            }
        };
        for p in sorted
            .iter()
            .filter(|p| x < p.right() + GAP && p.x < x + w + GAP)
        {
            let high = p.y - h - GAP;
            if low <= high {
                consider(anchor.y.clamp(low, high));
            }
            low = low.max(p.bottom() + GAP);
        }
        if low <= LIMIT - h {
            consider(anchor.y.clamp(low, LIMIT - h));
        }
    }
    best.map_or(anchor, |(_, p)| p)
}

/// Compact row-major grid without changing any dimensions.
pub fn tidy(places: &mut [Place]) {
    let columns = (places.len() as f32).sqrt().ceil().max(1.0) as usize;
    let mut y = 0;
    for row in places.chunks_mut(columns) {
        let mut x = 0;
        let mut height = 0;
        for p in row {
            p.x = x;
            p.y = y;
            height = height.max(i32::from(p.rows));
            x = p.right() + GAP;
        }
        y += height + GAP;
    }
}

/// Insert gaps at each distinct split, preserving row and column alignments.
/// Merged borders share one cell. Truly stacked panes (Monocle) need a grid.
pub fn explode(places: &mut [Place]) {
    if places.len() < 2 {
        return;
    }
    let mut xs: Vec<_> = places.iter().map(|p| p.x).collect();
    let mut ys: Vec<_> = places.iter().map(|p| p.y).collect();
    for axis in [&mut xs, &mut ys] {
        axis.sort_unstable();
        axis.dedup();
    }
    let offset = |axis: &[i32], pos| {
        (axis.partition_point(|&v| v < pos) as i32 * 2 - (axis.len() as i32 - 1)) * 2
    };
    for p in places.iter_mut() {
        p.x += offset(&xs, p.x);
        p.y += offset(&ys, p.y);
    }
    if places
        .iter()
        .enumerate()
        .any(|(i, p)| !p.valid() || places[..i].iter().any(|q| p.overlaps(*q)))
    {
        tidy(places);
    }
}

/// How fast, in cells per second, the view follows a tile dragged past its edge.
///
/// The speed grows with the square of the part of the tile that is out, so a tile only nudged over
/// the edge can still be put down there. A pointer that reaches the edge has no room left to push
/// the tile out farther, so it counts as well. Whatever was out at `start`, when the tile was
/// picked up, does not count: a tile larger than the view would otherwise scroll at once.
pub fn edge_scroll(
    start: FloatRect,
    tile: FloatRect,
    pointer: (f32, f32),
    view: FloatRect,
) -> (f32, f32) {
    // Each axis as (start, end), and how near its edge the pointer counts.
    let axis = |start: (f32, f32), tile: (f32, f32), pointer: f32, view: (f32, f32), near: f32| {
        let span = view.1 - view.0;
        let speed = |out: f32, start_out: f32, room: f32| {
            let out = out - start_out.max(0.) - 1.;
            if out <= 0. {
                return 0.;
            }
            let half = ((tile.1 - tile.0).min(span) / 2.).max(1.);
            let push = 0.7 * (1. - room / near).clamp(0., 1.);
            (out / half).max(push).min(1.).powi(2) * span
        };
        speed(tile.1 - view.1, start.1 - view.1, view.1 - 1. - pointer)
            - speed(view.0 - tile.0, view.0 - start.0, pointer - view.0)
    };
    let x = |r: FloatRect| (r.x, r.x + r.w);
    let y = |r: FloatRect| (r.y, r.y + r.h);
    (
        axis(x(start), x(tile), pointer.0, x(view), 4.),
        axis(y(start), y(tile), pointer.1, y(view), 2.),
    )
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpatialView {
    pub origin: Option<(i32, i32)>,
    /// Screen cells a drag has panned beyond the whole canvas cells in `origin`. A host that
    /// reports the pointer in pixels moves it by fractions, which would be lost one by one.
    pub pan_rest: (f32, f32),
    pub scale: f32,
    pub overview: bool,
}

impl Default for SpatialView {
    fn default() -> Self {
        Self {
            origin: None,
            pan_rest: (0., 0.),
            scale: 1.,
            overview: false,
        }
    }
}

impl SpatialView {
    pub fn preview(self) -> bool {
        self.overview || self.scale < 1.
    }
    /// Move the content by screen cells, starting at the origin the view is drawn from.
    pub fn pan(&mut self, from: (i32, i32), dx: f32, dy: f32) {
        let axis = |origin: i32, rest: f32, delta: f32| {
            let total = rest + delta;
            let cells = (total / self.scale).round();
            (
                origin.saturating_sub(cells as i32),
                total - cells * self.scale,
            )
        };
        let (x, rest_x) = axis(from.0, self.pan_rest.0, dx);
        let (y, rest_y) = axis(from.1, self.pan_rest.1, dy);
        self.origin = Some((x, y));
        self.pan_rest = (rest_x, rest_y);
    }

    pub fn reveal(&mut self, p: Place, bounds: FloatRect) {
        self.pan_rest = (0., 0.);
        let (x, y) = self.origin.unwrap_or_default();
        let reveal_axis = |pos: i32, start: i32, end: i32, span: f32| {
            let size = (span / self.scale).floor() as i32;
            pos.clamp((end - size).min(start), start.max(end - size))
        };
        self.origin = Some((
            reveal_axis(x, p.x, p.right(), bounds.w),
            reveal_axis(y, p.y, p.bottom(), bounds.h),
        ));
    }

    pub fn project(self, panes: &[(u32, Place)], bounds: FloatRect) -> (f32, f32, f32) {
        if self.overview && !panes.is_empty() {
            let left = panes.iter().map(|(_, p)| p.x).min().unwrap();
            let top = panes.iter().map(|(_, p)| p.y).min().unwrap();
            let width = (panes.iter().map(|(_, p)| p.right()).max().unwrap() - left).max(1) as f32;
            let height = (panes.iter().map(|(_, p)| p.bottom()).max().unwrap() - top).max(1) as f32;
            let scale = ((bounds.w - 2.).max(1.) / width)
                .min((bounds.h - 2.).max(1.) / height)
                .min(1.);
            return (
                bounds.x + (bounds.w - width * scale) * 0.5 - left as f32 * scale,
                bounds.y + (bounds.h - height * scale) * 0.5 - top as f32 * scale,
                scale,
            );
        }
        let (x, y) = self.origin.unwrap_or_default();
        (
            bounds.x - x as f32 * self.scale,
            bounds.y - y as f32 * self.scale,
            self.scale,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn tile(x: i32, y: i32) -> Place {
        Place {
            x,
            y,
            cols: 40,
            rows: 18,
        }
    }

    #[test]
    fn spatial_free_space_stays_near_the_anchor_and_reuses_gaps() {
        let center = tile(0, 0);
        let mut occupied = vec![center, tile(42, 0), tile(-42, 0), tile(0, 20)];
        assert_eq!(free_place(center, &occupied), tile(0, -20));
        occupied.push(tile(0, -20));
        let next = free_place(center, &occupied);
        assert!(next.valid() && !occupied.iter().any(|&p| p.overlaps(next)));
        occupied.remove(1);
        assert_eq!(free_place(center, &occupied), tile(42, 0));
    }

    #[test]
    fn spatial_explodes_merged_edges_and_stacks_without_changing_grids() {
        let mut panes = [tile(0, 0), tile(39, 0), tile(39, 17)];
        explode(&mut panes);
        assert!(panes[0].x < 0 && panes[0].right() < panes[1].x);
        assert!(panes[1].bottom() < panes[2].y);
        assert_eq!(panes[1].x, panes[2].x);
        panes.fill(tile(0, 0));
        explode(&mut panes);
        assert_eq!(panes, [tile(0, 0), tile(42, 0), tile(0, 20)]);
    }

    #[test]
    fn spatial_drag_snaps_and_large_resize_stops_at_the_first_neighbour() {
        let center = tile(0, 0);
        assert_eq!(tile(43, 0).snapped(&[center]), tile(42, 0));
        let grown = center.resized(
            ResizeCorner::LowerRight,
            200,
            100,
            &[tile(45, 0), tile(0, 21)],
        );
        assert_eq!((grown.cols, grown.rows), (45, 21));
        let upper = center.resized(
            ResizeCorner::UpperLeft,
            -200,
            -100,
            &[tile(-45, 0), tile(0, -21)],
        );
        assert_eq!(
            upper,
            Place {
                x: -5,
                y: -3,
                cols: 45,
                rows: 21
            }
        );
    }
}
