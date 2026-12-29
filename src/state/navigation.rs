//! One history for a window's held sessions. A workspace id follows the workspace when its
//! number changes and survives transport reconnects, but never names a new attachment.

use std::collections::VecDeque;

use super::{Attachment, AttachmentId, ConnectionState, State, WorkspaceId};
use crate::layout::{model::LayoutKind, shared::WindowToken, spatial::SpatialView};
use crate::pane::id::PaneId;

const HISTORY_LIMIT: usize = 100;

#[derive(Default)]
pub(super) struct JumpHistory {
    visits: VecDeque<Visit>,
    cursor: usize,
}

struct Visit {
    workspace: WorkspaceId,
    pane: Option<(PaneId, u64)>,
    spatial: Option<SpatialView>,
}

pub(crate) struct JumpTarget {
    index: usize,
    pub epoch: AttachmentId,
    pub workspace: usize,
    pub pane: Option<PaneId>,
    pub spatial: Option<SpatialView>,
}

impl State {
    /// Observe only the settled focus. A single action can switch sessions, switch workspaces and
    /// focus a pane there. Its intermediate stops never belonged to the user.
    pub(crate) fn sync_jump_history(&mut self) {
        let session = &self.attachment;
        if !session.session_attached || self.scratch_visible || self.relaunch.restore.is_some() {
            return;
        }
        let workspace = session.active_workspace_ref();
        let spatial = (workspace.layout_kind == LayoutKind::Spatial).then_some(SpatialView {
            pan_rest: (0., 0.),
            ..workspace.spatial
        });
        let pane = if let Some(id) = session.focused_pane {
            let Some(pane) = workspace.panes.iter().find(|p| p.id == id && !p.closing) else {
                return;
            };
            Some((id, pane.pty_generation))
        } else {
            None
        };
        let history = &mut self.jump_history;
        if let Some(here) = history.visits.get_mut(history.cursor)
            && here.workspace == workspace.id
            && here.pane.map(|(id, _)| id) == session.focused_pane
        {
            // Panning and zooming refine the same visit, including after a jump back.
            here.pane = pane;
            here.spatial = spatial;
            return;
        }
        history.visits.truncate(history.cursor + 1);
        if history.visits.len() == HISTORY_LIMIT {
            history.visits.pop_front();
        }
        history.visits.push_back(Visit {
            workspace: workspace.id,
            pane,
            spatial,
        });
        history.cursor = history.visits.len() - 1;
    }

    pub(crate) fn jump_target(&self, forward: bool) -> Option<JumpTarget> {
        let history = &self.jump_history;
        let mut index = history.cursor;
        loop {
            index = if forward {
                index + 1
            } else {
                index.checked_sub(1)?
            };
            let visit = history.visits.get(index)?;
            let Some((epoch, slot)) = visit.resolve(self) else {
                continue;
            };
            let pane = visit.pane.map(|(id, _)| id);
            if epoch == self.runtime_epoch
                && slot == self.current().active_workspace
                && pane == self.current().focused_pane
            {
                continue;
            }
            return Some(JumpTarget {
                index,
                epoch,
                workspace: slot,
                pane,
                spatial: visit.spatial,
            });
        }
    }

    pub(crate) fn take_jump(&mut self, forward: bool) -> Option<JumpTarget> {
        let destination = self.jump_target(forward)?;
        // The next sync sees this as the same visit and keeps the forward branch.
        self.jump_history.cursor = destination.index;
        Some(destination)
    }
}

impl Visit {
    fn resolve(&self, state: &State) -> Option<(AttachmentId, usize)> {
        let sessions = std::iter::once((state.runtime_epoch, state.current()))
            .chain(state.background.iter().map(|(&id, session)| (id, session)));
        for (epoch, session) in sessions {
            if !session.session_attached
                || session.remote_session_lost
                || (epoch != state.runtime_epoch
                    && session.connection != ConnectionState::Connected)
            {
                continue;
            }
            let Some(slot) = session
                .workspaces
                .iter()
                .position(|ws| ws.id == self.workspace)
            else {
                continue;
            };
            return self
                .available(session, slot, state.desktop_window)
                .then_some((epoch, slot));
        }
        None
    }

    fn available(&self, session: &Attachment, slot: usize, window: Option<WindowToken>) -> bool {
        if session
            .pending_background_closes
            .iter()
            .any(|close| self.pane == Some((close.pane_id, close.generation)))
        {
            return false;
        }
        // A parked attachment may still draw a closed pane. Its deferred layout is what a
        // switch would actually show. Check it before leaving the current session.
        if let Some((_, layout)) = &session.pending_background_layout {
            let Some(ws) = layout.workspaces.iter().find(|ws| ws.index == slot) else {
                return false;
            };
            return ws.window == window
                && self.visible(
                    ws.panes
                        .iter()
                        .map(|p| (p.pane_id, p.generation, p.minimized, p.fullscreen)),
                );
        }
        let ws = &session.workspaces[slot];
        if ws.window != window {
            return false;
        }
        let mut visible = ws.panes.iter().filter(|p| !p.closing);
        // A controller carries a pinned pane into the workspace it visits.
        if slot != session.active_workspace
            && session.is_controller()
            && self.pane.is_some()
            && session.active_workspace_ref().panes.iter().any(|p| {
                p.pinned
                    && !p.closing
                    && !p.minimized
                    && self.pane == Some((p.id, p.pty_generation))
            })
        {
            return !visible.any(|p| p.fullscreen);
        }
        self.visible(visible.map(|p| (p.id, p.pty_generation, p.minimized, p.fullscreen)))
    }

    fn visible(&self, panes: impl Iterator<Item = (PaneId, u64, bool, bool)>) -> bool {
        let mut found = self.pane.is_none();
        for (id, generation, minimized, fullscreen) in panes {
            let target = self.pane == Some((id, generation));
            if fullscreen && !target {
                return false;
            }
            if !minimized {
                if self.pane.is_none() {
                    return false;
                }
                found |= target;
            }
        }
        found
    }
}
