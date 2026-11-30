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
    /// The layout last scrolled, and its top row.
    pub scroll: Option<(DiffViewMode, usize)>,
    pub result: Option<Result<Vec<DiffSection>, String>>,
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
    /// The row in layout `to` that shows about what `row` shows in layout `from`. Layouts pair
    /// changed lines differently, so rows are matched from the start of their hunk.
    pub fn matching_row(&self, row: usize, from: DiffViewMode, to: DiffViewMode) -> usize {
        if from == to {
            return row;
        }
        let source = self.data.hunk_anchors(from);
        let target = self.data.hunk_anchors(to);
        let Some(hunk) = source.iter().rposition(|hunk| hunk.logical_line <= row) else {
            return row;
        };
        let Some(start) = target.get(hunk) else {
            return row;
        };
        let mapped = start.logical_line + row - source[hunk].logical_line;
        target
            .get(hunk + 1)
            .map_or(mapped, |next| mapped.min(next.logical_line - 1))
    }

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_row_keeps_its_hunk_when_the_layout_changes() {
        let mut patch = String::from("--- a/f\n+++ b/f\n");
        for start in [1, 21, 41] {
            patch.push_str(&format!("@@ -{start},4 +{start},4 @@\n before\n"));
            patch.push_str("-a\n-b\n+A\n+B\n after\n");
        }
        let section = DiffSection::nonempty(GitDiffPatches {
            staged: String::new(),
            unstaged: patch,
            untracked: String::new(),
        })
        .remove(0);
        let (split, unified) = (DiffViewMode::Split, DiffViewMode::Unified);
        let starts = |mode| {
            let anchors = section.data.hunk_anchors(mode);
            [anchors[1].logical_line, anchors[2].logical_line]
        };
        let ([split_1, split_2], [unified_1, unified_2]) = (starts(split), starts(unified));
        assert_ne!(split_2, unified_2);
        assert_eq!(
            section.matching_row(split_2 + 1, split, unified),
            unified_2 + 1
        );
        assert_eq!(section.matching_row(unified_1, unified, split), split_1);
        // The longer unified hunk does not spill into the next split one.
        assert_eq!(
            section.matching_row(unified_2 - 1, unified, split),
            split_2 - 1
        );
    }
}
