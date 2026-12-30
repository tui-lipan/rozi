use super::{AgentLocation, Attachment, AttachmentId, ConnectionState, Pane, State};
use crate::pane::id::PaneId;
use crate::session::protocol::RowKey;

/// The concrete terminal behind the selected row. A new process or a replacement attachment
/// must not take over a preview while its list is reordering behind the modal.
pub(crate) struct PanePreview {
    pub epoch: AttachmentId,
    pub pane: PaneId,
    generation: u64,
    row: Option<RowKey>,
    pub return_to_sidebar: bool,
}

impl PanePreview {
    pub fn new(state: &State, location: &AgentLocation) -> Result<Self, &'static str> {
        let epoch = match location {
            AgentLocation::Here { .. } => state.runtime_epoch,
            AgentLocation::OtherSession {
                session, target, ..
            } => state
                .parked_attachment_id(session, target.as_ref())
                .ok_or("Open the session first to preview its panes")?,
        };
        let pane = find(state, epoch, location.pane(), location.row())?.1;
        Ok(Self {
            epoch,
            pane: pane.id,
            generation: pane.pty_generation,
            row: location.row().cloned(),
            return_to_sidebar: state.sidebar.focused,
        })
    }

    pub fn screen<'a>(&self, state: &'a State) -> Result<(&'a Attachment, &'a Pane), &'static str> {
        let (attachment, pane) = find(state, self.epoch, self.pane, self.row.as_ref())?;
        if pane.pty_generation != self.generation {
            return Err("The pane restarted");
        }
        Ok((attachment, pane))
    }

    pub fn matches(&self, epoch: AttachmentId, pane: PaneId, generation: u64) -> bool {
        (self.epoch, self.pane, self.generation) == (epoch, pane, generation)
    }
}

pub(super) fn find<'a>(
    state: &'a State,
    epoch: AttachmentId,
    id: PaneId,
    row: Option<&RowKey>,
) -> Result<(&'a Attachment, &'a Pane), &'static str> {
    let attachment = state
        .attachment_for_epoch(epoch)
        .filter(|a| a.connection == ConnectionState::Connected)
        .ok_or("The session is disconnected")?;
    let pane = attachment
        .workspaces
        .iter()
        .flat_map(|ws| &ws.panes)
        .find(|pane| pane.id == id && !pane.closing)
        .ok_or("The pane closed")?;
    // A parked session defers reconciliation until it is foreground again.
    if attachment
        .pending_background_closes
        .iter()
        .any(|close| close.pane_id == id && close.generation == pane.pty_generation)
        || attachment
            .pending_background_layout
            .as_ref()
            .is_some_and(|(_, layout)| {
                !layout
                    .workspaces
                    .iter()
                    .flat_map(|ws| &ws.panes)
                    .any(|p| p.pane_id == id && p.generation == pane.pty_generation)
            })
    {
        return Err("The pane closed");
    }
    if let Some(key) = row
        && !pane
            .terminal
            .published_rows
            .iter()
            .any(|r| r.has_key(key) && r.active)
    {
        return Err("This activity is not on the pane’s screen");
    }
    Ok((attachment, pane))
}
