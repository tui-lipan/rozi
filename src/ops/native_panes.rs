//! Optional local presentation for a pane that remains an ordinary terminal.
//! The PTY keeps carrying the complete TUI and keyboard input. Only a presented
//! frame may receive high-resolution pointer, scroll and IME events.

use std::collections::HashMap;
use std::io::{self, Write};
use std::net::Shutdown;
use std::sync::{Arc, Mutex, Weak, mpsc};
use std::thread;
use std::time::Duration;

use tui_lipan::host::{PaneFrame, PaneFrameHandle, PaneInput};
use tui_lipan::prelude::*;

use crate::config::InputFrontend;
use crate::platform::ipc::{IpcConnection, ReadinessSet, ReadinessWatcher};
use crate::platform::native_pane::{Listener, endpoint, matches_pty};
use crate::session::protocol::PaneRef;
use crate::state::Pane;
use crate::{AppRoot, Msg};

type Cell = (u16, u16);
// Keep the only strong sender on the socket reader. At EOF even a frame
// still on the screen stops accepting input immediately.
type Writer = Weak<mpsc::SyncSender<PaneInput>>;

struct Delivery {
    frame: Arc<PaneFrame>,
    writer: Writer,
}

struct Mailbox {
    child_pid: u32,
    // None is an empty mailbox, Some(None) withdraws a previous frame at EOF.
    pending: Mutex<Option<Option<Delivery>>>,
}

impl Mailbox {
    fn new(child_pid: u32) -> Self {
        Self {
            child_pid,
            pending: Mutex::new(None),
        }
    }

    fn publish(&self, frame: Delivery, notify: &impl Fn()) {
        let wake = self.pending.lock().unwrap().replace(Some(frame)).is_none();
        if wake {
            notify();
        }
    }
}

struct Slot {
    mailbox: Arc<Mailbox>,
    frame: Option<(PaneFrameHandle, Writer)>,
}

#[derive(Default)]
pub(crate) struct NativePanes {
    worker: Option<Worker>,
    cell: Cell,
    slots: HashMap<PaneRef, Slot>,
}

impl NativePanes {
    pub(crate) fn drain(&mut self) -> Update {
        let mut update = Update::none();
        for slot in self.slots.values_mut() {
            let Some(frame) = slot.mailbox.pending.lock().unwrap().take() else {
                continue;
            };
            match (&slot.frame, frame) {
                (Some((handle, writer)), Some(frame)) if writer.ptr_eq(&frame.writer) => {
                    handle.set(frame.frame);
                    update = update.merge(Update::paint());
                }
                (None, None) => {}
                (_, frame) => {
                    // EOF and a relaunch can coalesce in the same mailbox.
                    // Give each connection a new handle so input follows its frame.
                    slot.frame = frame.map(|delivery| {
                        let handle = PaneFrameHandle::new(delivery.frame);
                        (handle, delivery.writer)
                    });
                    update = Update::full();
                }
            }
        }
        update
    }

    pub(crate) fn has_frames(&self) -> bool {
        self.slots.values().any(|slot| slot.frame.is_some())
    }

    pub(crate) fn frame(ctx: &Context<AppRoot>, pane: &Pane) -> Option<PaneFrameHandle> {
        let state = &ctx.state;
        let id = pane.id;
        let key = PaneRef {
            session_instance: state.current().session_instance.clone()?,
            pane_id: id,
            generation: pane.pty_generation,
        };
        let (handle, writer) = state.native_panes.slots.get(&key)?.frame.as_ref()?;
        let writer = writer.clone();
        let link = ctx.link().clone();
        let hover = state.config.pane.focus_on_hover && state.focused_pane() != Some(id);
        let synchronized = state.active_workspace_ref().synchronized && !pane.floating;
        Some(handle.clone().on_input(move |input| {
            let mods = input.pointer_modifiers();
            let activation = input.is_activation();
            // The terminal input callback fans committed text out to synchronized panes.
            if activation && mods.is_none() && synchronized {
                return false;
            }
            if writer
                .upgrade()
                .is_none_or(|tx| tx.try_send(input).is_err())
            {
                return false;
            }
            if activation {
                link.send(Msg::NativePaneActivity(key.clone(), mods));
            } else if hover && let Some(mods) = mods {
                link.send(Msg::HoverPane(id, mods));
            }
            true
        }))
    }
}

/// Acknowledge input already accepted by the writer. Never replay it to the PTY.
pub(crate) fn activity(ctx: &mut Context<AppRoot>, key: PaneRef, mods: Option<KeyMods>) -> Update {
    if ctx.state.current().session_instance.as_ref() != Some(&key.session_instance)
        || ctx.state.scratch_visible
        || !ctx
            .state
            .current()
            .active_workspace_ref()
            .panes
            .iter()
            .any(|pane| {
                pane.linked.is_none()
                    && pane.id == key.pane_id
                    && pane.pty_generation == key.generation
            })
    {
        return Update::none();
    }
    let acknowledged = crate::ops::focus::acknowledge_pane_input(&mut ctx.state, key.pane_id);
    let hover = if let Some(mods) = mods {
        crate::ops::focus::hover_focus_pane(ctx, key.pane_id, mods)
    } else {
        ctx.state.current_mut().engaged = true;
        Update::none()
    };
    if acknowledged { Update::full() } else { hover }
}

/// Reconcile on layout, attachment, controller and host metric changes. Replacing a
/// slot retires its mailbox too, so no reader can publish to a later incarnation.
pub(crate) fn sync(ctx: &mut Context<AppRoot>) -> Update {
    let Some(link) = ctx.state.command_link.as_ref() else {
        return Update::none();
    };
    let attachment = ctx.state.current();
    let visible = ctx.state.config.input.frontend != InputFrontend::Terminal
        && attachment.session_attached
        && attachment.remote_target.is_none()
        && attachment.remote_host.is_none()
        && !attachment.is_guest_session()
        && !ctx.state.scratch_visible
        && ctx.state.is_controller();
    let mut keys = Vec::new();
    if visible
        && let Some(instance) = &attachment.session_instance
        && let Some(workspace) = attachment.workspaces.get(attachment.active_workspace)
    {
        let fullscreen = workspace.panes.iter().any(|pane| pane.fullscreen);
        for pane in &workspace.panes {
            if pane.terminal_active
                && !pane.opening
                && !pane.closing
                && pane.linked.is_none()
                && !pane.minimized
                && (!fullscreen || pane.fullscreen)
                && pane.terminal.is_ready()
                && let Some(pid) = pane.terminal.child_pid
            {
                keys.push((
                    PaneRef {
                        session_instance: instance.clone(),
                        pane_id: pane.id,
                        generation: pane.pty_generation,
                    },
                    pid,
                ));
            }
        }
    }
    let cell = ctx.cell_size().map_or((10, 20), |size| {
        (
            size.width.clamp(1, 512) as u16,
            size.height.clamp(1, 512) as u16,
        )
    });
    let link = link.clone();
    let panes = &mut ctx.state.native_panes;
    if panes.cell == cell
        && keys.len() == panes.slots.len()
        && keys.iter().all(|(key, pid)| {
            panes
                .slots
                .get(key)
                .is_some_and(|slot| slot.mailbox.child_pid == *pid)
        })
    {
        return Update::none();
    }
    let update = if panes.has_frames() {
        Update::full()
    } else {
        Update::none()
    };
    if panes.cell != cell {
        panes.cell = cell;
        panes.slots.clear();
    }
    panes.slots.retain(|key, slot| {
        keys.iter()
            .any(|(visible, pid)| key == visible && *pid == slot.mailbox.child_pid)
    });
    for (key, pid) in keys {
        panes.slots.entry(key).or_insert_with(|| Slot {
            mailbox: Arc::new(Mailbox::new(pid)),
            frame: None,
        });
    }
    if panes.slots.is_empty() {
        panes.worker = None;
        return update;
    }
    if panes.worker.is_none() {
        panes.worker = Worker::start(move || link.send(Msg::NativePaneUpdated));
    }
    if let Some(worker) = &panes.worker {
        let targets = panes
            .slots
            .iter()
            .map(|(key, slot)| (key.clone(), slot.mailbox.clone()))
            .collect();
        let _ = worker.tx.send(Request::Visible(targets, cell));
    }
    update
}

type Targets = HashMap<PaneRef, Arc<Mailbox>>;

enum Request {
    Visible(Targets, Cell),
    Ready,
    Stop,
}

struct Worker {
    tx: mpsc::Sender<Request>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Worker {
    fn start(notify: impl Fn() + Send + Sync + 'static) -> Option<Self> {
        let (tx, rx) = mpsc::channel();
        let wake = tx.clone();
        let watcher = ReadinessWatcher::start(move || {
            let _ = wake.send(Request::Ready);
        })?;
        let retired = tx.clone();
        let thread = thread::Builder::new()
            .name("rozi-app-panes".into())
            .spawn(move || serve(rx, retired, watcher, Arc::new(notify)))
            .ok()?;
        Some(Self {
            tx,
            thread: Some(thread),
        })
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.tx.send(Request::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Binding {
    token: u64,
    listener: Listener,
    mailbox: Arc<Mailbox>,
    // Only the reader keeps this stream alive. Its cancellation handle dies at EOF.
    reader: Weak<Mutex<IpcConnection>>,
}

impl Drop for Binding {
    fn drop(&mut self) {
        if let Some(stream) = self.reader.upgrade() {
            let _ = stream.lock().unwrap().shutdown(Shutdown::Both);
        }
    }
}

fn serve(
    rx: mpsc::Receiver<Request>,
    retired: mpsc::Sender<Request>,
    watcher: ReadinessWatcher,
    notify: Arc<impl Fn() + Send + Sync + 'static>,
) {
    let mut targets = Targets::new();
    let mut bindings = HashMap::<PaneRef, Binding>::new();
    let mut token = 0;
    let mut cell = (10, 20);
    let mut readiness = ReadinessSet::default();
    let mut retry = false;
    loop {
        // Sleep indefinitely unless a previous controller still owns a requested socket.
        let request = if retry {
            rx.recv_timeout(Duration::from_millis(500))
        } else {
            rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected)
        };
        match request {
            Ok(Request::Visible(next, metrics)) => {
                bindings.retain(|key, binding| {
                    next.get(key)
                        .is_some_and(|mailbox| Arc::ptr_eq(mailbox, &binding.mailbox))
                });
                targets = next;
                cell = metrics;
            }
            Ok(Request::Ready) | Err(mpsc::RecvTimeoutError::Timeout) => {}
            _ => break,
        }
        retry = false;
        readiness.clear();
        for (key, mailbox) in &targets {
            if !bindings.contains_key(key) {
                let bound = endpoint(key.session_instance.as_str(), key.pane_id, key.generation)
                    .and_then(Listener::bind);
                let listener = match bound {
                    Ok(listener) => listener,
                    Err(err) => {
                        retry |= matches!(
                            err.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::AddrInUse
                        );
                        continue;
                    }
                };
                token += 1;
                bindings.insert(
                    key.clone(),
                    Binding {
                        token,
                        listener,
                        mailbox: mailbox.clone(),
                        reader: Weak::new(),
                    },
                );
            }
            let binding = bindings.get_mut(key).unwrap();
            let listener = binding.listener.listener();
            // Leave a replacement app queued until the old connection
            // retires. Do not arm a readable listener while the slot is busy.
            if binding.reader.upgrade().is_some() {
                continue;
            }
            while let Ok(stream) = listener.accept() {
                // Some platforms inherit the nonblocking listener flag.
                if !matches_pty(&stream, mailbox.child_pid)
                    || stream.set_nonblocking(false).is_err()
                {
                    continue;
                }
                let Ok(cancel) = stream.try_clone() else {
                    continue;
                };
                let retired = retired.clone();
                let cancel = Arc::new(Mutex::new(cancel));
                binding.reader = Arc::downgrade(&cancel);
                let mailbox = mailbox.clone();
                let notify = notify.clone();
                let _ = thread::Builder::new()
                    .name("rozi-pane-frames".into())
                    .spawn(move || {
                        read_frames(stream, cell, &mailbox, &*notify);
                        // Retire the cancellation handle before delivering EOF. A new
                        // connection can only publish after the withdrawal is queued.
                        let wake = {
                            let mut pending = mailbox.pending.lock().unwrap();
                            drop(cancel);
                            pending.replace(None).is_none()
                        };
                        if wake {
                            notify();
                        }
                        let _ = retired.send(Request::Ready);
                    });
                break;
            }
            if binding.reader.upgrade().is_none() {
                readiness.listener(binding.token, listener);
            }
        }
        if !watcher.arm(&readiness) {
            break;
        }
    }
}

fn read_frames(mut stream: IpcConnection, cell: Cell, mailbox: &Mailbox, notify: &impl Fn()) {
    let mut hello = *b"LIPN\x02\0\0\0\0\0\0\0";
    hello[8..10].copy_from_slice(&cell.0.to_le_bytes());
    hello[10..].copy_from_slice(&cell.1.to_le_bytes());
    if stream.write_all(&hello).is_ok()
        && let Ok(mut writer) = stream.try_clone()
        && writer
            .set_write_timeout(Some(Duration::from_secs(2)))
            .is_ok()
    {
        let (tx, rx) = mpsc::sync_channel::<PaneInput>(256);
        let tx = Arc::new(tx);
        if thread::Builder::new()
            .name("rozi-pane-input".into())
            .spawn(move || {
                for input in rx {
                    if input.write_to(&mut writer).is_err() {
                        let _ = writer.shutdown(Shutdown::Both);
                        break;
                    }
                }
            })
            .is_ok()
        {
            while let Ok(frame) = PaneFrame::read_from(&mut stream) {
                mailbox.publish(
                    Delivery {
                        frame: Arc::new(frame),
                        writer: Arc::downgrade(&tx),
                    },
                    notify,
                );
            }
        }
    }
    let _ = stream.shutdown(Shutdown::Both);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::protocol::SessionInstanceId;
    use std::io::Read;
    use std::time::Instant;
    use tui_lipan::host::{HostProfile, HostedApp, PixelSize};

    struct Example;

    impl Component for Example {
        type Properties = ();
        type State = ();
        type Message = ();
        fn create_state(&self, _: &()) {}
        fn update(&mut self, _: (), _: &mut Context<Self>) -> Update {
            Update::none()
        }
        fn view(&self, _: &Context<Self>) -> Element {
            Text::new("inside pane").into()
        }
    }

    fn frame() -> PaneFrame {
        let profile = HostProfile::new(
            32,
            12,
            PixelSize {
                width: 9,
                height: 18,
            },
        );
        let mut app = HostedApp::new(tui_lipan::App::new(), Example, (), profile, ()).unwrap();
        app.advance().unwrap();
        PaneFrame::capture(&app.frame().unwrap().unwrap()).unwrap()
    }

    fn connect(key: &PaneRef) -> IpcConnection {
        let endpoint =
            endpoint(key.session_instance.as_str(), key.pane_id, key.generation).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut stream = loop {
            match endpoint.connect() {
                Ok(stream) => break stream,
                Err(_) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
                Err(error) => panic!("connect to {}: {error}", endpoint.path().display()),
            }
        };
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut hello = [0; 12];
        stream.read_exact(&mut hello).unwrap();
        assert_eq!(&hello, b"LIPN\x02\0\0\0\x09\0\x12\0");
        stream
    }

    #[test]
    fn separate_pane_streams_withdraw_on_eof_and_on_workspace_change() {
        let (tx, rx) = mpsc::channel();
        let worker = Worker::start(move || {
            let _ = tx.send(());
        })
        .unwrap();
        let first = PaneRef {
            session_instance: SessionInstanceId::generate(),
            pane_id: 1,
            generation: 1,
        };
        let second = PaneRef {
            pane_id: 2,
            ..first.clone()
        };
        let a = Arc::new(Mailbox::new(std::process::id()));
        let b = Arc::new(Mailbox::new(std::process::id()));
        let targets = HashMap::from([(first.clone(), a.clone()), (second.clone(), b.clone())]);
        worker.tx.send(Request::Visible(targets, (9, 18))).unwrap();
        let mut one = connect(&first);
        let mut two = connect(&second);
        let socket = endpoint(
            first.session_instance.as_str(),
            first.pane_id,
            first.generation,
        )
        .unwrap();
        assert!(
            Listener::bind(socket.clone()).is_err(),
            "a second window cannot steal the stream"
        );
        let sample = frame();
        let wait = || rx.recv_timeout(Duration::from_secs(5)).unwrap();
        sample.write_to(&mut one).unwrap();
        wait();
        let mut panes = NativePanes::default();
        panes.slots.insert(
            first.clone(),
            Slot {
                mailbox: a.clone(),
                frame: None,
            },
        );
        assert_eq!(panes.drain().level(), tui_lipan::UpdateLevel::Full);
        assert!(b.pending.lock().unwrap().is_none());
        sample.write_to(&mut one).unwrap();
        wait();
        assert_eq!(panes.drain().level(), tui_lipan::UpdateLevel::Paint);
        // The next app may start before Desktop has observed the first EOF.
        let mut relaunch = socket.connect().unwrap();
        relaunch
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        drop(one);
        wait();
        assert_eq!(panes.drain().level(), tui_lipan::UpdateLevel::Full);
        assert!(panes.slots[&first].frame.is_none());
        let mut hello = [0; 12];
        relaunch.read_exact(&mut hello).unwrap();
        assert_eq!(&hello[..4], b"LIPN");
        sample.write_to(&mut relaunch).unwrap();
        wait();
        assert_eq!(panes.drain().level(), tui_lipan::UpdateLevel::Full);
        sample.write_to(&mut two).unwrap();
        wait();
        assert!(matches!(b.pending.lock().unwrap().take(), Some(Some(_))));
        worker
            .tx
            .send(Request::Visible(HashMap::new(), (9, 18)))
            .unwrap();
        assert_eq!(two.read(&mut [0]).unwrap(), 0);
        drop(worker);
        assert!(!socket.path().exists());
    }
}
