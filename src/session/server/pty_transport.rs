//! A moved terminal keeps its original PTY host (and thus its child wait handle
//! and Windows job). Only the PTY and a private duplex stream outlive that
//! session. The receiving server owns the pane and all terminal interpretation.
//! An ordinary spawn has no relay threads or sockets.
use super::*;
use crate::platform::process::PtyProcess;
use std::net::Shutdown;
use std::sync::{Condvar, Mutex};
use std::thread;
use tui_lipan::{TerminalCellSize, TerminalPtyError, TerminalReadGateStats};

use super::graphics_pacer::ReadPolicy;

type Events = Arc<ByteQueue<ServerEvent>>;
const TIMEOUT: Duration = Duration::from_secs(3);
const FRAME_LIMIT: usize = 16 * 1024 * 1024;

pub struct ServerPty {
    backend: Backend,
    policy: Mutex<ReadPolicy>,
    output: Arc<Output>,
}

enum Backend {
    Direct(TerminalPty),
    Relay(Remote),
}

/// Reserve the output boundary while the source event loop is exporting a
/// snapshot. A failed transfer leaves even already queued bytes untouched.
#[derive(Default)]
struct Output {
    route: Mutex<Option<Route>>,
    changed: Condvar,
}

enum Route {
    Local(Events, Option<ClientId>, PaneId, u64),
    Forward(Arc<ByteQueue<TerminalPtyEvent>>),
}

impl Output {
    fn new(events: Events, owner: Option<ClientId>, id: PaneId, generation: u64) -> Arc<Self> {
        Arc::new(Self {
            route: Mutex::new(Some(Route::Local(events, owner, id, generation))),
            ..Self::default()
        })
    }

    fn send(&self, event: TerminalPtyEvent) {
        let route = self
            .changed
            .wait_while(self.route.lock().unwrap(), |slot| slot.is_none())
            .unwrap();
        match route.as_ref().unwrap() {
            Route::Local(events, owner, id, generation) => {
                let event = ServerEvent::Pty(*owner, *id, *generation, event);
                let bytes = event.payload_bytes();
                let _ = events.push_blocking_with(event, bytes, ServerEvent::coalesce_output);
            }
            Route::Forward(events) => forward(events, event),
        }
    }

    fn resume(&self, route: Route) {
        *self.route.lock().unwrap() = Some(route);
        self.changed.notify_all();
    }
}

fn forward(events: &ByteQueue<TerminalPtyEvent>, event: TerminalPtyEvent) {
    let size = match &event {
        TerminalPtyEvent::Output(bytes) => bytes.len(),
        TerminalPtyEvent::Error(_) | TerminalPtyEvent::Exited(_) => 0,
    };
    let _ = events.push_blocking_with(event, size, |_, _| false);
}

impl ServerPty {
    pub(super) fn spawn(
        config: TerminalPtyConfig,
        events: Events,
        owner: Option<ClientId>,
        id: PaneId,
        generation: u64,
    ) -> std::result::Result<Self, TerminalPtyError> {
        let output = Output::new(events, owner, id, generation);
        let route = Arc::clone(&output);
        let pty = TerminalPty::spawn(config, move |event| route.send(event))?;
        Ok(Self {
            policy: Mutex::new(ReadPolicy::Open),
            backend: Backend::Direct(pty),
            output,
        })
    }

    pub fn pid(&self) -> Option<u32> {
        match &self.backend {
            Backend::Direct(pty) => pty.pid(),
            Backend::Relay(remote) => remote.pid,
        }
    }

    fn sample(&self) -> Sample {
        match &self.backend {
            Backend::Direct(pty) => Sample {
                foreground: PtyProcess::foreground_process_group_id(pty),
                line_input: crate::platform::process::line_input(pty),
            },
            Backend::Relay(remote) => *remote.sample.lock().unwrap(),
        }
    }

    pub fn line_input(&self) -> Option<bool> {
        match &self.backend {
            Backend::Direct(pty) => crate::platform::process::line_input(pty),
            Backend::Relay(remote) => remote.sample.lock().unwrap().line_input,
        }
    }

    pub fn foreground_process_group_id(&self) -> Option<i32> {
        match &self.backend {
            Backend::Direct(pty) => PtyProcess::foreground_process_group_id(pty),
            Backend::Relay(remote) => remote.sample.lock().unwrap().foreground,
        }
    }

    pub fn kill(&self) -> io::Result<()> {
        match &self.backend {
            Backend::Direct(pty) => pty.kill(),
            Backend::Relay(remote) => remote.shutdown(),
        }
    }

    pub fn write(&self, bytes: &[u8]) -> io::Result<()> {
        match &self.backend {
            Backend::Direct(pty) => pty.queue_write(bytes),
            Backend::Relay(remote) => remote.send(INPUT, bytes),
        }
    }

    /// The caller can reply now if the write completed inline. A relay accepts
    /// input at its command queue, as before, and drains it on its own thread.
    pub(super) fn write_with(
        &self,
        bytes: &[u8],
        complete: impl FnOnce(io::Result<()>) + Send + 'static,
    ) -> io::Result<bool> {
        match &self.backend {
            Backend::Direct(pty) => pty.queue_write_with(bytes, complete),
            Backend::Relay(remote) => remote.send(INPUT, bytes).map(|()| true),
        }
    }

    pub fn resize_with_cell_size(
        &self,
        cols: u16,
        rows: u16,
        cell: TerminalCellSize,
    ) -> io::Result<()> {
        match &self.backend {
            Backend::Direct(pty) => pty.resize_with_cell_size(cols, rows, cell),
            Backend::Relay(remote) => remote.send(
                RESIZE,
                &[cols, rows, cell.width, cell.height]
                    .map(u16::to_be_bytes)
                    .concat(),
            ),
        }
    }

    pub(super) fn read_stats(&self) -> TerminalReadGateStats {
        match &self.backend {
            Backend::Direct(pty) => pty.read_gate().stats(),
            Backend::Relay(_) => TerminalReadGateStats::default(),
        }
    }

    pub(super) fn apply_policy(&self, policy: ReadPolicy) {
        if policy == ReadPolicy::Unchanged {
            return;
        }
        // Only a new credit needs to repeat. Reapplying an unchanged hold wakes the
        // blocked PTY reader on every server tick, even for activity in another pane.
        let mut last = self.policy.lock().unwrap();
        if *last == policy
            && !matches!(
                policy,
                ReadPolicy::Credit {
                    available: true,
                    ..
                }
            )
        {
            return;
        }
        match &self.backend {
            Backend::Direct(pty) => graphics_pacer::apply_policy(&pty.read_gate(), policy),
            Backend::Relay(remote) => {
                let sent = match policy {
                    ReadPolicy::Open => remote.send(OPEN, &[]),
                    ReadPolicy::Credit { bytes, available } => remote.send(
                        CREDIT,
                        &[
                            (bytes as u32).to_be_bytes().as_slice(),
                            &[u8::from(available)],
                        ]
                        .concat(),
                    ),
                    ReadPolicy::Unchanged => unreachable!(),
                };
                if sent.is_err() {
                    return;
                }
            }
        }
        *last = policy;
    }
}

impl PtyProcess for ServerPty {
    fn pid(&self) -> Option<u32> {
        self.pid()
    }
    fn foreground_process_group_id(&self) -> Option<i32> {
        self.foreground_process_group_id()
    }
}

#[cfg(test)]
impl From<TerminalPty> for ServerPty {
    fn from(pty: TerminalPty) -> Self {
        Self {
            policy: Mutex::new(ReadPolicy::Open),
            backend: Backend::Direct(pty),
            output: Arc::default(),
        }
    }
}

// This private protocol is only between two servers of the same relay version.
// Payloads stay binary so graphics and large paste never pass through JSON.
const INPUT: u8 = 1;
const RESIZE: u8 = 2;
const OPEN: u8 = 3;
const CREDIT: u8 = 4;
const OUTPUT: u8 = 5;
const ERROR: u8 = 6;
const EXIT: u8 = 7;
const SAMPLE: u8 = 8;

fn frame(tag: u8, payload: &[u8]) -> io::Result<Vec<u8>> {
    if payload.len() > FRAME_LIMIT {
        return Err(io::Error::other("pane relay frame too large"));
    }
    let mut bytes = Vec::with_capacity(5 + payload.len());
    bytes.push(tag);
    bytes.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    bytes.extend_from_slice(payload);
    Ok(bytes)
}

fn read_frame(stream: &mut IpcConnection) -> io::Result<(u8, Vec<u8>)> {
    let mut header = [0; 5];
    stream.read_exact(&mut header)?;
    let len = u32::from_be_bytes(header[1..].try_into().unwrap()) as usize;
    if len > FRAME_LIMIT {
        return Err(io::Error::other("pane relay frame too large"));
    }
    let mut bytes = vec![0; len];
    stream.read_exact(&mut bytes)?;
    Ok((header[0], bytes))
}

#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Sample {
    foreground: Option<i32>,
    line_input: Option<bool>,
}

struct Remote {
    socket: Mutex<IpcConnection>,
    commands: Arc<ByteQueue<Vec<u8>>>,
    pid: Option<u32>,
    sample: Arc<Mutex<Sample>>,
}

impl Remote {
    fn send(&self, tag: u8, payload: &[u8]) -> io::Result<()> {
        let packet = frame(tag, payload)?;
        let size = packet.len();
        self.commands
            .try_push(packet, size)
            .map_err(|error| match error {
                PushError::Closed(_) => {
                    io::Error::new(io::ErrorKind::BrokenPipe, "pane relay closed")
                }
                _ => io::Error::new(io::ErrorKind::WouldBlock, "pane relay busy"),
            })
    }

    fn shutdown(&self) -> io::Result<()> {
        self.commands.close();
        self.socket.lock().unwrap().shutdown(Shutdown::Both)
    }
}

impl Drop for Remote {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct RelayOffer {
    name: String,
    source: [u8; 16],
    destination: [u8; 16],
    pid: Option<u32>,
    sample: Sample,
}

impl RelayOffer {
    fn endpoint(&self) -> io::Result<IpcEndpoint> {
        if self.name.len() != 16 || !self.name.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(io::Error::other("invalid pane relay name"));
        }
        Ok(IpcEndpoint::at_path(
            control::runtime_dir()?.join(format!("move-{}.sock", self.name)),
        ))
    }

    pub(super) fn connect(
        &self,
        events: Events,
        id: PaneId,
        generation: u64,
    ) -> io::Result<ServerPty> {
        let mut socket = self.endpoint()?.connect()?;
        socket.set_read_timeout(Some(TIMEOUT))?;
        socket.set_write_timeout(Some(TIMEOUT))?;
        let mut hello = [0; 16];
        socket.read_exact(&mut hello)?;
        if hello != self.source {
            return Err(io::Error::other("invalid pane relay host"));
        }
        let output = Output::new(events, None, id, generation);
        let route = Arc::clone(&output);
        let sample = Arc::new(Mutex::new(self.sample));
        let signals = Arc::clone(&sample);
        let commands = Arc::new(ByteQueue::<Vec<u8>>::new(FRAME_LIMIT + 5));
        let queue = Arc::clone(&commands);
        let mut reader = socket.try_clone()?;
        let mut writer = socket.try_clone()?;
        let (start, ready) = mpsc::channel();
        reader.set_read_timeout(None)?;
        writer.set_write_timeout(None)?;
        thread::Builder::new()
            .name("move-output".into())
            .spawn(move || {
                if ready.recv().is_ok() {
                    read_output(&mut reader, &route, &signals);
                }
            })?;
        let mut remote = Remote {
            socket: Mutex::new(socket),
            commands,
            pid: self.pid,
            sample,
        };
        thread::Builder::new()
            .name("move-input".into())
            .spawn(move || {
                while let Some(bytes) = queue.pop_blocking() {
                    if writer.write_all(&bytes).is_err() {
                        break;
                    }
                }
                queue.close();
                let _ = writer.shutdown(Shutdown::Both);
            })?;
        // Reserve all fallible local resources before asking the source to commit.
        remote
            .socket
            .get_mut()
            .unwrap()
            .write_all(&self.destination)?;
        let mut accepted = [0];
        remote.socket.get_mut().unwrap().read_exact(&mut accepted)?;
        if accepted != [1] {
            return Err(io::Error::other("pane relay expired"));
        }
        // Confirm that the receiver really saw acceptance. The source must not
        // discard a running pane when that write landed after a timeout.
        remote.socket.get_mut().unwrap().write_all(&[1])?;
        let _ = start.send(());
        Ok(ServerPty {
            policy: Mutex::new(ReadPolicy::Open),
            backend: Backend::Relay(remote),
            output,
        })
    }
}

fn read_output(stream: &mut IpcConnection, output: &Output, sample: &Mutex<Sample>) {
    while let Ok((tag, bytes)) = read_frame(stream) {
        match tag {
            OUTPUT => output.send(TerminalPtyEvent::Output(bytes.into())),
            SAMPLE if bytes.len() == 5 => {
                let group = i32::from_be_bytes(bytes[..4].try_into().unwrap());
                *sample.lock().unwrap() = Sample {
                    foreground: (group > 0).then_some(group),
                    line_input: match bytes[4] {
                        0 => Some(false),
                        1 => Some(true),
                        _ => None,
                    },
                };
            }
            ERROR => output.send(TerminalPtyEvent::Error(
                String::from_utf8_lossy(&bytes).into(),
            )),
            EXIT if bytes.len() == 4 => {
                output.send(TerminalPtyEvent::Exited(i32::from_be_bytes(
                    bytes[..].try_into().unwrap(),
                )));
                return;
            }
            _ => break,
        }
    }
    output.send(TerminalPtyEvent::Exited(-1));
}

/// Wait only after the server, its clients, endpoints and queues have gone away.
/// A relay owns neither a session name nor a snapshot. Its receiver closing the
/// stream ends the child, even if the receiving server crashed.
static RELAYS: (Mutex<usize>, Condvar) = (Mutex::new(0), Condvar::new());
pub(super) fn wait_for_relays() {
    drop(
        RELAYS
            .1
            .wait_while(RELAYS.0.lock().unwrap(), |n| *n != 0)
            .unwrap(),
    );
}

struct Host;

impl Host {
    fn new() -> Self {
        *RELAYS.0.lock().unwrap() += 1;
        Self
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        *RELAYS.0.lock().unwrap() -= 1;
        RELAYS.1.notify_all();
    }
}

#[derive(Default)]
struct Decision {
    accepted: bool,
    cancelled: bool,
}

pub(super) struct Pending {
    offer: RelayOffer,
    route: Option<Route>,
    output: Arc<Output>,
    decision: Arc<Mutex<Decision>>,
    commit: mpsc::Sender<ServerPty>,
    queue: Arc<ByteQueue<TerminalPtyEvent>>,
}

impl ServerPty {
    pub(super) fn offer(&self) -> io::Result<Pending> {
        let mut offer = RelayOffer {
            name: crate::session::remote::fresh_server_nonce()[..16].to_owned(),
            source: [0; 16],
            destination: [0; 16],
            pid: self.pid(),
            sample: self.sample(),
        };
        getrandom::fill(&mut offer.source).map_err(io::Error::other)?;
        getrandom::fill(&mut offer.destination).map_err(io::Error::other)?;
        // Never block the server behind a producer waiting for queue capacity.
        let mut route = self
            .output
            .route
            .try_lock()
            .map_err(|_| io::Error::other("pane output busy, retry the move"))?;
        let Some(Route::Local(events, None, ..)) = route.as_ref() else {
            return Err(io::Error::other("pane cannot be transferred"));
        };
        let queue = Arc::new(ByteQueue::new(events.stats().capacity));
        let decision = Arc::new(Mutex::new(Decision::default()));
        let (commit, receiver) = mpsc::channel();
        let pending = Pending {
            offer: offer.clone(),
            route: route.take(),
            output: Arc::clone(&self.output),
            decision: Arc::clone(&decision),
            commit,
            queue: Arc::clone(&queue),
        };
        drop(route);
        let endpoint = offer.endpoint()?;
        let listener = endpoint.bind()?.into_listener();
        let endpoint = RelayEndpoint(endpoint);
        listener.set_nonblocking(true)?;
        let host = Host::new();
        thread::Builder::new()
            .name("move-host".into())
            .spawn(move || {
                let _host = host;
                let _ = serve(offer, listener, endpoint, decision, receiver, queue);
            })?;
        Ok(pending)
    }
}

struct RelayEndpoint(IpcEndpoint);
impl Drop for RelayEndpoint {
    fn drop(&mut self) {
        self.0.remove_stale();
    }
}

impl Pending {
    pub(super) fn offer(&self) -> &RelayOffer {
        &self.offer
    }

    /// Once checked, a late connection can no longer change the result.
    pub(super) fn accepted(&self) -> bool {
        let mut decision = self.decision.lock().unwrap();
        decision.cancelled = !decision.accepted;
        decision.accepted
    }

    pub(super) fn commit(mut self, pty: ServerPty) {
        let Some(Route::Local(events, owner, id, generation)) = self.route.take() else {
            unreachable!()
        };
        // This is the only consumer of the server queue during the transaction.
        // Transfer everything received after the last screen update before
        // releasing the paused callback. No new bytes may overtake these.
        while let Some(ServerEvent::Pty(_, _, _, event)) = events.try_pop_ready(
            |e| matches!(e,ServerEvent::Pty(o,i,g,_) if (*o,*i,*g)==(owner,id,generation)),
            |e| (e, None),
        ) {
            forward(&self.queue, event);
        }
        self.output.resume(Route::Forward(Arc::clone(&self.queue)));
        let _ = self.commit.send(pty);
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        if let Some(route) = self.route.take() {
            self.decision.lock().unwrap().cancelled = true;
            self.output.resume(route);
        }
    }
}

fn serve(
    offer: RelayOffer,
    listener: IpcListener,
    endpoint: RelayEndpoint,
    decision: Arc<Mutex<Decision>>,
    receiver: mpsc::Receiver<ServerPty>,
    queue: Arc<ByteQueue<TerminalPtyEvent>>,
) -> io::Result<()> {
    let deadline = Instant::now() + TIMEOUT;
    let mut socket = loop {
        if Instant::now() >= deadline || decision.lock().unwrap().cancelled {
            return Ok(());
        }
        match listener.accept() {
            Ok(socket) => break socket,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(2))
            }
            Err(e) => return Err(e),
        }
    };
    drop(listener);
    drop(endpoint);
    socket.set_read_timeout(Some(TIMEOUT))?;
    socket.set_write_timeout(Some(TIMEOUT))?;
    socket.write_all(&offer.source)?;
    let mut reply = [0; 16];
    socket.read_exact(&mut reply)?;
    if reply != offer.destination {
        return Ok(());
    }
    let mut sender = socket.try_clone()?;
    sender.set_write_timeout(None)?;
    let (begin, start) = mpsc::channel::<Arc<ServerPty>>();
    let output = Arc::clone(&queue);
    thread::Builder::new()
        .name("move-host-output".into())
        .spawn(move || {
            if let Ok(pty) = start.recv() {
                let failed = write_output(&mut sender, &pty, &output).is_err();
                let _ = sender.shutdown(Shutdown::Both);
                if failed {
                    // A saturated relay may be waiting in a PTY write instead
                    // of reading the socket. Cancel it on a broken output link.
                    output.close();
                    let _ = pty.kill();
                }
            }
        })?;
    {
        let mut decision = decision.lock().unwrap();
        if decision.cancelled {
            return Ok(());
        }
        socket.write_all(&[1])?;
        let mut received = [0];
        socket.read_exact(&mut received)?;
        if received != [1] {
            return Ok(());
        }
        socket.set_read_timeout(None)?;
        decision.accepted = true;
    }
    let Ok(pty) = receiver.recv() else {
        return Ok(());
    };
    let pty = Arc::new(pty);
    pty.apply_policy(ReadPolicy::Open);
    let _ = begin.send(Arc::clone(&pty));
    let _ = read_commands(&mut socket, &pty);
    queue.close();
    let _ = socket.shutdown(Shutdown::Both);
    pty.kill()
}

fn write_output(
    socket: &mut IpcConnection,
    pty: &ServerPty,
    output: &ByteQueue<TerminalPtyEvent>,
) -> io::Result<()> {
    // A shell may hand the foreground to a program which never writes to the
    // terminal. Sample on the same cadence as the server, even when idle.
    let mut previous = None;
    let mut next = Instant::now();
    loop {
        let now = Instant::now();
        if now >= next {
            let sample = pty.sample();
            if previous != Some(sample) {
                let mut bytes = [0; 5];
                bytes[..4].copy_from_slice(&sample.foreground.unwrap_or_default().to_be_bytes());
                bytes[4] = sample.line_input.map_or(2, u8::from);
                socket.write_all(&frame(SAMPLE, &bytes)?)?;
                previous = Some(sample);
            }
            next = now + Duration::from_millis(250);
        }
        let Some((event, _, _)) = output.try_pop_with_bytes_and_more() else {
            if !output.wait_for_item_or_wake(
                output.wakes(),
                next.saturating_duration_since(Instant::now()),
            ) && output.stats().closed
            {
                return Ok(());
            }
            continue;
        };
        match event {
            TerminalPtyEvent::Output(bytes) => socket.write_all(&frame(OUTPUT, &bytes)?)?,
            TerminalPtyEvent::Error(message) => {
                socket.write_all(&frame(ERROR, message.as_bytes())?)?
            }
            TerminalPtyEvent::Exited(code) => {
                socket.write_all(&frame(EXIT, &code.to_be_bytes())?)?;
                return socket.finish_writes();
            }
        }
    }
}

fn read_commands(socket: &mut IpcConnection, pty: &ServerPty) -> io::Result<()> {
    loop {
        let (tag, bytes) = read_frame(socket)?;
        match tag {
            // A terminal can reject a write or resize transiently. It must not
            // be killed just because that operation failed.
            INPUT => {
                // Keep reading resize, credit and disconnect while a child
                // stalls. Only a saturated queue must backpressure this
                // relay's own thread. Its peer has already accepted the bytes.
                // At saturation the next socket read (including EOF) waits for
                // space in the PTY or cancellation from the output side.
                // This stream has no write acknowledgements. In particular,
                // a cancelled write at exit is not a failed spawn.
                if let Err(error) = pty.write(&bytes)
                    && error.kind() == io::ErrorKind::WouldBlock
                {
                    match &pty.backend {
                        Backend::Direct(master) => {
                            let _ = master.write(&bytes);
                        }
                        Backend::Relay(remote) => {
                            let packet = frame(INPUT, &bytes)?;
                            let size = packet.len();
                            remote
                                .commands
                                .push_blocking_with(packet, size, |_, _| false)
                                .map_err(|_| io::Error::other("pane relay closed"))?;
                        }
                    }
                }
            }
            RESIZE if bytes.len() == 8 => {
                let word = |i| u16::from_be_bytes([bytes[i], bytes[i + 1]]);
                let _ = pty.resize_with_cell_size(
                    word(0),
                    word(2),
                    TerminalCellSize::new(word(4), word(6)),
                );
            }
            OPEN if bytes.is_empty() => pty.apply_policy(ReadPolicy::Open),
            CREDIT if bytes.len() == 5 => pty.apply_policy(ReadPolicy::Credit {
                bytes: u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize,
                available: bytes[4] != 0,
            }),
            _ => return Err(io::Error::other("invalid pane relay command")),
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn spawn(script: &str) -> (Events, ServerPty) {
        let events = Arc::new(ByteQueue::new(1024 * 1024));
        let pty = ServerPty::spawn(
            TerminalPtyConfig::new("/bin/sh").arg("-c").arg(script),
            Arc::clone(&events),
            None,
            7,
            1,
        )
        .unwrap();
        (events, pty)
    }

    fn result(events: &Events, id: PaneId, generation: u64) -> (String, i32) {
        let mut bytes = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let time = deadline.saturating_duration_since(Instant::now());
            assert!(
                events.wait_for_item_or_wake(events.wakes(), time),
                "timeout after receiving {bytes:?}"
            );
            let Some(ServerEvent::Pty(None, current, actual, event)) = events.try_pop() else {
                panic!("unexpected server event")
            };
            assert_eq!((current, actual), (id, generation));
            match event {
                TerminalPtyEvent::Output(chunk) => bytes.extend_from_slice(&chunk),
                TerminalPtyEvent::Exited(code) => return (String::from_utf8(bytes).unwrap(), code),
                TerminalPtyEvent::Error(message) => panic!("{message}"),
            }
        }
    }

    #[test]
    fn relay_preserves_pending_output_input_grid_and_exit_after_source_queue_closes() {
        let (source, pty) =
            spawn("stty -echo; printf 'first:'; read x; printf '%s:' \"$x\"; stty size; exit 42");
        assert!(source.wait_for_item_or_wake(0, TIMEOUT));
        // Ensure the first callback has left its critical section before offering.
        drop(pty.output.route.lock().unwrap());
        let pending = pty.offer().unwrap();
        let destination = Arc::new(ByteQueue::new(1024 * 1024));
        let moved = pending
            .offer()
            .connect(Arc::clone(&destination), 42, 11)
            .unwrap();
        assert_eq!(moved.pid(), pty.pid());
        assert!(pending.accepted());
        pending.commit(pty);
        source.close();
        assert!(source.try_pop().is_none());
        moved
            .resize_with_cell_size(92, 36, TerminalCellSize::default())
            .unwrap();
        moved.write(b"second\n").unwrap();
        let (text, status) = result(&destination, 42, 11);
        assert_eq!(status, 42);
        assert_eq!(text.trim(), "first:second:36 92");
    }

    #[test]
    fn a_relay_sees_disconnect_while_the_child_is_not_reading() {
        let (events, pty) = spawn("stty raw -echo; printf ready; exec sleep 60");
        assert!(events.wait_for_item_or_wake(0, TIMEOUT));
        let pty = Arc::new(pty);
        let host = Arc::clone(&pty);
        let (mut client, socket) = std::os::unix::net::UnixStream::pair().unwrap();
        let (done, received) = mpsc::channel();
        let reader = thread::spawn(move || {
            let error = read_commands(&mut IpcConnection::from_unix(socket), &host).unwrap_err();
            let _ = done.send(error.kind());
        });
        client
            .write_all(&frame(INPUT, &[b'x'; 65_536]).unwrap())
            .unwrap();
        client.shutdown(Shutdown::Write).unwrap();
        let result = received.recv_timeout(TIMEOUT);
        pty.kill().unwrap();
        reader.join().unwrap();
        assert_eq!(result.unwrap(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn relay_input_racing_exit_cannot_turn_into_a_spawn_failure() {
        let (events, pty) = spawn("printf final");
        assert_eq!(result(&events, 7, 1), ("final".into(), 0));
        let (mut client, socket) = std::os::unix::net::UnixStream::pair().unwrap();
        client.write_all(&frame(INPUT, b"late").unwrap()).unwrap();
        client.shutdown(Shutdown::Write).unwrap();
        let error = read_commands(&mut IpcConnection::from_unix(socket), &pty).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
        assert!(events.try_pop().is_none());
    }

    #[test]
    fn moving_twice_keeps_the_same_child_and_retires_both_relays() {
        let (source, pty) = spawn("read x; echo got:$x; exit 31");
        let intermediate = Arc::new(ByteQueue::new(1024 * 1024));
        let destination = Arc::new(ByteQueue::new(1024 * 1024));
        let first = pty.offer().unwrap();
        let second = first
            .offer()
            .connect(Arc::clone(&intermediate), 2, 3)
            .unwrap();
        first.commit(pty);
        source.close();
        let pending = second.offer().unwrap();
        let last = pending
            .offer()
            .connect(Arc::clone(&destination), 4, 5)
            .unwrap();
        pending.commit(second);
        intermediate.close();
        last.write(b"final\n").unwrap();
        let (text, status) = result(&destination, 4, 5);
        assert!(text.contains("got:final"));
        assert_eq!(status, 31);
    }

    #[test]
    fn rejected_ticket_restores_source_callback_and_acceptance_is_final() {
        let (source, pty) = spawn("read x; printf 'got:%s' \"$x\"");
        let pending = pty.offer().unwrap();
        let mut ticket = pending.offer().clone();
        ticket.destination[0] ^= 1;
        let destination = Arc::new(ByteQueue::new(1024 * 1024));
        assert!(ticket.connect(Arc::clone(&destination), 42, 11).is_err());
        assert!(!pending.accepted());
        pty.write(b"original\n").unwrap();
        drop(pending);
        let (text, status) = result(&source, 7, 1);
        assert_eq!(status, 0);
        assert!(text.contains("got:original"));
        assert!(destination.try_pop().is_none());
    }
}
