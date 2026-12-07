//! Pane identity shared by the layout, session and app layers.

/// Identifies one pane within a session.
pub type PaneId = u32;

/// Reserved id of the popup pane, which is never part of a layout.
pub const POPUP_PANE_ID: PaneId = u32::MAX;

/// Exit statuses for recently closed panes, without retaining their terminal screens.
#[derive(Default)]
pub(crate) struct RecentPaneExits(std::collections::VecDeque<(PaneId, u64, i32)>);

impl RecentPaneExits {
    pub(crate) fn record(&mut self, pane: PaneId, generation: u64, code: i32) {
        const LIMIT: usize = 64;
        self.0.retain(|entry| entry.0 != pane);
        if self.0.len() == LIMIT {
            self.0.pop_front();
        }
        self.0.push_back((pane, generation, code));
    }

    pub(crate) fn forget_replaced(&mut self, pane: PaneId, generation: u64) {
        self.0
            .retain(|entry| entry.0 != pane || entry.1 == generation);
    }

    pub(crate) fn code(&self, pane: PaneId, generation: Option<u64>) -> Option<i32> {
        self.0
            .iter()
            .find(|entry| entry.0 == pane && generation.is_none_or(|value| entry.1 == value))
            .map(|entry| entry.2)
    }
}
