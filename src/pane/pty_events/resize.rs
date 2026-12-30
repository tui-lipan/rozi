use tui_lipan::prelude::*;

use crate::AppRoot;
use crate::pane::id::PaneId;
use crate::pane::lifecycle::find_pane_mut;

pub(crate) fn handle_pane_resize(
    ctx: &mut Context<AppRoot>,
    id: PaneId,
    cols: u16,
    rows: u16,
) -> Update {
    // A linked tile's viewport is local. The source server alone can resize
    // its PTY, through a fit reconciled after this update. Keep its actual
    // terminal untouched until that server broadcasts the ordered resize.
    if let Some(tile) = find_pane_mut(&mut ctx.state, id)
        && tile.linked.is_some()
    {
        tile.terminal.cols = cols;
        tile.terminal.rows = rows;
        return Update::none();
    }
    // Followers never drive shared PTY size: they letterbox to the controller's canonical canvas
    // and their screens reshape only via the server's broadcast `Resized`. Owner-local panes
    // (scratch/popup) do not affect canonical shared sizing, so their owner may resize them.
    let local = crate::pane::lifecycle::pane_is_local(&ctx.state, id);
    if follower_resize_is_suppressed(&ctx.state, local) {
        // Hold the size in case control follows. A session switched back to draws its first frame
        // before the server answers the request for control, and that frame's report is the only
        // one an unchanged viewport makes. See [`publish_controller_geometry`].
        if find_pane_mut(&mut ctx.state, id).is_some() {
            ctx.state
                .current_mut()
                .pending_resizes
                .insert((false, id), (cols.max(1), rows.max(1)));
        }
        return Update::none();
    }
    if let Some(update) = resize_scratch_pane(ctx, id, cols, rows) {
        return update;
    }
    // The pane rect updates immediately, but the client-side screen only reshapes on the server's
    // ordered `Resized` broadcast, so both parsers reshape at the same byte position.
    let client = ctx.state.current().session_client.clone();
    let attach_pending = ctx.state.current().pending_session_attach.is_some();
    if let Some(update) = validate_session_resize_target(ctx, id, client.is_none(), attach_pending)
    {
        return update;
    }
    // Keep pending geometry on the attachment rather than its transport-specific shared state: a
    // reconnect replaces the latter, but the widget may not report an unchanged viewport again.
    let resize_debounce_ms = ctx.state.config.pane.resize_debounce_ms;
    let Some((epoch, generation)) =
        queue_pending_resize(ctx, id, cols, rows, local, resize_debounce_ms)
    else {
        return Update::none();
    };
    if resize_debounce_ms == 0 {
        flush_pending_resizes(ctx, generation);
        return Update::none();
    }
    Update::full_with_command(schedule_pane_resize_flush(
        ctx.link(),
        epoch,
        generation,
        resize_debounce_ms,
    ))
}

fn follower_resize_is_suppressed(state: &crate::state::State, local: bool) -> bool {
    state.current().shared.is_some() && !state.is_controller() && !local
}

fn resize_scratch_pane(
    ctx: &mut Context<AppRoot>,
    id: PaneId,
    cols: u16,
    rows: u16,
) -> Option<Update> {
    if !crate::scratchpad::contains(&ctx.state, id) {
        return None;
    }
    let client = ctx.state.scratch_client();
    let Some(pane) = find_pane_mut(&mut ctx.state, id) else {
        return Some(Update::none());
    };
    let Some(client) = client else {
        pane.terminal.status = ManagedTerminalStatus::Error("scratch runtime disconnected".into());
        return Some(Update::full());
    };
    client.resize(id, pane.pty_generation, true, cols.max(1), rows.max(1));
    Some(Update::none())
}

fn validate_session_resize_target(
    ctx: &mut Context<AppRoot>,
    id: PaneId,
    disconnected: bool,
    attach_pending: bool,
) -> Option<Update> {
    match find_pane_mut(&mut ctx.state, id) {
        Some(pane) if disconnected && !attach_pending => {
            pane.terminal.status = ManagedTerminalStatus::Error("session disconnected".into());
            Some(Update::full())
        }
        Some(_) => None,
        None => Some(Update::none()),
    }
}

fn queue_pending_resize(
    ctx: &mut Context<AppRoot>,
    id: PaneId,
    cols: u16,
    rows: u16,
    local: bool,
    resize_debounce_ms: u64,
) -> Option<(u64, u64)> {
    let epoch = ctx.state.runtime_epoch;
    let attachment = ctx.state.current_mut();
    attachment
        .pending_resizes
        .insert((local, id), (cols.max(1), rows.max(1)));
    if resize_debounce_ms > 0 {
        if attachment.resize_flush_scheduled {
            return None;
        }
        attachment.resize_flush_generation = attachment.resize_flush_generation.wrapping_add(1);
        attachment.resize_flush_scheduled = true;
    }
    Some((epoch, attachment.resize_flush_generation))
}

fn schedule_pane_resize_flush(
    link: &tui_lipan::Link<crate::Msg>,
    epoch: u64,
    generation: u64,
    resize_debounce_ms: u64,
) -> Command {
    link.command_after(
        std::time::Duration::from_millis(resize_debounce_ms),
        move |link: CommandLink<crate::Msg>| {
            link.send(crate::Msg::FlushPaneResizes { epoch, generation });
        },
    )
}

/// Send the latest debounced size for every pane that still exists (see the controller debounce in
/// [`handle_pane_resize`]). Clears the pending set and re-arms scheduling.
///
/// A pending size is the only record of that pane's geometry there is: `client.resize` is reached
/// from here and from [`handle_pane_resize`] alone, both driven by the terminal widget, and the
/// widget reports a viewport only when it *changes*. Nothing re-derives one. So a size dropped here
/// leaves the PTY wrong until the pane's geometry happens to change again - which for a pane the
/// user is not currently resizing may be never.
pub(crate) fn flush_pending_resizes(ctx: &mut Context<AppRoot>, generation: u64) {
    if ctx.state.current().resize_flush_generation != generation {
        return;
    }
    let Some(client) = ctx.state.current().session_client.clone() else {
        // Mid-attach or a reconnect window. Disarm so a later report can schedule a fresh flush,
        // but keep the sizes: `flush_pending_resizes` runs again once the client is installed.
        ctx.state.current_mut().resize_flush_scheduled = false;
        return;
    };
    let publishes_shared_sizes = ctx.state.is_controller();
    // Panes another desktop window arranges take their size from that window.
    let arranged_elsewhere = panes_arranged_elsewhere(&ctx.state);
    let attachment = ctx.state.current_mut();
    attachment.resize_flush_scheduled = false;
    let pending: Vec<_> = attachment.pending_resizes.drain().collect();
    let pending: Vec<_> = pending
        .into_iter()
        .filter(|((local, id), _)| *local || !arranged_elsewhere.contains(id))
        .collect();
    let (pending, retained): (Vec<_>, Vec<_>) = pending
        .into_iter()
        .partition(|((local, _), _)| *local || publishes_shared_sizes);
    ctx.state.current_mut().pending_resizes.extend(retained);
    for ((local, id), (cols, rows)) in pending {
        if let Some(pane) =
            crate::pane::lifecycle::find_pane_in_namespace_mut(&mut ctx.state, id, local)
            && pane.linked.is_none()
        {
            client.resize(id, pane.pty_generation, local, cols.max(1), rows.max(1));
        }
    }
}

/// The shared panes on workspaces another desktop window arranges.
fn panes_arranged_elsewhere(state: &crate::state::State) -> Vec<crate::pane::id::PaneId> {
    state
        .current()
        .workspaces
        .iter()
        .enumerate()
        .filter(|&(index, _)| !state.shows_workspace(index))
        .flat_map(|(_, workspace)| workspace.panes.iter().map(|pane| pane.id))
        .collect()
}

/// Publish every shared pane's current size, with this client's cell size, as the new controller.
///
/// A follower never reports shared pane sizes, and the widget reports a viewport only when it
/// changes. So a client that takes control of panes whose grid already matches its own would never
/// tell the server its cell size, and the PTYs would keep the previous controller's pixel geometry.
/// A viewport reported while following is pending and wins over the size the program has now.
/// A spatial tile always returns to its place's grid, even if a legacy controller sized it
/// as a Grid pane and this client never mounts it, e.g. while in overview.
pub(crate) fn publish_controller_geometry(ctx: &mut Context<AppRoot>) {
    if !ctx.state.is_controller() {
        return;
    }
    let geometry =
        crate::layout::shared::SharedPaneGeometry::from_config(ctx.state.workspace_pane_config());
    let shown: Vec<bool> = (0..ctx.state.current().workspaces.len())
        .map(|index| ctx.state.shows_workspace(index))
        .collect();
    let attachment = ctx.state.current_mut();
    for (workspace, shown) in attachment.workspaces.iter().zip(shown) {
        if !shown {
            continue;
        }
        let spatial = workspace.layout_kind == crate::layout::model::LayoutKind::Spatial;
        for pane in &workspace.panes {
            if pane.linked.is_some() {
                continue;
            }
            let key = (false, pane.id);
            if spatial
                && !pane.floating
                && !pane.fullscreen
                && let Some(place) = pane.place
            {
                attachment
                    .pending_resizes
                    .insert(key, geometry.spatial_grid(place));
            } else {
                attachment
                    .pending_resizes
                    .entry(key)
                    .or_insert((pane.terminal.cols, pane.terminal.rows));
            }
        }
    }
    if attachment.pending_resizes.is_empty() {
        return;
    }
    let generation = attachment.resize_flush_generation;
    flush_pending_resizes(ctx, generation);
}

/// Complete a timer that followed its attachment into the background. Parking releases the server
/// lease, so preserve shared geometry until this attachment returns and regains control.
pub(crate) fn flush_background_resizes(
    state: &mut crate::state::State,
    epoch: u64,
    generation: u64,
) -> Update {
    let Some(attachment) = state.background.get_mut(&epoch) else {
        return Update::none();
    };
    if attachment.resize_flush_generation != generation {
        return Update::none();
    }
    attachment.resize_flush_scheduled = false;
    // Popups are torn down on a switch and never belong to a background attachment. Scratch
    // resizes use the client runtime directly and never enter this map.
    attachment.pending_resizes.retain(|(local, _), _| !*local);
    Update::none()
}
