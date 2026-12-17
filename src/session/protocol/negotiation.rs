use crate::session::protocol::constants::{MIN_SUPPORTED_PROTOCOL, PROTOCOL_VERSION};
use crate::session::protocol::messages::ClientMessage;

/// Error from [`negotiate_protocol`] when the advertised ranges do not overlap.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProtocolMismatch {
    pub client_max: u32,
    pub client_min: u32,
    pub server_max: u32,
    pub server_min: u32,
    pub older_side: ProtocolSide,
}

/// Which peer is too old for the other side's range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProtocolSide {
    Client,
    Server,
}

impl ProtocolMismatch {
    pub fn message(&self) -> String {
        let older = match self.older_side {
            ProtocolSide::Client => "client",
            ProtocolSide::Server => "server",
        };
        format!(
            "client protocol {}-{} is incompatible with server protocol {}-{} ({older} is older)",
            self.client_min, self.client_max, self.server_min, self.server_max
        )
    }
}

/// Choose the effective wire version for a client/server pair.
///
/// `effective = min(client_max, server_max)`, accepted only when it falls within both sides'
/// supported ranges.
pub fn negotiate_protocol(
    client_max: u32,
    client_min: u32,
    server_max: u32,
    server_min: u32,
) -> std::result::Result<u32, ProtocolMismatch> {
    let effective = client_max.min(server_max);
    if effective < client_min || effective < server_min {
        let older_side = if client_max < server_min {
            ProtocolSide::Client
        } else {
            ProtocolSide::Server
        };
        return Err(ProtocolMismatch {
            client_max,
            client_min,
            server_max,
            server_min,
            older_side,
        });
    }
    Ok(effective)
}

/// What an attach presents beyond who it is: proof that a server is the one this client just
/// started, and a claim on a slot a departing client reserved.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AttachProof {
    /// One-time identity proof for a server this client just spawned. When present, a same-name
    /// server with a different startup nonce rejects the attach.
    pub expected_server_nonce: Option<String>,
    /// The token from [`super::ServerMessage::HandoffPrepared`] that claims a reserved client slot.
    pub handoff_token: Option<String>,
    /// The desktop window this connection draws; see [`super::Capability::WindowWorkspaces`].
    pub window: Option<crate::layout::shared::WindowToken>,
}

impl AttachProof {
    /// Proof that the endpoint belongs to the server this client started with `nonce`.
    pub fn server_nonce(nonce: Option<String>) -> Self {
        Self {
            expected_server_nonce: nonce,
            handoff_token: None,
            window: None,
        }
    }

    pub fn with_window(mut self, window: Option<crate::layout::shared::WindowToken>) -> Self {
        self.window = window;
        self
    }

    pub fn with_handoff_token(mut self, token: Option<String>) -> Self {
        self.handoff_token = token;
        self
    }
}

/// Attach message using this build's supported protocol range.
pub fn attach_message(
    session: impl Into<String>,
    label: impl Into<String>,
    read_only: bool,
    shares_filesystem: bool,
) -> ClientMessage {
    attach_message_with_proof(
        session,
        label,
        read_only,
        shares_filesystem,
        AttachProof::default(),
    )
}

/// Attach presenting `proof`: a just-created server's nonce, a handoff claim, or both.
pub fn attach_message_with_proof(
    session: impl Into<String>,
    label: impl Into<String>,
    read_only: bool,
    shares_filesystem: bool,
    proof: AttachProof,
) -> ClientMessage {
    ClientMessage::Attach {
        capabilities: Some(super::Capabilities::for_active_engine()),
        session: session.into(),
        protocol_version: PROTOCOL_VERSION,
        min_protocol_version: MIN_SUPPORTED_PROTOCOL,
        label: label.into(),
        read_only,
        shares_filesystem,
        expected_server_nonce: proof.expected_server_nonce,
        handoff_token: proof.handoff_token,
        window: proof.window,
    }
}
