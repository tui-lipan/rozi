//! Server-authoritative shared layout: the structured document that describes a named session's
//! window-manager state (workspace membership + order, tiling trees + ratios, layout kind, start
//! axis, floating/fullscreen geometry, workspace names, sync flag, and pane identity). It is the
//! only layout representation on the wire - profile TOML remains the on-disk format for
//! profiles/autosave, but nothing in the session protocol uses TOML.
//!
//! A controller client commits a [`SharedLayout`] on every layout change; the server bumps a
//! revision and broadcasts it, and every follower reconciles its local `State` toward the document
//! via [`apply_shared_layout`] without touching live terminal screens.

use serde::{Deserialize, Serialize};
use tui_lipan::prelude::*;

use crate::layout::tiling::DwindleTree;
use crate::layout::tree_ser::{
    SerializedLayoutKind, SerializedSplitAxis, SerializedTree, from_dwindle, to_dwindle,
};
use crate::pane::id::PaneId;

/// Stable identity for an attached client, assigned by the server on attach.
pub type ClientId = u64;

/// Identifies one desktop window that owns workspaces of a session. The client that opens the
/// window picks it, so a workspace can be handed to the window before the window has attached.
pub type WindowToken = u64;

/// Oldest [`SharedLayout`] document generation this build accepts in [`SharedLayout::validate`].
///
/// Follows the session wire support window: documents in
/// `MIN_SHARED_LAYOUT_VERSION..=SHARED_LAYOUT_VERSION` are accepted, while older or newer
/// document generations are refused with [`SharedLayoutValidationError::UnsupportedVersion`].
pub const MIN_SHARED_LAYOUT_VERSION: u32 = 4;

/// Current document generation for [`SharedLayout`].
///
/// Bumped only for a breaking shape change (removing or renaming a field, changing a type, or
/// adding a new required field). Additive optional fields use `#[serde(default)]` and do not bump
/// this constant; layout features that a session server must preserve across re-encoding or
/// enforce during validation are gated on server capabilities in
/// [`SharedLayout::strip_unsupported`].
///
/// Generation 4 includes the controller's pane chrome geometry.
pub const SHARED_LAYOUT_VERSION: u32 = 4;

/// The complete shared window-manager document for a session. Fractions in [`FracRect`] are
/// relative to the controller's canonical pane canvas (`canvas_cols` × `canvas_rows`, excluding
/// the workbar) so followers place floats inside the same centered canvas.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct SharedLayout {
    pub version: u32,
    pub canvas_cols: u16,
    pub canvas_rows: u16,
    pub pane_geometry: SharedPaneGeometry,
    pub workspaces: Vec<SharedWorkspace>,
}

/// Geometry-affecting presentation shared with followers so their terminal grids match.
/// Colors, border glyphs, and animation recipes remain client-local.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct SharedPaneGeometry {
    pub show_titles: bool,
    pub titlebar: crate::pane::chrome::PaneTitlebarMode,
    pub border_mode: crate::pane::chrome::PaneBorderMode,
    pub keep_special_borders: bool,
    pub padding: (u16, u16, u16, u16),
    pub top_gap: i8,
    /// Rows the controller's workbar takes from its content area. A fullscreen pane covers them
    /// too, so a follower needs them to size it. Absent from older controllers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workbar_rows: Option<u16>,
}

impl Default for SharedPaneGeometry {
    /// The structural defaults of a stock config. `project.rs` tests that they still agree.
    fn default() -> Self {
        Self {
            show_titles: true,
            titlebar: crate::pane::chrome::PaneTitlebarMode::Bar,
            border_mode: crate::pane::chrome::PaneBorderMode::Separate,
            keep_special_borders: true,
            padding: (0, 0, 0, 0),
            top_gap: 1,
            workbar_rows: Some(1),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct SharedWorkspace {
    pub index: usize,
    pub name: Option<String>,
    pub synchronized: bool,
    pub layout: SharedLayoutKind,
    /// Places are active. The wire layout stays Grid for clients without spatial-layout.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub spatial: bool,
    pub start_axis: SharedSplitAxis,
    pub split_ratios: Vec<f32>,
    pub tree: Option<SharedTree>,
    pub panes: Vec<SharedPane>,
    /// The desktop window that owns this workspace, which alone arranges it and shows it. `None`
    /// is the session's main view, arranged by the layout controller.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<WindowToken>,
    /// The window this workspace was in when that window went away without being closed, such as
    /// in a crash or a logout. A desktop client reopens a window for each, holding them again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reopen: Option<WindowToken>,
    /// The pane canvas `(cols, rows)` this workspace's fractions are relative to, when it differs
    /// from the document's: a window sizes its own workspaces.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canvas: Option<(u16, u16)>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct SharedPane {
    pub pane_id: PaneId,
    pub generation: u64,
    pub title: Option<String>,
    pub profile_name: Option<String>,
    pub cwd: Option<String>,
    pub launch: Option<crate::pane::launch::PaneLaunch>,
    /// See [`crate::state::PaneIdentity::replay`]. Shared so a follower that takes control
    /// respawns an exited profile pane through the interactive shell, not the command runner.
    /// Defaulted so layout documents committed before this field existed still parse.
    #[serde(default)]
    pub replay: bool,
    pub keep_open: bool,
    pub floating: bool,
    /// Carried to whichever workspace the controller switches to. Only a floating pane is pinned.
    #[serde(default)]
    pub pinned: bool,
    /// Shown only as a pill in the corner tray until restored. Only a floating pane that is not
    /// fullscreen is minimized. Kept only by a server offering
    /// [`crate::session::protocol::Capability::MinimizedPanes`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub minimized: bool,
    pub fullscreen: bool,
    /// Fractions of the canonical canvas; `Some` only for floating panes.
    pub rect: Option<FracRect>,
    /// Outer cell rectangle on the spatial canvas, remembered while another layout is active.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub place: Option<crate::layout::spatial::Place>,
    /// Scrollable column width as a fraction of the tile viewport.
    #[serde(default = "default_shared_scrollable_width")]
    pub scrollable_width: f32,
}

fn default_shared_scrollable_width() -> f32 {
    crate::layout::model::DEFAULT_SCROLLABLE_WIDTH
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct FracRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// Another client's tiled drag, mirrored here so every attached client lifts the same pane out of
/// the same tiling.
///
/// This is presence state, not layout: it rides its own wire messages instead of
/// [`SharedLayout`](crate::layout::shared::SharedLayout), because a half-lifted pane must never be
/// persisted, resurrected, or inherited by whoever takes the control lease next. It is cleared
/// whenever the controller changes, so a disconnect mid-gesture heals into the authoritative
/// layout rather than leaving a pane floating forever.
///
/// Only *tiled* drags need it. A floating pane's rectangle is already part of the shared document,
/// so dragging one replicates through the ordinary layout commit.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct RemoteDrag {
    pub pane_id: PaneId,
    /// The lifted rectangle, as fractions of the controller's canonical canvas - the same frame
    /// [`SharedPane::rect`](crate::layout::shared::SharedPane::rect) uses, so a follower with a
    /// different viewport letterboxes it exactly like a floating pane.
    pub rect: FracRect,
}

/// The tiling tree with direct pane ids (no positional indirection like profile TOML).
pub type SharedTree = SerializedTree<PaneId>;
pub type SharedLayoutKind = SerializedLayoutKind;
pub type SharedSplitAxis = SerializedSplitAxis;

#[cfg(test)]
pub(super) mod test_support;

mod edit;
mod linked;
mod ownership;
mod placement;
mod project;
mod reconcile;
mod spatial;
mod validate;

pub(crate) use edit::*;
pub use ownership::*;
pub(crate) use placement::*;
pub use project::*;
pub(crate) use reconcile::*;
pub use validate::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hand_built_generation_4_document_parses_and_validates() {
        // Hand-built version 4 document exercising baseline fields, including a pre-pinned /
        // pre-scrollable-width pane shape and a floating pinned pane.
        let raw = serde_json::json!({
            "version": 4,
            "canvas_cols": 120,
            "canvas_rows": 36,
            "pane_geometry": {
                "show_titles": true,
                "titlebar": "bar",
                "border_mode": "separate",
                "keep_special_borders": true,
                "padding": [0, 0, 0, 0],
                "top_gap": 1
            },
            "workspaces": [
                {
                    "index": 0,
                    "name": "dev",
                    "synchronized": false,
                    "layout": "dwindle",
                    "start_axis": "horizontal",
                    "split_ratios": [0.5],
                    "tree": {
                        "kind": "split",
                        "axis": "horizontal",
                        "ratio": 0.5,
                        "first": { "kind": "leaf", "pane": 1 },
                        "second": { "kind": "leaf", "pane": 2 }
                    },
                    "panes": [
                        {
                            "pane_id": 1,
                            "generation": 1,
                            "title": "editor",
                            "profile_name": null,
                            "cwd": "/tmp",
                            "launch": { "kind": "shell", "command": "nvim" },
                            "keep_open": false,
                            "floating": false,
                            "fullscreen": false,
                            "rect": null
                        },
                        {
                            "pane_id": 2,
                            "generation": 3,
                            "title": null,
                            "profile_name": "default",
                            "cwd": null,
                            "launch": { "kind": "direct", "argv": ["cargo", "test"] },
                            "replay": true,
                            "keep_open": true,
                            "floating": false,
                            "pinned": false,
                            "fullscreen": false,
                            "rect": null,
                            "scrollable_width": 0.75
                        },
                        {
                            "pane_id": 3,
                            "generation": 2,
                            "title": "scratch",
                            "profile_name": null,
                            "cwd": null,
                            "launch": null,
                            "replay": false,
                            "keep_open": false,
                            "floating": true,
                            "pinned": true,
                            "fullscreen": false,
                            "rect": { "x": 0.1, "y": 0.15, "w": 0.6, "h": 0.5 }
                        }
                    ]
                }
            ]
        });

        let layout: SharedLayout =
            serde_json::from_value(raw).expect("generation 4 layout JSON parses");
        assert_eq!(layout.version, 4);
        assert_eq!(layout.validate(), Ok(()));
        assert!(!layout.workspaces[0].panes[0].replay);
        assert!(!layout.workspaces[0].panes[0].pinned);
        assert_eq!(
            layout.workspaces[0].panes[0].scrollable_width,
            crate::layout::model::DEFAULT_SCROLLABLE_WIDTH
        );
        assert!(layout.workspaces[0].panes[2].pinned);
    }

    #[test]
    fn shared_layout_ignores_unknown_extra_fields_from_newer_minor_releases() {
        let raw = serde_json::json!({
            "version": 4,
            "canvas_cols": 100,
            "canvas_rows": 30,
            "future_document_flag": true,
            "pane_geometry": {
                "show_titles": true,
                "titlebar": "integrated",
                "border_mode": "merged",
                "keep_special_borders": false,
                "padding": [1, 1, 1, 1],
                "top_gap": 0,
                "future_geometry_hint": "rounded"
            },
            "workspaces": [
                {
                    "index": 0,
                    "name": null,
                    "synchronized": false,
                    "layout": "columns",
                    "start_axis": "vertical",
                    "split_ratios": [],
                    "tree": { "kind": "leaf", "pane": 1 },
                    "future_workspace_badge": { "count": 3 },
                    "panes": [
                        {
                            "pane_id": 1,
                            "generation": 1,
                            "title": null,
                            "profile_name": null,
                            "cwd": null,
                            "launch": null,
                            "keep_open": false,
                            "floating": true,
                            "fullscreen": false,
                            "rect": {
                                "x": 0.2,
                                "y": 0.2,
                                "w": 0.5,
                                "h": 0.5,
                                "future_anchor": "center"
                            },
                            "future_pane_tag": "agent"
                        }
                    ]
                }
            ]
        });

        let layout: SharedLayout =
            serde_json::from_value(raw).expect("unknown additive JSON fields are ignored");
        assert_eq!(layout.validate(), Ok(()));
        assert_eq!(layout.workspaces.len(), 1);
        assert_eq!(layout.workspaces[0].panes[0].pane_id, 1);
    }
}
