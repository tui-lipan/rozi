use crate::control::LinkedPaneRef;
use crate::pane::id::PaneId;

use super::{Attachment, AttachmentId, Pane, State};

/// A second view on existing terminals. Its positions never enter either server's layout.
#[derive(Default)]
pub(crate) struct LinkedWorkspace {
    pub links: Vec<LinkedPaneRef>,
    pub restored: bool,
    pub visible: bool,
    pub picking: bool,
    pub selected: usize,
    /// Input must be explicitly enabled again after a reconnect, even to the same process.
    pub typing: Option<AttachmentId>,
    pub fit: Option<(AttachmentId, LinkedPaneRef)>,
}

impl LinkedWorkspace {
    pub fn selected(&self) -> Option<&LinkedPaneRef> {
        self.links.get(self.selected)
    }

    pub fn matches_pane(link: &LinkedPaneRef, pane: &Pane) -> bool {
        pane.id == link.pane_id
            && pane.pty_generation == link.generation
            && link.launch != 0
            && pane.link_launch == Some(link.launch)
    }

    pub fn includes(&self, attachment: &Attachment, id: PaneId, generation: Option<u64>) -> bool {
        self.visible
            && self.links.iter().any(|link| {
                link.pane_id == id
                    && generation.is_none_or(|g| g == link.generation)
                    && attachment.session_instance.as_ref() == Some(&link.session_instance)
                    && attachment
                        .workspaces
                        .iter()
                        .flat_map(|ws| &ws.panes)
                        .any(|pane| Self::matches_pane(link, pane))
            })
    }

    pub fn can_type(attachment: &Attachment, pane: &Pane) -> bool {
        attachment.session_client.is_some()
            && attachment.pane_input_block_reason().is_none()
            && pane.terminal.is_running()
    }

    pub fn can_fit(attachment: &Attachment, pane: &Pane) -> bool {
        Self::can_type(attachment, pane)
            && attachment
                .shared
                .as_ref()
                .is_some_and(|s| s.can_request_control())
            && attachment
                .session_client
                .as_ref()
                .is_some_and(|c| c.supports(crate::session::protocol::Capability::PaneFit))
    }
}

impl State {
    /// Resolve by server instance and launch, including deferred closes and layout changes
    /// on parked sessions. A duplicate attachment is ambiguous, even if it has the same pane id.
    pub(crate) fn linked_screen(
        &self,
        link: &LinkedPaneRef,
    ) -> Result<(AttachmentId, &Attachment, &Pane), &'static str> {
        let mut sources = std::iter::once((self.runtime_epoch, self.current()))
            .chain(self.background.iter().map(|(id, a)| (*id, a)))
            .filter(|(_, a)| a.session_instance.as_ref() == Some(&link.session_instance));
        let (epoch, _) = sources.next().ok_or("Session disconnected")?;
        if sources.next().is_some() {
            return Err("Multiple attachments to this session");
        }
        let (attachment, pane) = super::pane_preview::find(self, epoch, link.pane_id, None)?;
        if !LinkedWorkspace::matches_pane(link, pane) {
            return Err("The pane restarted");
        }
        Ok((epoch, attachment, pane))
    }

    pub(crate) fn background_visible(
        &self,
        epoch: AttachmentId,
        id: PaneId,
        generation: u64,
    ) -> bool {
        self.pane_preview
            .as_ref()
            .is_some_and(|p| p.matches(epoch, id, generation))
            || self
                .background
                .get(&epoch)
                .is_some_and(|a| self.linked.includes(a, id, Some(generation)))
    }
}

/// Keep each tile readable. Arrowing past the last tile on a small display turns a page.
pub(crate) struct LinkedGrid {
    pub cols: usize,
    pub first: usize,
    pub end: usize,
    pub width: u16,
    pub height: u16,
}

impl LinkedGrid {
    pub fn new(links: &LinkedWorkspace, width: u16, height: u16) -> Self {
        // Outer frame and two rows of footer hints.
        let w = width.saturating_sub(2).max(1);
        let h = height.saturating_sub(4).max(1);
        let max_cols = usize::from(w / 22).max(1);
        let max_rows = usize::from(h / 7).max(1);
        let size = max_cols * max_rows;
        let first = links.selected / size * size;
        let end = (first + size).min(links.links.len());
        let count = end.saturating_sub(first).max(1);
        // Prefer near-square desktop tiles, accounting for the shape of a terminal cell.
        let cols = ((count as f32 * f32::from(w) / (2.5 * f32::from(h)))
            .sqrt()
            .round() as usize)
            .clamp(count.div_ceil(max_rows), max_cols.min(count));
        let rows = count.div_ceil(cols);
        Self {
            cols,
            first,
            end,
            width: w / cols as u16,
            height: h / rows as u16,
        }
    }

    pub fn inner(&self) -> (u16, u16) {
        (self.width.saturating_sub(2), self.height.saturating_sub(2))
    }
}
