//! Which workspaces of a shared layout each writer arranges, and how a commit from one writer
//! lands in a document other writers share.
//!
//! The layout controller arranges the main view: every workspace without a `window`. A desktop
//! window arranges the workspaces whose `window` is its own. A commit carries the whole document,
//! but only the committer's workspaces are taken from it; every other workspace stays as the
//! server holds it, so two windows never overwrite each other's work.

use super::*;
use crate::layout::model::WORKSPACE_COUNT;

/// Who is committing a layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayoutWriter {
    /// The lease holder, which arranges the main view and the document's canvas and geometry.
    Controller,
    /// A desktop window, which arranges the workspaces it owns.
    Window(WindowToken),
}

impl LayoutWriter {
    /// Whether this writer may rewrite `current`, the workspace the server holds at an index
    /// (`None` when the document has none there), into `proposed`.
    ///
    /// A window may also take an empty workspace of the main view, for itself when it opens a new
    /// workspace or for a new window when a pane is torn off into one.
    pub fn may_edit(
        self,
        current: Option<&SharedWorkspace>,
        proposed: Option<&SharedWorkspace>,
    ) -> bool {
        let current_window = current.and_then(|workspace| workspace.window);
        match self {
            Self::Controller => current_window.is_none(),
            Self::Window(own) => {
                current_window == Some(own)
                    || (current_window.is_none()
                        && current.is_none_or(|workspace| workspace.panes.is_empty())
                        && proposed.is_some_and(|workspace| workspace.window.is_some()))
            }
        }
    }

    /// The workspace indexes this writer may rewrite in `current`.
    pub fn editable(self, current: &SharedLayout, proposed: &SharedLayout) -> Vec<usize> {
        (0..WORKSPACE_COUNT)
            .filter(|&index| {
                self.may_edit(workspace_at(current, index), workspace_at(proposed, index))
            })
            .collect()
    }
}

/// The workspace at zero-based `index`, if the document holds one.
pub fn workspace_at(layout: &SharedLayout, index: usize) -> Option<&SharedWorkspace> {
    layout
        .workspaces
        .iter()
        .find(|workspace| workspace.index == index)
}

/// Whether any workspace of `layout` belongs to a desktop window.
pub fn has_window_workspaces(layout: &SharedLayout) -> bool {
    layout
        .workspaces
        .iter()
        .any(|workspace| workspace.window.is_some())
}

/// `proposed` as it lands on `current` from `writer`: the writer's own workspaces from
/// `proposed`, everything else from `current`. A writer may hand a workspace it arranges to
/// another window, or a window give one back to the main view. A pane the writer moved into one of
/// its workspaces, dragged there from another window, leaves the workspace it was in.
pub fn merge_commit(
    current: &SharedLayout,
    proposed: SharedLayout,
    writer: LayoutWriter,
) -> SharedLayout {
    let editable = writer.editable(current, &proposed);
    let mut merged = match writer {
        LayoutWriter::Controller => SharedLayout {
            workspaces: Vec::new(),
            ..proposed.clone()
        },
        LayoutWriter::Window(_) => SharedLayout {
            workspaces: Vec::new(),
            ..current.clone()
        },
    };
    for index in 0..WORKSPACE_COUNT {
        let workspace = if editable.contains(&index) {
            workspace_at(&proposed, index).cloned()
        } else {
            workspace_at(current, index).cloned()
        };
        merged.workspaces.extend(workspace);
    }
    merged.release_moved_panes(&editable);
    merged
}

/// Every workspace of `layout` owned by one of `windows` given back to the main view. With
/// `reopen`, each remembers its window so a desktop client opens it again.
pub fn release_windows(layout: &mut SharedLayout, windows: &[WindowToken], reopen: bool) -> bool {
    let mut changed = false;
    for workspace in &mut layout.workspaces {
        if workspace
            .window
            .is_some_and(|window| windows.contains(&window))
        {
            if reopen {
                workspace.reopen = workspace.window;
            }
            workspace.window = None;
            workspace.canvas = None;
            changed = true;
        }
    }
    changed
}

/// The desktop windows `layout` gives workspaces to.
pub fn window_tokens(layout: &SharedLayout) -> Vec<WindowToken> {
    let mut tokens: Vec<_> = layout
        .workspaces
        .iter()
        .filter_map(|workspace| workspace.window)
        .collect();
    tokens.sort_unstable();
    tokens.dedup();
    tokens
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace(index: usize, window: Option<WindowToken>, panes: &[PaneId]) -> SharedWorkspace {
        SharedWorkspace {
            spatial: false,
            index,
            name: None,
            synchronized: false,
            layout: SharedLayoutKind::default(),
            start_axis: SharedSplitAxis::default(),
            split_ratios: Vec::new(),
            tree: None,
            panes: panes
                .iter()
                .map(|&pane_id| SharedPane {
                    place: None,
                    pane_id,
                    generation: 1,
                    title: None,
                    profile_name: None,
                    cwd: None,
                    launch: None,
                    replay: false,
                    keep_open: false,
                    floating: false,
                    pinned: false,
                    minimized: false,
                    fullscreen: false,
                    rect: None,
                    scrollable_width: crate::layout::model::DEFAULT_SCROLLABLE_WIDTH,
                })
                .collect(),
            window,
            reopen: None,
            canvas: window.map(|_| (40, 10)),
        }
    }

    fn layout(cols: u16, workspaces: Vec<SharedWorkspace>) -> SharedLayout {
        SharedLayout {
            version: SHARED_LAYOUT_VERSION,
            canvas_cols: cols,
            canvas_rows: 30,
            pane_geometry: SharedPaneGeometry::default(),
            workspaces,
        }
    }

    fn panes_of(layout: &SharedLayout, index: usize) -> Vec<PaneId> {
        workspace_at(layout, index)
            .map(|workspace| workspace.panes.iter().map(|pane| pane.pane_id).collect())
            .unwrap_or_default()
    }

    #[test]
    fn each_writer_lands_only_its_own_workspaces() {
        let current = layout(
            100,
            vec![workspace(0, None, &[1, 2]), workspace(1, Some(7), &[3])],
        );
        // Both writers propose a document where everything moved: each keeps only its part.
        let proposed = layout(
            80,
            vec![workspace(0, None, &[2, 1]), workspace(1, Some(7), &[3, 2])],
        );

        let by_controller = merge_commit(&current, proposed.clone(), LayoutWriter::Controller);
        assert_eq!(panes_of(&by_controller, 0), [2, 1]);
        assert_eq!(
            panes_of(&by_controller, 1),
            [3],
            "the window's workspace is not the controller's"
        );
        assert_eq!(
            by_controller.canvas_cols, 80,
            "the controller sets the document canvas"
        );

        let by_window = merge_commit(&current, proposed, LayoutWriter::Window(7));
        assert_eq!(
            panes_of(&by_window, 0),
            [1],
            "the main view is not the window's, but the pane it took leaves it"
        );
        assert_eq!(panes_of(&by_window, 1), [3, 2]);
        assert!(by_window.validate().is_ok(), "no pane is in two workspaces");
        assert_eq!(
            by_window.canvas_cols, 100,
            "a window leaves the document canvas alone"
        );
    }

    #[test]
    fn a_window_takes_only_an_empty_main_workspace_and_gives_away_only_its_own() {
        let current = layout(
            100,
            vec![
                workspace(0, None, &[1]),
                workspace(1, Some(8), &[2]),
                workspace(2, Some(7), &[3]),
            ],
        );
        let proposed = layout(
            100,
            vec![
                workspace(0, Some(7), &[1]),
                workspace(1, Some(7), &[2]),
                workspace(2, Some(8), &[3]),
                workspace(3, Some(7), &[]),
            ],
        );
        let merged = merge_commit(&current, proposed, LayoutWriter::Window(7));
        let window_of = |index| workspace_at(&merged, index).and_then(|ws| ws.window);
        assert_eq!(
            window_of(0),
            None,
            "a populated main workspace stays in the main view"
        );
        assert_eq!(
            window_of(1),
            Some(8),
            "another window's workspace stays its own"
        );
        assert_eq!(
            window_of(2),
            Some(8),
            "a window may hand its workspace to another"
        );
        assert_eq!(
            window_of(3),
            Some(7),
            "an empty main workspace can be taken"
        );
    }

    #[test]
    fn releasing_a_window_gives_its_workspaces_back_to_the_main_view() {
        let mut document = layout(
            100,
            vec![workspace(0, None, &[1]), workspace(1, Some(7), &[2])],
        );
        assert_eq!(window_tokens(&document), [7]);
        assert!(release_windows(&mut document, &[7], false));
        let released = workspace_at(&document, 1).unwrap();
        assert_eq!(
            (released.window, released.canvas, released.reopen),
            (None, None, None)
        );
        assert!(!has_window_workspaces(&document));
    }
}
