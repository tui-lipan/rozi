//! A single trusted local executable owned by the window, outside the session and its IPC.

use std::{
    cell::Cell,
    io::{self, BufReader},
    path::Path,
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Duration,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use tui_lipan::prelude::*;

use crate::{
    AppRoot, Msg,
    msg::NativeAppEvent,
    platform::command::{CommandGroup, configure_command_group, kill_on_supervisor_death},
};

pub(crate) mod wire;
use wire::{Input, Screen};

pub(crate) struct Display {
    pub screen: Screen,
    pub images: Vec<Arc<[u8]>>,
}

impl Display {
    // All parsing, pixel checks and encoding happen on the stdout thread.
    fn decode(mut screen: Screen) -> io::Result<Self> {
        let mut budget = wire::MAX_PIXELS;
        let mut images = Vec::new();
        for picture in &mut screen.pictures {
            let width = u32::from(picture.columns) * wire::CELL_W;
            let height = u32::from(picture.rows) * wire::CELL_H;
            let count = (width as usize).saturating_mul(height as usize);
            if count == 0
                || count > budget
                || images.len() >= 32
                || picture
                    .x
                    .checked_add(picture.columns)
                    .is_none_or(|x| x > screen.columns)
                || picture
                    .y
                    .checked_add(picture.rows)
                    .is_none_or(|y| y > screen.rows)
            {
                return Err(io::Error::other("invalid app image dimensions"));
            }
            budget -= count;
            let pixels = STANDARD
                .decode(std::mem::take(&mut picture.rgba))
                .map_err(io::Error::other)?;
            if pixels.len() != count * 4 {
                return Err(io::Error::other("invalid app image data"));
            }
            let mut bytes = Vec::new();
            let mut encoder = png::Encoder::new(&mut bytes, width, height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_compression(png::Compression::Fastest);
            encoder.write_header()?.write_image_data(&pixels)?;
            images.push(bytes.into());
        }
        Ok(Self { screen, images })
    }
}

// One outstanding wake, even if the child paints faster than the desktop.
type Mailbox = Arc<Mutex<Option<io::Result<Option<Display>>>>>;

pub(crate) struct Slot {
    child: Child,
    group: Option<CommandGroup>,
    pub name: String,
    pub input: mpsc::SyncSender<Input>,
    size: Cell<(u16, u16)>,
    pending: Mailbox,
    pub display: Option<Arc<Display>>,
    pub revision: u64,
}

impl Drop for Slot {
    fn drop(&mut self) {
        // Also interrupts blocked pipe workers if the app stops reading or writing.
        if let Some(group) = self.group.take() {
            group.terminate(&mut self.child);
        }
    }
}

impl Slot {
    pub fn resize(&self, columns: u16, rows: u16) {
        if self.size.get() != (columns, rows)
            && self.input.try_send(Input::Resize(columns, rows)).is_ok()
        {
            self.size.set((columns, rows));
        }
    }
}

pub(crate) fn start(ctx: &mut Context<AppRoot>, path: &Path) -> Update {
    match launch(path, ctx) {
        Ok(update) => update.merge(watch_exit(ctx)),
        Err(error) => {
            ctx.state.native_pane = false;
            crate::pane::pty_events::notify_error(
                ctx,
                "Could not launch native app",
                error.to_string(),
            )
            .update()
        }
    }
}

fn launch(path: &Path, ctx: &mut Context<AppRoot>) -> io::Result<Update> {
    let mut command = Command::new(path);
    command
        .arg(wire::ARG)
        .env_remove(crate::pane::TERMINAL_MARKER_ENV)
        .env_remove(tui_lipan::program_resume::TOKEN_ENV)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    configure_command_group(&mut command);
    kill_on_supervisor_death(&mut command);
    let mut child = command.spawn()?;
    let group = CommandGroup::new(&child).inspect_err(|_| {
        let _ = child.kill();
        let _ = child.wait();
    })?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    let mut stdout = BufReader::new(child.stdout.take().expect("piped stdout"));
    let (input, events) = mpsc::sync_channel(128);
    let pending = Mailbox::default();
    let slot = Slot {
        child,
        group: Some(group),
        name: path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into(),
        input,
        size: Cell::default(),
        pending: pending.clone(),
        display: None,
        revision: 0,
    };
    thread::Builder::new()
        .name("native-app-input".into())
        .spawn(move || {
            for event in events {
                if wire::write(&mut stdin, &event).is_err() {
                    break;
                }
            }
        })?;
    ctx.state.native_app = Some(slot);
    sync_focus(ctx);
    Ok(Update::command_only(ctx.link().command(move |link| {
        loop {
            let next =
                wire::read(&mut stdout).and_then(|frame| frame.map(Display::decode).transpose());
            let ended = !matches!(next, Ok(Some(_)));
            if pending.lock().unwrap().replace(next).is_none() {
                link.send(Msg::NativeApp(NativeAppEvent::Frame));
            }
            if ended {
                break;
            }
        }
    })))
}

pub(crate) fn sync_focus(ctx: &Context<AppRoot>) {
    if let Some(app) = &ctx.state.native_app {
        let focused = ctx.state.native_pane_focused && ctx.state.window_focused;
        let _ = app.input.try_send(Input::Focus(focused));
    }
}

// A program can exit while a background command still holds its stdout open.
fn watch_exit(ctx: &Context<AppRoot>) -> Update {
    Update::command_only(
        ctx.link()
            .command_after(Duration::from_millis(250), |link| {
                link.send(Msg::NativeApp(NativeAppEvent::CheckExit));
            }),
    )
}

pub(crate) fn handle(ctx: &mut Context<AppRoot>, event: NativeAppEvent) -> Update {
    let Some(slot) = &mut ctx.state.native_app else {
        return Update::none();
    };
    let next = match event {
        NativeAppEvent::Frame => {
            let Some(frame) = slot.pending.lock().unwrap().take() else {
                return Update::none();
            };
            frame
        }
        NativeAppEvent::CheckExit => {
            let Some(group) = &slot.group else {
                return Update::none();
            };
            let status = match group.reap_if_exited(&mut slot.child) {
                Ok(None) => return watch_exit(ctx),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => return watch_exit(ctx),
                result => result,
            };
            // The group was contained before the direct child was reaped. Drop must
            // never signal that group again now its id is free to be reused.
            slot.group = None;
            status.map(|_| None)
        }
    };
    if let Ok(Some(display)) = next {
        slot.display = Some(Arc::new(display));
        slot.revision = slot.revision.wrapping_add(1);
        return if ctx.state.native_pane_width(ctx.viewport()) == 0 {
            Update::none()
        } else {
            Update::render()
        };
    }
    let started = slot.display.is_some();
    ctx.state.native_app = None;
    ctx.state.native_pane = false;
    if ctx.state.native_pane_focused {
        ctx.state.native_pane_focused = false;
        crate::ops::focus::request_current_pane_focus(ctx);
    }
    if let Err(error) = next {
        crate::pane::pty_events::notify_error(ctx, "Native app closed", error.to_string());
    } else if !started {
        crate::pane::pty_events::notify_error(
            ctx,
            "Native app closed",
            "The program exited without sending a frame.",
        );
    }
    Update::full()
}
