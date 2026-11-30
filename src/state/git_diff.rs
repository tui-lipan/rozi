use std::sync::Arc;

use tui_lipan::{DiffData, DiffViewMode};

use super::AttachmentId;
use crate::session::protocol::GitDiffPatches;

pub(crate) struct GitDiff {
    pub title: String,
    pub epoch: AttachmentId,
    pub request_id: u64,
    pub active: usize,
    pub hunk: Option<usize>,
    pub result: Option<Result<Vec<DiffSection>, String>>,
}

pub(crate) struct DiffSection {
    pub label: &'static str,
    pub metadata: String,
    pub data: Arc<DiffData>,
    pub hunks: usize,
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
            }
        })
        .collect()
    }
}
