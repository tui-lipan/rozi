//! Linked panes belong to this client. Its live tree includes them, whereas a session
//! revision contains only native panes and the splits between them.

use super::{DwindleTree, PaneId, SharedLayout};
use crate::layout::model::LayoutKind;
use crate::layout::tiling::{
    collect_tree_leaves, effective_tile_tree, prune_tree_to_ids, tree_contains,
};
use crate::state::{Pane, State};

impl SharedLayout {
    pub(crate) fn strip_linked_tiles(&mut self, state: &State) {
        let panes = state.current().workspaces.iter().flat_map(|ws| &ws.panes);
        if panes.clone().any(|pane| pane.linked.is_some()) {
            let native = panes
                .filter(|pane| pane.linked.is_none())
                .map(|pane| pane.id)
                .collect();
            // Collapsing only the missing branches keeps native split axes and ratios.
            self.retain_panes(&native);
        }
    }
}

pub(super) struct LinkedTiles {
    workspace: usize,
    panes: Vec<(usize, Pane)>,
    tree: Option<DwindleTree>,
}

/// Set aside private panes absent from the document, including their original order.
pub(super) fn take_tiles(state: &mut State, missing: impl Fn(PaneId) -> bool) -> Vec<LinkedTiles> {
    let mut links = Vec::new();
    for (index, workspace) in state.current_mut().workspaces.iter_mut().enumerate() {
        let take = |pane: &Pane| pane.linked.is_some() && !pane.closing && missing(pane.id);
        if !workspace.panes.iter().any(take) {
            continue;
        }
        let tree = effective_tile_tree(workspace, None);
        let mut panes = Vec::new();
        for (position, pane) in std::mem::take(&mut workspace.panes).into_iter().enumerate() {
            if take(&pane) {
                panes.push((position, pane));
            } else {
                workspace.panes.push(pane);
            }
        }
        links.push(LinkedTiles {
            workspace: index,
            panes,
            tree,
        });
    }
    links
}

pub(super) fn restore_tiles(state: &mut State, links: Vec<LinkedTiles>, layout: &SharedLayout) {
    for saved in links {
        let workspace = &mut state.current_mut().workspaces[saved.workspace];
        let native = effective_tile_tree(workspace, None);
        let fullscreen = workspace
            .panes
            .iter()
            .any(|pane| !pane.closing && pane.fullscreen);
        let mut ids = Vec::new();
        for (position, mut pane) in saved.panes {
            // A server claiming a synthetic id wins. Never bind its PTY to a link.
            if layout.workspace_position_of(pane.id).is_some() {
                continue;
            }
            pane.fullscreen &= !fullscreen;
            ids.push(pane.id);
            workspace
                .panes
                .insert(position.min(workspace.panes.len()), pane);
        }
        if workspace.layout_kind == LayoutKind::Spatial {
            // Native places have priority if a revision occupies a link's previous spot.
            let mut tiles: Vec<_> = workspace
                .panes
                .iter_mut()
                .filter(|p| !p.closing && !p.floating)
                .collect();
            tiles.sort_by_key(|p| p.linked.is_some());
            crate::layout::spatial::fill_places(
                tiles.into_iter().map(|p| (p.id, &mut p.place)),
                workspace.focused_pane,
                Some(
                    workspace
                        .canvas
                        .unwrap_or((layout.canvas_cols, layout.canvas_rows)),
                ),
                None,
            );
        }
        let active = workspace.active_tiled_ids_by_pane_order();
        let Some(old) = saved.tree.and_then(|tree| prune_tree_to_ids(tree, &active)) else {
            continue;
        };
        workspace.tile_tree = Some(match native {
            None => old,
            Some(tree) if only_links(&old, &ids) => {
                // All former native neighbours left. Keep the private group together.
                DwindleTree::Split {
                    axis: workspace.start_axis,
                    ratio: 0.5,
                    first: Box::new(tree),
                    second: Box::new(old),
                }
            }
            Some(mut tree) => {
                graft(&mut tree, old, &ids);
                tree
            }
        });
    }
}

fn only_links(node: &DwindleTree, links: &[PaneId]) -> bool {
    match node {
        DwindleTree::Leaf(id) => links.contains(id),
        DwindleTree::Split { first, second, .. } => {
            only_links(first, links) && only_links(second, links)
        }
    }
}

/// Wrap the smallest surviving native group with its former private split. Splits that
/// separate *two* native groups already exist in the incoming tree and must stay as sent.
fn graft(tree: &mut DwindleTree, old: DwindleTree, links: &[PaneId]) {
    let DwindleTree::Split {
        mut first,
        mut second,
        axis,
        ratio,
    } = old
    else {
        return;
    };
    let anchor = if only_links(&first, links) {
        &mut second
    } else if only_links(&second, links) {
        &mut first
    } else {
        graft(tree, *first, links);
        graft(tree, *second, links);
        return;
    };
    let mut ids = Vec::new();
    collect_tree_leaves(anchor, &mut ids);
    ids.retain(|id| !links.contains(id));
    // Inner private splits are restored after this one so nested splits keep their order.
    let target = common_ancestor(tree, &ids);
    std::mem::swap(target, anchor);
    let nested = std::mem::replace(
        target,
        DwindleTree::Split {
            axis,
            ratio,
            first,
            second,
        },
    );
    graft(target, nested, links);
}

fn common_ancestor<'a>(tree: &'a mut DwindleTree, ids: &[PaneId]) -> &'a mut DwindleTree {
    let DwindleTree::Split { first, second, .. } = &*tree else {
        return tree;
    };
    let left = ids.iter().all(|id| tree_contains(first, *id));
    if !left && !ids.iter().all(|id| tree_contains(second, *id)) {
        return tree;
    }
    let DwindleTree::Split { first, second, .. } = tree else {
        unreachable!()
    };
    common_ancestor(if left { first } else { second }, ids)
}
