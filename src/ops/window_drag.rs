//! Dragging a pane from one desktop window to another.
//!
//! A tiled or floating pane dragged past the edge of its window becomes a drag the platform carries,
//! so it can cross into another window, which the pointer could not reach otherwise. A window of
//! the same session that it is dropped on takes it in at the drop point. Dropped anywhere else, it
//! tears off into a window of its own at the pointer, as releasing it outside the window always
//! has. Esc puts it back.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tui_lipan::FloatRect;
use tui_lipan::dnd::{
    DataStreamWriter, DataTarget, DragImageFormat, DragPosition, DropOperation, DropOperations,
    HostEvent, ProgramCommand, TerminalEvent,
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
    /// The size of the pane's picture beside the pointer, in pixels, so the window it lands in
    /// can start it from there.
    #[serde(default)]
    picture: Option<(u32, u32)>,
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
    let Some(mut payload) = payload(&ctx.state, id) else {
        return;
    };
    let image = image(&ctx.state, id);
    let picture = image.as_ref().and_then(|(_, _, size)| *size);
    payload.picture = picture;
    let Ok(payload) = serde_json::to_vec(&payload) else {
        return;
    };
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
    ctx.state.drag_and_drop.leaving = None;
    if let Some((format, bytes, _)) = image {
        if format == DragImageFormat::Png {
            ctx.state.drag_and_drop.leaving = Some(crate::state::Leaving {
                pane_id: id,
                png: std::sync::Arc::from(bytes.as_slice()),
                drag_rect: tui_lipan::FloatRect::default(),
                floating: false,
            });
        }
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
        away: false,
        picture,
        leave_to: None,
        failed: false,
    });
}

/// The widest and tallest a pane's picture beside the pointer is drawn, in pixels.
const PICTURE_SIZE: (u16, u16) = (480, 360);

/// A drag image: its format, its bytes, and its size in pixels when it is a picture.
type Picture = (DragImageFormat, Vec<u8>, Option<(u32, u32)>);

/// How wide the frame around a pane's picture is, in pixels.
const PICTURE_BORDER: u32 = 2;

/// What shows beside the pointer while pane `id` is dragged: a small framed picture of its screen,
/// with its size in pixels, or its title when that cannot be drawn.
fn image(state: &State, id: PaneId) -> Option<Picture> {
    let pane = state
        .active_workspace_ref()
        .panes
        .iter()
        .find(|pane| pane.id == id)?;
    let (cols, rows) = pane.terminal.with_screen_mut(|screen| {
        let frame = screen.capture_frame();
        (frame.width.max(1), frame.height.max(1))
    });
    // Cells twice as tall as wide, as small as it takes to fit, and never under 2 by 4 pixels.
    let width = (PICTURE_SIZE.0 / cols)
        .min(PICTURE_SIZE.1 / rows / 2)
        .clamp(2, 8);
    let picture = screen_png(pane, width);
    let border = state
        .theme
        .border_active
        .to_rgb()
        .unwrap_or((255, 255, 255));
    if let Some((png, size)) = picture.and_then(|png| framed(&png, border)) {
        return Some((DragImageFormat::Png, png, Some(size)));
    }
    let title = pane.titlebar_title(state.current().remote_target.is_some());
    Some((DragImageFormat::Text, title.into_bytes(), None))
}

/// Pane `pane`'s screen as PNG, `cell_width` pixels to a cell and twice that tall.
pub(crate) fn screen_png(pane: &crate::state::Pane, cell_width: u16) -> Option<Vec<u8>> {
    pane.terminal.with_screen_mut(|screen| {
        let frame = screen.capture_frame();
        let palette = screen.palette();
        let options = tui_lipan::PngOptions {
            cell_width,
            cell_height: cell_width * 2,
            scale: 1,
            render_cursor: false,
            default_fg: palette.foreground.unwrap_or(tui_lipan::Color::White),
            default_bg: palette.background.unwrap_or(tui_lipan::Color::Black),
            ansi_palette: palette.ansi,
            ..tui_lipan::PngOptions::default()
        };
        frame.to_png(&options).ok()
    })
}

/// An RGBA picture, row by row.
pub(crate) struct Pixels {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl Pixels {
    /// A `width` by `height` picture filled with `color`.
    pub(crate) fn filled(width: u32, height: u32, color: (u8, u8, u8)) -> Self {
        let pixel = [color.0, color.1, color.2, 255];
        Self {
            width,
            height,
            rgba: pixel.repeat((width * height) as usize),
        }
    }

    pub(crate) fn decode(png: &[u8]) -> Option<Self> {
        let mut decoder = png::Decoder::new(std::io::Cursor::new(png));
        decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
        let mut reader = decoder.read_info().ok()?;
        let mut pixels = vec![0; reader.output_buffer_size()?];
        let info = reader.next_frame(&mut pixels).ok()?;
        let rgba = match info.color_type {
            png::ColorType::Rgba => pixels,
            png::ColorType::Rgb => pixels
                .chunks_exact(3)
                .flat_map(|rgb| [rgb[0], rgb[1], rgb[2], 255])
                .collect(),
            _ => return None,
        };
        Some(Self {
            width: info.width,
            height: info.height,
            rgba,
        })
    }

    pub(crate) fn encode(&self) -> Option<Vec<u8>> {
        let mut encoded = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut encoded, self.width, self.height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().ok()?;
            writer.write_image_data(&self.rgba).ok()?;
        }
        Some(encoded)
    }

    /// Fill the rectangle at `(x, y)`, `w` by `h`, with `color`, clipped to the picture.
    pub(crate) fn fill(&mut self, x: u32, y: u32, w: u32, h: u32, color: (u8, u8, u8)) {
        for row in y..(y + h).min(self.height) {
            for col in x..(x + w).min(self.width) {
                let at = ((row * self.width + col) * 4) as usize;
                self.rgba[at..at + 4].copy_from_slice(&[color.0, color.1, color.2, 255]);
            }
        }
    }

    /// An outline `thickness` pixels wide just inside the rectangle at `(x, y)`, `w` by `h`.
    pub(crate) fn outline(
        &mut self,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        thickness: u32,
        color: (u8, u8, u8),
    ) {
        let t = thickness.min(w).min(h);
        self.fill(x, y, w, t, color);
        self.fill(x, (y + h).saturating_sub(t), w, t, color);
        self.fill(x, y, t, h, color);
        self.fill((x + w).saturating_sub(t), y, t, h, color);
    }

    /// Draw `other` with its top-left at `(x, y)`, cut to the `w` by `h` box there.
    pub(crate) fn draw(&mut self, other: &Self, x: u32, y: u32, w: u32, h: u32) {
        let w = w.min(other.width);
        let h = h.min(other.height);
        for row in 0..h {
            let (dy, sy) = (y + row, row);
            if dy >= self.height {
                break;
            }
            let cols = w.min(self.width.saturating_sub(x));
            let src = ((sy * other.width) * 4) as usize;
            let dst = ((dy * self.width + x) * 4) as usize;
            let len = (cols * 4) as usize;
            self.rgba[dst..dst + len].copy_from_slice(&other.rgba[src..src + len]);
        }
    }
}

/// `png` inside a frame of `color`, [`PICTURE_BORDER`] pixels wide, with its new size.
pub(crate) fn framed(png: &[u8], color: (u8, u8, u8)) -> Option<(Vec<u8>, (u32, u32))> {
    let inner = Pixels::decode(png)?;
    let (outer_w, outer_h) = (
        inner.width + PICTURE_BORDER * 2,
        inner.height + PICTURE_BORDER * 2,
    );
    let mut out = Pixels::filled(outer_w, outer_h, color);
    out.draw(
        &inner,
        PICTURE_BORDER,
        PICTURE_BORDER,
        inner.width,
        inner.height,
    );
    Some((out.encode()?, (outer_w, outer_h)))
}

pub(crate) fn stream(command: &ProgramCommand, bytes: &[u8], out: &mut Vec<u8>) {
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
        .find(|pane| pane.id == id && !pane.closing && pane.linked.is_none())?;
    Some(Payload {
        session: attachment.session_instance.clone()?,
        pane: id,
        generation: pane.pty_generation,
        picture: None,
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
            out.away = true;
            let (id, picture) = (out.pane_id, out.picture);
            leave(ctx, id, picture);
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
        // Dropped where nothing took it, the pane tears off; Esc puts it back. Otherwise a window
        // read the pane and took it.
        TerminalEvent::DragFinished { operation, .. } => {
            let out = ctx.state.drag_and_drop.pane_out.take()?;
            if *operation == Some(DropOperation::None) {
                return Some(tear_off(ctx, out.pane_id));
            }
            Some(Update::full())
        }
        _ => None,
    }
}

/// How long a pane takes to shrink into the picture of it the pointer carries away.
pub(crate) const LEAVE: TransitionConfig = TransitionConfig {
    duration: std::time::Duration::from_millis(180),
    easing: tui_lipan::animation::Easing::EaseOutQuad,
};

/// The key of pane `id`'s progress shrinking into its picture.
pub(crate) fn leave_key(id: PaneId) -> String {
    format!("rozi-pane-leave-{id}")
}

/// Pane `id` has gone with the platform: start it shrinking into its picture, which shows with its
/// top-left corner at the pointer.
fn leave(ctx: &mut Context<AppRoot>, id: PaneId, picture: Option<(u32, u32)>) {
    let session = ctx.state.moving_pane.filter(|session| session.id == id);
    if let (Some(session), Some(leaving)) = (session, ctx.state.drag_and_drop.leaving.as_mut()) {
        leaving.drag_rect = session.drag_rect;
        leaving.floating = session.was_floating;
    }
    let pointer = session.map(|session| (session.pointer_x, session.pointer_y));
    let (Some((x, y)), Some((width, height)), Some(cell)) = (pointer, picture, ctx.cell_size())
    else {
        return;
    };
    if cell.width == 0 || cell.height == 0 || !ctx.state.config.animations.enabled {
        return;
    }
    let w = (width as f32 / cell.width as f32).max(1.0);
    let h = (height as f32 / cell.height as f32).max(1.0);
    let viewport = ctx.viewport();
    let (vw, vh) = (f32::from(viewport.w), f32::from(viewport.h));
    let (x, y) = (x as f32, y as f32);
    // Out through the edge the pointer left by, so it is seen to go rather than vanish inside.
    let past = [
        (-x, FloatRect { x: -w, y, w, h }),
        (x - vw, FloatRect { x: vw, y, w, h }),
        (-y, FloatRect { x, y: -h, w, h }),
        (y - vh, FloatRect { x, y: vh, w, h }),
    ];
    let to = past
        .into_iter()
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .map_or(FloatRect { x, y, w, h }, |(_, rect)| rect);
    if let Some(out) = ctx.state.drag_and_drop.pane_out.as_mut() {
        out.leave_to = Some(to);
    }
    ctx.restart_transition_from(leave_key(id), 0.0_f32, 1.0, LEAVE);
}

/// Nothing took the pane: it opens in a window of its own, when it can.
fn tear_off(ctx: &mut Context<AppRoot>, id: PaneId) -> Update {
    if crate::ops::window::can_tear_off_pane(&ctx.state, id) {
        crate::ops::window::tear_off_pane_to_new_window(ctx, id, true)
    } else {
        Update::full()
    }
}

/// A pane or workspace only lands on a window that can take it. Refusing
/// must also withdraw the MIME type, since some hosts use it to decide the drop.
pub(crate) fn answer_window_drag(
    ctx: &Context<AppRoot>,
    mime: &str,
    position: &DragPosition,
    entering_source: bool,
) -> bool {
    let over_window = ctx.cell_size().is_none_or(|cell| {
        let view = ctx.viewport();
        crate::platform::desktop_drop::accepts_position(
            entering_source,
            [position.pixel_x, position.pixel_y],
            [
                u32::from(view.w) * cell.width,
                u32::from(view.h) * cell.height,
            ],
        )
    });
    let accepted = over_window && may_take(&ctx.state);
    let (operation, mimes) = if accepted {
        (DropOperation::Move, vec![Arc::from(mime)])
    } else {
        (DropOperation::None, Vec::new())
    };
    ctx.host_drag_and_drop().send(&ProgramCommand::DropStatus {
        operation,
        mimes: Some(mimes),
    });
    accepted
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
            hover(ctx, position, true);
            Some(Update::full())
        }
        TerminalEvent::DragOver { position, .. } if ctx.state.drag_and_drop.pane_in.is_some() => {
            hover(ctx, position, false);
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
fn hover(ctx: &mut Context<AppRoot>, position: &DragPosition, entering: bool) {
    let Some(pane_in) = ctx.state.drag_and_drop.pane_in.as_mut() else {
        return;
    };
    pane_in.x = cell(position.cell_x);
    pane_in.y = cell(position.cell_y);
    let entering_source = entering && ctx.state.drag_and_drop.pane_out.is_some();
    let accepted = answer_window_drag(ctx, PANE_MIME, position, entering_source);
    preview(ctx, accepted);
}

/// A pane id no pane has: the stand-in measuring where a pane from another window would land.
const STAND_IN: PaneId = PaneId::MAX - 1;

/// Outline where the pane over this window would land, when the user asked for drop outlines.
fn preview(ctx: &mut Context<AppRoot>, may_take: bool) {
    let viewport = ctx.viewport();
    let state = &mut ctx.state;
    // A Spatial canvas takes the pane where it is dropped, so there is no slot to outline.
    let outlines = state.config.pane.drop_preview
        && state.active_workspace_ref().layout_kind != crate::layout::model::LayoutKind::Spatial;
    let Some(pane_in) = state.drag_and_drop.pane_in.as_mut() else {
        return;
    };
    if !may_take || !outlines {
        pane_in.drop_rect = None;
        return;
    }
    let (x, y) = (pane_in.x, pane_in.y);
    // The pane coming back is this window's own, away: measure where it lands without it.
    let away = state.drag_and_drop.away().filter(|id| {
        state
            .active_workspace_ref()
            .panes
            .iter()
            .any(|pane| pane.id == *id && !pane.floating)
    });
    if let Some(id) = away {
        let rect = crate::ops::resize_move::returning_drop_preview(state, id, x, y, viewport);
        if let Some(pane_in) = state.drag_and_drop.pane_in.as_mut() {
            pane_in.drop_rect = rect;
        }
        return;
    }
    let Some(pane_in) = state.drag_and_drop.pane_in.as_mut() else {
        return;
    };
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

/// Whether this window can take a pane or workspace.
pub(crate) fn may_take(state: &State) -> bool {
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
            pane.id == payload.pane
                && pane.linked.is_none()
                && !pane.closing
                && pane.pty_generation == payload.generation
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
    // Dropped back on the window it left, it is here again.
    if let Some(out) = ctx.state.drag_and_drop.pane_out.as_mut()
        && out.pane_id == payload.pane
    {
        out.away = false;
    }
    arrive(ctx, payload, x, y);
    true
}

/// Start pane `payload.pane`, just placed, from the picture of it the pointer carried: its top-left
/// corner at the pointer, `(x, y)`.
fn arrive(ctx: &mut Context<AppRoot>, payload: &Payload, x: u16, y: u16) {
    let (Some((width, height)), Some(cell)) = (payload.picture, ctx.cell_size()) else {
        return;
    };
    if cell.width == 0 || cell.height == 0 {
        return;
    }
    let from = tui_lipan::FloatRect {
        x: f32::from(x),
        y: f32::from(y),
        w: (width as f32 / cell.width as f32).max(1.0),
        h: (height as f32 / cell.height as f32).max(1.0),
    };
    ctx.state
        .drag_and_drop
        .arrival
        .set(Some((payload.pane, from)));
    // Without pane surfaces, the pane's rect transition carries it from there.
    ctx.restart_transition_from(
        format!("rozi-pane-rect-{}", payload.pane),
        from,
        from,
        crate::layout::anim::instant_transition(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pane's picture beside the pointer gets a frame in the border colour, and the size the
    /// window it lands in starts it from counts the frame.
    #[test]
    fn a_pane_picture_is_framed_and_reports_its_framed_size() {
        let mut png = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut png, 3, 2);
            encoder.set_color(png::ColorType::Rgb);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(&[10; 3 * 2 * 3]).unwrap();
        }

        let (framed_png, size) = framed(&png, (200, 100, 50)).expect("framed");

        let border = PICTURE_BORDER;
        assert_eq!(size, (3 + border * 2, 2 + border * 2));
        let mut reader = png::Decoder::new(std::io::Cursor::new(framed_png))
            .read_info()
            .unwrap();
        let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut pixels).unwrap();
        assert_eq!((info.width, info.height), size);
        let at = |x: u32, y: u32| {
            let i = ((y * info.width + x) * 4) as usize;
            pixels[i..i + 4].to_vec()
        };
        assert_eq!(at(0, 0), [200, 100, 50, 255]);
        assert_eq!(at(border, border), [10, 10, 10, 255]);
        assert_eq!(at(info.width - 1, info.height - 1), [200, 100, 50, 255]);
    }

    /// A pane shrinking into its picture as it leaves for another window reports ever smaller
    /// viewports; its program must keep its size.
    #[test]
    fn a_pane_leaving_in_a_drag_keeps_its_programs_size() {
        crate::test_support::on_large_stack(|| {
            let mut backend = tui_lipan::TestBackend::new(AppRoot::default());
            let (client, _rx) = crate::session::client::SessionClient::test_channel();
            let attachment = backend.state_mut().current_mut();
            attachment.session_name = Some("demo".into());
            attachment.session_attached = true;
            attachment.session_client = Some(client);
            backend.state_mut().drag_and_drop.pane_out = Some(PaneOut {
                pane_id: 1,
                started: true,
                away: true,
                picture: None,
                leave_to: None,
                failed: false,
            });
            backend.render();

            backend.dispatch(crate::Msg::PaneResize(1, 5, 3)).unwrap();
            assert!(backend.state().current().pending_resizes.is_empty());

            // Back in place, it resizes as ever.
            backend.state_mut().drag_and_drop.pane_out = None;
            backend.dispatch(crate::Msg::PaneResize(1, 5, 3)).unwrap();
            assert_eq!(backend.state().current().pending_resizes.len(), 1);
        });
    }
}
