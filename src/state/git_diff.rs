use std::sync::Arc;

use tui_lipan::{DiffData, DiffLineAnchor, DiffViewMode};

use super::AttachmentId;
use crate::session::protocol::GitDiffPatches;

pub(crate) struct GitDiff {
    pub title: String,
    pub epoch: AttachmentId,
    pub request_id: u64,
    pub active: usize,
    pub hunk: Option<usize>,
    pub scroll: Option<DiffScroll>,
    pub result: Option<Result<Vec<DiffSection>, String>>,
}

/// Where the diff was last scrolled to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiffScroll {
    /// Modal width `row` belongs to. Other widths wrap differently or switch the layout, so they
    /// restore `anchor` instead.
    pub width: u16,
    pub row: usize,
    pub anchor: Option<DiffLineAnchor>,
}

pub(crate) struct DiffSection {
    pub label: &'static str,
    pub metadata: String,
    pub data: Arc<DiffData>,
    pub hunks: usize,
    /// The file is wholly added or deleted, so a split view would leave one pane empty.
    pub one_sided: bool,
}

impl DiffSection {
    pub fn nonempty(patches: GitDiffPatches) -> Vec<Self> {
        [
            ("Staged", patches.staged),
            ("Unstaged", patches.unstaged),
            ("Untracked", patches.untracked),
        ]
        .into_iter()
        .filter(|(_, patch)| !patch.is_empty())
        .map(|(label, patch)| {
            // Binary diffs, pure renames, and conflicts have no ordinary hunks.
            let (header, body) = patch
                .find("\n@@ ")
                .map_or((patch.as_str(), ""), |at| patch.split_at(at + 1));
            let data = Arc::new(DiffData::from_patch(body));
            let hunks = data.hunk_anchors(DiffViewMode::Unified).len();
            let one_sided = body
                .lines()
                .next()
                .is_some_and(|hunk| hunk.starts_with("@@ -0,0 ") || hunk.contains(" +0,0 @@"));
            let metadata = if hunks == 0 {
                patch
            } else {
                header
                    .lines()
                    .filter(|line| {
                        [
                            "rename ",
                            "old mode ",
                            "new mode ",
                            "new file ",
                            "deleted file ",
                        ]
                        .iter()
                        .any(|prefix| line.starts_with(prefix))
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            Self {
                label,
                metadata,
                data,
                hunks,
                one_sided,
            }
        })
        .collect()
    }
}
