use crate::control::LinkedPaneRef;
use crate::pane::id::PaneId;

use super::{Attachment, AttachmentId, Pane, State};

/// A second view on existing terminals. Its positions never enter either server's layout.
#[derive(Default)]
pub(crate) struct LinkedWorkspace {
    pub links: Vec<LinkedPaneRef>,
    pub restored: bool,
    pub picking: bool,
    pub fits: std::collections::HashMap<LinkedPaneRef, crate::ops::linked_fit::Fit>,
    next_id: u32,
}

impl LinkedWorkspace {
    /// Count down from the popup slot, independently of server pane allocation.
    /// Never reuse a tile id for a delayed input or clipboard callback.
    pub fn allocate_id(&mut self, next_pane_id: PaneId) -> Option<PaneId> {
        self.next_id = self.next_id.checked_add(1)?;
        let id = crate::pane::id::POPUP_PANE_ID.checked_sub(self.next_id)?;
        if id < next_pane_id {
            return None;
        }
        Some(id)
    }

    pub(super) fn may_be_tile(&self, id: PaneId) -> bool {
        id >= crate::pane::id::POPUP_PANE_ID.saturating_sub(self.next_id)
    }

    pub fn matches_pane(link: &LinkedPaneRef, pane: &Pane) -> bool {
        pane.id == link.pane_id
            && pane.pty_generation == link.generation
            && link.launch != 0
            && pane.link_launch == Some(link.launch)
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

impl super::Workspace {
    /// Another window has its own attachments and cannot resolve this client's tile IDs.
    pub(crate) fn has_linked_panes(&self) -> bool {
        self.panes
            .iter()
            .any(|pane| !pane.closing && pane.linked.is_some())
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

    pub(crate) fn focused_link(&self) -> Option<&LinkedPaneRef> {
        let (id, false) = self.focused_pane_target()? else {
            return None;
        };
        self.current()
            .active_workspace_ref()
            .panes
            .iter()
            .find(|p| p.id == id && !p.closing)?
            .linked
            .as_ref()
    }

    pub(crate) fn has_linked_panes(&self) -> bool {
        self.current().active_workspace_ref().has_linked_panes()
    }

    fn visible_link_tiles(&self) -> impl Iterator<Item = (PaneId, &LinkedPaneRef)> {
        let workspace = self.current().active_workspace_ref();
        let full = workspace
            .panes
            .iter()
            .find(|p| p.fullscreen && !p.closing && !p.minimized)
            .map(|p| p.id);
        let monocle = workspace.layout_kind == crate::layout::model::LayoutKind::Monocle;
        workspace
            .panes
            .iter()
            .filter(move |p| {
                !p.closing
                    && !p.minimized
                    && full.is_none_or(|id| id == p.id)
                    && (!monocle || p.floating || workspace.focused_pane == Some(p.id))
            })
            .filter_map(|p| Some((p.id, p.linked.as_ref()?)))
    }

    pub(crate) fn visible_links(&self) -> Vec<(PaneId, LinkedPaneRef)> {
        self.visible_link_tiles()
            .map(|(id, l)| (id, l.clone()))
            .collect()
    }

    pub(crate) fn linked_source_visible(
        &self,
        attachment: &Attachment,
        id: PaneId,
        generation: Option<u64>,
    ) -> bool {
        self.visible_link_tiles().any(|(_, link)| {
            link.pane_id == id
                && generation.is_none_or(|g| g == link.generation)
                && attachment.session_instance.as_ref() == Some(&link.session_instance)
                && attachment
                    .workspaces
                    .iter()
                    .flat_map(|w| &w.panes)
                    .any(|pane| LinkedWorkspace::matches_pane(link, pane))
        })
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
                .is_some_and(|a| self.linked_source_visible(a, id, Some(generation)))
    }
}
