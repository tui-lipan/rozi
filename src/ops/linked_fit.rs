//! Borrow a linked terminal's grid while its tile is visible. The tile records
//! the viewport reported by its widget, independently of the source screen.

use tui_lipan::prelude::*;

use crate::AppRoot;
use crate::pane::id::PaneId;
use crate::session::client::ConnectionToken;
use crate::state::{AttachmentId, LinkedWorkspace, State};

pub(crate) struct Fit {
    epoch: AttachmentId,
    connection: ConnectionToken,
    grid: (u16, u16),
    /// A request is in flight or this connection holds the fit. Keep the
    /// last attempted grid even after losing it, so a server update cannot
    /// make two viewers repeatedly take the size back from each other.
    requested: bool,
}

pub(crate) fn holder_changed(
    state: &mut State,
    epoch: AttachmentId,
    id: PaneId,
    generation: u64,
    mine: bool,
) {
    for (link, fit) in &mut state.linked.fits {
        if fit.epoch == epoch && link.pane_id == id && link.generation == generation {
            fit.requested = mine;
        }
    }
}

pub(crate) fn sync(ctx: &mut Context<AppRoot>) {
    let state = &mut ctx.state;
    let visible = state.visible_links();
    if visible.is_empty() && state.linked.fits.is_empty() {
        return;
    }
    let mut fits = std::mem::take(&mut state.linked.fits);
    fits.retain(|link, fit| {
        let Ok((epoch, source, pane)) = state.linked_screen(link) else {
            return false;
        };
        let Some(client) = &source.session_client else {
            return false;
        };
        // The server ends a fit on disconnect, permission loss and exit.
        // Never send a release to a replacement connection or process.
        if epoch != fit.epoch
            || !fit.connection.is(client)
            || !LinkedWorkspace::can_fit(source, pane)
        {
            return false;
        }
        if visible.iter().any(|(_, shown)| shown == link) {
            return true;
        }
        if fit.requested {
            client.release_pane_fit(link.pane_id, link.generation);
        }
        false
    });

    for (id, link) in visible {
        let Some(tile) = crate::pane::lifecycle::find_pane_in_namespace(state, id, false) else {
            continue;
        };
        let (cols, rows) = (tile.terminal.cols, tile.terminal.rows);
        if cols == 0 || rows == 0 {
            // No viewport report yet. Never send the placeholder's initial size.
            continue;
        }
        let grid = (cols.clamp(20, 500), rows.clamp(5, 200));
        let previous = fits.get(&link);
        if previous.is_some_and(|fit| fit.grid == grid) {
            continue;
        }
        let Ok((epoch, source, pane)) = state.linked_screen(&link) else {
            continue;
        };
        if !LinkedWorkspace::can_fit(source, pane) {
            continue;
        }
        let Some(client) = &source.session_client else {
            continue;
        };
        // Don't take a phone's or another desktop's fit. The user can try
        // again by resizing or reopening the tile after it is released.
        let available =
            pane.terminal.borrowed.is_none() || previous.is_some_and(|fit| fit.requested);
        let requested = available && client.fit_pane(link.pane_id, link.generation, grid.0, grid.1);
        fits.insert(
            link,
            Fit {
                epoch,
                connection: client.connection_token(),
                grid,
                requested,
            },
        );
    }
    state.linked.fits = fits;
}
