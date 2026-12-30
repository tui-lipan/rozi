#![allow(clippy::too_many_arguments)]

pub(crate) mod attachments;

use std::io;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use tui_lipan::TerminalColorPalette;
use tui_lipan::prelude::*;

use crate::layout::shared::{ClientId, SharedLayout};
use crate::pane::id::PaneId;
use crate::platform::ipc::{IpcConnection, IpcEndpoint};
use crate::runtime_metrics::{
    ByteBufferMetrics, CachedServerRuntimeMetrics, QueueMetrics, TimedServerRuntimeMetrics,
};
use crate::session::protocol::Frame;
use crate::session::protocol::{
    self, ClientMessage, MIN_SUPPORTED_PROTOCOL, PROTOCOL_VERSION, ServerMessage, WirePalette,
};
use crate::session::queue::{ByteQueue, MediaWeight, PushError, ReplacementKey, SegmentCoalesce};

const MAX_CLIENT_INBOUND_BYTES: usize = 8 * 1024 * 1024;
const MAX_CLIENT_INBOUND_MEDIA_BYTES: usize = 128 * 1024 * 1024;
const MAX_CLIENT_INBOUND_MEDIA_FILES: usize = 128;
const MAX_CLIENT_OUTBOUND_BYTES: usize = 8 * 1024 * 1024;
const MAX_INTERLEAVED_PANE_BYTES: usize = 64 * 1024;
/// How long [`SessionClient::shutdown`] waits for the writer thread to put the request on the wire
/// before returning. If it expires, the writer keeps the queued shutdown and finishes it in the
/// background after the final client handle is dropped.
const SHUTDOWN_FLUSH_TIMEOUT: Duration = Duration::from_secs(5);
/// Inbound silence after which the client treats the link as dropped. Matches
/// `session::server::DEFAULT_HEARTBEAT_TIMEOUT` so both ends agree. Wall-clock time catches a
/// suspend/resume that `Instant` (CLOCK_MONOTONIC) does not observe; monotonic time still fires
/// when wall-clock steps backwards.
const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(15);
/// Awake time a link gets to speak after a suspend before the client drops it. A server pings every
/// `session::server::HEARTBEAT_INTERVAL` (5s) of its own monotonic time, so a live local server or
/// a surviving remote link is heard well inside this window; a link the sleep killed still drops
/// promptly instead of waiting out a full [`HEARTBEAT_TIMEOUT`] awake.
const WAKE_GRACE: Duration = Duration::from_secs(8);
/// A gap this long between two watchdog checks means the reader did not run: the machine slept or
/// the process stalled. The reader checks about every [`HEARTBEAT_POLL`], so ordinary silence on a
/// dead link never looks like one.
const WAKE_GAP: Duration = Duration::from_secs(6);
/// Read-poll interval so a silent socket or SSH pipe wakes the reader to check the watchdog.
/// Also the attach-handshake read deadline.
const HEARTBEAT_POLL: Duration = Duration::from_secs(2);

/// One-shot "the shutdown request is on the wire" signal, raised by the writer thread.
///
/// Killing a session queues a `Shutdown` frame and then immediately drops the client, which tears
/// the socket down and stops the writer where it stands. Without something to wait on, the frame
/// the user's kill consists of is discarded before it is ever written, the server sees a plain
/// client disconnect, and a named session survives the kill that was supposed to end it.
struct ShutdownFlush {
    flushed: Mutex<bool>,
    changed: Condvar,
}

impl ShutdownFlush {
    fn new() -> Self {
        Self {
            flushed: Mutex::new(false),
            changed: Condvar::new(),
        }
    }

    /// Raised once the frame is written, and again when the writer stops for any other reason, so
    /// a waiter is never left blocked on a thread that is gone.
    fn signal(&self) {
        if let Ok(mut flushed) = self.flushed.lock() {
            *flushed = true;
            self.changed.notify_all();
        }
    }

    fn wait(&self, timeout: Duration) {
        let Ok(flushed) = self.flushed.lock() else {
            return;
        };
        let _ = self
            .changed
            .wait_timeout_while(flushed, timeout, |flushed| !*flushed);
    }
}

/// A point in the outbound queue the writer has reached, which proves everything queued before it
/// is on the wire. Unlike [`ShutdownFlush`], a writer that stops before reaching it never raises it.
pub(crate) struct WriteBarrier {
    reached: Mutex<bool>,
    changed: Condvar,
}

impl WriteBarrier {
    fn new() -> Self {
        Self {
            reached: Mutex::new(false),
            changed: Condvar::new(),
        }
    }

    pub(crate) fn reach(&self) {
        if let Ok(mut reached) = self.reached.lock() {
            *reached = true;
            self.changed.notify_all();
        }
    }

    fn wait(&self, timeout: Duration) -> bool {
        let Ok(reached) = self.reached.lock() else {
            return false;
        };
        self.changed
            .wait_timeout_while(reached, timeout, |reached| !*reached)
            .is_ok_and(|(reached, _)| *reached)
    }
}

impl std::fmt::Debug for WriteBarrier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WriteBarrier")
    }
}

/// One barrier is only ever the same as itself.
impl PartialEq for WriteBarrier {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}

/// Explicit transport lifecycle owner. When the final `SessionClient` handle for a session
/// is dropped, `ClientTransport` shuts down the stream, signals termination to reader/writer
/// worker threads, and closes the outbound queue.
struct ClientTransport {
    outbound: Arc<ByteQueue<ClientOutbound>>,
    inbound: Option<Arc<InboundMailbox>>,
    shutdown_stream: Mutex<Option<crate::platform::ipc::IpcConnection>>,
    shutdown_signal: Arc<AtomicBool>,
    shutdown_flush: Arc<ShutdownFlush>,
    /// The final client handle must leave the writer alive until it attempts this request.
    shutdown_requested: AtomicBool,
}

impl ClientTransport {
    fn disconnect(&self) {
        self.shutdown_signal.store(true, Ordering::SeqCst);
        self.outbound.close();
        if let Some(inbound) = &self.inbound {
            inbound.wake();
        }
        if let Ok(mut guard) = self.shutdown_stream.lock()
            && let Some(stream) = guard.take()
        {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
    }
}

impl Drop for ClientTransport {
    fn drop(&mut self) {
        if !self.shutdown_requested.load(Ordering::Acquire) {
            self.disconnect();
        }
    }
}

/// Which connection a request went out on, for matching a later reply or noticing that the
/// connection it depends on has been replaced. Weak, so remembering it never keeps a detached
/// session's socket open, and never mistaken for a newer connection at the same address.
#[derive(Clone, Debug)]
pub struct ConnectionToken(std::sync::Weak<ByteQueue<ClientOutbound>>);

impl ConnectionToken {
    /// Whether `client` is a handle to the connection this token was taken from.
    pub fn is(&self, client: &SessionClient) -> bool {
        std::ptr::eq(self.0.as_ptr(), Arc::as_ptr(&client.outbound))
    }
}

#[derive(Clone)]
pub struct SessionClient {
    /// RAII owner for the transport's connection and worker threads. Dropping the final
    /// reference closes the queue and socket.
    #[allow(dead_code)]
    transport: Option<Arc<ClientTransport>>,
    outbound: Arc<ByteQueue<ClientOutbound>>,
    attachment_replies: Arc<attachments::Replies>,
    transport_failed: Arc<AtomicBool>,
    inbound: Option<Arc<InboundMailbox>>,
    latest_server_metrics: Arc<Mutex<Option<TimedServerRuntimeMetrics>>>,
    metrics_request_pending: Arc<AtomicBool>,
    piped_buffer: Option<crate::platform::ipc::PipedBufferStatsHandle>,
    #[cfg(test)]
    test_observer: Option<mpsc::Sender<ClientOutbound>>,
    server_pid: Option<u32>,
    /// Filesystem family announced by the remote proxy, or the local platform for local IPC.
    pub(crate) path_family: crate::platform::paths::PathFamily,
    /// `SSH_CONNECTION` announced by the remote proxy; `None` for local IPC.
    pub(crate) ssh_connection: Option<String>,
    /// Wire generation agreed with this server.
    effective_protocol: u32,
    /// Every generation the server speaks, oldest first. A server that predates reporting its
    /// oldest is taken to speak no older generation than the one agreed.
    server_protocol: std::ops::RangeInclusive<u32>,
    /// What this connection may use beyond its generation's baseline. Every feature check goes
    /// through [`Self::supports`].
    capabilities: protocol::Capabilities,
    /// The server's release, when it said. See [`ServerMessage::Attached`].
    server_version: Option<String>,
    /// This client's host cell size in pixels, sent with the canonical PTY size so the server's
    /// PTYs report pixel dimensions the child can size images against. Read once: it is a
    /// property of the terminal this process is attached to, not of any one pane.
    cell: tui_lipan::TerminalCellSize,
}

struct HandshakeReader<'a> {
    inner: &'a mut IpcConnection,
    deadline: Instant,
    cancel_epoch: Option<u64>,
}

impl std::io::Read for HandshakeReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            if self
                .cancel_epoch
                .is_some_and(crate::session::bootstrap::remote_attach_cancelled)
            {
                return Err(io::Error::new(
                    io::ErrorKind::ConnectionAborted,
                    "reconnect cancelled",
                ));
            }
            let remaining = self.deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "session handshake deadline elapsed",
                ));
            }
            self.inner.set_read_timeout(Some(
                remaining
                    .min(Duration::from_millis(200))
                    .max(Duration::from_millis(1)),
            ))?;
            match std::io::Read::read(self.inner, buf) {
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                    ) =>
                {
                    continue;
                }
                result => return result,
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClientRuntimeStats {
    pub inbound: Option<QueueMetrics>,
    pub outbound: QueueMetrics,
    pub piped_remote: Option<ByteBufferMetrics>,
    pub server: Option<CachedServerRuntimeMetrics>,
}

/// A structured request to spawn a pane on the session server.
#[derive(Clone, Debug)]
pub struct SpawnPaneRequest {
    pub placement: Option<protocol::SpawnPlacementCommit>,
    pub pane_id: PaneId,
    pub local: bool,
    pub generation: u64,
    pub launch: Option<crate::pane::launch::PaneLaunch>,
    pub cwd: Option<String>,
    pub cols: u16,
    pub rows: u16,
    pub keep_open: bool,
    pub env: Vec<(String, String)>,
    /// The pane's own environment within `env`: [`crate::state::PaneIdentity::env`].
    pub spawn_env: Vec<(String, String)>,
    pub title: Option<String>,
    pub palette: TerminalColorPalette,
    pub shell: Vec<String>,
    pub command_shell: Vec<String>,
    /// [`crate::state::PaneIdentity::agent_resume`].
    pub agent_resume: Option<protocol::SpawnAgentResume>,
}

#[derive(Clone, Debug, PartialEq)]
// `ClientMessage::SpawnPane` (with its `shell`/`command_shell` argv, cross-platform plan Phase 4)
// makes `Control` noticeably larger than `PaneInput`. Every outbound message already goes through
// an `mpsc` channel send regardless (one heap-ish allocation either way), and this is a
// per-user-action/per-input-chunk channel, not a hot per-byte loop, so boxing `ClientMessage` here
// to shrink the enum is not worth the churn across every `ClientOutbound::Control(…)` construction
// and match site.
#[allow(clippy::large_enum_variant)]
pub(crate) enum ClientOutbound {
    Control(ClientMessage),
    PresentationAcks(Vec<protocol::PresentationAck>),
    AcquisitionAcks(Vec<protocol::AcquisitionAck>),
    PresentationInterest(Vec<protocol::PanePresentationInterest>),
    PaneInput {
        latency_sensitive: bool,
        pane_id: PaneId,
        local: bool,
        generation: u64,
        bytes: Vec<u8>,
    },
    /// Close the connection once everything queued before it is written, without a word to the
    /// server. Never written itself.
    Hangup,
    /// Raised once everything queued before it is written. Never written itself.
    Barrier(Arc<WriteBarrier>),
}

impl SessionClient {
    #[cfg(test)]
    pub(crate) fn test_channel() -> (Self, mpsc::Receiver<ClientOutbound>) {
        let outbound = Arc::new(ByteQueue::new(MAX_CLIENT_OUTBOUND_BYTES));
        let (test_tx, test_rx) = mpsc::channel();
        (
            Self {
                transport: None,
                outbound: Arc::clone(&outbound),
                attachment_replies: Arc::new(attachments::Replies::default()),
                transport_failed: Arc::new(AtomicBool::new(false)),
                inbound: None,
                latest_server_metrics: Arc::new(Mutex::new(None)),
                metrics_request_pending: Arc::new(AtomicBool::new(false)),
                piped_buffer: None,
                test_observer: Some(test_tx),
                cell: tui_lipan::TerminalCellSize::default(),
                path_family: crate::platform::paths::PathFamily::local(),
                ssh_connection: None,
                server_pid: None,
                effective_protocol: PROTOCOL_VERSION,
                server_protocol: PROTOCOL_VERSION..=PROTOCOL_VERSION,
                capabilities: protocol::Capabilities::current(),
                server_version: None,
            },
            test_rx,
        )
    }

    #[cfg(test)]
    pub(crate) fn with_capabilities(mut self, capabilities: protocol::Capabilities) -> Self {
        self.capabilities = capabilities;
        self
    }

    pub fn connect(
        endpoint: &IpcEndpoint,
        session: impl Into<String>,
        inbound: mpsc::Sender<Frame<ServerMessage>>,
    ) -> io::Result<Self> {
        let stream = endpoint.connect()?;
        Self::from_stream(stream, session, inbound)
    }

    pub fn connect_attached(
        endpoint: &IpcEndpoint,
        session: impl Into<String>,
        inbound: mpsc::Sender<Frame<ServerMessage>>,
        read_only: bool,
    ) -> io::Result<(Self, ServerMessage)> {
        let stream = endpoint.connect()?;
        Self::from_stream_attached(stream, session, inbound, read_only)
    }

    pub fn from_stream(
        stream: IpcConnection,
        session: impl Into<String>,
        inbound: mpsc::Sender<Frame<ServerMessage>>,
    ) -> io::Result<Self> {
        Ok(Self::from_stream_attached(stream, session, inbound, false)?.0)
    }

    pub fn from_stream_attached(
        stream: IpcConnection,
        session: impl Into<String>,
        inbound: mpsc::Sender<Frame<ServerMessage>>,
        read_only: bool,
    ) -> io::Result<(Self, ServerMessage)> {
        Self::from_stream_attached_with_proof(
            stream,
            session,
            inbound,
            read_only,
            protocol::AttachProof::default(),
        )
    }

    pub fn from_stream_attached_with_proof(
        stream: IpcConnection,
        session: impl Into<String>,
        inbound: mpsc::Sender<Frame<ServerMessage>>,
        read_only: bool,
        proof: protocol::AttachProof,
    ) -> io::Result<(Self, ServerMessage)> {
        Self::from_stream_attached_target(
            stream,
            session,
            InboundTarget::Channel(inbound),
            read_only,
            true,
            HEARTBEAT_POLL,
            None,
            proof,
        )
    }

    pub(crate) fn connect_attached_mailbox(
        endpoint: &IpcEndpoint,
        session: impl Into<String>,
        inbound: Arc<InboundMailbox>,
        read_only: bool,
        proof: protocol::AttachProof,
    ) -> io::Result<(Self, ServerMessage)> {
        let session = session.into();
        // A local bare endpoint puts this client on the server's own machine and account; a
        // qualified `owner/name` guest attachment must never read the owner's files outside panes.
        let shares_filesystem = !crate::session::naming::is_shared_target(&session);
        Self::from_stream_attached_target(
            endpoint.connect()?,
            session,
            InboundTarget::Mailbox(inbound),
            read_only,
            shares_filesystem,
            HEARTBEAT_POLL,
            None,
            proof,
        )
    }

    /// Attach over a stream that may not lead to this machine's filesystem.
    ///
    /// `shares_filesystem` is what an SSH attach sets to `false`: the panes run over there, so a
    /// frame the child leaves in a file over there is not something this process can open.
    pub(crate) fn from_stream_attached_mailbox(
        stream: IpcConnection,
        session: impl Into<String>,
        inbound: Arc<InboundMailbox>,
        read_only: bool,
        shares_filesystem: bool,
        proof: protocol::AttachProof,
    ) -> io::Result<(Self, ServerMessage)> {
        Self::from_stream_attached_target(
            stream,
            session,
            InboundTarget::Mailbox(inbound),
            read_only,
            shares_filesystem,
            HEARTBEAT_POLL,
            None,
            proof,
        )
    }

    /// Attach over a remote stream while limiting the handshake to the reconnect budget that
    /// remains after SSH and the remote preamble.
    pub(crate) fn from_stream_attached_mailbox_with_timeout(
        stream: IpcConnection,
        session: impl Into<String>,
        inbound: Arc<InboundMailbox>,
        read_only: bool,
        shares_filesystem: bool,
        handshake_timeout: Duration,
        cancel_epoch: Option<u64>,
        proof: protocol::AttachProof,
    ) -> io::Result<(Self, ServerMessage)> {
        Self::from_stream_attached_target(
            stream,
            session,
            InboundTarget::Mailbox(inbound),
            read_only,
            shares_filesystem,
            HEARTBEAT_POLL
                .min(handshake_timeout)
                .max(Duration::from_millis(1)),
            cancel_epoch,
            proof,
        )
    }

    fn from_stream_attached_target(
        stream: IpcConnection,
        session: impl Into<String>,
        inbound: InboundTarget,
        read_only: bool,
        shares_filesystem: bool,
        handshake_timeout: Duration,
        cancel_epoch: Option<u64>,
        proof: protocol::AttachProof,
    ) -> io::Result<(Self, ServerMessage)> {
        let mut stream = stream;
        let session: String = session.into();
        let shares_filesystem =
            shares_filesystem && !crate::session::naming::is_shared_target(&session);
        // Advice for a refused attach names commands that act on this machine, which reach a
        // remote session's server only through `--remote`.
        let advice_for = shares_filesystem.then(|| session.clone());
        let server_pid = stream.peer_pid();
        let piped_buffer = stream.piped_buffer_stats_handle();
        let mut reader = stream.try_clone()?;
        if cancel_epoch.is_some_and(crate::session::bootstrap::remote_attach_cancelled) {
            return Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "reconnect cancelled",
            ));
        }
        protocol::write_frame(
            &mut stream,
            &protocol::attach_message_with_proof(
                session,
                crate::platform::user::current_user_label(),
                read_only,
                shares_filesystem,
                proof,
            ),
        )?;
        let attached = protocol::read_frame::<_, ServerMessage>(&mut HandshakeReader {
            inner: &mut reader,
            deadline: Instant::now() + handshake_timeout,
            cancel_epoch,
        })?;
        // Keep the poll timeout after the handshake. A silent transport — sleep, a lost network,
        // or a half-open SSH pipe — never delivers EOF, so the reader has to wake on its own and
        // let the inbound watchdog expire the link.
        reader.set_read_timeout(Some(HEARTBEAT_POLL))?;
        #[cfg(windows)]
        // A pending synchronous ReadFile on a duplicated named-pipe handle can hold up WriteFile on
        // its sibling, delaying both keys and heartbeat pongs. Polling keeps the duplex path live.
        reader.set_nonblocking(true)?;
        let effective_protocol = validate_attached(advice_for.as_deref(), &attached)?;
        let (capabilities, server_version, server_protocol) = match &attached {
            ServerMessage::Attached {
                capabilities,
                rozi_version,
                protocol_version,
                protocol_min,
                ..
            } => (
                protocol::Capabilities::negotiated_for_panes(capabilities.as_ref()),
                rozi_version.clone(),
                protocol_min
                    .filter(|min| min <= protocol_version)
                    .unwrap_or(effective_protocol)
                    ..=(*protocol_version).max(effective_protocol),
            ),
            _ => unreachable!("validated attach reply"),
        };
        let metrics_enabled = capabilities.supports(protocol::Capability::RuntimeMetrics);
        let outbound = Arc::new(ByteQueue::<ClientOutbound>::new(MAX_CLIENT_OUTBOUND_BYTES));
        let shutdown_signal = Arc::new(AtomicBool::new(false));
        // The worker threads may be blocked in platform I/O. Do not construct a transport without
        // the duplicate handle used to interrupt those operations.
        let shutdown_stream = stream.try_clone()?;
        let shutdown_flush = Arc::new(ShutdownFlush::new());
        let client_inbound = inbound.mailbox();
        let transport = Arc::new(ClientTransport {
            outbound: Arc::clone(&outbound),
            inbound: client_inbound.clone(),
            shutdown_stream: Mutex::new(Some(shutdown_stream)),
            shutdown_signal: Arc::clone(&shutdown_signal),
            shutdown_flush: Arc::clone(&shutdown_flush),
            shutdown_requested: AtomicBool::new(false),
        });
        let writer_outbound = Arc::clone(&outbound);
        let writer_inbound = client_inbound.clone();
        let writer_shutdown_signal = Arc::clone(&shutdown_signal);
        let writer_shutdown_flush = Arc::clone(&shutdown_flush);
        let writer_capabilities = capabilities.clone();
        thread::spawn(move || {
            while let Some(message) = writer_outbound.pop_blocking() {
                if writer_shutdown_signal.load(Ordering::Relaxed) {
                    break;
                }
                // The same gate as `send_control`, for requests queued on the transport directly.
                if let ClientOutbound::Control(control) = &message
                    && !admits(&writer_capabilities, control)
                {
                    continue;
                }
                let ends_the_server = matches!(
                    &message,
                    ClientOutbound::Control(
                        ClientMessage::Shutdown
                            | ClientMessage::ShutdownForRestart
                            | ClientMessage::ShutdownForUpgrade
                            | ClientMessage::Detach
                    ) | ClientOutbound::Hangup
                );
                let result = match message {
                    ClientOutbound::Control(message) => {
                        let result = protocol::write_frame(&mut stream, &message);
                        if ends_the_server {
                            writer_shutdown_flush.signal();
                        }
                        result
                    }
                    ClientOutbound::AcquisitionAcks(acks) => {
                        protocol::write_acquisition_acks(&mut stream, &acks)
                    }
                    ClientOutbound::PresentationAcks(acks) => {
                        protocol::write_presentation_acks(&mut stream, &acks)
                    }
                    ClientOutbound::PresentationInterest(interest) => {
                        protocol::write_presentation_interest(&mut stream, &interest)
                    }
                    ClientOutbound::PaneInput {
                        latency_sensitive,
                        pane_id,
                        local,
                        generation,
                        bytes,
                    } => protocol::write_pane_input_with_priority(
                        &mut stream,
                        pane_id,
                        generation,
                        local,
                        latency_sensitive,
                        &bytes,
                    ),
                    // The server reads the end of the stream as the client's departure. A socket
                    // already gone has departed all the same.
                    ClientOutbound::Hangup => {
                        let _ = stream.shutdown(std::net::Shutdown::Both);
                        writer_shutdown_flush.signal();
                        Ok(())
                    }
                    ClientOutbound::Barrier(barrier) => {
                        barrier.reach();
                        Ok(())
                    }
                };
                if result.is_err() {
                    if !writer_shutdown_signal.load(Ordering::Relaxed)
                        && let Some(inbound) = &writer_inbound
                    {
                        inbound.fail("session writer disconnected".to_string());
                    }
                    break;
                }
                if ends_the_server {
                    break;
                }
            }
            writer_outbound.close();
            writer_shutdown_flush.signal();
        });
        let heartbeat_outbound = Arc::clone(&outbound);
        let reader_outbound = Arc::clone(&outbound);
        let latest_server_metrics = Arc::new(Mutex::new(None));
        let reader_metrics = Arc::clone(&latest_server_metrics);
        let metrics_request_pending = Arc::new(AtomicBool::new(false));
        let reader_metrics_request_pending = Arc::clone(&metrics_request_pending);
        let reader_shutdown_signal = Arc::clone(&shutdown_signal);
        let attachment_replies = Arc::new(attachments::Replies::default());
        let reader_attachment_replies = Arc::clone(&attachment_replies);
        thread::spawn(move || {
            forward_inbound_trusted(
                shares_filesystem,
                &mut reader,
                &inbound,
                Some(&heartbeat_outbound),
                Some(&reader_metrics),
                Some(&reader_metrics_request_pending),
                metrics_enabled,
                Some(&reader_shutdown_signal),
                HEARTBEAT_TIMEOUT,
                Some(&reader_attachment_replies),
            );
            // A failed acquisition must end the connection even if its UI mailbox is parked.
            // The transport owner retains another descriptor, so dropping this reader alone
            // does not deliver EOF to the server.
            let _ = reader.shutdown(std::net::Shutdown::Both);
            reader_shutdown_signal.store(true, Ordering::Release);
            reader_outbound.close();
        });
        let client = Self {
            transport: Some(transport),
            outbound,
            attachment_replies,
            transport_failed: Arc::new(AtomicBool::new(false)),
            inbound: client_inbound,
            latest_server_metrics,
            metrics_request_pending,
            piped_buffer,
            #[cfg(test)]
            test_observer: None,
            path_family: crate::platform::paths::PathFamily::local(),
            ssh_connection: None,
            server_pid,
            effective_protocol,
            server_protocol,
            capabilities,
            server_version,
            cell: tui_lipan::host_cell_size(),
        };
        client.request_runtime_metrics();
        Ok((client, attached))
    }

    pub fn server_pid(&self) -> Option<u32> {
        self.server_pid
    }

    /// Negotiated wire version for this connection.
    pub fn effective_protocol(&self) -> u32 {
        self.effective_protocol
    }

    /// Every generation the server speaks, which another build could attach to it with. The
    /// generation this connection agreed is only the newest both ends speak.
    pub fn server_protocol(&self) -> std::ops::RangeInclusive<u32> {
        self.server_protocol.clone()
    }

    /// Stand in for a server that speaks `protocol`.
    #[cfg(test)]
    pub(crate) fn set_server_protocol(&mut self, protocol: std::ops::RangeInclusive<u32>) {
        self.effective_protocol = *protocol.end();
        self.server_protocol = protocol;
    }

    pub fn capabilities(&self) -> &protocol::Capabilities {
        &self.capabilities
    }

    /// Whether this connection negotiated `capability`. The only feature check UI code uses.
    pub fn supports(&self, capability: protocol::Capability) -> bool {
        self.capabilities.supports(capability)
    }

    /// The release the server runs, when it reported one.
    pub fn server_version(&self) -> Option<&str> {
        self.server_version.as_deref()
    }

    /// Stand in for a server that reported `version` on attach.
    #[cfg(test)]
    pub(crate) fn set_server_version(&mut self, version: &str) {
        self.server_version = Some(version.to_string());
    }

    pub fn request_runtime_metrics(&self) {
        if !self
            .capabilities
            .supports(protocol::Capability::RuntimeMetrics)
        {
            return;
        }
        try_enqueue_runtime_metrics_request(&self.outbound, &self.metrics_request_pending);
    }

    pub fn runtime_stats(&self) -> ClientRuntimeStats {
        let queue_metrics = |stats: crate::session::queue::QueueStats| QueueMetrics {
            bytes: ByteBufferMetrics::new(stats.bytes, stats.high_water_bytes, stats.capacity),
            queued_items: stats.len as u64,
            coalesced_frames: stats.coalesced_frames,
            coalesced_bytes: stats.coalesced_bytes,
        };
        ClientRuntimeStats {
            inbound: self
                .inbound
                .as_ref()
                .map(|inbound| queue_metrics(inbound.queue.stats())),
            outbound: queue_metrics(self.outbound.stats()),
            piped_remote: self
                .piped_buffer
                .as_ref()
                .and_then(|handle| handle.stats())
                .map(|stats| {
                    ByteBufferMetrics::new(stats.current, stats.high_water, stats.capacity)
                }),
            server: self
                .latest_server_metrics
                .lock()
                .expect("server metrics cache poisoned")
                .as_ref()
                .map(TimedServerRuntimeMetrics::cached),
        }
    }

    /// Tell the server whether this client is parked — attached with its screens kept live, but not
    /// displaying the session. A parked client gives up the layout-control lease, so keeping a
    /// session open in the background never makes it look occupied to the next client to attach.
    pub fn set_parked(&self, parked: bool) {
        self.send_control(ClientMessage::SetParked { parked });
    }

    /// Ask the server to reserve this client's slot for the process that replaces it. `false` when
    /// the server cannot (see [`protocol::Capability::ClientHandoff`]); the answer arrives as
    /// [`ServerMessage::HandoffPrepared`] carrying `request_id`. The reservation does nothing until
    /// [`Self::commit_handoff`] commits it.
    pub fn prepare_handoff(&self, request_id: u64, hold: Duration) -> bool {
        self.send_control(ClientMessage::PrepareHandoff {
            request_id,
            hold_ms: u64::try_from(hold.as_millis()).unwrap_or(u64::MAX),
        })
    }

    /// Commit the reservation `token` names; answered by [`ServerMessage::HandoffCommitted`].
    pub fn commit_handoff(&self, request_id: u64, token: String) -> bool {
        self.send_control(ClientMessage::CommitHandoff { request_id, token })
    }

    /// Discard the reservation `token` names: the relaunch failed and this client stays. Answered
    /// by [`ServerMessage::HandoffAborted`].
    pub fn abort_handoff(&self, request_id: u64, token: String) -> bool {
        self.send_control(ClientMessage::AbortHandoff { request_id, token })
    }

    /// Ask the server to list one directory on its own host.
    pub fn list_directory(&self, path: String, show_hidden: bool) {
        self.send_control(ClientMessage::ListDirectory { path, show_hidden });
    }

    /// Ask the server to scan a repository on its own host for changed paths.
    pub fn list_changes(&self, root: String) {
        self.send_control(ClientMessage::ListChanges { root });
    }

    pub(crate) fn read_git_diff(&self, request_id: u64, root: String, path: String) -> bool {
        self.supports(protocol::Capability::GitDiff)
            && self.send_control(ClientMessage::ReadGitDiff {
                request_id,
                root,
                path,
                context: None,
            })
    }

    pub fn spawn_pane(&self, request: SpawnPaneRequest) {
        self.send_control(ClientMessage::SpawnPane {
            placement: request.placement,
            pane_id: request.pane_id,
            local: request.local,
            generation: request.generation,
            launch: request.launch,
            cwd: request.cwd,
            cols: request.cols,
            rows: request.rows,
            keep_open: request.keep_open,
            env: request.env,
            title: request.title,
            palette: WirePalette::from(request.palette),
            shell: request.shell,
            command_shell: request.command_shell,
            cell_width: self.cell.width,
            cell_height: self.cell.height,
            spawn_env: Some(request.spawn_env),
            agent_resume: request.agent_resume,
        });
    }

    pub fn acknowledge_presentations(&self, acks: Vec<protocol::PresentationAck>) {
        if !acks.is_empty() {
            self.send(ClientOutbound::PresentationAcks(acks));
        }
    }

    pub fn set_presentation_interest(&self, interest: Vec<protocol::PanePresentationInterest>) {
        if !interest.is_empty() {
            self.send(ClientOutbound::PresentationInterest(interest));
        }
    }

    /// Write drag-and-drop escape codes to a pane, making this client the owner of its drag.
    /// Nothing is sent to a server without drag-and-drop routing.
    pub fn send_drag_and_drop(
        &self,
        pane_id: PaneId,
        generation: u64,
        local: bool,
        escape_codes: String,
    ) {
        if !self.supports(protocol::Capability::DragAndDrop) {
            return;
        }
        let _ = self.send_control(protocol::ClientMessage::DragAndDrop {
            pane_id,
            local,
            generation,
            escape_codes,
        });
    }

    /// Guard every chunk of a linked paste against a switch to another program.
    pub fn send_linked_input(
        &self,
        pane_id: PaneId,
        generation: u64,
        launch: u64,
        bytes: Vec<u8>,
        latency_sensitive: bool,
    ) {
        // A byte in a JSON array can occupy four bytes including its comma.
        const CHUNK: usize = 64 * 1024;
        let send = |bytes| {
            self.send_control(ClientMessage::LinkedInput {
                pane_id,
                generation,
                launch,
                bytes,
                latency_sensitive,
            })
        };
        if bytes.len() <= CHUNK {
            send(bytes);
        } else {
            for chunk in bytes.chunks(CHUNK) {
                if !send(chunk.to_vec()) {
                    break;
                }
            }
        }
    }

    pub fn send_input(&self, pane_id: PaneId, generation: u64, local: bool, bytes: Vec<u8>) {
        self.send(ClientOutbound::PaneInput {
            latency_sensitive: true,
            pane_id,
            local,
            generation,
            bytes,
        });
    }
    pub fn send_continuous_input(
        &self,
        pane_id: PaneId,
        generation: u64,
        local: bool,
        bytes: Vec<u8>,
    ) {
        self.send(ClientOutbound::PaneInput {
            latency_sensitive: false,
            pane_id,
            generation,
            local,
            bytes,
        });
    }
    pub fn resize(&self, pane_id: PaneId, generation: u64, local: bool, cols: u16, rows: u16) {
        self.send_control(ClientMessage::Resize {
            pane_id,
            local,
            generation,
            cols,
            rows,
            cell_width: self.cell.width,
            cell_height: self.cell.height,
        });
    }
    /// Publish where a lifted tiled pane currently sits. Cheap enough to send per pointer event:
    /// the payload is one id and four floats, and it is dropped rather than queued once the
    /// transport fails.
    pub fn drag_update(&self, pane_id: PaneId, rect: crate::layout::shared::FracRect) {
        self.send_control(ClientMessage::DragUpdate { pane_id, rect });
    }

    /// End the lifted-pane gesture. The caller commits the resulting layout first; see
    /// [`ClientMessage::DragEnd`].
    pub fn drag_end(&self) {
        self.send_control(ClientMessage::DragEnd);
    }

    pub fn kill(&self, pane_id: PaneId, generation: u64, local: bool) {
        self.send_control(ClientMessage::Kill {
            pane_id,
            local,
            generation,
        });
    }
    pub fn set_palette(
        &self,
        pane_id: PaneId,
        generation: u64,
        local: bool,
        palette: TerminalColorPalette,
    ) {
        self.send_control(ClientMessage::SetPalette {
            pane_id,
            local,
            generation,
            palette: WirePalette::from(palette),
        });
    }
    pub fn set_pane_logging(&self, pane_id: PaneId, generation: u64, local: bool, enabled: bool) {
        self.send_control(ClientMessage::SetPaneLogging {
            pane_id,
            local,
            generation,
            enabled,
        });
    }
    pub fn set_pane_status(
        &self,
        pane_id: PaneId,
        generation: u64,
        local: bool,
        status: Option<String>,
        reason: Option<String>,
    ) {
        self.send_control(ClientMessage::SetPaneStatus {
            pane_id,
            local,
            generation,
            status,
            reason,
        });
    }

    pub fn report_agent(
        &self,
        request_id: u64,
        pane_id: PaneId,
        generation: u64,
        local: bool,
        agent: Option<String>,
        integration: String,
        state: Option<protocol::AgentState>,
        response: Option<crate::control::AgentResponsePayload>,
        reason: Option<String>,
        native_session: Option<String>,
        unless_quiet: Option<protocol::AgentState>,
        ended: bool,
        seq: u64,
    ) {
        self.send_control(ClientMessage::ReportAgent {
            response,
            request_id,
            pane_id,
            local,
            generation,
            agent,
            integration,
            state,
            reason,
            native_session,
            unless_quiet,
            ended,
            seq,
        });
    }

    pub fn report_agent_session(
        &self,
        request_id: u64,
        pane_id: PaneId,
        generation: u64,
        local: bool,
        agent: String,
        native_session: String,
    ) {
        self.send_control(ClientMessage::ReportAgentSession {
            request_id,
            pane_id,
            local,
            generation,
            agent,
            native_session,
        });
    }

    /// Ask the session server to run a session-owned control command for this client, answered
    /// by a [`ServerMessage::AttachedControlResult`] carrying `request_id`.
    pub fn attached_control(&self, request_id: u64, request: crate::control::ControlRequest) {
        self.send_control(ClientMessage::AttachedControl {
            request_id,
            request,
        });
    }

    /// Answer a layout write the server relayed to this client as layout controller.
    pub fn relayed_control_result(&self, relay_id: u64, response: crate::control::ControlResponse) {
        self.send_control(ClientMessage::RelayedControlResult { relay_id, response });
    }

    /// Stop the action call started by an earlier [`Self::attached_control`].
    pub fn cancel_attached_control(&self, request_id: u64) {
        self.send_control(ClientMessage::CancelAttachedControl { request_id });
    }

    /// Ask the host to reload its sleep policy; only a writable controller may do this.
    pub fn reload_sleep_policy(&self) {
        self.send_control(ClientMessage::ReloadSleepPolicy);
    }

    /// Ask the session server to re-read its agent definitions after a config reload.
    ///
    /// Detection is server-side, so a reload that changed `[[agents]]` or an extension's agents
    /// has no effect on live panes until the server hears about it. Ignored by the server unless
    /// this client holds the layout-control lease.
    pub fn reload_spawn_policy(&self) {
        self.send_control(ClientMessage::ReloadSpawnPolicy);
    }

    pub fn reload_agents(&self) {
        self.send_control(ClientMessage::ReloadAgents);
    }

    /// Ask the session-held publisher of `row` in a shared pane to bring it on screen.
    pub fn activate_published_row(&self, pane_id: PaneId, generation: u64, row: protocol::RowKey) {
        self.send_control(ClientMessage::ActivatePublishedRow {
            pane_id,
            generation,
            row,
        });
    }

    /// Tell the session server that finished runs of `reference` were looked at.
    pub fn mark_agent_seen(&self, reference: protocol::AgentRef, runs: Option<u64>) {
        self.send_control(ClientMessage::MarkAgentSeen { reference, runs });
    }

    /// Tell the session server whether the person is at this client, and which waiting agents they
    /// just looked at.
    pub fn report_presence(
        &self,
        focused: Option<bool>,
        idle: Duration,
        looked_at: Vec<protocol::AgentRef>,
    ) {
        self.send_control(ClientMessage::ReportPresence {
            focused,
            idle_ms: u64::try_from(idle.as_millis()).unwrap_or(u64::MAX),
            looked_at,
        });
    }

    /// Replace one publisher's rows in a pane; an empty list withdraws them.
    #[allow(clippy::too_many_arguments)]
    pub fn report_pane_rows(
        &self,
        pane_id: PaneId,
        generation: u64,
        local: bool,
        publisher: &crate::state::PublisherIdentity,
        rows: Vec<crate::session::protocol::PublishedRow>,
        epoch: u64,
        responses: Vec<crate::control::PublishedAgentResponse>,
    ) {
        self.send_control(ClientMessage::ReportPaneRows {
            epoch,
            responses,
            pane_id,
            local,
            generation,
            publisher: publisher.id.clone(),
            kind: publisher.kind,
            rows,
        });
    }
    /// Commit a new shared layout, optimistically based on `base_rev`. The server accepts it only
    /// while this client holds the lease and `base_rev` matches the current revision.
    /// `live` marks a commit made mid-gesture; see [`ClientMessage::CommitLayout`].
    pub fn commit_layout(&self, base_rev: u64, layout: SharedLayout, live: bool) {
        self.send_control(ClientMessage::CommitLayout {
            base_rev,
            layout,
            live,
        });
    }
    /// Take workspace `index` from `from` into what this client arranges; see
    /// [`ClientMessage::ClaimWorkspace`].
    pub fn claim_workspace(&self, index: usize, from: Option<crate::layout::shared::WindowToken>) {
        self.send_control(ClientMessage::ClaimWorkspace { index, from });
    }
    /// Ask the current controller for the layout-control lease. The server auto-grants only when no
    /// controller holds it; otherwise it flags the request for the controller to grant or decline.
    pub fn request_control(&self) {
        self.send_control(ClientMessage::RequestControl);
    }
    pub fn set_control_takeover(&self, allowed: bool) {
        self.send_control(ClientMessage::SetControlTakeover { allowed });
    }
    pub fn grant_control(&self, to: ClientId) {
        self.send_control(ClientMessage::GrantControl { to });
    }
    pub fn decline_control(&self, to: ClientId) {
        self.send_control(ClientMessage::DeclineControl { to });
    }
    /// Controller-only: remove another client from the session.
    pub fn evict_client(&self, target: ClientId) {
        self.send_control(ClientMessage::EvictClient { target });
    }
    /// Borrow this pane’s grid without changing its layout or its base size.
    pub(crate) fn fit_pane(&self, pane_id: PaneId, generation: u64, cols: u16, rows: u16) -> bool {
        self.send_control(ClientMessage::FitPane {
            pane_id,
            generation,
            cols,
            rows,
            cell_width: self.cell.width,
            cell_height: self.cell.height,
        })
    }

    /// Give a pane someone borrowed its own size back.
    pub fn release_pane_fit(&self, pane_id: PaneId, generation: u64) {
        self.send_control(ClientMessage::ReleasePaneFit {
            pane_id,
            generation,
        });
    }

    pub fn set_input_lock(&self, locked: bool) {
        self.send_control(ClientMessage::SetInputLock { locked });
    }

    pub fn set_session_origin(&self, origin: crate::session::origin::SessionOrigin) {
        self.send_control(ClientMessage::SetSessionOrigin { origin });
    }

    /// Identifies this connection without keeping it open.
    pub fn connection_token(&self) -> ConnectionToken {
        ConnectionToken(Arc::downgrade(&self.outbound))
    }

    pub fn worktree(&self, request_id: u64, request: protocol::WorktreeRequest) {
        self.send_control(ClientMessage::Worktree {
            request_id,
            request,
        });
    }
    /// Write pane input and have the server answer `token` in the same step, marking where the
    /// pane's output stops being older than this input (see [`ClientMessage::MarkedInput`]).
    pub fn send_marked_input(
        &self,
        pane_id: PaneId,
        generation: u64,
        local: bool,
        bytes: Vec<u8>,
        token: u64,
    ) {
        self.send_control(ClientMessage::MarkedInput {
            pane_id,
            local,
            generation,
            bytes,
            token,
        });
    }
    /// Ask the session server to encode and deliver a synthetic mouse gesture for a pane.
    pub fn send_mouse(
        &self,
        request_id: u64,
        pane_id: PaneId,
        generation: u64,
        local: bool,
        action: crate::control::MouseAction,
        mark: bool,
    ) {
        self.send_control(ClientMessage::SendMouse {
            request_id,
            pane_id,
            local,
            generation,
            action,
            mark,
        });
    }
    /// Reply to a server heartbeat.
    pub fn pong(&self, seq: u64) {
        self.send_control(ClientMessage::Pong { seq });
    }
    pub fn rename(&self, name: String) {
        self.send_control(ClientMessage::Rename { name });
    }
    /// Ask the server for a single-pane full VT replay (fallback when a binary history snapshot
    /// fails to reassemble, decode, or apply without tearing down the session connection).
    pub(crate) fn request_pane_replay(&self, pane_id: PaneId, generation: u64) {
        self.send_control(ClientMessage::RequestPaneReplay {
            pane_id,
            generation,
        });
    }

    /// End this transport so reconnect obtains a complete retained replay.
    pub(crate) fn end_for_replay(&self) {
        if let Some(transport) = &self.transport {
            transport.disconnect();
        }
    }

    /// Tell the server this client is leaving for good. A detach is the last thing a connection
    /// says, so the writer stops after it.
    pub fn detach(&self) {
        self.send_control(ClientMessage::Detach);
    }

    /// [`Self::detach`], waiting briefly for it to reach the wire. For a process about to exit: a
    /// detach still queued when it does would reach the server as a dropped connection instead.
    pub fn detach_and_wait(&self) {
        self.end_server(ClientMessage::Detach);
    }

    /// Wait until everything queued so far is on the wire. `false` when that did not happen within
    /// `timeout`: the connection failed, or the server is not reading.
    pub fn flush_within(&self, timeout: Duration) -> bool {
        if self.transport.is_none() {
            // A test channel: everything sent was handed over already.
            return true;
        }
        if self.transport_failed.load(Ordering::Acquire) {
            return false;
        }
        let barrier = Arc::new(WriteBarrier::new());
        self.send(ClientOutbound::Barrier(Arc::clone(&barrier)));
        barrier.wait(timeout)
    }

    /// Ask the server to end the session, waiting briefly for the request to reach the wire.
    ///
    /// Every caller drops its client immediately afterwards — killing, restarting, discarding a
    /// parked ephemeral, quitting. If the writer has not run by the time this wait expires, the
    /// final handle leaves the queued request and socket with the writer. The writer closes its
    /// side after attempting `Shutdown`; the reader closes when the server goes away.
    pub fn shutdown(&self) {
        self.end_server(ClientMessage::Shutdown);
    }

    /// [`Self::shutdown`] for a session about to start again under this name: its panes and
    /// snapshot end and its deployments stay.
    pub fn shutdown_for_restart(&self) {
        self.end_server(ClientMessage::ShutdownForRestart);
    }

    /// End the connection for the process replacing this client. With `token`, its last word
    /// arms the slot that token reserves, so the server holds it for the replacement; without one
    /// the connection just ends. Unlike [`Self::detach`], neither says this client is leaving for
    /// good.
    pub fn end_for_handoff(&self, token: Option<String>) {
        if let Some(token) = token {
            self.send_control(ClientMessage::DepartForHandoff { token });
        }
        self.send(ClientOutbound::Hangup);
        self.await_final_write();
    }

    fn end_server(&self, message: ClientMessage) {
        self.send_control(message);
        self.await_final_write();
    }

    /// Wait for the writer to put the last thing queued on the wire, so the process can go.
    fn await_final_write(&self) {
        if let Some(transport) = &self.transport {
            if !self.transport_failed.load(Ordering::Acquire) {
                transport.shutdown_requested.store(true, Ordering::Release);
            }
            transport.shutdown_flush.wait(SHUTDOWN_FLUSH_TIMEOUT);
        }
    }

    /// Queue a request, through the send gate: a request the server did not negotiate is not
    /// sent, and the answer is `false`. UI code asks [`Self::supports`] before offering the
    /// feature, so this only catches a caller that forgot to.
    fn send_control(&self, message: ClientMessage) -> bool {
        if !admits(&self.capabilities, &message) {
            return false;
        }
        self.send(ClientOutbound::Control(message));
        true
    }

    fn send(&self, message: ClientOutbound) {
        #[cfg(test)]
        if let Some(observer) = &self.test_observer {
            let _ = observer.send(message);
            return;
        }
        if self.transport_failed.load(Ordering::Acquire) {
            return;
        }
        let bytes = message.wire_bytes();
        if let Err(error) = self.outbound.try_push(message, bytes) {
            self.transport_failed.store(true, Ordering::Release);
            // The writer can finish before the reader sees EOF. Leave disconnect reporting
            // to the reader instead of replacing it with a spurious capacity error.
            if matches!(error, PushError::Closed(_)) {
                return;
            }
            self.outbound.close();
            if let Some(inbound) = &self.inbound {
                inbound.fail("session outbound queue exceeded 8 MiB".to_string());
            }
        }
    }
}

enum InboundTarget {
    Channel(mpsc::Sender<Frame<ServerMessage>>),
    Mailbox(Arc<InboundMailbox>),
}

impl InboundTarget {
    fn mailbox(&self) -> Option<Arc<InboundMailbox>> {
        match self {
            Self::Channel(_) => None,
            Self::Mailbox(mailbox) => Some(Arc::clone(mailbox)),
        }
    }

    fn wait_for_capacity(
        &self,
        frame: &Frame<ServerMessage>,
        shutdown: Option<&AtomicBool>,
    ) -> std::result::Result<(), ()> {
        match self {
            Self::Channel(_) => Ok(()),
            Self::Mailbox(mailbox) => mailbox.wait_for_capacity(frame, shutdown),
        }
    }

    fn send(&self, frame: Frame<ServerMessage>) -> std::result::Result<(), ()> {
        match self {
            Self::Channel(channel) => channel.send(frame).map_err(|_| ()),
            Self::Mailbox(mailbox) => mailbox.push(frame),
        }
    }

    fn send_event(
        &self,
        event: InboundEvent,
        bytes: usize,
        shutdown: Option<&AtomicBool>,
    ) -> std::result::Result<(), ()> {
        match self {
            Self::Channel(_) => Ok(()),
            Self::Mailbox(mailbox) => mailbox.push_event_weighted(event, bytes, shutdown),
        }
    }

    fn disconnected(&self) {
        if let Self::Mailbox(mailbox) = self {
            mailbox.disconnected();
        }
    }
}

#[derive(Debug)]
pub(crate) enum InboundEvent {
    Frame(Box<Frame<ServerMessage>>),
    /// A validated binary scrollback history snapshot decoded off the UI thread.
    HistorySnapshot {
        pane_id: PaneId,
        generation: u64,
        snapshot: Box<tui_lipan::TerminalHistorySnapshot>,
    },
    /// Binary history snapshot reassembly or decode failed; the UI should request a single-pane
    /// full VT replay instead of disconnecting.
    HistorySnapshotFallback {
        pane_id: PaneId,
        generation: u64,
    },
    Disconnected,
    Failed(String),
}

#[cfg(test)]
impl PartialEq for InboundEvent {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Frame(a), Self::Frame(b)) => a == b,
            (
                Self::HistorySnapshot {
                    pane_id: p1,
                    generation: g1,
                    snapshot: s1,
                },
                Self::HistorySnapshot {
                    pane_id: p2,
                    generation: g2,
                    snapshot: s2,
                },
            ) => p1 == p2 && g1 == g2 && s1.remaining_rows() == s2.remaining_rows(),
            (
                Self::HistorySnapshotFallback {
                    pane_id: p1,
                    generation: g1,
                },
                Self::HistorySnapshotFallback {
                    pane_id: p2,
                    generation: g2,
                },
            ) => p1 == p2 && g1 == g2,
            (Self::Disconnected, Self::Disconnected) => true,
            (Self::Failed(a), Self::Failed(b)) => a == b,
            _ => false,
        }
    }
}

pub struct InboundMailbox {
    queue: ByteQueue<InboundEvent>,
    scheduled: AtomicBool,
    active: AtomicBool,
    ended: AtomicBool,
    epoch: u64,
    session_name: Mutex<String>,
    link: Option<CommandLink<crate::Msg>>,
}

impl InboundMailbox {
    pub(crate) fn new(
        epoch: u64,
        session_name: String,
        link: CommandLink<crate::Msg>,
    ) -> Arc<Self> {
        Self::with_limits(
            epoch,
            session_name,
            Some(link),
            MAX_CLIENT_INBOUND_BYTES,
            MAX_CLIENT_INBOUND_MEDIA_BYTES,
            MAX_CLIENT_INBOUND_MEDIA_FILES,
        )
    }

    fn with_limits(
        epoch: u64,
        session_name: String,
        link: Option<CommandLink<crate::Msg>>,
        capacity: usize,
        media_bytes: usize,
        media_files: usize,
    ) -> Arc<Self> {
        Arc::new(Self {
            queue: ByteQueue::with_media_limits(capacity, media_bytes, media_files),
            scheduled: AtomicBool::new(false),
            active: AtomicBool::new(false),
            ended: AtomicBool::new(false),
            epoch,
            session_name: Mutex::new(session_name),
            link,
        })
    }

    #[cfg(test)]
    fn for_test_with_limits(capacity: usize, media_bytes: usize, media_files: usize) -> Arc<Self> {
        Self::with_limits(
            1,
            "test".to_string(),
            None,
            capacity,
            media_bytes,
            media_files,
        )
    }

    pub(crate) fn wake(&self) {
        self.queue.wake();
    }

    fn wait_for_capacity(
        self: &Arc<Self>,
        frame: &Frame<ServerMessage>,
        shutdown: Option<&AtomicBool>,
    ) -> std::result::Result<(), ()> {
        let bytes = inbound_frame_bytes(frame);
        let media = inbound_frame_media(frame);
        let replacement = inbound_replacement_key(frame);
        if let Err(error) = self
            .queue
            .wait_for_capacity(bytes, media, replacement, shutdown)
        {
            if shutdown.is_some_and(|sig| sig.load(Ordering::Relaxed)) {
                return Err(());
            }
            self.fail(inbound_push_error_message(
                &error,
                bytes,
                self.queue.stats().capacity,
            ));
            return Err(());
        }
        Ok(())
    }

    pub(crate) fn push(
        self: &Arc<Self>,
        frame: Frame<ServerMessage>,
    ) -> std::result::Result<(), ()> {
        // Parsing terminal graphics can briefly take longer than the socket reader needs to fill
        // this bounded mailbox. Backpressure that reader instead of tearing down a healthy local
        // session: the server still owns per-client outbox isolation, so a genuinely slow client
        // cannot stall broadcasts to everyone else.
        let bytes = inbound_frame_bytes(&frame);
        let result = enqueue_inbound_frame(&self.queue, frame);
        if let Err(error) = result {
            self.fail(inbound_push_error_message(
                &error,
                bytes,
                self.queue.stats().capacity,
            ));
            return Err(());
        }
        self.schedule();
        Ok(())
    }

    fn push_event_weighted_if(
        self: &Arc<Self>,
        event: InboundEvent,
        bytes: usize,
        worker_stop: Option<&AtomicBool>,
        shutdown: Option<&AtomicBool>,
        keep: impl FnOnce() -> bool,
    ) -> std::result::Result<(), ()> {
        if self.ended.load(Ordering::Acquire) {
            return Err(());
        }
        let capacity = self.queue.stats().capacity;
        // Charge real byte weight for decoded snapshots so a slow UI backpressures the decoder
        // worker, while clamping each snapshot and reserving headroom so live echo and control
        // frames never block behind decoded snapshots on the transport reader thread.
        let max_weight = (capacity / 4).max(1).min(capacity);
        let weight = bytes.min(max_weight);
        let reserve_headroom = if weight > 0 {
            (capacity / 4).min(capacity.saturating_sub(weight))
        } else {
            0
        };
        match self.queue.push_blocking_if(
            event,
            weight,
            reserve_headroom,
            worker_stop,
            shutdown,
            keep,
        ) {
            Ok(true) => {
                self.schedule();
                Ok(())
            }
            Ok(false) => Ok(()),
            Err(error) => {
                if worker_stop.is_some_and(|sig| sig.load(Ordering::Acquire))
                    || shutdown.is_some_and(|sig| sig.load(Ordering::Relaxed))
                    || self.ended.load(Ordering::Acquire)
                {
                    return Err(());
                }
                self.fail(inbound_push_error_message(&error, weight, capacity));
                Err(())
            }
        }
    }

    fn push_event_weighted(
        self: &Arc<Self>,
        event: InboundEvent,
        bytes: usize,
        shutdown: Option<&AtomicBool>,
    ) -> std::result::Result<(), ()> {
        self.push_event_weighted_if(event, bytes, None, shutdown, || true)
    }

    pub(crate) fn activate(self: &Arc<Self>) {
        self.active.store(true, Ordering::Release);
        self.schedule();
    }

    pub(crate) fn pop(&self) -> Option<(InboundEvent, usize, bool)> {
        self.queue.try_pop_with_bytes_and_more()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.queue.stats().len == 0
    }

    #[cfg(test)]
    pub(crate) fn drain_is_scheduled(&self) -> bool {
        self.scheduled.load(Ordering::Acquire)
    }

    pub(crate) fn session_name(&self) -> String {
        self.session_name
            .lock()
            .expect("session name poisoned")
            .clone()
    }

    /// Follow a server rename, so the end of this connection is still matched to its attachment.
    pub(crate) fn renamed(&self, session: &str) {
        let mut name = self.session_name.lock().expect("session name poisoned");
        *name = crate::session::naming::with_owner_of(&name, session);
    }

    pub(crate) fn finish_drain(self: &Arc<Self>) {
        self.scheduled.store(false, Ordering::Release);
        if self.queue.stats().len > 0 {
            self.schedule();
        }
    }

    fn disconnected(self: &Arc<Self>) {
        if !self.ended.swap(true, Ordering::AcqRel) {
            let _ = self.queue.try_push(InboundEvent::Disconnected, 0);
            self.schedule();
        }
    }

    pub(crate) fn fail(self: &Arc<Self>, message: String) {
        if !self.ended.swap(true, Ordering::AcqRel) {
            let _ = self.queue.try_push(InboundEvent::Failed(message), 0);
            self.schedule();
        }
    }

    fn schedule(self: &Arc<Self>) {
        if self.active.load(Ordering::Acquire)
            && self
                .scheduled
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            && let Some(link) = &self.link
        {
            link.send(crate::Msg::DrainSessionFrames {
                epoch: self.epoch,
                mailbox: Arc::clone(self),
            });
        }
    }
}

fn inbound_push_error_message<T>(error: &PushError<T>, bytes: usize, capacity: usize) -> String {
    match error {
        PushError::TooLarge(_) if bytes > capacity => {
            "session inbound frame exceeded 8 MiB".to_string()
        }
        PushError::TooLarge(_) => {
            "session inbound media exceeded client retention bounds".to_string()
        }
        PushError::Closed(_) => "session inbound queue closed".to_string(),
        // Blocking insertion waits for capacity, so `Full` is not produced.
        PushError::Full(_) => "session inbound queue unavailable".to_string(),
    }
}

/// Keep each pane's output in one entry within the current output-only segment. This retains
/// per-pane byte order and control-frame boundaries while avoiding one queue lock and parser call
/// per tiny interleaved frame. Independent graphics instead replace their queued predecessor.
fn enqueue_inbound_frame(
    queue: &ByteQueue<InboundEvent>,
    frame: Frame<ServerMessage>,
) -> std::result::Result<(), PushError<InboundEvent>> {
    let bytes = inbound_frame_bytes(&frame);
    let media = inbound_frame_media(&frame);
    let replacement = inbound_replacement_key(&frame);
    invalidate_inbound_replacements(queue, &frame);
    let event = InboundEvent::Frame(Box::new(frame));
    if let Some(key) = replacement {
        queue.push_blocking_latest_media(event, bytes, media, key)
    } else {
        queue.push_blocking_within_segment_media(event, bytes, media, coalesce_inbound_segment)
    }
}

fn inbound_replacement_key(frame: &Frame<ServerMessage>) -> Option<ReplacementKey> {
    match frame {
        Frame::PaneOutput {
            pane_id,
            local,
            generation,
            metadata,
            ..
        } => metadata.replacement_key(*pane_id, *local, *generation),
        _ => None,
    }
}

fn inbound_frame_media(frame: &Frame<ServerMessage>) -> MediaWeight {
    let Frame::PaneOutput {
        media: Some(media), ..
    } = frame
    else {
        return MediaWeight::default();
    };
    if !media.acquired.is_empty() {
        let bytes = media
            .acquired
            .iter()
            .fold(0usize, |acc, item| acc.saturating_add(item.file.byte_len()));
        MediaWeight {
            bytes,
            files: media.acquired.len(),
        }
    } else {
        let bytes = media
            .files
            .iter()
            .fold(0usize, |acc, item| acc.saturating_add(item.byte_len));
        MediaWeight {
            bytes,
            files: media.files.len(),
        }
    }
}

fn invalidate_inbound_replacements(queue: &ByteQueue<InboundEvent>, frame: &Frame<ServerMessage>) {
    match frame {
        // A send's wait takes its baseline at the mark: nothing after it may overtake it.
        Frame::Control(
            ServerMessage::Attached { .. }
            | ServerMessage::InputMarked { .. }
            | ServerMessage::SendMouseResult { .. },
        ) => queue.clear_replacements(),
        Frame::Control(ServerMessage::PaneReset { pane_id, .. }) => {
            queue.invalidate_replacements(*pane_id, false)
        }
        Frame::Control(
            ServerMessage::Resized { pane_id, local, .. }
            | ServerMessage::Exited { pane_id, local, .. }
            | ServerMessage::SpawnResult { pane_id, local, .. },
        ) => queue.invalidate_replacements(*pane_id, *local),
        Frame::PaneOutput {
            pane_id,
            local,
            metadata,
            ..
        } if !matches!(
            metadata.class,
            protocol::OutputClass::IndependentGraphics { .. }
        ) =>
        {
            queue.invalidate_replacements(*pane_id, *local)
        }
        _ => {}
    }
}

fn inbound_frame_bytes(frame: &Frame<ServerMessage>) -> usize {
    match frame {
        Frame::PaneBytes { bytes, .. } => bytes.len().saturating_add(protocol::PANE_FRAME_OVERHEAD),
        Frame::PaneOutput { bytes, .. } => bytes
            .len()
            .saturating_add(protocol::PANE_OUTPUT_FRAME_OVERHEAD),
        Frame::PaneHistorySnapshot { bytes, .. } => bytes
            .len()
            .saturating_add(protocol::PANE_HISTORY_SNAPSHOT_OVERHEAD),
        Frame::PresentationAcks(acks) => 5 + acks.len() * 21,
        Frame::AcquisitionAcks(acks) => 5 + acks.len() * 21,
        Frame::PresentationInterest(interest) => 5 + interest.len() * 15,
        Frame::Control(message) => serde_json::to_vec(message)
            .map(|bytes| bytes.len().saturating_add(5))
            .unwrap_or(5),
    }
}

fn coalesce_inbound_segment(
    queued: &mut InboundEvent,
    next: &InboundEvent,
    adjacent: bool,
) -> SegmentCoalesce {
    let (InboundEvent::Frame(queued), InboundEvent::Frame(next)) = (queued, next) else {
        return SegmentCoalesce::Barrier;
    };
    let (
        Frame::PaneOutput {
            media: None,
            metadata,
            pane_id,
            local,
            generation,
            bytes,
        },
        Frame::PaneOutput {
            media: None,
            metadata: next_metadata,
            pane_id: next_pane,
            local: next_local,
            generation: next_generation,
            bytes: next_bytes,
        },
    ) = (queued.as_mut(), next.as_ref())
    else {
        return SegmentCoalesce::Barrier;
    };
    if !matches!(metadata.class, protocol::OutputClass::Ordered)
        || !matches!(next_metadata.class, protocol::OutputClass::Ordered)
    {
        return SegmentCoalesce::Barrier;
    }
    if pane_id != next_pane || local != next_local || generation != next_generation {
        return SegmentCoalesce::Continue;
    }
    if !adjacent && bytes.len().saturating_add(next_bytes.len()) > MAX_INTERLEAVED_PANE_BYTES {
        // This matching bucket cannot take the bytes. Older same-pane entries are behind it in
        // the pane transcript, so they are no longer valid merge targets.
        return SegmentCoalesce::Barrier;
    }
    bytes.extend_from_slice(next_bytes);
    *metadata = *next_metadata;
    SegmentCoalesce::Merged
}

impl ClientOutbound {
    fn wire_bytes(&self) -> usize {
        match self {
            Self::Control(message) => protocol::control_frame_wire_bytes(message),
            Self::PresentationAcks(acks) => 5 + acks.len() * 21,
            Self::AcquisitionAcks(acks) => 5 + acks.len() * 21,
            Self::PresentationInterest(interest) => 5 + interest.len() * 15,
            Self::PaneInput { bytes, .. } => {
                bytes.len().saturating_add(protocol::PANE_FRAME_OVERHEAD)
            }
            Self::Hangup | Self::Barrier(_) => 0,
        }
    }
}

fn plain_access_message(message: &str, code: &str, fallback: &str) -> String {
    let trimmed = message.trim();
    if trimmed.is_empty() || trimmed.contains(code) {
        fallback.to_string()
    } else {
        trimmed.to_string()
    }
}

/// Validate the attach reply and return the negotiated wire version.
/// `local_session` names the session when its server runs on this machine, for advice on a refusal.
fn validate_attached(local_session: Option<&str>, attached: &ServerMessage) -> io::Result<u32> {
    let advice = || match local_session {
        Some(name) => crate::session::discovery::incompatible_session_advice(name),
        None => "update rozi on both ends, or restart the session on its host".to_string(),
    };
    if let ServerMessage::Error { code, message, .. } = attached {
        // A version skew (an older server still running an earlier wire protocol) is the common
        // cause here; give the user something actionable instead of a debug dump.
        let detail = if code == crate::session::protocol::PROTOCOL_MISMATCH_ERROR_CODE {
            format!(
                "runs an incompatible rozi version ({message}); {}",
                advice()
            )
        } else if code == crate::session::protocol::NOT_SHARED_ERROR_CODE {
            plain_access_message(message, code, "this session is not shared with you")
        } else if code == crate::session::protocol::PERMISSION_DENIED_ERROR_CODE {
            plain_access_message(
                message,
                code,
                "your role in this session does not allow that",
            )
        } else {
            message.clone()
        };
        return Err(io::Error::new(io::ErrorKind::InvalidData, detail));
    }
    let ServerMessage::Attached {
        protocol_version: server_max,
        effective_protocol,
        ..
    } = attached
    else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("attach handshake failed: {attached:?}"),
        ));
    };
    // Pre-negotiation servers omit effective_protocol (serde default 0) and echo their own
    // protocol_version; treat that echo as the effective version.
    let effective = if *effective_protocol == 0 {
        *server_max
    } else {
        *effective_protocol
    };
    if !(MIN_SUPPORTED_PROTOCOL..=PROTOCOL_VERSION).contains(&effective) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "runs an incompatible rozi version (negotiated protocol {effective}; client supports {MIN_SUPPORTED_PROTOCOL}-{PROTOCOL_VERSION}); {}",
                advice()
            ),
        ));
    }
    Ok(effective)
}

enum TransportFrameDisposition {
    Forward,
    Consumed,
    Disconnect,
}

fn handle_transport_frame(
    frame: &Frame<ServerMessage>,
    outbound: Option<&Arc<ByteQueue<ClientOutbound>>>,
    latest_server_metrics: Option<&Arc<Mutex<Option<TimedServerRuntimeMetrics>>>>,
    metrics_request_pending: Option<&Arc<AtomicBool>>,
    request_metrics_on_heartbeat: bool,
    shutdown_signal: Option<&Arc<AtomicBool>>,
) -> TransportFrameDisposition {
    if let Frame::Control(ServerMessage::Ping { seq }) = frame
        && let Some(outbound) = outbound
    {
        if shutdown_signal.is_some_and(|signal| signal.load(Ordering::Relaxed)) {
            return TransportFrameDisposition::Disconnect;
        }
        let pong = ClientOutbound::Control(ClientMessage::Pong { seq: *seq });
        let bytes = pong.wire_bytes();
        if outbound.try_push(pong, bytes).is_err() {
            return TransportFrameDisposition::Disconnect;
        }
        if request_metrics_on_heartbeat
            && (seq & protocol::HISTORY_PACE_PING_FLAG) == 0
            && let Some(pending) = metrics_request_pending
        {
            try_enqueue_runtime_metrics_request(outbound, pending);
        }
        return TransportFrameDisposition::Consumed;
    }
    if let Frame::Control(ServerMessage::RuntimeMetrics { metrics }) = frame
        && let Some(cache) = latest_server_metrics
    {
        *cache.lock().expect("server metrics cache poisoned") = Some(
            TimedServerRuntimeMetrics::received(metrics.as_ref().clone()),
        );
        if let Some(pending) = metrics_request_pending {
            pending.store(false, Ordering::Release);
        }
    }
    TransportFrameDisposition::Forward
}

/// Decides when inbound silence means the transport is dead.
///
/// Awake silence past the timeout expires the link. A long gap between two checks means the reader
/// did not run (suspend, or a process stall), and every link sees it at once on wake, including
/// healthy local sockets whose server never noticed. Instead of dropping them all, the watchdog
/// gives the link [`WAKE_GRACE`] of awake time to be heard from and only expires it if it stays
/// silent. The gap is measured on both clocks because platforms disagree on suspend: Linux and
/// macOS `Instant` stops while suspended and only the wall clock jumps, but Windows `Instant`
/// (QueryPerformanceCounter) keeps counting. A wall clock stepped backwards is ignored.
struct SilenceWatchdog {
    timeout: Duration,
    wake_gap: Duration,
    wake_grace: Duration,
    last_heard: Instant,
    last_check_instant: Instant,
    last_check_wall: SystemTime,
    wake_deadline: Option<Instant>,
}

impl SilenceWatchdog {
    fn new(
        timeout: Duration,
        wake_gap: Duration,
        wake_grace: Duration,
        now_instant: Instant,
        now_wall: SystemTime,
    ) -> Self {
        Self {
            timeout,
            wake_gap,
            wake_grace,
            last_heard: now_instant,
            last_check_instant: now_instant,
            last_check_wall: now_wall,
            wake_deadline: None,
        }
    }

    fn heard(&mut self, now_instant: Instant, now_wall: SystemTime) {
        self.last_heard = now_instant;
        self.last_check_instant = now_instant;
        self.last_check_wall = now_wall;
        self.wake_deadline = None;
    }

    fn expired(&mut self, now_instant: Instant, now_wall: SystemTime) -> bool {
        let instant_gap = now_instant.saturating_duration_since(self.last_check_instant);
        let wall_gap = now_wall
            .duration_since(self.last_check_wall)
            .unwrap_or_default();
        self.last_check_instant = now_instant;
        self.last_check_wall = now_wall;
        if instant_gap.max(wall_gap) >= self.wake_gap {
            self.wake_deadline = Some(now_instant + self.wake_grace);
        }
        if let Some(deadline) = self.wake_deadline {
            return now_instant >= deadline;
        }
        now_instant.saturating_duration_since(self.last_heard) >= self.timeout
    }
}

#[cfg(test)]
fn forward_inbound<R: std::io::Read>(
    reader: &mut R,
    inbound: &InboundTarget,
    outbound: Option<&Arc<ByteQueue<ClientOutbound>>>,
    latest_server_metrics: Option<&Arc<Mutex<Option<TimedServerRuntimeMetrics>>>>,
    metrics_request_pending: Option<&Arc<AtomicBool>>,
    request_metrics_on_heartbeat: bool,
    shutdown_signal: Option<&Arc<AtomicBool>>,
    heartbeat_timeout: Duration,
    attachment_replies: Option<&attachments::Replies>,
) {
    forward_inbound_trusted(
        false,
        reader,
        inbound,
        outbound,
        latest_server_metrics,
        metrics_request_pending,
        request_metrics_on_heartbeat,
        shutdown_signal,
        heartbeat_timeout,
        attachment_replies,
    )
}

/// Acquisition is serial on the transport reader. Every acknowledgement is therefore a proven
/// prefix even when the UI subsequently coalesces, hides, parks, resets or buffers the envelope.
fn acquire_frame_media(
    frame: &mut Frame<ServerMessage>,
    trusted_local: bool,
    acks: &mut Vec<protocol::AcquisitionAck>,
) -> io::Result<()> {
    let Frame::PaneOutput {
        pane_id,
        local,
        generation,
        media: Some(media),
        bytes,
        ..
    } = frame
    else {
        return Ok(());
    };
    if !trusted_local {
        return Err(io::Error::other(
            "remote output named a local immutable file",
        ));
    }
    for binding in &media.files {
        let file = tui_lipan::TerminalImmutableFile::acquire(
            &binding.path,
            binding.byte_len,
            binding.format,
        )?;
        let acquired = tui_lipan::TerminalOutputMedia {
            command_range: binding.command_range.clone(),
            file,
        };
        acquired.validate_command(bytes)?;
        media.acquired.push(acquired);
    }
    acks.push(protocol::AcquisitionAck {
        local: *local,
        pane_id: *pane_id,
        generation: *generation,
        sequence: media.acquisition_sequence,
    });
    Ok(())
}

fn enqueue_acquisition_acks(
    outbound: Option<&Arc<ByteQueue<ClientOutbound>>>,
    acks: Vec<protocol::AcquisitionAck>,
) -> bool {
    if acks.is_empty() {
        return true;
    }
    let Some(outbound) = outbound else {
        return false;
    };
    let ack = ClientOutbound::AcquisitionAcks(acks);
    let len = ack.wire_bytes();
    outbound
        .try_push_with(ack, len, |queued, next| {
            let (ClientOutbound::AcquisitionAcks(queued), ClientOutbound::AcquisitionAcks(next)) =
                (queued, next)
            else {
                return false;
            };
            if queued.len().saturating_add(next.len()) > 4096 {
                return false;
            }
            queued.extend_from_slice(next);
            true
        })
        .is_ok()
}

/// Maximum concurrent incomplete `PaneHistorySnapshot` streams retained off-thread before
/// rejecting new incomplete streams into per-pane VT fallback.
const MAX_PENDING_HISTORY_SNAPSHOTS: usize = 64;
/// Maximum total raw bytes buffered across pending reassembly buffers plus queued worker decode
/// jobs on a single connection. Keeps multi-pane large histories (e.g. 8 panes × ~10 MiB Han)
/// from tripping spurious full-VT fallbacks while still bounding total client memory.
const MAX_TOTAL_HISTORY_SNAPSHOT_BYTES: usize = 128 * 1024 * 1024;
/// Bound for per-stream failure deduplication entries so a misbehaving peer cannot grow the set.
const MAX_FAILED_HISTORY_STREAMS: usize = 256;

/// Bounded transport-reader reassembler for chunked `PaneHistorySnapshot` frames.
///
/// Only reassembles raw payload bytes; actual `TerminalHistorySnapshot::decode` runs on a
/// dedicated [`HistoryDecodeWorker`] thread so large histories never block live output frames on
/// the connection reader.
#[derive(Default)]
struct HistorySnapshotReassembler {
    pending: std::collections::HashMap<(PaneId, u64), Vec<u8>>,
    failed: std::collections::HashSet<(PaneId, u64)>,
    total_bytes: usize,
}

enum ReassembledHistory {
    Incomplete,
    Complete(Vec<u8>),
    Fallback,
}

impl HistorySnapshotReassembler {
    fn clear_pane(&mut self, pane_id: PaneId, _generation: u64) {
        let mut removed_bytes = 0usize;
        self.pending.retain(|&(id, _), buf| {
            if id == pane_id {
                removed_bytes = removed_bytes.saturating_add(buf.len());
                false
            } else {
                true
            }
        });
        self.failed.retain(|&(id, _)| id != pane_id);
        self.total_bytes = self.total_bytes.saturating_sub(removed_bytes);
    }

    fn record_failure(&mut self, key: (PaneId, u64)) -> ReassembledHistory {
        if self.failed.contains(&key) {
            return ReassembledHistory::Incomplete;
        }
        if self.failed.len() >= MAX_FAILED_HISTORY_STREAMS {
            self.failed.clear();
        }
        self.failed.insert(key);
        ReassembledHistory::Fallback
    }

    fn push(
        &mut self,
        pane_id: PaneId,
        generation: u64,
        flags: u8,
        chunk: Vec<u8>,
        queued_decode_bytes: usize,
    ) -> ReassembledHistory {
        let valid_flags =
            protocol::PANE_HISTORY_SNAPSHOT_FLAG_START | protocol::PANE_HISTORY_SNAPSHOT_FLAG_END;
        let key = (pane_id, generation);
        if flags & !valid_flags != 0 {
            self.clear_pane(pane_id, generation);
            return self.record_failure(key);
        }
        let start = flags & protocol::PANE_HISTORY_SNAPSHOT_FLAG_START != 0;
        let end = flags & protocol::PANE_HISTORY_SNAPSHOT_FLAG_END != 0;

        if start {
            self.clear_pane(pane_id, generation);
            if chunk.len() > protocol::MAX_HISTORY_SNAPSHOT_BYTES
                || self
                    .total_bytes
                    .saturating_add(queued_decode_bytes)
                    .saturating_add(chunk.len())
                    > MAX_TOTAL_HISTORY_SNAPSHOT_BYTES
            {
                return self.record_failure(key);
            }
            if end {
                return ReassembledHistory::Complete(chunk);
            }
            if self.pending.len() >= MAX_PENDING_HISTORY_SNAPSHOTS {
                return self.record_failure(key);
            }
            self.total_bytes += chunk.len();
            self.pending.insert(key, chunk);
            return ReassembledHistory::Incomplete;
        }

        // Non-START chunk without an active buffer is rejected cleanly once per stream.
        let Some(existing_len) = self.pending.get(&key).map(Vec::len) else {
            return self.record_failure(key);
        };
        if self
            .total_bytes
            .saturating_add(queued_decode_bytes)
            .saturating_add(chunk.len())
            > MAX_TOTAL_HISTORY_SNAPSHOT_BYTES
            || existing_len.saturating_add(chunk.len()) > protocol::MAX_HISTORY_SNAPSHOT_BYTES
        {
            self.clear_pane(pane_id, generation);
            return self.record_failure(key);
        }
        if let Some(buf) = self.pending.get_mut(&key) {
            buf.extend_from_slice(&chunk);
            self.total_bytes += chunk.len();
        }
        if !end {
            return ReassembledHistory::Incomplete;
        }
        let raw = self.pending.remove(&key).unwrap_or_default();
        self.total_bytes = self.total_bytes.saturating_sub(raw.len());
        ReassembledHistory::Complete(raw)
    }
}

struct HistoryDecodeJob {
    pane_id: PaneId,
    generation: u64,
    reset_seq: u64,
    raw: Vec<u8>,
}

/// Dedicated per-connection worker thread that decodes reassembled `TLNH` payloads off both the UI
/// thread and the transport reader thread, so large histories never delay live echo frames.
struct HistoryDecodeWorker {
    tx: Option<mpsc::Sender<HistoryDecodeJob>>,
    handle: Option<thread::JoinHandle<()>>,
    in_flight_bytes: Arc<AtomicUsize>,
    reset_epochs: Arc<Mutex<std::collections::HashMap<PaneId, u64>>>,
    worker_stop: Arc<AtomicBool>,
}

impl HistoryDecodeWorker {
    fn new() -> Self {
        Self {
            tx: None,
            handle: None,
            in_flight_bytes: Arc::new(AtomicUsize::new(0)),
            reset_epochs: Arc::new(Mutex::new(std::collections::HashMap::new())),
            worker_stop: Arc::new(AtomicBool::new(false)),
        }
    }

    fn in_flight_bytes(&self) -> usize {
        self.in_flight_bytes.load(Ordering::Acquire)
    }

    fn bump_reset_epoch(&self, pane_id: PaneId) {
        let mut epochs = self.reset_epochs.lock().expect("reset epochs poisoned");
        let entry = epochs.entry(pane_id).or_insert(0);
        *entry = entry.wrapping_add(1);
    }

    fn current_reset_epoch(&self, pane_id: PaneId) -> u64 {
        self.reset_epochs
            .lock()
            .expect("reset epochs poisoned")
            .get(&pane_id)
            .copied()
            .unwrap_or(0)
    }

    fn submit(
        &mut self,
        pane_id: PaneId,
        generation: u64,
        raw: Vec<u8>,
        mailbox: Option<Arc<InboundMailbox>>,
        shutdown: Option<&Arc<AtomicBool>>,
    ) -> bool {
        let Some(mailbox) = mailbox else {
            return true;
        };
        let reset_seq = self.current_reset_epoch(pane_id);
        let raw_len = raw.len();
        if self.tx.is_none() {
            let (tx, rx) = mpsc::channel::<HistoryDecodeJob>();
            let in_flight = Arc::clone(&self.in_flight_bytes);
            let epochs = Arc::clone(&self.reset_epochs);
            let worker_stop = Arc::clone(&self.worker_stop);
            let shutdown_flag = shutdown.cloned();
            let mailbox_worker = Arc::clone(&mailbox);
            let spawned = thread::Builder::new()
                .name("rozi-history-decode".to_string())
                .spawn(move || {
                    while let Ok(job) = rx.recv() {
                        let len = job.raw.len();
                        if worker_stop.load(Ordering::Acquire)
                            || shutdown_flag
                                .as_ref()
                                .is_some_and(|sig| sig.load(Ordering::Relaxed))
                        {
                            in_flight.fetch_sub(len, Ordering::AcqRel);
                            break;
                        }
                        let still_current = || {
                            epochs
                                .lock()
                                .expect("reset epochs poisoned")
                                .get(&job.pane_id)
                                .copied()
                                .unwrap_or(0)
                                == job.reset_seq
                        };
                        if !still_current() {
                            in_flight.fetch_sub(len, Ordering::AcqRel);
                            continue;
                        }
                        let decoded = tui_lipan::TerminalHistorySnapshot::decode(&job.raw);
                        drop(job.raw);
                        in_flight.fetch_sub(len, Ordering::AcqRel);
                        if !still_current() {
                            continue;
                        }
                        let (event, weight) = match decoded {
                            Ok(snapshot) => (
                                InboundEvent::HistorySnapshot {
                                    pane_id: job.pane_id,
                                    generation: job.generation,
                                    snapshot: Box::new(snapshot),
                                },
                                len,
                            ),
                            Err(_) => (
                                InboundEvent::HistorySnapshotFallback {
                                    pane_id: job.pane_id,
                                    generation: job.generation,
                                },
                                0,
                            ),
                        };
                        // Re-check `still_current` atomically under the mailbox lock after waiting
                        // for capacity so a decoded snapshot can never be queued after a newer
                        // same-generation `PaneReset` or `Exited`.
                        if mailbox_worker
                            .push_event_weighted_if(
                                event,
                                weight,
                                Some(&worker_stop),
                                shutdown_flag.as_deref(),
                                still_current,
                            )
                            .is_err()
                        {
                            break;
                        }
                    }
                });
            match spawned {
                Ok(handle) => {
                    self.tx = Some(tx);
                    self.handle = Some(handle);
                }
                Err(_) => {
                    // Thread spawn failed: fall back synchronously rather than dropping history.
                    let event = match tui_lipan::TerminalHistorySnapshot::decode(&raw) {
                        Ok(snapshot) => InboundEvent::HistorySnapshot {
                            pane_id,
                            generation,
                            snapshot: Box::new(snapshot),
                        },
                        Err(_) => InboundEvent::HistorySnapshotFallback {
                            pane_id,
                            generation,
                        },
                    };
                    let weight = if matches!(event, InboundEvent::HistorySnapshot { .. }) {
                        raw_len
                    } else {
                        0
                    };
                    return mailbox
                        .push_event_weighted(event, weight, shutdown.map(Arc::as_ref))
                        .is_ok();
                }
            }
        }
        self.in_flight_bytes.fetch_add(raw_len, Ordering::AcqRel);
        let job = HistoryDecodeJob {
            pane_id,
            generation,
            reset_seq,
            raw,
        };
        if let Some(tx) = &self.tx
            && tx.send(job).is_ok()
        {
            true
        } else {
            self.in_flight_bytes.fetch_sub(raw_len, Ordering::AcqRel);
            false
        }
    }

    fn finish(mut self, mailbox: Option<&Arc<InboundMailbox>>, abort: bool) {
        self.tx = None;
        if abort {
            self.worker_stop.store(true, Ordering::Release);
        }
        if let Some(mailbox) = mailbox {
            mailbox.wake();
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn forward_inbound_trusted<R: std::io::Read>(
    trusted_local: bool,
    reader: &mut R,
    inbound: &InboundTarget,
    outbound: Option<&Arc<ByteQueue<ClientOutbound>>>,
    latest_server_metrics: Option<&Arc<Mutex<Option<TimedServerRuntimeMetrics>>>>,
    metrics_request_pending: Option<&Arc<AtomicBool>>,
    request_metrics_on_heartbeat: bool,
    shutdown_signal: Option<&Arc<AtomicBool>>,
    heartbeat_timeout: Duration,
    attachment_replies: Option<&attachments::Replies>,
) {
    let mut decoder = protocol::FrameDecoder::default();
    let mut history_reassembler = HistorySnapshotReassembler::default();
    let mut history_decoder = HistoryDecodeWorker::new();
    let mut read_aborted = false;
    let mut watchdog = SilenceWatchdog::new(
        heartbeat_timeout,
        WAKE_GAP.min(heartbeat_timeout),
        WAKE_GRACE.min(heartbeat_timeout),
        Instant::now(),
        SystemTime::now(),
    );
    'read: loop {
        if shutdown_signal.is_some_and(|sig| sig.load(Ordering::Relaxed)) {
            break;
        }
        let would_block = match decoder.read_from_status(reader) {
            Ok(protocol::FrameReadStatus::Eof) => break,
            Ok(protocol::FrameReadStatus::Read(_)) => {
                watchdog.heard(Instant::now(), SystemTime::now());
                false
            }
            Ok(protocol::FrameReadStatus::WouldBlock) => {
                if watchdog.expired(Instant::now(), SystemTime::now()) {
                    break;
                }
                true
            }
            Err(_) => break,
        };
        loop {
            if shutdown_signal.is_some_and(|sig| sig.load(Ordering::Relaxed)) {
                break 'read;
            }
            match decoder.next_frame::<ServerMessage>() {
                Ok(Some(mut frame)) => {
                    if let Frame::Control(ServerMessage::AttachmentAck { transfer_id, error }) =
                        &frame
                    {
                        if let Some(replies) = attachment_replies {
                            replies.acknowledge(*transfer_id, error.clone());
                        }
                        continue;
                    }
                    if let Frame::Control(
                        ServerMessage::PaneReset {
                            pane_id,
                            generation,
                            ..
                        }
                        | ServerMessage::Exited {
                            pane_id,
                            local: false,
                            generation,
                            ..
                        },
                    ) = &frame
                    {
                        history_reassembler.clear_pane(*pane_id, *generation);
                        history_decoder.bump_reset_epoch(*pane_id);
                    }
                    if let Frame::PaneHistorySnapshot {
                        pane_id,
                        generation,
                        flags,
                        bytes,
                    } = frame
                    {
                        let queued = history_decoder.in_flight_bytes();
                        match history_reassembler.push(pane_id, generation, flags, bytes, queued) {
                            ReassembledHistory::Incomplete => {}
                            ReassembledHistory::Complete(raw) => {
                                if !history_decoder.submit(
                                    pane_id,
                                    generation,
                                    raw,
                                    inbound.mailbox(),
                                    shutdown_signal,
                                ) {
                                    read_aborted = true;
                                    break 'read;
                                }
                            }
                            ReassembledHistory::Fallback => {
                                if inbound
                                    .send_event(
                                        InboundEvent::HistorySnapshotFallback {
                                            pane_id,
                                            generation,
                                        },
                                        0,
                                        shutdown_signal.map(Arc::as_ref),
                                    )
                                    .is_err()
                                {
                                    read_aborted = true;
                                    break 'read;
                                }
                            }
                        }
                        continue;
                    }
                    match handle_transport_frame(
                        &frame,
                        outbound,
                        latest_server_metrics,
                        metrics_request_pending,
                        request_metrics_on_heartbeat,
                        shutdown_signal,
                    ) {
                        TransportFrameDisposition::Forward => {}
                        TransportFrameDisposition::Consumed => continue,
                        TransportFrameDisposition::Disconnect => {
                            read_aborted = true;
                            break 'read;
                        }
                    }
                    // Wait for client retention capacity before importing or acknowledging a file:
                    // the server keeps its obligation pinned until the ACK arrives, so a lagging
                    // UI applies backpressure to the connection rather than accumulating unbounded
                    // client hard links behind the 8 MiB wire-byte mailbox limit.
                    if inbound
                        .wait_for_capacity(&frame, shutdown_signal.map(Arc::as_ref))
                        .is_err()
                    {
                        read_aborted = true;
                        break 'read;
                    }
                    let mut acks = Vec::new();
                    if acquire_frame_media(&mut frame, trusted_local, &mut acks).is_err() {
                        read_aborted = true;
                        break 'read;
                    }
                    if !enqueue_acquisition_acks(outbound, acks) {
                        read_aborted = true;
                        break 'read;
                    }
                    if inbound.send(frame).is_err() {
                        read_aborted = true;
                        break 'read;
                    }
                }
                Ok(None) => break,
                Err(_) => {
                    read_aborted = true;
                    break 'read;
                }
            }
        }
        if would_block {
            thread::sleep(Duration::from_millis(1));
        }
    }
    let mailbox_ref = inbound.mailbox();
    let abort_worker = read_aborted
        || shutdown_signal.is_some_and(|sig| sig.load(Ordering::Relaxed))
        || mailbox_ref
            .as_ref()
            .is_some_and(|m| m.ended.load(Ordering::Acquire));
    history_decoder.finish(mailbox_ref.as_ref(), abort_worker);
    if let Some(replies) = attachment_replies {
        replies.disconnect();
    }
    inbound.disconnected();
}

/// The client's send gate: whether the server negotiated what `message` needs.
fn admits(capabilities: &protocol::Capabilities, message: &ClientMessage) -> bool {
    message
        .required_capability()
        .is_none_or(|capability| capabilities.supports(capability))
}

fn try_enqueue_runtime_metrics_request(outbound: &ByteQueue<ClientOutbound>, pending: &AtomicBool) {
    if pending.swap(true, Ordering::AcqRel) {
        return;
    }
    let request = ClientOutbound::Control(ClientMessage::RequestRuntimeMetrics);
    let bytes = request.wire_bytes();
    // Instrumentation is best-effort and must never fail the transport.
    if outbound.try_push(request, bytes).is_err() {
        pending.store(false, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::protocol::SessionInstanceId;
    #[cfg(unix)]
    use std::io::Read;
    #[cfg(unix)]
    use std::os::unix::net::UnixStream;

    /// A relaunch replaces the process only once every connection proved its queue is written; a
    /// writer that never gets there must read as not flushed, however it stopped.
    #[test]
    fn a_write_barrier_proves_only_what_the_writer_reached() {
        let barrier = Arc::new(WriteBarrier::new());
        assert!(
            !barrier.wait(Duration::from_millis(10)),
            "nothing reached it"
        );
        let reached = Arc::clone(&barrier);
        let writer = thread::spawn(move || reached.reach());
        assert!(barrier.wait(Duration::from_secs(5)));
        writer.join().unwrap();

        // A writer that stops first drops the barrier unreached.
        let abandoned = Arc::new(WriteBarrier::new());
        drop(ClientOutbound::Barrier(Arc::clone(&abandoned)));
        assert!(!abandoned.wait(Duration::from_millis(10)));
    }

    #[cfg(unix)]
    #[test]
    fn a_connection_whose_writer_stopped_does_not_flush() {
        let (client_stream, mut server_stream) = UnixStream::pair().expect("socket pair");
        let (inbound_tx, _inbound_rx) = mpsc::channel();
        let attached = attached_message();
        let server = thread::spawn(move || {
            let _: ClientMessage = protocol::read_frame(&mut server_stream).expect("read attach");
            protocol::write_frame(&mut server_stream, &attached).expect("write attached");
            // Reads until the client leaves.
            while let Ok(message) = protocol::read_frame::<_, ClientMessage>(&mut server_stream) {
                if message == ClientMessage::Detach {
                    break;
                }
            }
        });
        let (client, _) = SessionClient::from_stream_attached(
            crate::platform::ipc::IpcConnection::from_unix(client_stream),
            "test",
            inbound_tx,
            false,
        )
        .expect("attach");
        assert!(client.flush_within(Duration::from_secs(5)));
        // A detach is the last thing a connection says; its writer stops after it.
        client.detach_and_wait();
        server.join().unwrap();
        assert!(
            !client.flush_within(Duration::from_millis(200)),
            "a writer that has stopped proves nothing"
        );
    }

    fn attached_message() -> ServerMessage {
        ServerMessage::Attached {
            capabilities: None,
            session_instance: SessionInstanceId::for_test("test"),
            protocol_version: PROTOCOL_VERSION,
            effective_protocol: PROTOCOL_VERSION,
            session: "test".to_string(),
            client_id: 7,
            panes: Vec::new(),
            layout_rev: 0,
            layout: None,
            controller: Some(7),
            clients: Vec::new(),
            input_locked: false,
            allow_takeover: false,
            origin: crate::session::origin::SessionOrigin::default(),
            rozi_version: None,
            handoff_claimed: None,
            protocol_min: None,
        }
    }

    #[test]
    #[cfg(unix)]
    fn failed_acquisition_closes_the_transport_without_ui_dispatch() {
        let (client_stream, mut server_stream) = UnixStream::pair().unwrap();
        server_stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let server = std::thread::spawn(move || {
            let _: ClientMessage = protocol::read_frame(&mut server_stream).unwrap();
            protocol::write_frame(&mut server_stream, &attached_message()).unwrap();
            let root = tempfile::tempdir().unwrap();
            let bytes = b"\x1b_Ga=T,t=f,f=32,s=1,v=1;L3RtcC9taXNzaW5n\x1b\\";
            let media = protocol::OutputMedia {
                acquisition_sequence: 1,
                files: vec![protocol::ImmutableFileBinding {
                    command_range: 0..bytes.len(),
                    path: root.path().join("missing"),
                    byte_len: 4,
                    format: 32,
                }],
                acquired: Vec::new(),
            };
            protocol::write_pane_output_media_frame(
                &mut server_stream,
                7,
                2,
                false,
                protocol::OutputMetadata::default(),
                Some(&media),
                bytes,
            )
            .unwrap();
            let closed = loop {
                match server_stream.read(&mut [0; 1024]) {
                    Ok(0) => break true,
                    Ok(_) => continue, // The initial metrics request may already be queued.
                    Err(_) => break false,
                }
            };
            assert!(
                closed,
                "acquisition failure must close transport before UI dispatch"
            );
        });
        let (tx, _rx) = mpsc::channel();
        // Keep the transport owner alive and never drain the UI channel.
        let (_client, _) = SessionClient::from_stream_attached_target(
            IpcConnection::from_unix(client_stream),
            "test",
            InboundTarget::Channel(tx),
            false,
            true,
            Duration::from_secs(2),
            None,
            protocol::AttachProof::default(),
        )
        .unwrap();
        server.join().unwrap();
    }

    /// The client's send gate: a request the server did not negotiate is refused locally and
    /// never queued.
    #[test]
    fn a_request_the_server_did_not_negotiate_is_not_sent() {
        let (mut client, outbound) = SessionClient::test_channel();
        assert!(client.send_control(ClientMessage::RequestRuntimeMetrics));
        assert_eq!(
            outbound.try_recv().unwrap(),
            ClientOutbound::Control(ClientMessage::RequestRuntimeMetrics)
        );

        client.capabilities =
            protocol::Capabilities::current().without(protocol::Capability::RuntimeMetrics);
        assert!(!client.send_control(ClientMessage::RequestRuntimeMetrics));
        assert!(client.send_control(ClientMessage::Pong { seq: 1 }));
        assert_eq!(
            outbound.try_recv().unwrap(),
            ClientOutbound::Control(ClientMessage::Pong { seq: 1 })
        );
        assert!(outbound.try_recv().is_err());
    }

    /// The writer applies the gate too, to requests queued on the transport without going through
    /// `send_control`: against a server that negotiated nothing, the metrics request never reaches
    /// the wire, and the request queued after it still does.
    #[test]
    #[cfg(unix)]
    fn the_writer_never_writes_a_gated_request() {
        let (client_stream, mut server_stream) = UnixStream::pair().unwrap();
        server_stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let server = std::thread::spawn(move || {
            let _: ClientMessage = protocol::read_frame(&mut server_stream).unwrap();
            protocol::write_frame(&mut server_stream, &attached_message()).unwrap();
            protocol::read_frame::<_, ClientMessage>(&mut server_stream).unwrap()
        });
        let (tx, _rx) = mpsc::channel();
        let (client, _) = SessionClient::from_stream_attached_target(
            IpcConnection::from_unix(client_stream),
            "test",
            InboundTarget::Channel(tx),
            false,
            true,
            Duration::from_secs(2),
            None,
            protocol::AttachProof::default(),
        )
        .unwrap();
        try_enqueue_runtime_metrics_request(&client.outbound, &client.metrics_request_pending);
        client.rename("renamed".to_string());
        assert_eq!(
            server.join().unwrap(),
            ClientMessage::Rename {
                name: "renamed".to_string()
            }
        );
    }

    #[test]
    #[cfg(unix)]
    fn attached_stream_decodes_control_and_pane_frames() {
        let (mut client_stream, mut server_stream) = UnixStream::pair().expect("socket pair");
        let server = std::thread::spawn(move || {
            protocol::write_frame(&mut server_stream, &ServerMessage::Ping { seq: 11 })
                .expect("write control frame");
            protocol::write_pane_output_frame(
                &mut server_stream,
                3,
                5,
                false,
                protocol::OutputMetadata::default(),
                b"ready\n",
            )
            .expect("write pane frame");
        });

        let (inbound_tx, inbound_rx) = mpsc::channel();
        forward_inbound(
            &mut client_stream,
            &InboundTarget::Channel(inbound_tx),
            None,
            None,
            None,
            false,
            None,
            HEARTBEAT_TIMEOUT,
            None,
        );
        assert_eq!(
            inbound_rx
                .recv_timeout(Duration::from_secs(1))
                .expect("control frame"),
            Frame::Control(ServerMessage::Ping { seq: 11 })
        );
        assert_eq!(
            inbound_rx
                .recv_timeout(Duration::from_secs(1))
                .expect("pane frame"),
            Frame::PaneOutput {
                media: None,
                metadata: protocol::OutputMetadata::default(),
                pane_id: 3,
                local: false,
                generation: 5,
                bytes: b"ready\n".to_vec(),
            }
        );
        server.join().expect("server thread");
    }

    #[test]
    fn attach_error_is_returned_without_starting_client_threads() {
        let error = validate_attached(
            Some("dev"),
            &ServerMessage::Error {
                code: crate::session::protocol::PROTOCOL_MISMATCH_ERROR_CODE.to_string(),
                message: "server uses protocol 2".to_string(),
                peer: None,
            },
        )
        .expect_err("attach must fail");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("incompatible rozi version"));
        assert!(validate_attached(Some("dev"), &attached_message()).is_ok());
        assert!(validate_attached(Some("dev"), &ServerMessage::Ping { seq: 1 }).is_err());

        // A refusal says what restarting costs and how, never only to kill the session. The command
        // it names acts on this machine, so a remote session gets advice that does not depend on it.
        let refusal = || ServerMessage::Error {
            code: crate::session::protocol::PROTOCOL_MISMATCH_ERROR_CODE.to_string(),
            message: "server uses protocol 2".to_string(),
            peer: None,
        };
        let local = validate_attached(Some("dev"), &refusal())
            .expect_err("attach must fail")
            .to_string();
        assert!(
            local.contains(
                "`rozi sessions upgrade dev` reopens it on this rozi from its last snapshot and ends its programs"
            ),
            "{local}"
        );
        assert!(!local.contains("kill it"), "{local}");
        let remote = validate_attached(None, &refusal())
            .expect_err("attach must fail")
            .to_string();
        assert!(remote.contains("update rozi on both ends"), "{remote}");
        assert!(!remote.contains("rozi sessions restart"), "{remote}");
    }

    #[test]
    fn transport_replies_to_ping_without_waiting_for_ui_dispatch() {
        let mut bytes = Vec::new();
        protocol::write_frame(&mut bytes, &ServerMessage::Ping { seq: 42 }).unwrap();
        let (inbound_tx, inbound_rx) = mpsc::channel();
        let outbound = Arc::new(ByteQueue::new(MAX_CLIENT_OUTBOUND_BYTES));

        forward_inbound(
            &mut std::io::Cursor::new(bytes),
            &InboundTarget::Channel(inbound_tx),
            Some(&outbound),
            None,
            None,
            false,
            None,
            HEARTBEAT_TIMEOUT,
            None,
        );

        assert_eq!(
            outbound.try_pop().unwrap(),
            ClientOutbound::Control(ClientMessage::Pong { seq: 42 })
        );
        assert!(inbound_rx.try_recv().is_err());
    }

    #[test]
    fn history_pace_ping_replies_pong_without_requesting_metrics() {
        let seq = protocol::HISTORY_PACE_PING_FLAG | 7;
        let mut bytes = Vec::new();
        protocol::write_frame(&mut bytes, &ServerMessage::Ping { seq }).unwrap();
        let (inbound_tx, inbound_rx) = mpsc::channel();
        let outbound = Arc::new(ByteQueue::new(MAX_CLIENT_OUTBOUND_BYTES));
        let metrics_pending = Arc::new(AtomicBool::new(false));

        forward_inbound(
            &mut std::io::Cursor::new(bytes),
            &InboundTarget::Channel(inbound_tx),
            Some(&outbound),
            None,
            Some(&metrics_pending),
            true,
            None,
            HEARTBEAT_TIMEOUT,
            None,
        );

        assert_eq!(
            outbound.try_pop().unwrap(),
            ClientOutbound::Control(ClientMessage::Pong { seq })
        );
        assert!(
            outbound.try_pop().is_none(),
            "history-pace Ping must not trigger an extra RequestRuntimeMetrics frame"
        );
        assert!(!metrics_pending.load(Ordering::Acquire));
        assert!(inbound_rx.try_recv().is_err());
    }

    const TEST_TIMEOUT: Duration = Duration::from_secs(15);
    const TEST_GAP: Duration = Duration::from_secs(6);
    const TEST_GRACE: Duration = Duration::from_secs(8);
    const POLL: Duration = Duration::from_secs(2);
    const SLEPT: Duration = Duration::from_secs(2 * 60 * 60);

    fn test_watchdog(start: Instant, wall: SystemTime) -> SilenceWatchdog {
        SilenceWatchdog::new(TEST_TIMEOUT, TEST_GAP, TEST_GRACE, start, wall)
    }

    /// Polls every [`POLL`] from `from` up to (not including) `until`, both clocks in step.
    fn poll_awake(
        watchdog: &mut SilenceWatchdog,
        start: Instant,
        wall: SystemTime,
        from: Duration,
        until: Duration,
    ) -> bool {
        let mut at = from;
        while at < until {
            if watchdog.expired(start + at, wall + at) {
                return true;
            }
            at += POLL;
        }
        false
    }

    #[test]
    fn silence_watchdog_expires_after_awake_silence() {
        let start = Instant::now();
        let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
        let mut watchdog = test_watchdog(start, wall);
        assert!(!poll_awake(&mut watchdog, start, wall, POLL, TEST_TIMEOUT));
        assert!(watchdog.expired(start + TEST_TIMEOUT, wall + TEST_TIMEOUT));
    }

    /// Wakes the watchdog after a suspend and checks the woken link is given grace, survives a
    /// heartbeat inside it, and expires if it stays silent through it.
    fn assert_wake_grace(woke_instant: Duration, woke_wall: Duration) {
        let start = Instant::now();
        let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);

        let mut silent = test_watchdog(start, wall);
        assert!(!poll_awake(&mut silent, start, wall, POLL, POLL * 2));
        let woke = start + woke_instant;
        let woke_wall = wall + woke_wall;
        assert!(
            !silent.expired(woke, woke_wall),
            "the first check after wake drops the link"
        );
        assert!(!poll_awake(&mut silent, woke, woke_wall, POLL, TEST_GRACE));
        assert!(silent.expired(woke + TEST_GRACE, woke_wall + TEST_GRACE));

        let mut alive = test_watchdog(start, wall);
        assert!(!alive.expired(woke, woke_wall));
        let ping = Duration::from_secs(4);
        alive.heard(woke + ping, woke_wall + ping);
        assert!(!poll_awake(
            &mut alive,
            woke,
            woke_wall,
            ping + POLL,
            ping + TEST_TIMEOUT
        ));
        assert!(alive.expired(woke + ping + TEST_TIMEOUT, woke_wall + ping + TEST_TIMEOUT));
    }

    #[test]
    fn silence_watchdog_grants_wake_grace_when_only_the_wall_clock_counts_suspend() {
        // Linux/macOS: `Instant` stops while suspended, the wall clock jumps.
        assert_wake_grace(POLL * 3, SLEPT);
    }

    #[test]
    fn silence_watchdog_grants_wake_grace_when_both_clocks_count_suspend() {
        // Windows: QueryPerformanceCounter keeps counting through suspend.
        assert_wake_grace(SLEPT, SLEPT);
    }

    #[test]
    fn silence_watchdog_ignores_a_backwards_wall_clock_step() {
        let start = Instant::now();
        let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
        let mut watchdog = test_watchdog(start, wall + Duration::from_secs(60));
        let mut at = POLL;
        while at < TEST_TIMEOUT {
            assert!(!watchdog.expired(start + at, wall + at));
            at += POLL;
        }
        assert!(watchdog.expired(start + TEST_TIMEOUT, wall + TEST_TIMEOUT));
    }

    struct SilentReader;

    impl std::io::Read for SilentReader {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::new(io::ErrorKind::TimedOut, "silent"))
        }
    }

    #[test]
    fn inbound_silence_ends_the_reader() {
        let (inbound_tx, inbound_rx) = mpsc::channel();
        let started = std::time::Instant::now();
        forward_inbound(
            &mut SilentReader,
            &InboundTarget::Channel(inbound_tx),
            None,
            None,
            None,
            false,
            None,
            Duration::from_millis(40),
            None,
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "watchdog must not wait for a later EOF"
        );
        assert!(inbound_rx.try_recv().is_err());
    }

    fn queued_client(capacity: usize) -> (SessionClient, Arc<InboundMailbox>) {
        let (mut client, _) = SessionClient::test_channel();
        let mailbox = InboundMailbox::for_test_with_limits(1024, 0, 0);
        client.test_observer = None;
        client.outbound = Arc::new(ByteQueue::new(capacity));
        client.inbound = Some(Arc::clone(&mailbox));
        (client, mailbox)
    }

    #[test]
    fn a_send_after_writer_shutdown_does_not_report_queue_overflow() {
        let (client, mailbox) = queued_client(MAX_CLIENT_OUTBOUND_BYTES);
        // The writer has stopped after the final request, but the reader has yet to see EOF.
        client.outbound.close();
        client.set_parked(true);
        mailbox.disconnected();
        assert_eq!(mailbox.pop().unwrap().0, InboundEvent::Disconnected);
    }

    #[test]
    fn large_paste_counts_bytes_and_overflow_fails_transport_explicitly() {
        let capacity = 64;
        let (client, mailbox) = queued_client(capacity);
        let outbound = &client.outbound;

        client.send_input(
            1,
            1,
            false,
            vec![b'x'; capacity - protocol::PANE_FRAME_OVERHEAD],
        );
        assert_eq!(outbound.stats().bytes, capacity);
        let stats = client.runtime_stats().outbound;
        assert_eq!(stats.bytes.current_bytes, capacity as u64);
        assert_eq!(stats.bytes.high_water_bytes, capacity as u64);
        assert_eq!(stats.bytes.capacity_bytes, capacity as u64);
        assert_eq!(stats.queued_items, 1);
        assert!(!client.transport_failed.load(Ordering::Acquire));
        client.send_input(1, 1, false, vec![b'y']);
        assert!(client.transport_failed.load(Ordering::Acquire));
        assert!(outbound.stats().closed);
        assert_eq!(outbound.stats().high_water_bytes, capacity);
        assert!(matches!(
            mailbox.pop(),
            Some((InboundEvent::Failed(_), _, _))
        ));
    }

    #[test]
    fn metrics_refresh_is_best_effort_and_coalesces_while_pending() {
        let outbound = ByteQueue::new(1024);
        let pending = AtomicBool::new(false);
        try_enqueue_runtime_metrics_request(&outbound, &pending);
        try_enqueue_runtime_metrics_request(&outbound, &pending);
        assert_eq!(outbound.stats().len, 1);
        assert!(pending.load(Ordering::Acquire));

        let full = ByteQueue::new(1);
        let full_pending = AtomicBool::new(false);
        try_enqueue_runtime_metrics_request(&full, &full_pending);
        assert_eq!(full.stats().len, 0);
        assert!(!full_pending.load(Ordering::Acquire));
    }

    #[test]
    fn inbound_coalescing_matches_exact_pane_identity() {
        let mut output = InboundEvent::Frame(Box::new(Frame::PaneOutput {
            media: None,
            metadata: protocol::OutputMetadata::default(),
            pane_id: 1,
            local: false,
            generation: 2,
            bytes: b"alpha".to_vec(),
        }));
        let continuation = InboundEvent::Frame(Box::new(Frame::PaneOutput {
            media: None,
            metadata: protocol::OutputMetadata::default(),
            pane_id: 1,
            local: false,
            generation: 2,
            bytes: b"beta".to_vec(),
        }));
        assert_eq!(
            coalesce_inbound_segment(&mut output, &continuation, false),
            SegmentCoalesce::Merged
        );
        assert_eq!(
            output,
            InboundEvent::Frame(Box::new(Frame::PaneOutput {
                media: None,
                metadata: protocol::OutputMetadata::default(),
                pane_id: 1,
                local: false,
                generation: 2,
                bytes: b"alphabeta".to_vec(),
            }))
        );
        for mismatch in [
            Frame::PaneOutput {
                media: None,
                metadata: protocol::OutputMetadata::default(),
                pane_id: 2,
                local: false,
                generation: 2,
                bytes: b"pane".to_vec(),
            },
            Frame::PaneOutput {
                media: None,
                metadata: protocol::OutputMetadata::default(),
                pane_id: 1,
                local: true,
                generation: 2,
                bytes: b"local".to_vec(),
            },
            Frame::PaneOutput {
                media: None,
                metadata: protocol::OutputMetadata::default(),
                pane_id: 1,
                local: false,
                generation: 3,
                bytes: b"generation".to_vec(),
            },
        ] {
            assert_eq!(
                coalesce_inbound_segment(
                    &mut output,
                    &InboundEvent::Frame(Box::new(mismatch)),
                    false,
                ),
                SegmentCoalesce::Continue
            );
        }
        assert_eq!(
            coalesce_inbound_segment(
                &mut output,
                &InboundEvent::Frame(Box::new(Frame::Control(ServerMessage::Ping { seq: 1 }))),
                false,
            ),
            SegmentCoalesce::Barrier
        );
    }

    #[test]
    fn inbound_coalescing_groups_interleaved_panes_without_crossing_control() {
        let queue = ByteQueue::new(4096);
        let push = |frame| {
            let bytes = inbound_frame_bytes(&frame);
            queue
                .push_blocking_within_segment(
                    InboundEvent::Frame(Box::new(frame)),
                    bytes,
                    coalesce_inbound_segment,
                )
                .unwrap();
        };

        push(Frame::PaneOutput {
            media: None,
            metadata: protocol::OutputMetadata::default(),
            pane_id: 1,
            local: false,
            generation: 2,
            bytes: b"a1".to_vec(),
        });
        push(Frame::PaneOutput {
            media: None,
            metadata: protocol::OutputMetadata::default(),
            pane_id: 2,
            local: false,
            generation: 2,
            bytes: b"b1".to_vec(),
        });
        push(Frame::PaneOutput {
            media: None,
            metadata: protocol::OutputMetadata::default(),
            pane_id: 1,
            local: false,
            generation: 2,
            bytes: b"a2".to_vec(),
        });
        let control = ServerMessage::Resized {
            pane_id: 1,
            local: false,
            generation: 2,
            cols: 80,
            rows: 24,
            cell_width: 0,
            cell_height: 0,
        };
        push(Frame::Control(control.clone()));
        push(Frame::PaneOutput {
            media: None,
            metadata: protocol::OutputMetadata::default(),
            pane_id: 1,
            local: false,
            generation: 2,
            bytes: b"a3".to_vec(),
        });

        assert_eq!(queue.stats().len, 4);
        assert!(matches!(
            queue.try_pop(),
            Some(InboundEvent::Frame(frame))
                if matches!(&*frame, Frame::PaneOutput { pane_id: 1, bytes, .. } if bytes == b"a1a2")
        ));
        assert!(matches!(
            queue.try_pop(),
            Some(InboundEvent::Frame(frame))
                if matches!(&*frame, Frame::PaneOutput { pane_id: 2, bytes, .. } if bytes == b"b1")
        ));
        assert_eq!(
            queue.try_pop(),
            Some(InboundEvent::Frame(Box::new(Frame::Control(control))))
        );
        assert!(matches!(
            queue.try_pop(),
            Some(InboundEvent::Frame(frame))
                if matches!(&*frame, Frame::PaneOutput { pane_id: 1, bytes, .. } if bytes == b"a3")
        ));
    }

    /// A send's wait takes its baseline at `InputMarked`, so graphics behind the mark must never
    /// replace an older frame ahead of it, even when the server reuses the replacement key.
    #[test]
    fn inbound_independent_graphics_never_overtake_an_input_mark() {
        let queue = ByteQueue::new(MAX_CLIENT_INBOUND_BYTES);
        let graphics = |sequence: u64, bytes: &[u8]| Frame::PaneOutput {
            media: None,
            metadata: protocol::OutputMetadata {
                sequence,
                coalesce_epoch: 0,
                class: protocol::OutputClass::IndependentGraphics {
                    image: 7,
                    incarnation: 1,
                    revision: sequence,
                },
            },
            pane_id: 1,
            local: false,
            generation: 2,
            bytes: bytes.to_vec(),
        };
        enqueue_inbound_frame(&queue, graphics(1, b"A")).unwrap();
        enqueue_inbound_frame(
            &queue,
            Frame::Control(ServerMessage::InputMarked { token: 9 }),
        )
        .unwrap();
        enqueue_inbound_frame(&queue, graphics(2, b"B")).unwrap();
        // Frames on the same side of the mark still replace one another.
        enqueue_inbound_frame(&queue, graphics(3, b"C")).unwrap();

        assert_eq!(queue.stats().len, 3);
        assert!(matches!(
            queue.try_pop(),
            Some(InboundEvent::Frame(frame))
                if matches!(&*frame, Frame::PaneOutput { bytes, .. } if bytes == b"A")
        ));
        assert!(matches!(
            queue.try_pop(),
            Some(InboundEvent::Frame(frame))
                if matches!(&*frame, Frame::Control(ServerMessage::InputMarked { token: 9 }))
        ));
        assert!(matches!(
            queue.try_pop(),
            Some(InboundEvent::Frame(frame))
                if matches!(&*frame, Frame::PaneOutput { bytes, .. } if bytes == b"C")
        ));
    }

    #[test]
    fn inbound_coalescing_caps_non_adjacent_aggregation_at_64kib() {
        let queue = ByteQueue::new(MAX_CLIENT_INBOUND_BYTES);
        let push = |pane_id, bytes: Vec<u8>| {
            let frame = Frame::PaneOutput {
                media: None,
                metadata: protocol::OutputMetadata::default(),
                pane_id,
                local: false,
                generation: 2,
                bytes,
            };
            let weight = inbound_frame_bytes(&frame);
            queue
                .push_blocking_within_segment(
                    InboundEvent::Frame(Box::new(frame)),
                    weight,
                    coalesce_inbound_segment,
                )
                .unwrap();
        };

        push(1, vec![b'a'; 32 * 1024]);
        push(2, vec![b'x']);
        push(1, vec![b'b'; 32 * 1024]);
        assert_eq!(queue.stats().len, 2);

        push(1, vec![b'c']);
        assert_eq!(queue.stats().len, 3);
    }

    #[test]
    fn inbound_coalescing_does_not_merge_past_a_full_same_pane_bucket() {
        let queue = ByteQueue::new(MAX_CLIENT_INBOUND_BYTES);
        let push = |pane_id, bytes: Vec<u8>| {
            let frame = Frame::PaneOutput {
                media: None,
                metadata: protocol::OutputMetadata::default(),
                pane_id,
                local: false,
                generation: 2,
                bytes,
            };
            let weight = inbound_frame_bytes(&frame);
            queue
                .push_blocking_within_segment(
                    InboundEvent::Frame(Box::new(frame)),
                    weight,
                    coalesce_inbound_segment,
                )
                .unwrap();
        };

        push(1, vec![b'a']);
        push(2, vec![b'x']);
        push(1, vec![b'b'; MAX_INTERLEAVED_PANE_BYTES]);
        push(3, vec![b'y']);
        push(1, vec![b'c']);

        assert_eq!(queue.stats().len, 5);
        assert!(matches!(
            queue.try_pop(),
            Some(InboundEvent::Frame(frame))
                if matches!(&*frame, Frame::PaneOutput { pane_id: 1, bytes, .. } if bytes == b"a")
        ));
        assert!(matches!(
            queue.try_pop(),
            Some(InboundEvent::Frame(frame))
                if matches!(&*frame, Frame::PaneOutput { pane_id: 2, bytes, .. } if bytes == b"x")
        ));
        assert!(matches!(
            queue.try_pop(),
            Some(InboundEvent::Frame(frame))
                if matches!(&*frame, Frame::PaneOutput { pane_id: 1, bytes, .. }
                    if bytes.len() == MAX_INTERLEAVED_PANE_BYTES && bytes[0] == b'b')
        ));
        assert!(matches!(
            queue.try_pop(),
            Some(InboundEvent::Frame(frame))
                if matches!(&*frame, Frame::PaneOutput { pane_id: 3, bytes, .. } if bytes == b"y")
        ));
        assert!(matches!(
            queue.try_pop(),
            Some(InboundEvent::Frame(frame))
                if matches!(&*frame, Frame::PaneOutput { pane_id: 1, bytes, .. } if bytes == b"c")
        ));
    }

    #[test]
    fn inbound_coalescing_delivers_quiet_output_after_one_hot_bucket() {
        let queue = ByteQueue::new(MAX_CLIENT_INBOUND_BYTES);
        let push = |pane_id, bytes: Vec<u8>| {
            let frame = Frame::PaneOutput {
                media: None,
                metadata: protocol::OutputMetadata::default(),
                pane_id,
                local: false,
                generation: 2,
                bytes,
            };
            let weight = inbound_frame_bytes(&frame);
            queue
                .push_blocking_within_segment(
                    InboundEvent::Frame(Box::new(frame)),
                    weight,
                    coalesce_inbound_segment,
                )
                .unwrap();
        };

        push(1, vec![b'h'; 64]);
        push(2, vec![b'q'; 64]);
        for _ in 0..(256 * 1024 / 64) {
            push(1, vec![b'h'; 64]);
        }

        assert!(matches!(
            queue.try_pop(),
            Some(InboundEvent::Frame(frame))
                if matches!(&*frame, Frame::PaneOutput { pane_id: 1, bytes, .. }
                    if bytes.len() == MAX_INTERLEAVED_PANE_BYTES)
        ));
        assert!(matches!(
            queue.try_pop(),
            Some(InboundEvent::Frame(frame))
                if matches!(&*frame, Frame::PaneOutput { pane_id: 2, bytes, .. } if bytes.as_slice() == [b'q'; 64])
        ));
    }

    #[test]
    fn inbound_coalescing_keeps_large_browser_redraws_in_one_ui_delivery() {
        let first = vec![b'a'; 64 * 1024];
        let second = vec![b'b'; 512 * 1024];
        let mut output = InboundEvent::Frame(Box::new(Frame::PaneOutput {
            media: None,
            metadata: protocol::OutputMetadata::default(),
            pane_id: 1,
            local: false,
            generation: 2,
            bytes: first,
        }));
        let continuation = InboundEvent::Frame(Box::new(Frame::PaneOutput {
            media: None,
            metadata: protocol::OutputMetadata::default(),
            pane_id: 1,
            local: false,
            generation: 2,
            bytes: second,
        }));

        assert_eq!(
            coalesce_inbound_segment(&mut output, &continuation, false),
            SegmentCoalesce::Barrier,
            "non-adjacent output must stay within the drain fairness cap"
        );
        assert_eq!(
            coalesce_inbound_segment(&mut output, &continuation, true),
            SegmentCoalesce::Merged,
            "the existing adjacent redraw path remains uncapped"
        );
        let InboundEvent::Frame(frame) = output else {
            panic!("coalesced pane output");
        };
        let Frame::PaneOutput { bytes, .. } = *frame else {
            panic!("coalesced pane bytes");
        };
        assert_eq!(bytes.len(), 576 * 1024);
    }

    #[test]
    #[cfg(windows)]
    fn windows_duplex_transport_delivers_pong_while_reader_polls() {
        let endpoint = IpcEndpoint::at_path(
            crate::test_support::private_temp_dir("client-duplex")
                .join(format!("duplex-{}.sock", std::process::id())),
        );
        endpoint.remove_stale();
        let listener = endpoint.bind().unwrap().into_listener();

        let server = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let mut stream = listener.accept().expect("accept client");
                let exchange = (|| -> io::Result<()> {
                    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
                    assert!(matches!(
                        protocol::read_frame::<_, ClientMessage>(&mut stream)?,
                        ClientMessage::Attach { .. }
                    ));
                    protocol::write_frame(&mut stream, &attached_message())?;
                    protocol::write_frame(&mut stream, &ServerMessage::Ping { seq: 77 })?;
                    // The client drives its own traffic too - a runtime-metrics request goes out
                    // on attach - so the pong is not necessarily the next frame on the wire.
                    let pong = loop {
                        let message = protocol::read_frame::<_, ClientMessage>(&mut stream)?;
                        if matches!(message, ClientMessage::Pong { .. }) {
                            break message;
                        }
                    };
                    assert_eq!(pong, ClientMessage::Pong { seq: 77 });
                    Ok(())
                })();
                match exchange {
                    Ok(()) => break,
                    // The client retries an attempt that met a busy pipe, dropping the connection
                    // it had. Seen from here that attempt hangs up mid-handshake, which Windows
                    // reports as any of these depending on where the read was. Accept the next
                    // attempt rather than failing the test on the one the client abandoned.
                    Err(err)
                        if matches!(
                            err.kind(),
                            io::ErrorKind::BrokenPipe
                                | io::ErrorKind::UnexpectedEof
                                | io::ErrorKind::ConnectionReset
                                | io::ErrorKind::ConnectionAborted
                        ) && Instant::now() < deadline =>
                    {
                        continue;
                    }
                    Err(err) => panic!("server exchange failed: {err}"),
                }
            }
        });

        let (inbound_tx, _inbound_rx) = mpsc::channel();
        let deadline = Instant::now() + Duration::from_secs(5);
        let (_client, attached) = loop {
            match SessionClient::connect_attached(&endpoint, "test", inbound_tx.clone(), false) {
                Ok(attached) => break attached,
                // The transport reports a busy pipe as `WouldBlock`; this loop deliberately does
                // not recognize the raw Win32 code, so a regression that lets it escape fails here.
                Err(err)
                    if err.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline =>
                {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(err) => panic!("connect attached failed: {err}"),
            }
        };
        assert!(matches!(attached, ServerMessage::Attached { .. }));
        server.join().unwrap();
        endpoint.remove_stale();
    }

    #[test]
    #[cfg(unix)]
    fn dropping_final_client_owner_shuts_down_transport() {
        let (client_stream, mut server_stream) = UnixStream::pair().expect("socket pair");
        let (inbound_tx, _inbound_rx) = mpsc::channel();
        let attached = attached_message();

        let server = thread::spawn(move || {
            let msg: ClientMessage = protocol::read_frame(&mut server_stream).expect("read attach");
            assert!(matches!(msg, ClientMessage::Attach { .. }));
            protocol::write_frame(&mut server_stream, &attached).expect("write attached");

            // Consume possible metrics request
            let _ = protocol::read_frame::<_, ClientMessage>(&mut server_stream);

            // Wait for EOF once client drops
            let mut buf = [0u8; 16];
            let read = server_stream.read(&mut buf);
            assert!(matches!(read, Ok(0) | Err(_)));
        });

        let (client, _attached) = SessionClient::from_stream_attached(
            crate::platform::ipc::IpcConnection::from_unix(client_stream),
            "test",
            inbound_tx,
            false,
        )
        .expect("from_stream_attached");

        // Clone simulating background/parked attachment
        let parked_clone = client.clone();
        drop(client);
        assert!(parked_clone.transport.is_some());
        thread::sleep(Duration::from_millis(50));

        // Dropping final clone shuts down the stream
        drop(parked_clone);
        server.join().expect("server thread finished on eof");
    }

    #[test]
    fn dropping_final_owner_preserves_a_queued_shutdown_for_the_writer() {
        let outbound = Arc::new(ByteQueue::new(MAX_CLIENT_OUTBOUND_BYTES));
        outbound
            .try_push(ClientOutbound::Control(ClientMessage::Shutdown), 0)
            .expect("queue shutdown");
        let shutdown_signal = Arc::new(AtomicBool::new(false));
        let transport = ClientTransport {
            outbound: Arc::clone(&outbound),
            inbound: None,
            shutdown_stream: Mutex::new(None),
            shutdown_signal: Arc::clone(&shutdown_signal),
            shutdown_flush: Arc::new(ShutdownFlush::new()),
            shutdown_requested: AtomicBool::new(true),
        };

        drop(transport);

        assert!(!shutdown_signal.load(Ordering::Acquire));
        assert!(!outbound.stats().closed);
        assert!(matches!(
            outbound.try_pop(),
            Some(ClientOutbound::Control(ClientMessage::Shutdown))
        ));
    }
}

#[cfg(test)]
mod acquisition_tests {
    use super::*;
    use base64::Engine as _;

    fn frame() -> (tui_lipan::TerminalOutputTransaction, Frame<ServerMessage>) {
        frame_with_identity(1, 9, protocol::OutputMetadata::default())
    }

    fn frame_with_identity(
        acquisition_sequence: u64,
        image_id: u32,
        metadata: protocol::OutputMetadata,
    ) -> (tui_lipan::TerminalOutputTransaction, Frame<ServerMessage>) {
        let source = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(source.path(), [image_id as u8, 2, 3, 255]).unwrap();
        let name = base64::engine::general_purpose::STANDARD
            .encode(source.path().to_string_lossy().as_bytes());
        let mut server = tui_lipan::TerminalScreen::new(5, 20, 100);
        server.set_image_file_storage_enabled(true);
        server.set_output_transaction_recording(true);
        server.set_image_relay_policy(tui_lipan::GraphicsRelayPolicy::NamedAsFiles);
        server.process_bytes(
            format!("\x1b_Ga=T,t=f,f=32,s=1,v=1,i={image_id},C=1,q=2;{name}\x1b\\").as_bytes(),
        );
        let transaction = server.take_output_transactions().remove(0);
        let files = transaction
            .media
            .iter()
            .map(|m| protocol::ImmutableFileBinding {
                command_range: m.command_range.clone(),
                path: m.file.path().to_owned(),
                byte_len: m.file.byte_len(),
                format: m.file.format(),
            })
            .collect();
        let frame = Frame::PaneOutput {
            pane_id: 7,
            generation: 2,
            local: false,
            metadata,
            bytes: transaction.bytes.clone(),
            media: Some(protocol::OutputMedia {
                acquisition_sequence,
                files,
                acquired: Vec::new(),
            }),
        };
        (transaction, frame)
    }

    #[test]
    fn hidden_transport_acquires_and_acknowledges_before_any_ui_or_presentation() {
        let (transaction, mut frame) = frame();
        let mut acks = Vec::new();
        acquire_frame_media(&mut frame, true, &mut acks).unwrap();
        assert_eq!(acks.len(), 1);
        let Frame::PaneOutput {
            media: Some(media), ..
        } = &frame
        else {
            panic!("media envelope");
        };
        let private = media.acquired[0].file.path().to_owned();
        assert_ne!(private, transaction.media[0].file.path());
        drop(transaction);
        assert_eq!(std::fs::read(&private).unwrap(), [9, 2, 3, 255]);
        drop(frame);
        assert!(!private.exists());
    }

    #[test]
    fn remote_and_failed_acquisitions_cannot_advance_the_watermark() {
        let (transaction, mut frame) = frame();
        let mut acks = Vec::new();
        assert!(acquire_frame_media(&mut frame, false, &mut acks).is_err());
        assert!(acks.is_empty());
        drop(transaction);
        assert!(acquire_frame_media(&mut frame, true, &mut acks).is_err());
        assert!(acks.is_empty());
    }

    #[test]
    fn undrained_mailbox_backpressures_distinct_media_before_acquiring_or_acknowledging() {
        let (tx1, f1) = frame_with_identity(1, 1, protocol::OutputMetadata::default());
        let (tx2, f2) = frame_with_identity(2, 2, protocol::OutputMetadata::default());
        let (tx3, f3) = frame_with_identity(3, 3, protocol::OutputMetadata::default());

        let mut wire = Vec::new();
        for frame in [&f1, &f2, &f3] {
            let Frame::PaneOutput {
                pane_id,
                generation,
                local,
                metadata,
                media,
                bytes,
            } = frame
            else {
                unreachable!();
            };
            protocol::write_pane_output_media_frame(
                &mut wire,
                *pane_id,
                *generation,
                *local,
                *metadata,
                media.as_ref(),
                bytes,
            )
            .unwrap();
        }
        assert!(
            wire.len() < MAX_CLIENT_INBOUND_BYTES,
            "wire representation of NamedAsFiles frames fits within the 8 MiB mailbox wire capacity"
        );

        // Wire capacity is the full 8 MiB, while client media capacity allows only two 4-byte
        // files (8 media bytes, 2 media files).
        let mailbox = InboundMailbox::for_test_with_limits(MAX_CLIENT_INBOUND_BYTES, 8, 2);
        let outbound = Arc::new(ByteQueue::new(MAX_CLIENT_OUTBOUND_BYTES));
        let reader_mailbox = Arc::clone(&mailbox);
        let reader_outbound = Arc::clone(&outbound);
        let reader = thread::spawn(move || {
            forward_inbound_trusted(
                true,
                &mut std::io::Cursor::new(wire),
                &InboundTarget::Mailbox(reader_mailbox),
                Some(&reader_outbound),
                None,
                None,
                false,
                None,
                HEARTBEAT_TIMEOUT,
                None,
            );
        });

        let deadline = Instant::now() + Duration::from_secs(2);
        while mailbox.queue.stats().len < 2 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        thread::sleep(Duration::from_millis(25));

        let stats = mailbox.queue.stats();
        assert_eq!(stats.len, 2);
        assert_eq!(stats.media_bytes, 8);
        assert_eq!(stats.media_files, 2);
        assert!(
            !reader.is_finished(),
            "third media frame must block on client media retention bounds"
        );

        // Only the first two frames have been acquired and acknowledged; the third remains pinned
        // on the server until the client drains a frame from the mailbox.
        assert_eq!(
            outbound.try_pop(),
            Some(ClientOutbound::AcquisitionAcks(vec![
                protocol::AcquisitionAck {
                    local: false,
                    pane_id: 7,
                    generation: 2,
                    sequence: 1,
                },
                protocol::AcquisitionAck {
                    local: false,
                    pane_id: 7,
                    generation: 2,
                    sequence: 2,
                },
            ]))
        );
        assert_eq!(outbound.try_pop(), None);

        // Server can safely drop transactions 1 and 2 once acknowledged, while transaction 3 stays
        // alive until the client drains capacity.
        drop(tx1);
        drop(tx2);

        let Some((InboundEvent::Frame(first), _, true)) = mailbox.pop() else {
            panic!("expected first media frame");
        };
        let Frame::PaneOutput {
            media: Some(first_media),
            ..
        } = &*first
        else {
            panic!("expected acquired media on first frame");
        };
        let first_private = first_media.acquired[0].file.path().to_owned();
        assert_eq!(std::fs::read(&first_private).unwrap(), [1, 2, 3, 255]);
        drop(first);
        assert!(!first_private.exists());

        reader
            .join()
            .expect("reader finishes once media capacity opens");
        drop(tx3);

        assert_eq!(
            outbound.try_pop(),
            Some(ClientOutbound::AcquisitionAcks(vec![
                protocol::AcquisitionAck {
                    local: false,
                    pane_id: 7,
                    generation: 2,
                    sequence: 3,
                },
            ]))
        );
        let stats = mailbox.queue.stats();
        assert_eq!(stats.high_water_media_bytes, 8);
        assert_eq!(stats.high_water_media_files, 2);

        let Some((InboundEvent::Frame(second), _, true)) = mailbox.pop() else {
            panic!("expected second media frame");
        };
        let Some((InboundEvent::Frame(third), _, _)) = mailbox.pop() else {
            panic!("expected third media frame");
        };
        let Frame::PaneOutput {
            media: Some(third_media),
            ..
        } = &*third
        else {
            panic!("expected acquired media on third frame");
        };
        assert_eq!(
            std::fs::read(third_media.acquired[0].file.path()).unwrap(),
            [3, 2, 3, 255]
        );
        drop(second);
        drop(third);
        assert_eq!(mailbox.queue.stats().media_bytes, 0);
        assert_eq!(mailbox.queue.stats().media_files, 0);
    }

    #[test]
    fn independent_graphics_replacement_reclaims_superseded_client_media_files() {
        let meta = |sequence: u64| protocol::OutputMetadata {
            sequence,
            coalesce_epoch: 0,
            class: protocol::OutputClass::IndependentGraphics {
                image: 9,
                incarnation: 1,
                revision: sequence,
            },
        };
        let (tx1, mut f1) = frame_with_identity(1, 9, meta(1));
        let (tx2, mut f2) = frame_with_identity(2, 9, meta(2));
        let mut acks = Vec::new();
        acquire_frame_media(&mut f1, true, &mut acks).unwrap();
        acquire_frame_media(&mut f2, true, &mut acks).unwrap();
        drop(tx1);
        drop(tx2);

        let first_private = match &f1 {
            Frame::PaneOutput {
                media: Some(media), ..
            } => media.acquired[0].file.path().to_owned(),
            _ => unreachable!(),
        };
        let second_private = match &f2 {
            Frame::PaneOutput {
                media: Some(media), ..
            } => media.acquired[0].file.path().to_owned(),
            _ => unreachable!(),
        };
        assert!(first_private.exists());
        assert!(second_private.exists());

        // Queue allows only 1 media file (4 media bytes); replacing the same-image entry must
        // fit within the single-file budget and immediately unlink the superseded private file.
        let queue = ByteQueue::with_media_limits(MAX_CLIENT_INBOUND_BYTES, 4, 1);
        enqueue_inbound_frame(&queue, f1).unwrap();
        assert_eq!(queue.stats().media_bytes, 4);
        assert_eq!(queue.stats().media_files, 1);

        enqueue_inbound_frame(&queue, f2).unwrap();
        assert!(
            !first_private.exists(),
            "superseded frame drops its private hard link"
        );
        assert!(second_private.exists());
        assert_eq!(queue.stats().len, 1);
        assert_eq!(queue.stats().media_bytes, 4);
        assert_eq!(queue.stats().media_files, 1);
        assert_eq!(queue.stats().coalesced_frames, 1);

        let popped = queue.try_pop().unwrap();
        drop(popped);
        assert!(!second_private.exists());
        assert_eq!(queue.stats().media_bytes, 0);
        assert_eq!(queue.stats().media_files, 0);
    }

    #[test]
    fn oversized_client_media_frame_fails_mailbox_without_acquiring_or_acknowledging() {
        let (_tx, frame) = frame_with_identity(1, 1, protocol::OutputMetadata::default());
        let Frame::PaneOutput {
            pane_id,
            generation,
            local,
            metadata,
            media,
            bytes,
        } = &frame
        else {
            unreachable!();
        };
        let mut wire = Vec::new();
        protocol::write_pane_output_media_frame(
            &mut wire,
            *pane_id,
            *generation,
            *local,
            *metadata,
            media.as_ref(),
            bytes,
        )
        .unwrap();

        let mailbox = InboundMailbox::for_test_with_limits(MAX_CLIENT_INBOUND_BYTES, 2, 1);
        let outbound = Arc::new(ByteQueue::new(MAX_CLIENT_OUTBOUND_BYTES));
        forward_inbound_trusted(
            true,
            &mut std::io::Cursor::new(wire),
            &InboundTarget::Mailbox(Arc::clone(&mailbox)),
            Some(&outbound),
            None,
            None,
            false,
            None,
            HEARTBEAT_TIMEOUT,
            None,
        );

        assert_eq!(outbound.try_pop(), None);
        assert_eq!(
            mailbox.pop(),
            Some((
                InboundEvent::Failed(
                    "session inbound media exceeded client retention bounds".to_string()
                ),
                0,
                false,
            ))
        );
    }

    #[test]
    fn history_snapshot_reassembler_rejects_orphan_oversized_and_corrupt_chunks_with_fallback() {
        let mut wire = Vec::new();
        // 1. Multiple chunks without START must trigger ONE deduplicated per-pane fallback, never disconnect.
        protocol::write_pane_history_snapshot_frame(&mut wire, 7, 1, 0, b"orphan-1").unwrap();
        protocol::write_pane_history_snapshot_frame(&mut wire, 7, 1, 0, b"orphan-2").unwrap();
        protocol::write_pane_history_snapshot_frame(
            &mut wire,
            7,
            1,
            protocol::PANE_HISTORY_SNAPSHOT_FLAG_END,
            b"orphan-3",
        )
        .unwrap();
        // 2. Corrupt single-chunk TLNH decoded on worker thread triggers per-pane fallback, never disconnect.
        protocol::write_pane_history_snapshot_frame(
            &mut wire,
            8,
            2,
            protocol::PANE_HISTORY_SNAPSHOT_FLAG_START | protocol::PANE_HISTORY_SNAPSHOT_FLAG_END,
            b"TLNH\x01\x00corrupt",
        )
        .unwrap();
        // 3. Intervening PaneReset clears a partial START buffer so a stale continuation falls back.
        protocol::write_pane_history_snapshot_frame(
            &mut wire,
            9,
            3,
            protocol::PANE_HISTORY_SNAPSHOT_FLAG_START,
            b"TLNH",
        )
        .unwrap();
        protocol::write_frame(
            &mut wire,
            &ServerMessage::PaneReset {
                pane_id: 9,
                generation: 3,
                cols: 40,
                rows: 10,
                cell_width: 0,
                cell_height: 0,
                history_pending: true,
            },
        )
        .unwrap();
        protocol::write_pane_history_snapshot_frame(
            &mut wire,
            9,
            3,
            protocol::PANE_HISTORY_SNAPSHOT_FLAG_END,
            b"stale-tail",
        )
        .unwrap();
        // 4. Raw wire frame with unknown flag bit (0x80) reaches the reassembler and falls back
        //    per pane instead of failing the whole connection in the frame decoder (S1).
        {
            let mut body = Vec::new();
            body.extend_from_slice(&12u32.to_be_bytes());
            body.extend_from_slice(&4u64.to_be_bytes());
            body.push(0u8); // shared
            body.push(0x80 | protocol::PANE_HISTORY_SNAPSHOT_FLAG_START);
            body.extend_from_slice(b"future");
            wire.extend_from_slice(&((1 + body.len()) as u32).to_be_bytes());
            wire.push(0x80 | 7); // FRAME_KIND_PANE_HISTORY_SNAPSHOT
            wire.extend_from_slice(&body);
        }

        let mailbox = InboundMailbox::for_test_with_limits(
            MAX_CLIENT_INBOUND_BYTES,
            MAX_CLIENT_INBOUND_MEDIA_BYTES,
            MAX_CLIENT_INBOUND_MEDIA_FILES,
        );
        forward_inbound_trusted(
            true,
            &mut std::io::Cursor::new(wire),
            &InboundTarget::Mailbox(Arc::clone(&mailbox)),
            None,
            None,
            None,
            false,
            None,
            HEARTBEAT_TIMEOUT,
            None,
        );

        let mut events = Vec::new();
        while let Some((event, _, _)) = mailbox.pop() {
            events.push(event);
        }
        assert!(
            matches!(events.last(), Some(InboundEvent::Disconnected)),
            "stream must end cleanly without Failed: {events:?}"
        );
        assert!(
            !events.iter().any(|e| matches!(e, InboundEvent::Failed(_))),
            "none of the bad history streams may fail the connection: {events:?}"
        );
        let fallback_count = |pane: PaneId, expected_gen: u64| {
            events
                .iter()
                .filter(|e| {
                    matches!(
                        e,
                        InboundEvent::HistorySnapshotFallback {
                            pane_id,
                            generation
                        } if *pane_id == pane && *generation == expected_gen
                    )
                })
                .count()
        };
        assert_eq!(
            fallback_count(7, 1),
            1,
            "orphan chunks must deduplicate to 1 fallback"
        );
        assert_eq!(fallback_count(8, 2), 1, "corrupt TLNH must fall back once");
        assert_eq!(
            fallback_count(9, 3),
            1,
            "stale tail after PaneReset must fall back once"
        );
        assert_eq!(
            fallback_count(12, 4),
            1,
            "unknown flag bit must fall back per pane"
        );

        // 5. Direct cap test: exceeding MAX_HISTORY_SNAPSHOT_BYTES clears state and falls back.
        let mut reassembler = HistorySnapshotReassembler::default();
        assert!(matches!(
            reassembler.push(
                10,
                1,
                protocol::PANE_HISTORY_SNAPSHOT_FLAG_START,
                vec![0u8; 1024],
                0,
            ),
            ReassembledHistory::Incomplete
        ));
        assert!(matches!(
            reassembler.push(10, 1, 0, vec![0u8; protocol::MAX_HISTORY_SNAPSHOT_BYTES], 0),
            ReassembledHistory::Fallback
        ));
        assert_eq!(reassembler.total_bytes, 0);
        assert!(reassembler.pending.is_empty());

        // 6. Concurrent incomplete stream count is capped at MAX_PENDING_HISTORY_SNAPSHOTS.
        for pane_id in 100..100 + MAX_PENDING_HISTORY_SNAPSHOTS as u32 {
            assert!(matches!(
                reassembler.push(
                    pane_id,
                    1,
                    protocol::PANE_HISTORY_SNAPSHOT_FLAG_START,
                    Vec::new(),
                    0,
                ),
                ReassembledHistory::Incomplete
            ));
        }
        assert!(matches!(
            reassembler.push(
                100 + MAX_PENDING_HISTORY_SNAPSHOTS as u32,
                1,
                protocol::PANE_HISTORY_SNAPSHOT_FLAG_START,
                Vec::new(),
                0,
            ),
            ReassembledHistory::Fallback
        ));

        // 7. S2: valid decoded snapshot charges real byte weight in InboundMailbox.
        #[cfg(feature = "native-engine")]
        {
            let mut src = tui_lipan::TerminalScreen::new(4, 40, 100);
            for i in 0..20 {
                src.process_bytes(format!("weighted row {i:03}\r\n").as_bytes());
            }
            let mut snap_bytes = Vec::new();
            assert!(src.write_history_snapshot(&mut snap_bytes).unwrap());
            assert!(!snap_bytes.is_empty());

            let mut valid_wire = Vec::new();
            protocol::write_pane_history_snapshot_frame(
                &mut valid_wire,
                20,
                1,
                protocol::PANE_HISTORY_SNAPSHOT_FLAG_START
                    | protocol::PANE_HISTORY_SNAPSHOT_FLAG_END,
                &snap_bytes,
            )
            .unwrap();
            let weighted_mailbox = InboundMailbox::for_test_with_limits(
                MAX_CLIENT_INBOUND_BYTES,
                MAX_CLIENT_INBOUND_MEDIA_BYTES,
                MAX_CLIENT_INBOUND_MEDIA_FILES,
            );
            forward_inbound_trusted(
                true,
                &mut std::io::Cursor::new(valid_wire),
                &InboundTarget::Mailbox(Arc::clone(&weighted_mailbox)),
                None,
                None,
                None,
                false,
                None,
                HEARTBEAT_TIMEOUT,
                None,
            );
            let (ev, weight, _) = weighted_mailbox.pop().expect("decoded snapshot event");
            assert!(matches!(
                ev,
                InboundEvent::HistorySnapshot { pane_id: 20, .. }
            ));
            assert_eq!(weight, snap_bytes.len());
        }
    }

    #[cfg(feature = "native-engine")]
    #[test]
    fn decoded_snapshot_never_lands_after_later_pane_reset() {
        let mut src = tui_lipan::TerminalScreen::new(4, 80, 5000);
        for i in 0..3000 {
            src.process_bytes(
                format!("stale history row {i:05} lorem ipsum dolor sit amet\r\n").as_bytes(),
            );
        }
        let mut snap = Vec::new();
        assert!(src.write_history_snapshot(&mut snap).unwrap());
        let mut stale_after_reset = 0;
        for _round in 0..10 {
            let mut wire = Vec::new();
            protocol::write_pane_history_snapshot_frame(
                &mut wire,
                20,
                1,
                protocol::PANE_HISTORY_SNAPSHOT_FLAG_START
                    | protocol::PANE_HISTORY_SNAPSHOT_FLAG_END,
                &snap,
            )
            .unwrap();
            for _ in 0..400 {
                protocol::write_frame(
                    &mut wire,
                    &ServerMessage::PaneReset {
                        pane_id: 21,
                        generation: 1,
                        cols: 80,
                        rows: 4,
                        cell_width: 0,
                        cell_height: 0,
                        history_pending: false,
                    },
                )
                .unwrap();
            }
            protocol::write_frame(
                &mut wire,
                &ServerMessage::PaneReset {
                    pane_id: 20,
                    generation: 1,
                    cols: 80,
                    rows: 4,
                    cell_width: 0,
                    cell_height: 0,
                    history_pending: false,
                },
            )
            .unwrap();
            for _ in 0..50 {
                protocol::write_frame(
                    &mut wire,
                    &ServerMessage::PaneReset {
                        pane_id: 21,
                        generation: 1,
                        cols: 80,
                        rows: 4,
                        cell_width: 0,
                        cell_height: 0,
                        history_pending: false,
                    },
                )
                .unwrap();
            }
            let mailbox = InboundMailbox::for_test_with_limits(
                8 * 1024,
                MAX_CLIENT_INBOUND_MEDIA_BYTES,
                MAX_CLIENT_INBOUND_MEDIA_FILES,
            );
            let drain_box = Arc::clone(&mailbox);
            let drainer = thread::spawn(move || {
                let mut order = Vec::new();
                loop {
                    thread::sleep(Duration::from_micros(200));
                    match drain_box.pop() {
                        Some((InboundEvent::Disconnected, _, _))
                        | Some((InboundEvent::Failed(_), _, _)) => break,
                        Some((InboundEvent::HistorySnapshot { pane_id: 20, .. }, _, _)) => {
                            order.push("snapshot")
                        }
                        Some((InboundEvent::Frame(f), _, _)) => {
                            if matches!(
                                *f,
                                Frame::Control(ServerMessage::PaneReset { pane_id: 20, .. })
                            ) {
                                order.push("reset");
                            }
                        }
                        Some(_) => {}
                        None => thread::sleep(Duration::from_micros(300)),
                    }
                }
                order
            });
            forward_inbound_trusted(
                true,
                &mut std::io::Cursor::new(wire),
                &InboundTarget::Mailbox(Arc::clone(&mailbox)),
                None,
                None,
                None,
                false,
                None,
                HEARTBEAT_TIMEOUT,
                None,
            );
            let order = drainer.join().unwrap();
            if order.as_slice() == ["reset", "snapshot"] {
                stale_after_reset += 1;
            }
        }
        assert_eq!(
            stale_after_reset, 0,
            "stale snapshot must never be delivered after a later same-generation PaneReset"
        );
    }
}
