//! Dragging a pane from one desktop window to another.
//!
//! A tiled or floating pane dragged past the edge of its window becomes a drag the platform carries,
//! so it can cross into another window, which the pointer could not reach otherwise. A window of
//! the same session that it is dropped on takes it in at the drop point. Dropped anywhere else, it
//! tears off into a window of its own, as releasing it outside the window always has.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tui_lipan::dnd::{
    DataStreamWriter, DataTarget, DragImageFormat, DropOperation, DropOperations, HostEvent,
    ProgramCommand, TerminalEvent,
};
use tui_lipan::prelude::*;

use crate::AppRoot;
use crate::pane::id::PaneId;
use crate::session::protocol::SessionInstanceId;
use crate::state::{PaneIn, PaneOut, State};

/// The type a dragged pane is offered as. Only rozi windows take it.
pub(crate) const PANE_MIME: &str = "application/x-rozi-pane";

/// The most a pane payload may hold; anything longer is not one of ours.
const MAX_PAYLOAD: usize = 4096;

/// Which pane a drag carries.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Payload {
    session: SessionInstanceId,
    pane: PaneId,
    generation: u64,
}

/// Whether panes can be dragged between windows here.
pub(crate) fn available(ctx: &Context<AppRoot>) -> bool {
    ctx.host().supports_windows() && ctx.host_drag_and_drop().supported()
}

/// Hand pane `id`, which the pointer just dragged past the window's edge, to the platform.
///
/// Does nothing while the pane is already out, or when it cannot leave this window.
pub(crate) fn start(ctx: &mut Context<AppRoot>, id: PaneId) {
    if ctx.state.drag_and_drop.pane_out.is_some() || ctx.state.scratch_visible || !available(ctx) {
        return;
    }
    let Some(payload) = payload(&ctx.state, id) else {
        return;
    };
    let Ok(payload) = serde_json::to_vec(&payload) else {
        return;
    };
    let image = image(&ctx.state, id);
    let host = ctx.host_drag_and_drop();
    host.send(&ProgramCommand::Offer {
        operations: DropOperations::MOVE,
        mimes: vec![Arc::from(PANE_MIME)],
    });
    let mut out = Vec::new();
    stream(
        &ProgramCommand::PresentData {
            mime_index: 0,
            bytes: Vec::new(),
            end: true,
        },
        &payload,
        &mut out,
    );
    if let Some((format, bytes)) = image {
        stream(
            &ProgramCommand::PresentImage {
                image: 1,
                format,
                width: 1,
                height: 1,
                opacity: 1024,
                bytes: Vec::new(),
                end: true,
            },
            &bytes,
            &mut out,
        );
    }
    host.send_encoded(&out);
    host.send(&ProgramCommand::StartDrag);
    ctx.state.drag_and_drop.pane_out = Some(PaneOut {
        pane_id: id,
        started: false,
        failed: false,
    });
}

/// The widest and tallest a pane's picture beside the pointer is drawn, in pixels.
const PICTURE_SIZE: (u16, u16) = (480, 360);

/// What shows beside the pointer while pane `id` is dragged: a small picture of its screen, or its
/// title when that cannot be drawn.
fn image(state: &State, id: PaneId) -> Option<(DragImageFormat, Vec<u8>)> {
    let pane = state
        .active_workspace_ref()
        .panes
        .iter()
        .find(|pane| pane.id == id)?;
    let picture = pane.terminal.with_screen_mut(|screen| {
        let frame = screen.capture_frame();
        let palette = screen.palette();
        let cols = frame.width.max(1);
        let rows = frame.height.max(1);
        // Cells twice as tall as wide, as small as it takes to fit, and never under 2 by 4 pixels.
        let width = (PICTURE_SIZE.0 / cols)
            .min(PICTURE_SIZE.1 / rows / 2)
            .clamp(2, 8);
        let options = tui_lipan::PngOptions {
            cell_width: width,
            cell_height: width * 2,
            scale: 1,
            render_cursor: false,
            default_fg: palette.foreground.unwrap_or(tui_lipan::Color::White),
            default_bg: palette.background.unwrap_or(tui_lipan::Color::Black),
            ansi_palette: palette.ansi,
            ..tui_lipan::PngOptions::default()
        };
        frame.to_png(&options).ok()
    });
    if let Some(png) = picture {
        return Some((DragImageFormat::Png, png));
    }
    let title = pane.titlebar_title(state.current().remote_target.is_some());
    Some((DragImageFormat::Text, title.into_bytes()))
}

fn stream(command: &ProgramCommand, bytes: &[u8], out: &mut Vec<u8>) {
    if let Some(meta) = command.data_meta() {
        let mut writer = DataStreamWriter::new(meta);
        writer.write(bytes, out);
        writer.finish(out);
    }
}

/// What a drag of pane `id` carries, if this window may let it go.
fn payload(state: &State, id: PaneId) -> Option<Payload> {
    let attachment = state.current();
    if !attachment.session_attached || !state.is_controller() {
        return None;
    }
    let pane = state
        .active_workspace_ref()
        .panes
        .iter()
        .find(|pane| pane.id == id && !pane.closing)?;
    Some(Payload {
        session: attachment.session_instance.clone()?,
        pane: id,
        generation: pane.pty_generation,
    })
}

/// The pane the pointer held is going out of this window, or it was not after all: the release
/// came first, and the drag ends as an ordinary one.
pub(crate) fn released(state: &mut State) {
    state.drag_and_drop.pane_out.take_if(|out| !out.started);
}

/// Handle a host event that belongs to a pane drag between windows. `None` when it does not.
pub(crate) fn host_event(ctx: &mut Context<AppRoot>, event: &HostEvent) -> Option<Update> {
    if let Some(update) = source_event(ctx, &event.event) {
        return Some(update);
    }
    target_event(ctx, &event.event)
}

/// The drag of a pane out of this window moved on.
fn source_event(ctx: &mut Context<AppRoot>, event: &TerminalEvent) -> Option<Update> {
    let out = ctx.state.drag_and_drop.pane_out.as_mut()?;
    match event {
        TerminalEvent::DragStarted => {
            out.started = true;
            // The platform has the pointer now: the pane goes back to its slot until a window
            // takes it, and no release comes to end the move.
            crate::ops::resize_move::hand_move_to_platform(ctx);
            Some(Update::full())
        }
        TerminalEvent::DragFailed(_) if !out.started => {
            // The move goes on inside the window, and its release ends it as before. It is not
            // tried again before then.
            out.failed = true;
            Some(Update::none())
        }
        TerminalEvent::DragAccepted { .. }
        | TerminalEvent::DragActionChanged { .. }
        | TerminalEvent::DragDropped
        | TerminalEvent::DragDataRequested { .. } => Some(Update::none()),
        // A drag that was not canceled ended in a window that read the pane and took it.
        TerminalEvent::DragFinished { canceled } => {
            let out = ctx.state.drag_and_drop.pane_out.take()?;
            if *canceled {
                return Some(tear_off(ctx, out.pane_id));
            }
            Some(Update::full())
        }
        _ => None,
    }
}

/// Nothing took the pane: it opens in a window of its own, when it can.
fn tear_off(ctx: &mut Context<AppRoot>, id: PaneId) -> Update {
    if crate::ops::window::can_tear_off_pane(&ctx.state, id) {
        crate::ops::window::tear_off_pane_to_new_window(ctx, id)
    } else {
        Update::full()
    }
}

/// A drag over this window, if it carries a pane.
fn target_event(ctx: &mut Context<AppRoot>, event: &TerminalEvent) -> Option<Update> {
    match event {
        TerminalEvent::DragOver {
            position,
            mimes: Some(mimes),
            ..
        } => {
            let index = mimes.iter().position(|mime| &**mime == PANE_MIME);
            let Some(index) = index.and_then(|index| u32::try_from(index + 1).ok()) else {
                ctx.state.drag_and_drop.pane_in = None;
                return None;
            };
            ctx.state.drag_and_drop.pane_in = Some(PaneIn {
                mime_index: index,
                ..PaneIn::default()
            });
            hover(ctx, position.cell_x, position.cell_y);
            Some(Update::full())
        }
        TerminalEvent::DragOver { position, .. } if ctx.state.drag_and_drop.pane_in.is_some() => {
            hover(ctx, position.cell_x, position.cell_y);
            Some(Update::full())
        }
        TerminalEvent::DragLeave => {
            ctx.state.drag_and_drop.pane_in.take()?;
            Some(Update::full())
        }
        TerminalEvent::Drop { position, .. } => {
            let pane_in = ctx.state.drag_and_drop.pane_in.as_mut()?;
            pane_in.x = cell(position.cell_x);
            pane_in.y = cell(position.cell_y);
            pane_in.read = Some(Vec::new());
            pane_in.drop_rect = None;
            let index = pane_in.mime_index;
            ctx.host_drag_and_drop()
                .send(&ProgramCommand::RequestData(DataTarget::Mime { index }));
            Some(Update::none())
        }
        TerminalEvent::Data { bytes, end, .. } => {
            let pane_in = ctx.state.drag_and_drop.pane_in.as_mut()?;
            let read = pane_in.read.as_mut()?;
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
            ctx.state.drag_and_drop.pane_in.as_ref()?.read.as_ref()?;
            Some(finish(ctx, None))
        }
        _ => None,
    }
}

fn cell(value: u32) -> u16 {
    u16::try_from(value).unwrap_or(u16::MAX)
}

/// Tell the source whether the pane may land here.
fn hover(ctx: &mut Context<AppRoot>, x: u32, y: u32) {
    let Some(pane_in) = ctx.state.drag_and_drop.pane_in.as_mut() else {
        return;
    };
    pane_in.x = cell(x);
    pane_in.y = cell(y);
    let operation = if may_take(&ctx.state) {
        DropOperation::Move
    } else {
        DropOperation::None
    };
    preview(ctx, operation == DropOperation::Move);
    ctx.host_drag_and_drop().send(&ProgramCommand::DropStatus {
        operation,
        mimes: Some(vec![Arc::from(PANE_MIME)]),
    });
}

/// A pane id no pane has: the stand-in measuring where a pane from another window would land.
const STAND_IN: PaneId = PaneId::MAX - 1;

/// Outline where the pane over this window would land, when the user asked for drop outlines.
fn preview(ctx: &mut Context<AppRoot>, may_take: bool) {
    let viewport = ctx.viewport();
    let state = &mut ctx.state;
    let Some(pane_in) = state.drag_and_drop.pane_in.as_mut() else {
        return;
    };
    if !may_take || !state.config.pane.drop_preview {
        pane_in.drop_rect = None;
        return;
    }
    let (x, y) = (pane_in.x, pane_in.y);
    let stand_in = pane_in.stand_in.take().map_or_else(
        || crate::state::Pane::new_local(STAND_IN, 0, tui_lipan::FloatRect::default()),
        |pane| *pane,
    );
    let (rect, stand_in) =
        crate::ops::resize_move::incoming_drop_preview(state, stand_in, x, y, viewport);
    if let Some(pane_in) = state.drag_and_drop.pane_in.as_mut() {
        pane_in.drop_rect = rect;
        pane_in.stand_in = Some(Box::new(stand_in));
    }
}

/// Whether this window can take a pane into what it shows now.
fn may_take(state: &State) -> bool {
    let attachment = state.current();
    attachment.session_attached
        && state.is_controller()
        && !state.scratch_visible
        && state.popup.is_none()
}

/// The drop's payload has been read, or could not be: take the pane it names, and end the drop.
fn finish(ctx: &mut Context<AppRoot>, payload: Option<Payload>) -> Update {
    let pane_in = ctx.state.drag_and_drop.pane_in.take();
    let taken = match (payload, pane_in) {
        (Some(payload), Some(pane_in)) => take(ctx, &payload, pane_in.x, pane_in.y),
        _ => false,
    };
    let operation = if taken {
        DropOperation::Move
    } else {
        DropOperation::None
    };
    ctx.host_drag_and_drop()
        .send(&ProgramCommand::FinishDrop { operation });
    Update::full()
}

/// Move the pane `payload` names into the workspace this window shows, at root cell `(x, y)`.
fn take(ctx: &mut Context<AppRoot>, payload: &Payload, x: u16, y: u16) -> bool {
    if !may_take(&ctx.state)
        || ctx.state.current().session_instance.as_ref() != Some(&payload.session)
    {
        return false;
    }
    let Some(source) = ctx.state.current().workspaces.iter().position(|workspace| {
        workspace.panes.iter().any(|pane| {
            pane.id == payload.pane && !pane.closing && pane.pty_generation == payload.generation
        })
    }) else {
        return false;
    };
    let target = ctx.state.current().active_workspace;
    if !ctx.state.take_workspace(target) {
        return false;
    }
    crate::ops::resize_move::finish_shared_pointer_gesture(ctx);
    if source != target
        && !crate::ops::focus::transfer_pane(&mut ctx.state, payload.pane, source, target)
    {
        return false;
    }
    crate::ops::resize_move::place_dropped_pane(ctx, payload.pane, x, y);
    crate::ops::focus::focus_pane(&mut ctx.state, payload.pane);
    crate::ops::focus::request_pane_focus(ctx, payload.pane);
    true
}
