//! Reverse peer bridge (`--remote-peer-bridge <PEER>`): let a connected remote host reach back to
//! this client's local sessions over the outbound SSH connection the UI already owns.
//!
//! No listening network port, no inbound SSH to a laptop behind NAT, and no persistent daemon on
//! the remote host:
//!
//! - The UI spawns `ssh … rozi --remote-peer-bridge <local-identity>` only for hosts the user has
//!   explicitly configured in `[remote.peers.<id>]` (with `bridge = true`, the default) when
//!   `[remote] identity` is set.
//! - On the remote host, `--remote-peer-bridge` binds a private per-user IPC endpoint under the
//!   runtime directory (`peer-<identity>@<id>.sock`). When the SSH channel closes or goes idle,
//!   it unlinks its endpoint and exits.
//! - On the client, every bridged request is checked against a strict command allowlist (agent
//!   messaging only), restricted to bare sessions of this user's own account, stripped of caller
//!   authority, and — for `AgentAsk` — stamped with the authenticated `peer_id` of the SSH bridge
//!   it arrived on so one peer cannot spoof another.

use std::collections::HashMap;
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::target::{RemoteTarget, valid_peer_identity};
use crate::config::RemoteConfig;
use crate::control::{
    ControlCommand, ControlErrorCode, ControlRequest, ControlResponse, MAX_CONTROL_MESSAGE,
};
use crate::platform::ipc::{EndpointRegistry, IpcConnection};
use crate::session::protocol::Capability;

const PROTOCOL_VERSION: u32 = 1;
/// Largest framed JSON payload allowed across the bridge SSH pipe.
const MAX_FRAME_BYTES: usize = MAX_CONTROL_MESSAGE + 16 * 1024;
/// Most concurrent bridged requests allowed in flight on one bridge at once.
const MAX_IN_FLIGHT: usize = 16;
/// How often the client pings the remote bridge so both sides detect a silent link drop.
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);
/// How long the client waits for any frame (including `Pong`) before reconnecting.
const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(45);
/// How long the remote bridge serves with no frame from its client before cleaning up and exiting.
pub(crate) const IDLE_LIMIT: Duration = Duration::from_secs(60);
/// Local IPC handshake read timeout for one incoming CLI request on the remote host.
const LOCAL_REQUEST_READ_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
enum ClientToHost {
    Hello {
        protocol_min: u32,
        protocol_max: u32,
        peer: String,
    },
    Response {
        id: u64,
        response: ControlResponse,
    },
    Ping,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
enum HostToClient {
    Ready {
        protocol_version: u32,
    },
    Request {
        id: u64,
        session: String,
        request: Box<ControlRequest>,
    },
    Pong,
}

/// One JSON line written by `rozi --peer <PEER> --session <SESSION>` to a live peer bridge.
#[derive(Debug, Serialize, Deserialize)]
struct LocalBridgeRequest {
    session: String,
    request: ControlRequest,
}

struct RemoveOnDrop(PathBuf);

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

struct InFlightGuard(Arc<AtomicUsize>);

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

fn write_frame(writer: &mut impl Write, value: &impl Serialize) -> io::Result<()> {
    let bytes = serde_json::to_vec(value).map_err(io::Error::other)?;
    if bytes.len() > MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "peer bridge frame exceeds size limit",
        ));
    }
    writer.write_all(&(bytes.len() as u32).to_be_bytes())?;
    writer.write_all(&bytes)?;
    writer.flush()
}

fn read_frame<T: serde::de::DeserializeOwned>(reader: &mut impl Read) -> io::Result<T> {
    let mut len_buf = [0u8; 4];
    reader.read_exact(&mut len_buf)?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 || len > MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "peer bridge frame size out of bounds",
        ));
    }
    let mut bytes = vec![0u8; len];
    reader.read_exact(&mut bytes)?;
    serde_json::from_slice(&bytes).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
}

fn bridge_id() -> String {
    let mut bytes = [0u8; 4];
    getrandom::fill(&mut bytes).expect("operating-system randomness unavailable");
    format!(
        "{:02x}{:02x}{:02x}{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3]
    )
}

enum HostEvent {
    Frame(ClientToHost),
    Closed,
    LocalRequest {
        session: String,
        request: Box<ControlRequest>,
        reply: mpsc::Sender<ControlResponse>,
    },
}

/// Entry point for `rozi --remote-peer-bridge <PEER>` over SSH stdio.
pub fn run_remote_peer_bridge(peer: &str) -> Result<(), String> {
    let runtime_dir = crate::control::runtime_dir().map_err(|err| err.to_string())?;
    serve_with(peer, io::stdin(), io::stdout(), &runtime_dir, IDLE_LIMIT)
        .map_err(|err| err.to_string())
}

/// Serve one client-owned peer bridge over `input`/`output`, binding its private local endpoint
/// inside `runtime_dir` until the client closes the channel or exceeds `idle_limit`.
pub(crate) fn serve_with(
    peer: &str,
    mut input: impl Read + Send + 'static,
    mut output: impl Write,
    runtime_dir: &Path,
    idle_limit: Duration,
) -> io::Result<()> {
    if !valid_peer_identity(peer) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid peer identity `{peer}`"),
        ));
    }
    let hello: ClientToHost = read_frame(&mut input)?;
    match hello {
        ClientToHost::Hello {
            protocol_min,
            protocol_max,
            peer: announced,
        } => {
            crate::session::protocol::negotiate_protocol(
                PROTOCOL_VERSION,
                PROTOCOL_VERSION,
                protocol_max,
                protocol_min,
            )
            .map_err(|err| io::Error::new(io::ErrorKind::Unsupported, err.message()))?;
            if announced != peer {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "peer bridge hello did not match requested peer identity",
                ));
            }
        }
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "peer bridge expected hello frame",
            ));
        }
    }

    let endpoint = EndpointRegistry::peer_bridge_endpoint(runtime_dir, peer, &bridge_id());
    let bridge_path = endpoint.path().to_path_buf();
    let listener = endpoint.bind()?.into_listener();
    let _cleanup = RemoveOnDrop(bridge_path);

    write_frame(
        &mut output,
        &HostToClient::Ready {
            protocol_version: PROTOCOL_VERSION,
        },
    )?;

    let (events_tx, events_rx) = mpsc::channel::<HostEvent>();

    // Reader thread for the SSH pipe from the connecting client.
    {
        let tx = events_tx.clone();
        std::thread::spawn(move || {
            loop {
                match read_frame::<ClientToHost>(&mut input) {
                    Ok(frame) => {
                        if tx.send(HostEvent::Frame(frame)).is_err() {
                            return;
                        }
                    }
                    Err(_) => {
                        let _ = tx.send(HostEvent::Closed);
                        return;
                    }
                }
            }
        });
    }

    // Local IPC accept loop for CLI callers on this host (`rozi --peer <peer> --session ...`).
    {
        let tx = events_tx.clone();
        std::thread::spawn(move || {
            let _ = listener.set_nonblocking(false);
            loop {
                match listener.accept() {
                    Ok(stream) => {
                        let tx = tx.clone();
                        std::thread::spawn(move || handle_local_client(stream, tx));
                    }
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => return,
                }
            }
        });
    }

    let mut pending: HashMap<u64, mpsc::Sender<ControlResponse>> = HashMap::new();
    let mut next_id: u64 = 1;
    let mut last_seen = Instant::now();

    while let Some(remaining) = idle_limit.checked_sub(last_seen.elapsed()) {
        match events_rx.recv_timeout(remaining) {
            Ok(HostEvent::Frame(ClientToHost::Ping)) => {
                last_seen = Instant::now();
                if write_frame(&mut output, &HostToClient::Pong).is_err() {
                    break;
                }
            }
            Ok(HostEvent::Frame(ClientToHost::Response { id, response })) => {
                last_seen = Instant::now();
                if let Some(reply) = pending.remove(&id) {
                    let _ = reply.send(response);
                }
            }
            Ok(HostEvent::Frame(ClientToHost::Hello { .. })) => {
                // Unexpected second hello: tear down cleanly.
                break;
            }
            Ok(HostEvent::Closed) => break,
            Ok(HostEvent::LocalRequest {
                session,
                request,
                reply,
            }) => {
                if pending.len() >= MAX_IN_FLIGHT {
                    let _ = reply.send(ControlResponse::error_with(
                        ControlErrorCode::Unavailable,
                        "peer bridge is busy; try again",
                    ));
                    continue;
                }
                let id = next_id;
                next_id = next_id.wrapping_add(1).max(1);
                pending.insert(id, reply);
                if write_frame(
                    &mut output,
                    &HostToClient::Request {
                        id,
                        session,
                        request,
                    },
                )
                .is_err()
                {
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => break,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    // Dropping `pending` wakes every waiting local caller; dropping `_cleanup` unlinks the socket.
    drop(pending);
    Ok(())
}

fn handle_local_client(mut stream: IpcConnection, events: mpsc::Sender<HostEvent>) {
    let _ = stream.set_read_timeout(Some(LOCAL_REQUEST_READ_TIMEOUT));
    let line = {
        let mut reader = BufReader::new(&mut stream);
        match crate::control::read_control_line(&mut reader) {
            Ok(Some(line)) => line,
            _ => return,
        }
    };
    let _ = stream.set_read_timeout(None);
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return;
    }
    let envelope: LocalBridgeRequest = match serde_json::from_str(trimmed) {
        Ok(envelope) => envelope,
        Err(err) => {
            let _ = write_local_response(
                &mut stream,
                &ControlResponse::error_with(
                    ControlErrorCode::InvalidArgument,
                    format!("invalid peer bridge request: {err}"),
                ),
            );
            return;
        }
    };
    let (reply_tx, reply_rx) = mpsc::channel();
    if events
        .send(HostEvent::LocalRequest {
            session: envelope.session,
            request: Box::new(envelope.request),
            reply: reply_tx,
        })
        .is_err()
    {
        return;
    }
    let response = match reply_rx.recv() {
        Ok(response) => response,
        Err(_) => ControlResponse::error_with(
            ControlErrorCode::Unavailable,
            "peer bridge disconnected before answering",
        ),
    };
    let _ = write_local_response(&mut stream, &response);
}

fn write_local_response(stream: &mut IpcConnection, response: &ControlResponse) -> io::Result<()> {
    let json = serde_json::to_string(response).map_err(io::Error::other)?;
    writeln!(stream, "{json}")?;
    stream.flush()
}

/// Whether a live reverse peer bridge for `peer` is currently listening in `runtime_dir`.
pub(crate) fn has_live_bridge_in(runtime_dir: &Path, peer: &str) -> bool {
    if !valid_peer_identity(peer) {
        return false;
    }
    EndpointRegistry::list_live_peer_bridge_endpoints(runtime_dir, peer)
        .is_ok_and(|endpoints| !endpoints.is_empty())
}

/// Whether a live reverse peer bridge for `peer` is currently listening in the default runtime dir.
pub(crate) fn has_live_bridge(peer: &str) -> bool {
    let Ok(runtime_dir) = crate::control::runtime_dir() else {
        return false;
    };
    has_live_bridge_in(&runtime_dir, peer)
}

/// Distinct peer identities currently bridged *into* `runtime_dir` from other machines' UIs.
pub(crate) fn list_live_incoming_peers_in(runtime_dir: &Path) -> Vec<String> {
    EndpointRegistry::list_live_peer_bridges(runtime_dir)
        .unwrap_or_default()
        .into_iter()
        .filter(|peer| valid_peer_identity(peer))
        .collect()
}

/// Distinct peer identities currently bridged *into* this host's default runtime dir.
pub(crate) fn list_live_incoming_peers() -> Vec<String> {
    let Ok(runtime_dir) = crate::control::runtime_dir() else {
        return Vec::new();
    };
    list_live_incoming_peers_in(&runtime_dir)
}

/// Send one control request over a live reverse peer bridge for `peer` in `runtime_dir`.
///
/// Returns `None` when no live bridge exists for `peer` (so the caller can fall back to configured
/// direct SSH). Returns `Some(Ok(response))` when a bridge answered, or `Some(Err(message))` when
/// an active bridge failed mid-call.
pub(crate) fn call_bridge_in(
    runtime_dir: &Path,
    peer: &str,
    session: &str,
    request: &ControlRequest,
) -> Option<Result<ControlResponse, String>> {
    if !valid_peer_identity(peer) {
        return None;
    }
    let endpoints = EndpointRegistry::list_live_peer_bridge_endpoints(runtime_dir, peer).ok()?;
    for endpoint in endpoints {
        let Ok(mut stream) = endpoint.connect() else {
            continue;
        };
        let envelope = LocalBridgeRequest {
            session: session.to_string(),
            request: request.clone(),
        };
        let payload = match serde_json::to_string(&envelope) {
            Ok(payload) => payload,
            Err(err) => return Some(Err(format!("could not encode peer bridge request: {err}"))),
        };
        if let Err(err) = writeln!(stream, "{payload}").and_then(|()| stream.flush()) {
            return Some(Err(format!("could not send peer bridge request: {err}")));
        }
        let mut reader = BufReader::new(stream);
        match crate::control::read_control_reply_line(&mut reader) {
            Ok(Some(line)) => {
                return Some(
                    serde_json::from_str::<ControlResponse>(line.trim()).map_err(|err| {
                        format!("invalid response from peer bridge `{peer}`: {err}")
                    }),
                );
            }
            Ok(None) => {
                return Some(Err(format!("peer bridge `{peer}` closed before answering")));
            }
            Err(err) => {
                return Some(Err(format!(
                    "could not read response from peer bridge `{peer}`: {err}"
                )));
            }
        }
    }
    None
}

/// Send one control request over a live reverse peer bridge in the default runtime dir.
pub(crate) fn call_bridge(
    peer: &str,
    session: &str,
    request: &ControlRequest,
) -> Option<Result<ControlResponse, String>> {
    let runtime_dir = crate::control::runtime_dir().ok()?;
    call_bridge_in(&runtime_dir, peer, session, request)
}

/// Whether `command` is allowed to arrive from a remote peer over a reverse bridge.
///
/// Restricted strictly to agent discovery (`AgentsList`) and the structured `agents ask`
/// lifecycle. Terminal reads, raw input, pane creation, actions, and replies are all denied.
pub(crate) fn is_bridged_command_allowed(command: &ControlCommand) -> bool {
    matches!(
        command,
        ControlCommand::AgentsList
            | ControlCommand::AgentAsk { .. }
            | ControlCommand::AgentAwait { .. }
            | ControlCommand::AgentRequest { .. }
            | ControlCommand::AgentCancel { .. }
            | ControlCommand::AgentAttach { .. }
            | ControlCommand::AgentAttachCancel { .. }
    )
}

/// Sanitize and validate one request arriving from authenticated `peer_id` before dispatching it
/// to a local session on this machine.
pub(crate) fn sanitize_bridged_request(
    peer_id: &str,
    session: &str,
    mut request: ControlRequest,
) -> Result<ControlRequest, ControlResponse> {
    if !crate::session::naming::valid_bare_name(session) {
        return Err(ControlResponse::error_with(
            ControlErrorCode::NotPermitted,
            "peer bridge only addresses bare sessions of this account",
        ));
    }
    if !is_bridged_command_allowed(&request.command) {
        return Err(ControlResponse::error_with(
            ControlErrorCode::NotPermitted,
            "this command is not permitted over a peer bridge",
        ));
    }
    // Strip all caller authority fields: a remote peer has no pane or worker identity here.
    request.source_pane = None;
    request.source_session = None;
    request.extension = None;
    request.caller_context = None;
    request.credential = None;

    // Authenticate the asker's peer identity from the SSH connection itself, preventing a peer
    // from claiming to be a different peer (or a local session).
    if let ControlCommand::AgentAsk {
        asker_address: Some(address),
        ..
    } = &mut request.command
    {
        address.peer = Some(peer_id.to_string());
    }
    Ok(request)
}

/// Execute one sanitized bridged request against a local session server on this machine.
fn dispatch_bridged_request(
    peer_id: &str,
    session: &str,
    request: ControlRequest,
) -> ControlResponse {
    let mut request = match sanitize_bridged_request(peer_id, session, request) {
        Ok(request) => request,
        Err(refusal) => return refusal,
    };
    let mut connection = match crate::session::headless::SessionControlConnection::new(session) {
        Ok(connection) => connection,
        Err(err) => {
            return ControlResponse::error_with(ControlErrorCode::Unavailable, err.to_string());
        }
    };
    // If a local session server predates `RemoteAskerAddress`, gracefully drop `asker_address`
    // rather than refusing the ask or risking the older server treating it as a local address.
    if matches!(
        request.command,
        ControlCommand::AgentAsk {
            asker_address: Some(_),
            ..
        }
    ) {
        match connection.probe() {
            Ok(()) => {
                if !connection.supports(Capability::RemoteAskerAddress)
                    && let ControlCommand::AgentAsk { asker_address, .. } = &mut request.command
                {
                    *asker_address = None;
                }
            }
            Err(err) => {
                return ControlResponse::error_with(ControlErrorCode::Unavailable, err.to_string());
            }
        }
    }
    match connection.run(request) {
        Ok(response) => response,
        Err(err) => ControlResponse::error_with(ControlErrorCode::Unavailable, err.to_string()),
    }
}

/// Live connection state of one client-owned reverse peer bridge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PeerBridgeStatus {
    Connecting,
    Connected,
    Unsupported,
    Disconnected,
}

/// Run the client half of one already-connected peer bridge channel until EOF, timeout, or stop.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_client_session<S, F>(
    mut reader: S,
    writer: S,
    peer_id: &str,
    local_identity: &str,
    heartbeat_interval: Duration,
    heartbeat_timeout: Duration,
    on_ready: impl FnOnce(),
    dispatch: Arc<F>,
) -> io::Result<()>
where
    S: Read + Write + Send + 'static,
    F: Fn(&str, &str, ControlRequest) -> ControlResponse + Send + Sync + 'static,
{
    let writer = Arc::new(Mutex::new(writer));
    {
        let mut out = writer.lock().unwrap();
        write_frame(
            &mut *out,
            &ClientToHost::Hello {
                protocol_min: PROTOCOL_VERSION,
                protocol_max: PROTOCOL_VERSION,
                peer: local_identity.to_string(),
            },
        )?;
    }

    match read_frame::<HostToClient>(&mut reader)? {
        HostToClient::Ready { protocol_version } if protocol_version == PROTOCOL_VERSION => {
            on_ready();
        }
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "peer bridge did not send ready frame",
            ));
        }
    }

    let (stop_hb_tx, stop_hb_rx) = mpsc::channel::<()>();
    {
        let writer = Arc::clone(&writer);
        std::thread::spawn(move || {
            loop {
                match stop_hb_rx.recv_timeout(heartbeat_interval) {
                    Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => return,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        let mut out = writer.lock().unwrap();
                        if write_frame(&mut *out, &ClientToHost::Ping).is_err() {
                            return;
                        }
                    }
                }
            }
        });
    }

    let in_flight = Arc::new(AtomicUsize::new(0));
    let mut last_activity = Instant::now();
    let result = loop {
        match read_frame::<HostToClient>(&mut reader) {
            Ok(HostToClient::Pong) => {
                last_activity = Instant::now();
            }
            Ok(HostToClient::Request {
                id,
                session,
                request,
            }) => {
                last_activity = Instant::now();
                let current = in_flight.fetch_add(1, Ordering::AcqRel);
                if current >= MAX_IN_FLIGHT {
                    in_flight.fetch_sub(1, Ordering::AcqRel);
                    let mut out = writer.lock().unwrap();
                    let _ = write_frame(
                        &mut *out,
                        &ClientToHost::Response {
                            id,
                            response: ControlResponse::error_with(
                                ControlErrorCode::Unavailable,
                                "peer bridge is busy; try again",
                            ),
                        },
                    );
                    continue;
                }
                let guard = InFlightGuard(Arc::clone(&in_flight));
                let writer = Arc::clone(&writer);
                let dispatch = Arc::clone(&dispatch);
                let peer_id = peer_id.to_string();
                std::thread::spawn(move || {
                    let _guard = guard;
                    let response = dispatch(&peer_id, &session, *request);
                    let mut out = writer.lock().unwrap();
                    let _ = write_frame(&mut *out, &ClientToHost::Response { id, response });
                });
            }
            Ok(HostToClient::Ready { .. }) => {
                break Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unexpected duplicate ready frame from peer bridge",
                ));
            }
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                ) && last_activity.elapsed() < heartbeat_timeout =>
            {
                continue;
            }
            Err(err) => break Err(err),
        }
    };

    let _ = stop_hb_tx.send(());
    result
}

struct BridgeControl {
    cancelled: bool,
    status: PeerBridgeStatus,
    connection: Option<IpcConnection>,
}

impl Default for BridgeControl {
    fn default() -> Self {
        Self {
            cancelled: false,
            status: PeerBridgeStatus::Connecting,
            connection: None,
        }
    }
}

/// Client-owned reverse peer bridge handle. Dropping it stops reconnects and closes the SSH
/// channel, which immediately cleans up the bridge endpoint on the remote host.
pub(crate) struct PeerBridge {
    pub target: RemoteTarget,
    pub peer_id: String,
    pub local_identity: String,
    stop: mpsc::Sender<()>,
    control: Arc<Mutex<BridgeControl>>,
}

type ChannelSpawnResult = io::Result<(IpcConnection, std::thread::JoinHandle<String>)>;

impl PeerBridge {
    /// Current connection status of this reverse peer bridge.
    pub(crate) fn status(&self) -> PeerBridgeStatus {
        self.control.lock().unwrap().status
    }

    #[cfg(test)]
    pub(crate) fn dormant(
        target: RemoteTarget,
        peer_id: String,
        local_identity: String,
        status: PeerBridgeStatus,
    ) -> Self {
        let (stop, _) = mpsc::channel();
        Self {
            target,
            peer_id,
            local_identity,
            stop,
            control: Arc::new(Mutex::new(BridgeControl {
                cancelled: false,
                status,
                connection: None,
            })),
        }
    }

    /// Start supervising a reverse peer bridge to `target` (configured as trusted peer `peer_id`),
    /// announcing this machine as `local_identity`.
    pub(crate) fn start(
        target: RemoteTarget,
        peer_id: String,
        local_identity: String,
        config: RemoteConfig,
        on_status: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        let connect_target = target.clone();
        let connect_identity = local_identity.clone();
        Self::start_with(
            target,
            peer_id,
            local_identity,
            move || {
                super::spawn_rozi_channel(
                    &connect_target,
                    &config,
                    &["--remote-peer-bridge", &connect_identity],
                )
            },
            Arc::new(on_status),
            Arc::new(dispatch_bridged_request),
        )
    }

    fn start_with<C, N, F>(
        target: RemoteTarget,
        peer_id: String,
        local_identity: String,
        connect: C,
        on_status: Arc<N>,
        dispatch: Arc<F>,
    ) -> Self
    where
        C: Fn() -> ChannelSpawnResult + Send + 'static,
        N: Fn() + Send + Sync + 'static,
        F: Fn(&str, &str, ControlRequest) -> ControlResponse + Send + Sync + 'static,
    {
        let (stop, stopped) = mpsc::channel();
        let control = Arc::new(Mutex::new(BridgeControl::default()));
        let bridge = Self {
            target,
            peer_id: peer_id.clone(),
            local_identity: local_identity.clone(),
            stop,
            control: Arc::clone(&control),
        };
        std::thread::spawn(move || {
            let mut attempt: u32 = 0;
            loop {
                if control.lock().unwrap().cancelled
                    || stopped.try_recv() != Err(mpsc::TryRecvError::Empty)
                {
                    break;
                }
                set_bridge_status(&control, PeerBridgeStatus::Connecting, on_status.as_ref());
                let started = Instant::now();
                let outcome = run_once(
                    &connect,
                    &peer_id,
                    &local_identity,
                    &control,
                    &on_status,
                    Arc::clone(&dispatch),
                );
                if let Some(connection) = control.lock().unwrap().connection.take() {
                    let _ = connection.shutdown(std::net::Shutdown::Both);
                }
                if control.lock().unwrap().cancelled
                    || stopped.try_recv() != Err(mpsc::TryRecvError::Empty)
                {
                    break;
                }
                match outcome {
                    RunOutcome::Unsupported => {
                        set_bridge_status(
                            &control,
                            PeerBridgeStatus::Unsupported,
                            on_status.as_ref(),
                        );
                        break;
                    }
                    RunOutcome::Cancelled => break,
                    RunOutcome::Disconnected => {
                        set_bridge_status(
                            &control,
                            PeerBridgeStatus::Disconnected,
                            on_status.as_ref(),
                        );
                        if started.elapsed() >= Duration::from_secs(10) {
                            attempt = 0;
                        }
                        let delay = retry_delay(attempt);
                        attempt = attempt.saturating_add(1);
                        if stopped.recv_timeout(delay) != Err(mpsc::RecvTimeoutError::Timeout) {
                            break;
                        }
                    }
                }
            }
        });
        bridge
    }
}

fn set_bridge_status<N: Fn()>(
    control: &Mutex<BridgeControl>,
    status: PeerBridgeStatus,
    on_status: &N,
) {
    let changed = {
        let mut guard = control.lock().unwrap();
        if guard.cancelled || guard.status == status {
            false
        } else {
            guard.status = status;
            true
        }
    };
    if changed {
        on_status();
    }
}

impl Drop for PeerBridge {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        let connection = {
            let mut guard = self.control.lock().unwrap();
            guard.cancelled = true;
            guard.connection.take()
        };
        if let Some(connection) = connection {
            let _ = connection.shutdown(std::net::Shutdown::Both);
        }
    }
}

enum RunOutcome {
    Disconnected,
    /// Bridge handle was dropped before or during connection setup.
    Cancelled,
    /// Remote binary does not recognize `--remote-peer-bridge`; retrying will not help.
    Unsupported,
}

fn run_once<C, N, F>(
    connect: &C,
    peer_id: &str,
    local_identity: &str,
    control: &Arc<Mutex<BridgeControl>>,
    on_status: &Arc<N>,
    dispatch: Arc<F>,
) -> RunOutcome
where
    C: Fn() -> ChannelSpawnResult,
    N: Fn() + Send + Sync + 'static,
    F: Fn(&str, &str, ControlRequest) -> ControlResponse + Send + Sync + 'static,
{
    let Ok((connection, stderr)) = connect() else {
        return RunOutcome::Disconnected;
    };
    let _ = connection.set_read_timeout(Some(HEARTBEAT_TIMEOUT));
    let Ok(writer) = connection.try_clone() else {
        let _ = connection.shutdown(std::net::Shutdown::Both);
        let _ = stderr.join();
        return RunOutcome::Disconnected;
    };
    let Ok(reader) = connection.try_clone() else {
        let _ = connection.shutdown(std::net::Shutdown::Both);
        let _ = stderr.join();
        return RunOutcome::Disconnected;
    };
    {
        let mut guard = control.lock().unwrap();
        if guard.cancelled {
            drop(guard);
            let _ = connection.shutdown(std::net::Shutdown::Both);
            drop(writer);
            drop(reader);
            let _ = stderr.join();
            return RunOutcome::Cancelled;
        }
        guard.connection = Some(connection);
    }
    let _ = run_client_session(
        reader,
        writer,
        peer_id,
        local_identity,
        HEARTBEAT_INTERVAL,
        HEARTBEAT_TIMEOUT,
        || set_bridge_status(control, PeerBridgeStatus::Connected, on_status.as_ref()),
        dispatch,
    );
    if let Some(connection) = control.lock().unwrap().connection.take() {
        let _ = connection.shutdown(std::net::Shutdown::Both);
    }
    let stderr_text = stderr.join().unwrap_or_default();
    if stderr_text.contains("unknown flag `--remote-peer-bridge`") {
        RunOutcome::Unsupported
    } else {
        RunOutcome::Disconnected
    }
}

fn retry_delay(attempt: u32) -> Duration {
    Duration::from_millis((500_u64 << attempt.min(6)).min(30_000))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::{AgentTarget, AskerAddress};
    use crate::session::protocol::{AgentRef, PaneRef, SessionInstanceId};

    #[cfg(unix)]
    fn socket_pair() -> (
        std::os::unix::net::UnixStream,
        std::os::unix::net::UnixStream,
    ) {
        std::os::unix::net::UnixStream::pair().expect("unix socket pair")
    }

    /// A short directory for the bridge endpoint: a Unix socket path has to fit in `sun_path`
    /// (104 bytes on macOS/NetBSD), so not under a deep macOS `/var/folders/.../T` temp dir.
    #[cfg(unix)]
    fn short_dir() -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix("rozi-pb")
            .tempdir_in("/tmp")
            .expect("short temp dir")
    }

    #[test]
    fn sanitize_allows_agent_messaging_and_pins_peer_identity() {
        let req = ControlRequest {
            command: ControlCommand::AgentAsk {
                target: AgentTarget::Pane(3),
                prompt: "Status?".into(),
                parent: None,
                follows: None,
                asker_label: Some("Codex (7 · backend@workstation)".into()),
                asker_address: Some(Box::new(AskerAddress {
                    peer: Some("spoofed-peer".into()),
                    session: "backend".into(),
                    handle: "codex-1".into(),
                    agent: AgentRef {
                        pane: PaneRef {
                            session_instance: SessionInstanceId::for_test(
                                "a2b9c4d5e6f708192a3b4c5d6e7f8091",
                            ),
                            pane_id: 7,
                            generation: 1,
                        },
                        slot: None,
                        incarnation: 1,
                    },
                })),
                attachments: Vec::new(),
                now: false,
                no_reply: true,
            },
            source_pane: Some(9),
            source_session: Some(SessionInstanceId::for_test("evil")),
            extension: None,
            caller_context: None,
            credential: Some("secret".into()),
        };

        let sanitized = sanitize_bridged_request("workstation", "dev", req).expect("allowed");
        assert_eq!(sanitized.source_pane, None);
        assert_eq!(sanitized.source_session, None);
        assert_eq!(sanitized.credential, None);
        let ControlCommand::AgentAsk { asker_address, .. } = sanitized.command else {
            panic!("expected AgentAsk");
        };
        assert_eq!(
            asker_address.unwrap().peer.as_deref(),
            Some("workstation"),
            "bridge must stamp the authenticated SSH peer, not the claimed one"
        );
    }

    #[test]
    fn sanitize_rejects_disallowed_commands_and_non_bare_sessions() {
        let ask = ControlRequest {
            command: ControlCommand::AgentAsk {
                target: AgentTarget::Pane(3),
                prompt: "hi".into(),
                parent: None,
                follows: None,
                asker_label: None,
                asker_address: None,
                attachments: Vec::new(),
                now: false,
                no_reply: true,
            },
            source_pane: None,
            source_session: None,
            extension: None,
            caller_context: None,
            credential: None,
        };
        for bad_session in ["alice/dev", "../dev", "", "dev; rm -rf /"] {
            let err = sanitize_bridged_request("workstation", bad_session, ask.clone())
                .expect_err(bad_session);
            assert_eq!(err.code, Some(ControlErrorCode::NotPermitted));
        }

        for denied in [
            ControlCommand::SendText {
                target: Some(1),
                text: "rm -rf /".into(),
                wait: None,
                capture: None,
                scale: None,
            },
            ControlCommand::CapturePane {
                target: Some(1),
                scrollback: None,
                render: crate::control::CaptureRender::Text,
                image_pixels: false,
                scale: None,
                wait: None,
            },
            ControlCommand::AgentRead {
                target: AgentTarget::Pane(1),
                scrollback: None,
            },
            ControlCommand::AgentPrompt {
                target: AgentTarget::Pane(1),
                prompt: "hi".into(),
                allow_working: false,
                wait: None,
                timeout_ms: None,
                capture: None,
                result: false,
            },
            ControlCommand::AgentReply {
                id: "rq_123456".into(),
                text: "spoof".into(),
            },
            ControlCommand::RunAction {
                action: "quit".into(),
            },
            ControlCommand::ListPanes,
        ] {
            let req = ControlRequest {
                command: denied,
                source_pane: None,
                source_session: None,
                extension: None,
                caller_context: None,
                credential: None,
            };
            let err = sanitize_bridged_request("workstation", "dev", req).expect_err("denied");
            assert_eq!(err.code, Some(ControlErrorCode::NotPermitted));
        }
    }

    #[cfg(unix)]
    #[test]
    fn bridge_relays_request_and_cleans_up_socket_on_close() {
        let temp = short_dir();
        let dir = temp.path().to_path_buf();
        let (client_end, host_end) = socket_pair();
        let host_in = host_end.try_clone().unwrap();
        let host_out = host_end;
        let dir_for_host = dir.clone();
        let host_thread = std::thread::spawn(move || {
            serve_with(
                "laptop",
                host_in,
                host_out,
                &dir_for_host,
                Duration::from_secs(5),
            )
        });

        let client_reader = client_end.try_clone().unwrap();
        let client_writer = client_end.try_clone().unwrap();
        let seen = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let seen_for_dispatch = Arc::clone(&seen);
        let client_thread = std::thread::spawn(move || {
            let dispatch = Arc::new(move |peer: &str, session: &str, req: ControlRequest| {
                let sanitized = match sanitize_bridged_request(peer, session, req) {
                    Ok(req) => req,
                    Err(refusal) => return refusal,
                };
                if let ControlCommand::AgentAsk { asker_address, .. } = &sanitized.command {
                    seen_for_dispatch.lock().unwrap().push((
                        session.to_string(),
                        asker_address
                            .as_ref()
                            .and_then(|a| a.peer.clone())
                            .unwrap_or_default(),
                    ));
                }
                ControlResponse::ok(serde_json::json!({ "id": "rq_abcdef" }))
            });
            let _ = run_client_session(
                client_reader,
                client_writer,
                "workstation",
                "laptop",
                Duration::from_secs(1),
                Duration::from_secs(5),
                || {},
                dispatch,
            );
        });

        // Wait for the remote bridge socket to appear.
        let deadline = Instant::now() + Duration::from_secs(3);
        while !has_live_bridge_in(&dir, "laptop") {
            assert!(Instant::now() < deadline, "bridge socket did not appear");
            std::thread::sleep(Duration::from_millis(10));
        }

        let ask = ControlRequest {
            command: ControlCommand::AgentAsk {
                target: AgentTarget::Pane(2),
                prompt: "Review complete.".into(),
                parent: None,
                follows: None,
                asker_label: Some("Codex (7 · backend@workstation)".into()),
                asker_address: Some(Box::new(AskerAddress {
                    peer: Some("forged".into()),
                    session: "backend".into(),
                    handle: "codex-1".into(),
                    agent: AgentRef {
                        pane: PaneRef {
                            session_instance: SessionInstanceId::for_test(
                                "a2b9c4d5e6f708192a3b4c5d6e7f8091",
                            ),
                            pane_id: 7,
                            generation: 1,
                        },
                        slot: None,
                        incarnation: 1,
                    },
                })),
                attachments: Vec::new(),
                now: false,
                no_reply: true,
            },
            source_pane: None,
            source_session: None,
            extension: None,
            caller_context: None,
            credential: None,
        };
        let response = call_bridge_in(&dir, "laptop", "dev", &ask)
            .expect("bridge found")
            .expect("bridge answered");
        assert!(response.ok, "{response:?}");
        assert_eq!(
            seen.lock().unwrap().as_slice(),
            &[("dev".into(), "workstation".into())]
        );

        // Denied command is refused cleanly over the live bridge.
        let denied = ControlRequest {
            command: ControlCommand::SendText {
                target: Some(1),
                text: "nope".into(),
                wait: None,
                capture: None,
                scale: None,
            },
            source_pane: None,
            source_session: None,
            extension: None,
            caller_context: None,
            credential: None,
        };
        let refusal = call_bridge_in(&dir, "laptop", "dev", &denied)
            .expect("bridge found")
            .expect("bridge answered");
        assert!(!refusal.ok);
        assert_eq!(refusal.code, Some(ControlErrorCode::NotPermitted));

        // Closing the client end tears down the host bridge and unlinks its socket.
        let _ = client_end.shutdown(std::net::Shutdown::Both);
        host_thread.join().unwrap().unwrap();
        client_thread.join().unwrap();
        assert!(!has_live_bridge_in(&dir, "laptop"));
        let remaining: Vec<_> = std::fs::read_dir(&dir).unwrap().collect();
        assert!(
            remaining.is_empty(),
            "bridge socket must be unlinked on exit"
        );
    }

    #[cfg(unix)]
    #[test]
    fn dropping_bridge_during_connect_shuts_down_late_channel_without_serving() {
        let temp = short_dir();
        let endpoint = EndpointRegistry::peer_bridge_endpoint(temp.path(), "test", "late");
        let listener = endpoint.bind().unwrap().into_listener();
        let _cleanup = RemoveOnDrop(endpoint.path().to_path_buf());

        let (connecting_tx, connecting_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = Mutex::new(release_rx);
        let endpoint_for_connect = endpoint.clone();

        let bridge = PeerBridge::start_with(
            RemoteTarget::Alias("workstation".into()),
            "workstation".into(),
            "laptop".into(),
            move || {
                let _ = connecting_tx.send(());
                let _ = release_rx.lock().unwrap().recv();
                let conn = endpoint_for_connect.connect()?;
                let stderr = std::thread::spawn(String::new);
                Ok((conn, stderr))
            },
            Arc::new(|| {}),
            Arc::new(|_: &str, _: &str, _: ControlRequest| {
                panic!("cancelled bridge must never dispatch requests")
            }),
        );

        // Wait until `connect()` is in flight, then drop the handle (user disconnected the host).
        connecting_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("connect started");
        drop(bridge);
        release_tx.send(()).unwrap();

        // The late-returning connection must be shut down immediately without sending `Hello`.
        let mut peer_end = listener.accept().expect("late connect accepted");
        // macOS refuses socket options with EINVAL once the other end has already shut down, which
        // is the outcome under test arriving first.
        if let Err(error) = peer_end.set_read_timeout(Some(Duration::from_secs(3))) {
            assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput, "{error}");
        }
        let mut buf = [0u8; 16];
        match peer_end.read(&mut buf) {
            Ok(n) => assert_eq!(n, 0, "cancelled bridge must not send Hello or stay open"),
            Err(error) => assert_eq!(
                error.kind(),
                std::io::ErrorKind::ConnectionReset,
                "peer end should observe the connection closed: {error}"
            ),
        }
    }
}
