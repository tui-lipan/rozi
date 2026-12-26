//! Spatial places belong to the shared layout. No client viewport or zoom enters these edits.

use super::*;
use crate::layout::model::LayoutKind;
use crate::layout::spatial::{Place, explode, tidy};

impl SharedWorkspace {
    pub fn layout_kind(&self) -> LayoutKind {
        if self.spatial {
            LayoutKind::Spatial
        } else {
            self.layout.into()
        }
    }

    /// Take the initial places from the controller's previous tiles, including its gaps.
    /// On re-entry preserve all remembered places and find room for newcomers only.
    pub(super) fn enter_spatial(
        &mut self,
        canvas: (u16, u16),
        geometry: SharedPaneGeometry,
        grid: impl Fn(PaneId) -> Option<(u16, u16)>,
    ) {
        let canvas = self.canvas.unwrap_or(canvas);
        if self
            .panes
            .iter()
            .all(|pane| pane.floating || pane.place.is_none())
        {
            let bounds = canvas_bounds(canvas);
            let top =
                crate::layout::geometry::workspace_tile_bounds(bounds, f32::from(geometry.top_gap))
                    .y;
            let tiles =
                crate::layout::workspace_target_rects_excluding_with_visible_and_float_bounds(
                    &SharedTileSource::new(self, canvas),
                    bounds,
                    bounds,
                    None,
                    None,
                    f32::from(geometry.top_gap),
                    geometry.tile_gap(),
                );
            let mut places: Vec<_> = self
                .panes
                .iter()
                .filter(|pane| !pane.floating)
                .map(|pane| {
                    let mut rect =
                        crate::layout::placement_for(&tiles, pane.pane_id).unwrap_or(bounds);
                    rect.y -= top;
                    // A detached session has no window to resize its programs as tiles split.
                    if let Some(size) = grid(pane.pane_id) {
                        let (cols, rows) = geometry.tile_size(size);
                        rect.w = f32::from(cols);
                        rect.h = f32::from(rows);
                    }
                    Place::from_rect(rect)
                })
                .collect();
            explode(&mut places);
            for (pane, place) in self
                .panes
                .iter_mut()
                .filter(|pane| !pane.floating)
                .zip(places)
            {
                pane.place = Some(place);
            }
        }
        self.spatial = true;
        self.layout = SharedLayoutKind::Grid;
        self.fill_places(None, canvas);
    }

    /// New tiles use the requested neighbour or the most recent tile. A pane returning from
    /// floating keeps its place if nobody has taken it in the meantime.
    pub(crate) fn fill_places(&mut self, anchor: Option<PaneId>, canvas: (u16, u16)) {
        self.insert_places(anchor, canvas, None);
    }

    pub(crate) fn insert_places(
        &mut self,
        anchor: Option<PaneId>,
        canvas: (u16, u16),
        requested_size: Option<(u16, u16)>,
    ) {
        crate::layout::spatial::fill_places(
            self.panes
                .iter_mut()
                .filter(|p| !p.floating)
                .map(|p| (p.pane_id, &mut p.place)),
            anchor,
            self.spatial.then_some(canvas),
            requested_size,
        );
    }

    pub(crate) fn spatial_place(&self, id: PaneId) -> Option<Place> {
        if !self.spatial {
            return None;
        }
        self.panes
            .iter()
            .find(|p| p.pane_id == id && !p.floating && !p.fullscreen)?
            .place
    }
}

impl SharedLayout {
    pub(crate) fn tidy(&mut self, index: usize) -> bool {
        let Some(workspace) = self
            .workspaces
            .iter_mut()
            .find(|w| w.index == index && w.spatial)
        else {
            return false;
        };
        let mut places: Vec<_> = workspace
            .panes
            .iter()
            .filter(|p| !p.floating)
            .filter_map(|p| p.place)
            .collect();
        tidy(&mut places);
        let mut changed = false;
        for (pane, place) in workspace
            .panes
            .iter_mut()
            .filter(|p| !p.floating)
            .zip(places)
        {
            changed |= pane.place != Some(place);
            pane.place = Some(place);
        }
        changed
    }

    /// A legacy writer sees Grid and cannot echo spatial metadata. Keep it on the server
    /// for the next capable controller, including across old-client splits and restarts.
    pub(crate) fn preserve_spatial(&mut self, current: &Self) {
        let remembered: std::collections::HashMap<_, _> = current
            .workspaces
            .iter()
            .flat_map(|w| &w.panes)
            .filter_map(|p| Some(((p.pane_id, p.generation), p.place?)))
            .collect();
        for ws in &mut self.workspaces {
            ws.spatial = ws.layout == SharedLayoutKind::Grid
                && workspace_at(current, ws.index).is_some_and(|w| w.spatial);
            for pane in &mut ws.panes {
                pane.place = remembered.get(&(pane.pane_id, pane.generation)).copied();
            }
            ws.fill_places(
                None,
                ws.canvas.unwrap_or((self.canvas_cols, self.canvas_rows)),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::layout_with_panes;
    use super::*;

    #[test]
    fn reentering_spatial_preserves_the_tiles_and_finds_room_for_newcomers() {
        let mut layout = layout_with_panes(&[(1, 1), (2, 1)]);
        layout.set_layout_kind(0, LayoutKind::Columns);
        layout.set_layout_kind(0, LayoutKind::Spatial);
        let a = layout.workspaces[0].panes[0].place.unwrap();
        let b = layout.workspaces[0].panes[1].place.unwrap();
        assert_eq!((a.cols + b.cols, a.rows, b.rows), (99, 27, 27));
        assert!(a.x < 0 && b.x > 50);
        layout.set_layout_kind(0, LayoutKind::Grid);
        layout.canvas_cols = 50;
        layout.workspaces[0]
            .panes
            .push(layout_with_panes(&[(3, 1)]).workspaces[0].panes.remove(0));
        layout.set_layout_kind(0, LayoutKind::Spatial);
        layout.validate().unwrap();
        let panes = &layout.workspaces[0].panes;
        assert_eq!(panes[0].place, Some(a));
        assert_eq!(panes[1].place, Some(b));
        let c = panes[2].place.unwrap();
        assert_eq!((c.cols, c.rows), (b.cols, b.rows));
        layout.swap_panes(1, 2).unwrap();
        assert_eq!(layout.workspaces[0].panes[0].place, Some(b));
        layout.remove_pane(2);
        assert_eq!(layout.workspaces[0].panes[1].place, Some(c));
        assert!(layout.tidy(0));
        layout.validate().unwrap();
        assert!(!layout.tidy(0));
    }
}
