//! Dragging a workspace tab from one desktop window to another.
//!
//! A tab dragged past the edge of its window becomes a drag the platform carries. A window of the
//! same session that it is dropped on asks the session server for the workspace, with its panes
//! and layout, and goes to it once it arrives. Dropped anywhere else, the workspace opens in a
//! window of its own.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tui_lipan::dnd::{
    DataTarget, DragImageFormat, DropOperation, DropOperations, HostEvent, ProgramCommand,
    TerminalEvent,
};
use tui_lipan::prelude::*;

use crate::AppRoot;
use crate::layout::shared::WindowToken;
use crate::session::protocol::SessionInstanceId;
use crate::state::{State, WorkspaceIn, WorkspaceOut};

/// The type a dragged workspace is offered as. Only rozi windows take it.
pub(crate) const WORKSPACE_MIME: &str = "application/x-rozi-workspace";

/// The most a workspace payload may hold; anything longer is not one of ours.
const MAX_PAYLOAD: usize = 4096;

/// How long a window waits for a workspace it asked for before it stops expecting it.
const CLAIM_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// Which workspace a drag carries, and which window it leaves.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Payload {
    session: SessionInstanceId,
    slot: usize,
    #[serde(default)]
    window: Option<WindowToken>,
}

/// Hand workspace `slot`, whose tab the pointer just dragged past the window's edge, to the
/// platform. Does nothing while one is already out, or when it cannot leave this window.
pub(crate) fn start(ctx: &mut Context<AppRoot>, slot: usize) {
    let dnd = &ctx.state.drag_and_drop;
    if dnd.workspace_out.is_some()
        || dnd.pane_out.is_some()
        || ctx.state.scratch_visible
        || !crate::ops::window_drag::available(ctx)
    {
        return;
    }
    let Some(payload) = payload(&ctx.state, slot) else {
        return;
    };
    let Ok(payload) = serde_json::to_vec(&payload) else {
        return;
    };
    let viewport = ctx.viewport();
    let image = picture(&ctx.state, slot, viewport).map_or_else(
        || (DragImageFormat::Text, label(&ctx.state, slot).into_bytes()),
        |png| (DragImageFormat::Png, png),
    );
    let host = ctx.host_drag_and_drop();
    host.send(&ProgramCommand::Offer {
        operations: DropOperations::MOVE,
        mimes: vec![Arc::from(WORKSPACE_MIME)],
    });
    let mut out = Vec::new();
    crate::ops::window_drag::stream(
        &ProgramCommand::PresentData {
            mime_index: 0,
            bytes: Vec::new(),
            end: true,
        },
        &payload,
        &mut out,
    );
    crate::ops::window_drag::stream(
        &ProgramCommand::PresentImage {
            image: 1,
            format: image.0,
            width: 1,
            height: 1,
            opacity: 1024,
            bytes: Vec::new(),
            end: true,
        },
        &image.1,
        &mut out,
    );
    host.send_encoded(&out);
    host.send(&ProgramCommand::StartDrag);
    ctx.state.drag_and_drop.workspace_out = Some(WorkspaceOut {
        slot,
        started: false,
        failed: false,
    });
}

/// The tab drag ended in the window: a workspace drag the platform never started is over too.
pub(crate) fn tab_drag_ended(state: &mut State) {
    state
        .drag_and_drop
        .workspace_out
        .take_if(|out| !out.started);
}

/// What a drag of workspace `slot` carries, if this window may let it go.
fn payload(state: &State, slot: usize) -> Option<Payload> {
    let attachment = state.current();
    let workspace = attachment.workspaces.get(slot)?;
    let populated = |slot: usize| {
        state.shows_workspace(slot) && attachment.workspaces[slot].visible_count() > 0
    };
    // The main window keeps a workspace with panes. A detached window may give its last one away,
    // and closes.
    let keeps_one = state.desktop_window.is_some()
        || (0..attachment.workspaces.len()).any(|other| other != slot && populated(other));
    if !attachment.session_attached
        || !state.is_controller()
        || !populated(slot)
        || workspace.visible_count() == 0
        || !keeps_one
    {
        return None;
    }
    Some(Payload {
        session: attachment.session_instance.clone()?,
        slot,
        window: state.desktop_window,
    })
}

/// The widest and tallest a workspace's picture beside the pointer is drawn, in pixels.
const PICTURE_SIZE: (f32, f32) = (480.0, 360.0);

/// A small picture of workspace `slot` for beside the pointer: each pane's screen where the
/// workspace arranges it, outlined like its border, in the frame a dragged pane's picture has.
fn picture(state: &State, slot: usize, viewport: tui_lipan::Rect) -> Option<Vec<u8>> {
    use crate::ops::window_drag::{Pixels, framed, screen_png};
    let workspace = state.current().workspaces.get(slot)?;
    let placements = crate::layout::workspace_target_rects(
        workspace,
        state.layout_bounds(viewport),
        state.layout_top_gap(),
        state.tile_gap(),
    );
    let shown: Vec<_> = placements
        .iter()
        .filter_map(|placement| {
            let pane = workspace
                .panes
                .iter()
                .find(|pane| pane.id == placement.id && !pane.closing)?;
            Some((pane, placement.rect))
        })
        .collect();
    let left = shown
        .iter()
        .map(|(_, rect)| rect.x)
        .fold(f32::MAX, f32::min);
    let top = shown
        .iter()
        .map(|(_, rect)| rect.y)
        .fold(f32::MAX, f32::min);
    let right = shown
        .iter()
        .map(|(_, rect)| rect.x + rect.w)
        .fold(0.0, f32::max);
    let bottom = shown
        .iter()
        .map(|(_, rect)| rect.y + rect.h)
        .fold(0.0, f32::max);
    let (cols, rows) = ((right - left).max(1.0), (bottom - top).max(1.0));
    // Cells twice as tall as wide, as small as it takes to fit, and never under 2 by 4 pixels.
    let cell = (PICTURE_SIZE.0 / cols)
        .min(PICTURE_SIZE.1 / rows / 2.0)
        .floor()
        .clamp(2.0, 8.0);
    let px = |cells: f32| (cells * cell).round().max(0.0) as u32;
    let rgb = |color: tui_lipan::Color| color.to_rgb_or(tui_lipan::Color::Black);
    let theme = &state.theme;
    let mut canvas = Pixels::filled(px(cols), px(rows * 2.0), rgb(theme.surface.backdrop));
    let active = rgb(theme.border_active);
    let inactive = match theme.border.fg {
        Some(tui_lipan::Paint::Solid(color) | tui_lipan::Paint::Alpha { color, .. }) => rgb(color),
        _ => active,
    };
    for (pane, rect) in shown {
        let (x, y) = (px(rect.x - left), px((rect.y - top) * 2.0));
        let (w, h) = (px(rect.w), px(rect.h * 2.0));
        if let Some(screen) = screen_png(pane, cell as u16).and_then(|png| Pixels::decode(&png)) {
            // The screen sits inside the pane's one-cell border.
            let inset = px(1.0);
            let content_h = h.saturating_sub(px(2.0) * 2);
            canvas.draw(
                &screen,
                x + inset,
                y + px(2.0),
                w.saturating_sub(inset * 2),
                content_h,
            );
        }
        let border = if workspace.focused_pane == Some(pane.id) {
            active
        } else {
            inactive
        };
        canvas.outline(x, y, w, h, 1, border);
    }
    let (png, _) = framed(&canvas.encode()?, active)?;
    Some(png)
}

/// The tab's label, which shows beside the pointer when no picture can be drawn.
fn label(state: &State, slot: usize) -> String {
    let name = state.current().workspaces[slot]
        .name
        .as_deref()
        .filter(|name| !name.is_empty());
    match name {
        Some(name) => format!("{} {name}", slot + 1),
        None => format!("Workspace {}", slot + 1),
    }
}

/// Handle a host event that belongs to a workspace drag between windows. `None` when it does not.
pub(crate) fn host_event(ctx: &mut Context<AppRoot>, event: &HostEvent) -> Option<Update> {
    if let Some(update) = source_event(ctx, &event.event) {
        return Some(update);
    }
    target_event(ctx, &event.event)
}

/// The drag of a workspace out of this window moved on.
fn source_event(ctx: &mut Context<AppRoot>, event: &TerminalEvent) -> Option<Update> {
    let out = ctx.state.drag_and_drop.workspace_out.as_mut()?;
    match event {
        TerminalEvent::DragStarted => {
            out.started = true;
            Some(Update::full())
        }
        TerminalEvent::DragFailed(_) if !out.started => {
            out.failed = true;
            Some(Update::none())
        }
        TerminalEvent::DragAccepted { .. }
        | TerminalEvent::DragActionChanged { .. }
        | TerminalEvent::DragDropped
        | TerminalEvent::DragDataRequested { .. } => Some(Update::none()),
        // Dropped where nothing took it, the workspace opens in a window of its own; Esc keeps
        // it here. Otherwise a window read it and asked the server for it.
        TerminalEvent::DragFinished { operation, .. } => {
            let out = ctx.state.drag_and_drop.workspace_out.take()?;
            if *operation == Some(DropOperation::None)
                && crate::ops::window::can_tear_off_workspace(&ctx.state, out.slot)
            {
                return Some(crate::ops::window::tear_off_workspace(ctx, out.slot, true));
            }
            Some(Update::full())
        }
        _ => None,
    }
}

/// A drag over this window, if it carries a workspace.
fn target_event(ctx: &mut Context<AppRoot>, event: &TerminalEvent) -> Option<Update> {
    match event {
        TerminalEvent::DragOver {
            mimes: Some(mimes), ..
        } => {
            let index = mimes.iter().position(|mime| &**mime == WORKSPACE_MIME);
            let Some(index) = index.and_then(|index| u32::try_from(index + 1).ok()) else {
                ctx.state.drag_and_drop.workspace_in = None;
                return None;
            };
            ctx.state.drag_and_drop.workspace_in = Some(WorkspaceIn {
                mime_index: index,
                read: None,
            });
            answer(ctx);
            Some(Update::none())
        }
        TerminalEvent::DragOver { .. } if ctx.state.drag_and_drop.workspace_in.is_some() => {
            answer(ctx);
            Some(Update::none())
        }
        TerminalEvent::DragLeave => {
            ctx.state.drag_and_drop.workspace_in.take()?;
            Some(Update::none())
        }
        TerminalEvent::Drop { .. } => {
            let workspace_in = ctx.state.drag_and_drop.workspace_in.as_mut()?;
            workspace_in.read = Some(Vec::new());
            let index = workspace_in.mime_index;
            ctx.host_drag_and_drop()
                .send(&ProgramCommand::RequestData(DataTarget::Mime { index }));
            Some(Update::none())
        }
        TerminalEvent::Data { bytes, end, .. } => {
            let workspace_in = ctx.state.drag_and_drop.workspace_in.as_mut()?;
            let read = workspace_in.read.as_mut()?;
            read.extend_from_slice(bytes);
            if read.len() > MAX_PAYLOAD {
                return Some(finish(ctx, None));
            }
            if !*end {
                return Some(Update::none());
            }
            let payload = serde_json::from_slice(read).ok();
            Some(finish(ctx, payload))
        }
        TerminalEvent::DataError { .. } => {
            ctx.state
                .drag_and_drop
                .workspace_in
                .as_ref()?
                .read
                .as_ref()?;
            Some(finish(ctx, None))
        }
        _ => None,
    }
}

/// Tell the source whether the workspace may come here.
fn answer(ctx: &mut Context<AppRoot>) {
    let operation = if may_take(&ctx.state) {
        DropOperation::Move
    } else {
        DropOperation::None
    };
    ctx.host_drag_and_drop().send(&ProgramCommand::DropStatus {
        operation,
        mimes: Some(vec![Arc::from(WORKSPACE_MIME)]),
    });
}

/// Whether this window can take a workspace in.
fn may_take(state: &State) -> bool {
    state.current().session_attached
        && state.is_controller()
        && !state.scratch_visible
        && state.popup.is_none()
}

/// The drop's payload has been read, or could not be: ask for the workspace it names, and end the
/// drop.
fn finish(ctx: &mut Context<AppRoot>, payload: Option<Payload>) -> Update {
    ctx.state.drag_and_drop.workspace_in = None;
    let taken = payload.is_some_and(|payload| take(ctx, &payload));
    let operation = if taken {
        DropOperation::Move
    } else {
        DropOperation::None
    };
    ctx.host_drag_and_drop()
        .send(&ProgramCommand::FinishDrop { operation });
    Update::full()
}

/// Ask the session server for the workspace `payload` names. Dropped back on the window it came
/// from, it simply stays.
fn take(ctx: &mut Context<AppRoot>, payload: &Payload) -> bool {
    let state = &ctx.state;
    let attachment = state.current();
    if !may_take(state) || attachment.session_instance.as_ref() != Some(&payload.session) {
        return false;
    }
    if payload.window == state.desktop_window {
        return true;
    }
    let Some(client) = attachment.session_client.clone() else {
        return false;
    };
    crate::ops::session::flush_layout_commit(ctx);
    client.claim_workspace(payload.slot, payload.window);
    ctx.state.drag_and_drop.claimed = Some((payload.slot, std::time::Instant::now()));
    true
}

/// Repairs, after every message: go to a workspace this window asked for once it is here, and off
/// the active workspace when another window has taken it.
pub(crate) fn follow_workspaces(ctx: &mut Context<AppRoot>) {
    if let Some((slot, asked)) = ctx.state.drag_and_drop.claimed {
        if ctx.state.shows_workspace(slot) {
            ctx.state.drag_and_drop.claimed = None;
            crate::ops::focus::switch_workspace(&mut ctx.state, slot);
            crate::ops::focus::request_current_pane_focus(ctx);
        } else if asked.elapsed() > CLAIM_WAIT {
            ctx.state.drag_and_drop.claimed = None;
        }
    }
    let state = &ctx.state;
    let attachment = state.current();
    // A window that is still opening goes to the workspace it was opened for.
    let opening = state.desktop_window.is_some() && !state.window_showed_panes;
    if !attachment.session_attached
        || !state.is_controller()
        || opening
        || state.shows_workspace(attachment.active_workspace)
    {
        return;
    }
    let shown = |slot: &usize| state.shows_workspace(*slot);
    let populated = |slot: &usize| attachment.workspaces[*slot].visible_count() > 0;
    let all = 0..attachment.workspaces.len();
    let next = all
        .clone()
        .filter(shown)
        .find(populated)
        .or_else(|| all.clone().find(shown));
    if let Some(slot) = next {
        crate::ops::focus::switch_workspace(&mut ctx.state, slot);
        crate::ops::focus::request_current_pane_focus(ctx);
    }
}
