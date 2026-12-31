//! Optional local presentation for a pane that remains an ordinary terminal.
//! The PTY keeps carrying the complete TUI and keyboard input. Only a presented
//! frame may receive high-resolution pointer, scroll, IME and drop events.

use std::collections::HashMap;
use std::io::{self, Write};
use std::net::Shutdown;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak, mpsc};
use std::thread;
use std::time::Duration;

use tui_lipan::host::{PaneFrame, PaneFrameHandle, PaneInput};
use tui_lipan::prelude::*;

use crate::config::{DesktopEffects, InputFrontend};
use crate::platform::ipc::{IpcConnection, ReadinessSet, ReadinessWatcher};
use crate::platform::native_pane::{Listener, endpoint, matches_pty};
use crate::session::protocol::PaneRef;
use crate::state::{Pane, State};
use crate::{AppRoot, Msg};

type Cell = (u16, u16);
// Keep the only strong sender on the socket reader. At EOF even a frame
// still on the screen stops accepting input immediately.
type Writer = Weak<mpsc::SyncSender<PaneInput>>;

struct Delivery {
    frame: Arc<PaneFrame>,
    writer: Writer,
    accessibility: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Access {
    accessibility: bool,
    drag_and_drop: bool,
}

impl Access {
    fn for_client(state: &State) -> Self {
        Self {
            accessibility: state.config.desktop_native_pane_accessibility,
            drag_and_drop: state.config.desktop_native_pane_drag_and_drop
                && state.config.clipboard.drag_and_drop,
        }
    }
}

struct Mailbox {
    access: Access,
    child_pid: u32,
    // Older apps reject the accessibility hello and reconnect. Offer them the plain
    // one on that retry, without downgrading the next app in this PTY.
    retry_plain: AtomicBool,
    // None is an empty mailbox, Some(None) withdraws a previous frame at EOF.
    pending: Mutex<Option<Option<Delivery>>>,
}

impl Mailbox {
    fn new(child_pid: u32, access: Access) -> Self {
        Self {
            access,
            child_pid,
            retry_plain: AtomicBool::new(false),
            pending: Mutex::new(None),
        }
    }

    fn matches(&self, pid: u32, access: Access) -> bool {
        self.child_pid == pid && self.access == access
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
    // Retire input synchronously when the UI drops this slot, even if a drag
    // still holds the old callback and the worker has yet to close the socket.
    frame: Option<(PaneFrameHandle, Rc<Writer>)>,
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
                        let handle = PaneFrameHandle::new(delivery.frame)
                            .accessibility(delivery.accessibility);
                        (handle, Rc::new(delivery.writer))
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
        // Keep the connection alive in Plain, but route input and accessibility to the terminal.
        if state.config.desktop_effects == DesktopEffects::Plain || !local_controller(state) {
            return None;
        }
        let id = pane.id;
        let key = PaneRef {
            session_instance: state.current().session_instance.clone()?,
            pane_id: id,
            generation: pane.pty_generation,
        };
        let slot = state.native_panes.slots.get(&key)?;
        let (handle, writer) = slot.frame.as_ref()?;
        let writer = Rc::downgrade(writer);
        // Keep a program's explicit terminal drop registration on Rozi's router.
        let drops =
            slot.mailbox.access.drag_and_drop && pane.terminal.drag_and_drop.drops.is_none();
        let link = ctx.link().clone();
        let hover = state.config.pane.focus_on_hover && state.focused_pane() != Some(id);
        let synchronized = state.active_workspace_ref().synchronized && !pane.floating;
        Some(handle.clone().drag_and_drop(drops).on_input(move |input| {
            let mods = input.pointer_modifiers();
            let activity = input.is_activation().then(|| {
                if input.is_drop() {
                    Activity::Drop
                } else {
                    mods.map_or(Activity::Commit, Activity::Pointer)
                }
            });
            // Only committed typing fans out through the terminal input callback.
            if synchronized && matches!(activity, Some(Activity::Commit)) {
                return false;
            }
            if writer
                .upgrade()
                .and_then(|writer| writer.upgrade())
                .is_none_or(|tx| tx.try_send(input).is_err())
            {
                return false;
            }
            if let Some(activity) = activity {
                link.send(Msg::NativePaneActivity(key.clone(), activity));
            } else if hover && let Some(mods) = mods {
                link.send(Msg::HoverPane(id, mods));
            }
            true
        }))
    }
}

#[derive(Clone, Copy)]
pub enum Activity {
    Pointer(KeyMods),
    Commit,
    Drop,
}

/// Acknowledge input already accepted by the writer. Never replay it to the PTY.
pub(crate) fn activity(ctx: &mut Context<AppRoot>, key: PaneRef, activity: Activity) -> Update {
    if ctx.state.current().session_instance.as_ref() != Some(&key.session_instance)
        || !local_controller(&ctx.state)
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
    let update = match activity {
        Activity::Pointer(mods) => crate::ops::focus::hover_focus_pane(ctx, key.pane_id, mods),
        Activity::Commit => {
            ctx.state.current_mut().engaged = true;
            Update::none()
        }
        Activity::Drop => {
            ctx.state.current_mut().engaged = true;
            crate::ops::focus::focus_pane_anywhere(ctx, key.pane_id);
            Update::full()
        }
    };
    if acknowledged { Update::full() } else { update }
}

fn local_controller(state: &State) -> bool {
    let attachment = state.current();
    state.config.input.frontend != InputFrontend::Terminal
        && attachment.session_attached
        && attachment.remote_target.is_none()
        && attachment.remote_host.is_none()
        && !attachment.is_guest_session()
        && !state.scratch_visible
        && attachment.is_controller()
        && attachment.pane_input_block_reason().is_none()
}

/// Reconcile on layout, attachment, controller and host metric changes. Replacing a
/// slot retires its mailbox too, so no reader can publish to a later incarnation.
pub(crate) fn sync(ctx: &mut Context<AppRoot>) -> Update {
    let Some(link) = ctx.state.command_link.as_ref() else {
        return Update::none();
    };
    let attachment = ctx.state.current();
    let access = Access::for_client(&ctx.state);
    let mut keys = Vec::new();
    if local_controller(&ctx.state)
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
                .is_some_and(|slot| slot.mailbox.matches(*pid, access))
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
    // A changed grant needs a fresh hello and invalidates any pending transfer.
    panes.slots.retain(|key, slot| {
        keys.iter()
            .any(|(visible, pid)| key == visible && slot.mailbox.matches(*pid, access))
    });
    for (key, pid) in keys {
        panes.slots.entry(key).or_insert_with(|| Slot {
            mailbox: Arc::new(Mailbox::new(pid, access)),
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
    let accessibility =
        mailbox.access.accessibility && !mailbox.retry_plain.swap(false, Ordering::Relaxed);
    hello[5] = u8::from(accessibility);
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
            let mut received = false;
            while let Ok(frame) = PaneFrame::read_from(&mut stream) {
                received = true;
                mailbox.publish(
                    Delivery {
                        frame: Arc::new(frame),
                        writer: Arc::downgrade(&tx),
                        accessibility,
                    },
                    notify,
                );
            }
            if accessibility && !received {
                mailbox.retry_plain.store(true, Ordering::Relaxed);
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
    use tui_lipan::TestBackend;
    use tui_lipan::dnd::{DataTarget, DragPosition, DropOperations, TaggedEvent, TerminalEvent};
    use tui_lipan::host::{HostEvent, HostProfile, HostedApp, PixelSize, PresentOutcome};

    struct Example {
        view: Element,
        outer: mpsc::Sender<TerminalEvent>,
    }

    impl Component for Example {
        type Properties = ();
        type State = ();
        type Message = ();
        fn create_state(&self, _: &()) {}
        fn update(&mut self, _: (), _: &mut Context<Self>) -> Update {
            Update::none()
        }
        fn view(&self, _: &Context<Self>) -> Element {
            self.view.clone()
        }
        fn on_host_drag_and_drop(
            &mut self,
            event: tui_lipan::dnd::HostEvent,
            _: &mut Context<Self>,
        ) -> Update {
            self.outer.send(event.event).unwrap();
            Update::none()
        }
    }

    const CELL: PixelSize = PixelSize {
        width: 9,
        height: 18,
    };

    fn host(view: Element, w: u16, h: u16) -> (HostedApp<Example>, mpsc::Receiver<TerminalEvent>) {
        let mut profile = HostProfile::new(w, h, CELL);
        profile.max_surfaces = 32;
        let (outer, rx) = mpsc::channel();
        let mut app = HostedApp::new(
            tui_lipan::App::new(),
            Example { view, outer },
            (),
            profile,
            (),
        )
        .unwrap();
        app.advance().unwrap();
        (app, rx)
    }

    fn frame(w: u16, h: u16) -> PaneFrame {
        let view = Element::from(Input::new("")).semantic_name("Native search");
        let (mut child, _) = host(view, w, h);
        let mut frame = PaneFrame::capture(&child.frame().unwrap().unwrap()).unwrap();
        assert!(frame.include_semantics(&child.semantics()));
        frame
    }

    fn desktop() -> (TestBackend<AppRoot>, PaneRef, Key) {
        crate::test_support::isolate_user_dirs();
        let mut backend = TestBackend::new(AppRoot::default());
        let deadline = Instant::now() + Duration::from_secs(5);
        while backend.state().command_link.is_none() {
            assert!(Instant::now() < deadline, "missing command link");
            backend.pump().unwrap();
            thread::yield_now();
        }
        let state = backend.state_mut();
        state.config.input.frontend = InputFrontend::Desktop;
        let instance = SessionInstanceId::generate();
        let attachment = state.current_mut();
        attachment.session_attached = true;
        attachment.session_instance = Some(instance.clone());
        attachment.workspaces[0].synchronized = true;
        let pane = &mut attachment.workspaces[0].panes[0];
        pane.opening = false;
        pane.terminal_active = true;
        pane.terminal.child_pid = Some(std::process::id());
        pane.terminal.process_server_output(b"\x1b[?1049h");
        let terminal = pane.keys.terminal.clone();
        let key = PaneRef {
            session_instance: instance,
            pane_id: pane.id,
            generation: pane.pty_generation,
        };
        backend.dispatch(Msg::RefreshPaintLayers).unwrap();
        (backend, key, terminal)
    }

    #[test]
    fn native_pane_reconnects_on_consent_change_and_retires_on_lost_control() {
        crate::test_support::on_large_stack(|| {
            let (mut backend, key, _) = desktop();
            let mut plain = connect(&key, b"LIPN\x02\0\0\0\x0a\0\x14\0");
            backend.state_mut().config.desktop_native_pane_accessibility = true;
            backend.dispatch(Msg::RefreshPaintLayers).unwrap();
            assert_eq!(plain.read(&mut [0]).unwrap(), 0);
            let mut trusted = connect(&key, b"LIPN\x02\x01\0\0\x0a\0\x14\0");
            let mut shared = crate::state::SharedSessionState::new(1);
            shared.controller = Some(2);
            backend.state_mut().current_mut().shared = Some(shared);
            backend.dispatch(Msg::RefreshPaintLayers).unwrap();
            assert_eq!(trusted.read(&mut [0]).unwrap(), 0);
            assert!(backend.state().native_panes.slots.is_empty());

            let attachment = backend.state_mut().current_mut();
            attachment.shared = None;
            attachment.remote_host = Some("remote".into());
            backend.dispatch(Msg::RefreshPaintLayers).unwrap();
            assert!(backend.state().native_panes.slots.is_empty());
        });
    }

    #[test]
    fn native_drops_use_only_the_presented_connection() {
        crate::test_support::on_deeper_stack(|| {
            let (mut backend, key, terminal) = desktop();
            let rect = backend.rect_of_key(&terminal).unwrap();
            let viewport = backend.viewport();
            let payloads = [
                ("text/plain", b"hello".as_slice()),
                ("text/uri-list", b"file:///tmp/report.txt\r\n"),
            ];
            let (tx, inputs) = mpsc::sync_channel(2);
            let tx = Arc::new(tx);
            let position = DragPosition {
                cell_x: rect.x as u32 + 2,
                cell_y: rect.y as u32 + 1,
                pixel_x: i32::from(rect.x) * 9 + 21,
                pixel_y: i32::from(rect.y) * 18 + 22,
            };
            let drop = |mime: &str| TerminalEvent::Drop {
                position,
                operations: DropOperations::COPY,
                mimes: vec![mime.into()],
            };
            let data = |bytes: &[u8]| TerminalEvent::Data {
                target: DataTarget::Mime { index: 1 },
                kind: None,
                remote: false,
                bytes: bytes.to_vec(),
                end: true,
            };
            // Present the actual Rozi view and its callbacks in a multi-surface host.
            // TestBackend alone flattens everything onto one terminal surface.
            #[derive(Clone, Copy, Debug, PartialEq, Eq)]
            enum Case {
                NoConsent,
                ClipboardDisabled,
                TerminalRegistered,
                NoReceiver,
                Plain,
                Direct,
            }
            use Case::*;
            for (accessibility, case) in [
                (true, NoConsent),
                (false, ClipboardDisabled),
                (true, TerminalRegistered),
                (true, NoReceiver),
                (true, Plain),
                (true, Direct),
                (false, Direct),
            ] {
                let state = backend.state_mut();
                state.config.desktop_effects = if case == Plain {
                    DesktopEffects::Plain
                } else {
                    DesktopEffects::Full
                };
                state.config.desktop_native_pane_accessibility = accessibility;
                state.config.desktop_native_pane_drag_and_drop = case != NoConsent;
                state.config.clipboard.drag_and_drop = case != ClipboardDisabled;
                state.current_mut().workspaces[0].panes[0]
                    .terminal
                    .drag_and_drop
                    .drops = (case == TerminalRegistered).then(Default::default);
                backend.dispatch(Msg::RefreshPaintLayers).unwrap();
                let mut snapshot = frame(rect.w, rect.h);
                if case != NoReceiver {
                    snapshot.accept_direct_drops(true);
                }
                backend.state().native_panes.slots[&key].mailbox.publish(
                    Delivery {
                        frame: Arc::new(snapshot),
                        writer: Arc::downgrade(&tx),
                        accessibility,
                    },
                    &|| {},
                );
                backend.dispatch(Msg::NativePaneUpdated).unwrap();
                let (mut app, outer) = host(backend.element().clone(), viewport.w, viewport.h);
                let generation = app.frame().unwrap().unwrap().generation;
                app.presented(generation, PresentOutcome::Presented);
                assert_eq!(
                    app.semantics()
                        .nodes()
                        .any(|n| n.name.as_deref() == Some("Native search")),
                    accessibility && case != Plain
                );
                let mut send = |event| {
                    app.dispatch(HostEvent::DragAndDrop(TaggedEvent {
                        client_id: None,
                        event,
                    }));
                    app.advance().unwrap();
                };
                if case != Direct {
                    for (mime, bytes) in payloads {
                        send(drop(mime));
                        send(data(bytes));
                        assert_eq!(
                            outer.try_iter().collect::<Vec<_>>(),
                            [drop(mime), data(bytes)],
                            "{case:?} must leave {mime} on the regular route"
                        );
                    }
                    assert!(inputs.try_recv().is_err());
                    continue;
                }
                let movement = TerminalEvent::Drop {
                    position,
                    operations: DropOperations::MOVE,
                    mimes: vec![crate::ops::window_drag::PANE_MIME.into()],
                };
                send(movement.clone());
                assert_eq!(outer.try_recv().unwrap(), movement);
                backend.state_mut().current_mut().engaged = false;
                backend.state_mut().set_focused_pane(None);
                for (mime, bytes) in payloads {
                    send(drop(mime));
                    send(data(bytes));
                    let input = inputs.try_recv().unwrap();
                    assert!(input.is_drop());
                    assert!(inputs.try_recv().is_err());
                    assert!(
                        outer.try_recv().is_err(),
                        "native drop also reached terminal routing"
                    );
                }
                backend.pump().unwrap();
                assert_eq!(backend.state().focused_pane(), Some(key.pane_id));
                assert!(backend.state().current().engaged);
                send(drop("text/plain"));
                backend.state_mut().config.clipboard.drag_and_drop = false;
                backend.dispatch(Msg::RefreshPaintLayers).unwrap();
                send(data(b"late"));
                assert!(
                    inputs.try_recv().is_err(),
                    "retired route accepted late data"
                );
                assert!(outer.try_recv().is_err(), "refused transfer became a paste");
            }
        });
    }

    fn connect(key: &PaneRef, expected: &[u8; 12]) -> IpcConnection {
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
        assert_eq!(&hello, expected);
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
        let a = Arc::new(Mailbox::new(
            std::process::id(),
            Access {
                accessibility: true,
                drag_and_drop: false,
            },
        ));
        let b = Arc::new(Mailbox::new(
            std::process::id(),
            Access {
                accessibility: false,
                drag_and_drop: true,
            },
        ));
        let targets = HashMap::from([(first.clone(), a.clone()), (second.clone(), b.clone())]);
        worker.tx.send(Request::Visible(targets, (9, 18))).unwrap();
        let accessible = b"LIPN\x02\x01\0\0\x09\0\x12\0";
        let plain = b"LIPN\x02\0\0\0\x09\0\x12\0";
        // An app from before accessibility closes on that hello, then retries.
        drop(connect(&first, accessible));
        rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(matches!(a.pending.lock().unwrap().take(), Some(None)));
        let mut one = connect(&first, plain);
        let mut two = connect(&second, plain);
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
        let sample = frame(32, 12);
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
        let shares_controls = |panes: &NativePanes| {
            let handle = panes.slots[&first].frame.as_ref().unwrap().0.clone();
            let screen = tui_lipan::TerminalScreen::new(12, 32, 100);
            let view = Terminal::new()
                .screen(tui_lipan::TerminalScreenHandle::new(Rc::new(
                    std::cell::RefCell::new(screen),
                )))
                .scrollbar(false)
                .h_scrollbar(false)
                .pane_frame(handle);
            let (mut app, _outer) = host(view.into(), 32, 12);
            let generation = app.frame().unwrap().unwrap().generation;
            app.presented(generation, PresentOutcome::Presented);
            app.semantics()
                .nodes()
                .any(|node| node.name.as_deref() == Some("Native search"))
        };
        assert!(
            !shares_controls(&panes),
            "the plain retry ignores an unsolicited outline"
        );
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
        assert_eq!(&hello, accessible);
        sample.write_to(&mut relaunch).unwrap();
        wait();
        assert_eq!(panes.drain().level(), tui_lipan::UpdateLevel::Full);
        assert!(shares_controls(&panes), "a new app can share its controls");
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
