//! Copy this helper and wire.rs into an application. No Rozi dependency is needed.

use std::{
    io,
    sync::{Arc, mpsc},
    thread,
    time::Instant,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use tui_lipan::{
    core::event::MouseButton,
    host::*,
    prelude::{App, Component, KeyBinding, KeyCode},
};

use super::wire::*;

type AppResult = std::result::Result<(), Box<dyn std::error::Error>>;

enum Event {
    Wake,
    Input(Input),
    Closed,
}

pub fn run<C: Component + 'static>(app: App, component: C, props: C::Properties) -> AppResult {
    if std::env::args().nth(1).as_deref() != Some(ARG) {
        app.mount_with_props(component, props).run()?;
        return Ok(());
    }

    // Only the reader touches stdin. Wakeups can coalesce with input already waiting.
    let (wake, events) = mpsc::sync_channel(128);
    let sender = wake.clone();
    thread::spawn(move || {
        let mut input = io::stdin().lock();
        while let Ok(Some(message)) = read::<Input>(&mut input) {
            if sender.send(Event::Input(message)).is_err() {
                return;
            }
        }
        let _ = sender.send(Event::Closed);
    });
    // The shell initially owns focus. A hidden app can receive focus updates
    // before the first window large enough to give it a viewport.
    let mut focused = false;
    let (columns, rows) = loop {
        match events.recv()? {
            Event::Input(Input::Resize(w, h)) => break (w, h),
            Event::Input(Input::Focus(value)) => focused = value,
            Event::Closed => return Ok(()),
            _ => {}
        }
    };
    let cell = PixelSize {
        width: CELL_W,
        height: CELL_H,
    };
    let profile = HostProfile::new(columns, rows, cell);
    let mut host = HostedApp::new(app, component, props, profile, ())?;
    host.dispatch(HostEvent::Focus(focused));
    host.set_waker(Arc::new(move || {
        let _ = wake.try_send(Event::Wake);
    }));
    let mut output = io::BufWriter::new(io::stdout().lock());
    loop {
        let event = match host.advance()? {
            Wait::Exit => return Ok(()),
            Wait::Now => {
                if let Some(frame) = host.frame()? {
                    let generation = frame.generation;
                    write(&mut output, &capture(&frame))?;
                    host.presented(generation, PresentOutcome::Presented);
                }
                events.try_recv().ok()
            }
            Wait::Until(time) => events
                .recv_timeout(time.saturating_duration_since(Instant::now()))
                .ok(),
            Wait::Idle => Some(events.recv()?),
        };
        match event {
            Some(Event::Closed) => return Ok(()),
            Some(Event::Input(message)) => {
                if let Some(event) = translate(message) {
                    host.dispatch(event);
                }
            }
            Some(Event::Wake) | None => {}
        }
    }
}

fn translate(message: Input) -> Option<HostEvent> {
    Some(match message {
        Input::Resize(w, h) => HostEvent::Resize(HostSize::new(w, h)),
        Input::Focus(focused) => HostEvent::Focus(focused),
        Input::Key { binding, character } => {
            let mut key = binding
                .parse::<KeyBinding>()
                .ok()?
                .key_events()
                .ok()?
                .pop()?;
            if let Some(ch) = character {
                key.code = KeyCode::Char(ch);
            }
            HostEvent::Key(key)
        }
        Input::Move(x, y) => HostEvent::Pointer(HostPointer::new(HostPointerKind::Moved, x, y)),
        Input::Button { down, x, y } => {
            let kind = if down {
                HostPointerKind::Down(MouseButton::Left)
            } else {
                HostPointerKind::Up(MouseButton::Left)
            };
            HostEvent::Pointer(HostPointer::new(kind, x, y))
        }
        Input::Scroll { x, y, dx, dy } => HostEvent::Scroll(HostScroll::new(
            ScrollDelta::Pixels {
                x: f64::from(dx) * f64::from(CELL_W),
                y: f64::from(dy) * f64::from(CELL_H),
            },
            x,
            y,
        )),
    })
}

fn capture(frame: &PresentationFrame<'_>) -> Screen {
    // HostProfile::new asks for one composited surface.
    let surface = &frame.surfaces[0];
    let mut runs = Vec::<Run>::new();
    for (y, row) in surface.cells.rows().enumerate() {
        for (x, cell) in row.enumerate() {
            if cell.is_continuation() {
                continue;
            }
            let (x, y) = (x as u16, y as u16);
            let mods = cell.modifiers();
            let cursor = frame.cursor.is_some_and(|c| (c.column, c.row) == (x, y));
            let ink = Ink {
                fg: cell.fg(),
                bg: cell.bg(),
                bold: mods.bold,
                dim: mods.dim,
                italic: mods.italic,
                underline: mods.underline.is_some(),
                reverse: mods.reverse ^ cursor,
                strike: mods.strikethrough,
            };
            if runs.last().is_none_or(|run| run.y != y || run.ink != ink) {
                runs.push(Run {
                    x,
                    y,
                    ink,
                    text: String::new(),
                });
            }
            let text = &mut runs.last_mut().unwrap().text;
            if mods.hidden {
                text.extend(std::iter::repeat_n(' ', usize::from(cell.width())));
            } else {
                text.push_str(cell.symbol());
            }
        }
    }
    let mut screen = Screen {
        columns: surface.cells.width(),
        rows: surface.cells.height(),
        runs,
        pictures: Vec::new(),
    };
    let mut budget = MAX_PIXELS;
    for placement in surface.images.placements() {
        let Some(source) = surface.images.source(placement.source) else {
            continue;
        };
        let Some(pixels) = source.pixels() else {
            continue;
        };
        for visible in surface.images.region(placement.visible) {
            if screen.pictures.len() >= 32 {
                return screen;
            }
            if let Some(picture) = crop(placement, *visible, &pixels, &mut budget) {
                screen.pictures.push(picture);
            }
        }
    }
    screen
}

// Resample just the visible source crop. Pad partial cells with transparent pixels.
fn crop(
    place: &ImagePlacement,
    rect: PixelRect,
    pixels: &ImagePixels<'_>,
    budget: &mut usize,
) -> Option<Picture> {
    let (left, top) = (rect.x as u32, rect.y as u32);
    let (x, y) = (left / CELL_W, top / CELL_H);
    let columns = (left % CELL_W + rect.width).div_ceil(CELL_W);
    let rows = (top % CELL_H + rect.height).div_ceil(CELL_H);
    let width = columns * CELL_W;
    let count = width as usize * (rows * CELL_H) as usize;
    *budget = budget.checked_sub(count)?;
    let mut data = vec![0; count * 4];
    let (dest, src) = (place.dest, place.source_rect);
    for dy in top..top + rect.height {
        let sy = src.y as usize
            + (dy as i32 - dest.y) as usize * src.height as usize / dest.height as usize;
        for dx in left..left + rect.width {
            let sx = src.x as usize
                + (dx as i32 - dest.x) as usize * src.width as usize / dest.width as usize;
            let source = sy * pixels.stride() + sx * 4;
            let target = ((dy - y * CELL_H) * width + dx - x * CELL_W) as usize * 4;
            data[target..target + 4].copy_from_slice(pixels.data().get(source..source + 4)?);
        }
    }
    Some(Picture {
        x: x as u16,
        y: y as u16,
        columns: columns as u16,
        rows: rows as u16,
        rgba: STANDARD.encode(data),
    })
}
