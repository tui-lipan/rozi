//! Plain layout vocabulary: split axes, directions, layout kinds, gaps and the constants the
//! tiling math shares. It depends on no application state.

/// Gap, in cells, between left|right tiled panes.
pub const TILE_GAP: f32 = 1.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SplitAxis {
    Horizontal,
    Vertical,
}

impl SplitAxis {
    /// The axis workspace `index` starts splitting along: alternating, so neighbouring workspaces
    /// differ.
    pub fn start_for_workspace(index: usize) -> Self {
        if index.is_multiple_of(2) {
            Self::Horizontal
        } else {
            Self::Vertical
        }
    }

    pub fn flipped(self) -> Self {
        match self {
            Self::Horizontal => Self::Vertical,
            Self::Vertical => Self::Horizontal,
        }
    }

    pub fn at_depth(self, depth: usize) -> Self {
        if depth.is_multiple_of(2) {
            self
        } else {
            self.flipped()
        }
    }
}

/// Per-axis gap between tiled panes. Split apart because the two axes differ: left|right splits
/// carry a visible column gap, while top|bottom splits sit flush. Other border modes select zero,
/// positive divider, or negative merged-frame gaps through `State::tile_gap`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TileGap {
    pub horizontal: f32,
    pub vertical: f32,
}

impl TileGap {
    /// The default un-merged gaps: a column between left|right splits, none between stacked panes.
    pub const DEFAULT: TileGap = TileGap {
        horizontal: TILE_GAP,
        vertical: 0.0,
    };

    pub fn for_axis(self, axis: SplitAxis) -> f32 {
        match axis {
            SplitAxis::Horizontal => self.horizontal,
            SplitAxis::Vertical => self.vertical,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Direction {
    Left,
    Down,
    Up,
    Right,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LayoutKind {
    #[default]
    Dwindle,
    Master,
    Grid,
    Columns,
    Rows,
    Scrollable,
    Monocle,
    Spatial,
}

/// How many split ratios a fresh workspace carries.
pub const DEFAULT_SPLIT_RATIO_SLOTS: usize = 16;

impl LayoutKind {
    /// The layout a workspace starts with.
    pub const DEFAULT: LayoutKind = LayoutKind::Dwindle;

    /// The split ratios a fresh workspace starts with.
    pub fn default_split_ratios() -> Vec<f32> {
        vec![DEFAULT_RATIO; DEFAULT_SPLIT_RATIO_SLOTS]
    }

    /// Every layout in cycle order. `toggled` walks this list, so the order here
    /// is the order `Action::ToggleLayout` rotates through.
    pub fn all() -> &'static [LayoutKind] {
        &[
            Self::Dwindle,
            Self::Master,
            Self::Grid,
            Self::Columns,
            Self::Rows,
            Self::Scrollable,
            Self::Monocle,
            Self::Spatial,
        ]
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Dwindle => "dwindle",
            Self::Master => "master",
            Self::Grid => "grid",
            Self::Columns => "columns",
            Self::Rows => "rows",
            Self::Scrollable => "scrollable",
            Self::Monocle => "monocle",
            Self::Spatial => "spatial",
        }
    }

    /// The layout's name as Settings shows it.
    pub fn title(self) -> &'static str {
        match self {
            Self::Dwindle => "Dwindle",
            Self::Master => "Master",
            Self::Grid => "Grid",
            Self::Columns => "Columns",
            Self::Rows => "Rows",
            Self::Scrollable => "Scrollable",
            Self::Monocle => "Monocle",
            Self::Spatial => "Spatial",
        }
    }

    /// Parse a config `[layout] default` spelling back into a mode. Matching is
    /// case-insensitive against [`Self::label`]; unknown names yield `None` so the caller can
    /// warn and keep the built-in default.
    pub fn from_label(name: &str) -> Option<Self> {
        let name = name.trim().to_ascii_lowercase();
        Self::all()
            .iter()
            .copied()
            .find(|kind| kind.label() == name)
    }

    pub fn toggled(self) -> Self {
        let all = Self::all();
        let index = all.iter().position(|kind| *kind == self).unwrap_or(0);
        all[(index + 1) % all.len()]
    }
}

pub const WORKSPACE_COUNT: usize = 9;

/// Which visible edge a Scrollable strip anchor aligns to when scrolling into view.
/// Local viewport state only — never persisted in profiles or SharedLayout.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScrollableRevealEdge {
    /// Align the anchor pane's left edge with the visible left edge.
    #[default]
    Left,
    /// Align the anchor pane's right edge with the visible right edge.
    Right,
    /// Hold the anchor pane's left edge this many cells right of the visible left edge (negative
    /// when it sits scrolled past it). Reordering panes records the strip's scroll this way so a
    /// pane can land in a visible slot without the columns around it sliding.
    LeftOffset(i32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResizeCorner {
    UpperLeft,
    UpperRight,
    LowerLeft,
    LowerRight,
}

pub const OFFSCREEN_MIN_VISIBLE: f32 = 6.0;
pub const DEFAULT_RATIO: f32 = 0.58;
/// Share for a split whose two sides have no size of their own to keep: a freshly spawned
/// pane, or one dropped in from floating. A pane that already had a width brings it along
/// instead - see `tiling::redock_split_ratio`.
pub const EVEN_SPLIT_RATIO: f32 = 0.5;
/// Default Scrollable column width as a fraction of the tile viewport.
pub const DEFAULT_SCROLLABLE_WIDTH: f32 = 0.45;
pub const MIN_SPLIT_RATIO: f32 = 0.20;
pub const MAX_SPLIT_RATIO: f32 = 0.80;
/// Default weight for tile width against height when choosing a dwindle split direction.
pub const DEFAULT_SPLIT_WIDTH_MULTIPLIER: f32 = 2.3;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_kind_cycles_through_every_layout() {
        assert_eq!(LayoutKind::Dwindle.toggled(), LayoutKind::Master);
        assert_eq!(LayoutKind::Master.toggled(), LayoutKind::Grid);
        assert_eq!(LayoutKind::Grid.toggled(), LayoutKind::Columns);
        assert_eq!(LayoutKind::Columns.toggled(), LayoutKind::Rows);
        assert_eq!(LayoutKind::Rows.toggled(), LayoutKind::Scrollable);
        assert_eq!(LayoutKind::Scrollable.toggled(), LayoutKind::Monocle);
        assert_eq!(LayoutKind::Monocle.toggled(), LayoutKind::Spatial);
        assert_eq!(LayoutKind::Spatial.toggled(), LayoutKind::Dwindle);
        assert_eq!(LayoutKind::all().len(), 8);
    }

    #[test]
    fn from_label_round_trips_every_layout_case_insensitively() {
        let labels: Vec<&str> = LayoutKind::all().iter().map(|k| k.label()).collect();
        assert_eq!(
            labels,
            [
                "dwindle",
                "master",
                "grid",
                "columns",
                "rows",
                "scrollable",
                "monocle",
                "spatial"
            ]
        );
        for kind in LayoutKind::all() {
            assert_eq!(LayoutKind::from_label(kind.label()), Some(*kind));
        }
        assert_eq!(
            LayoutKind::from_label("  Master "),
            Some(LayoutKind::Master)
        );
        assert_eq!(LayoutKind::from_label("GRID"), Some(LayoutKind::Grid));
        assert_eq!(LayoutKind::from_label("spiral"), None);
        assert_eq!(LayoutKind::from_label(""), None);
    }
}
