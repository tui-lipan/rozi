use tui_lipan::TextInput;

use crate::config::RemotePeerConfig;
use crate::session::remote::{valid_peer_identity, valid_peer_remote};

/// Stable key for one row in the `Agent peers…` overlay.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum PeerRowKey {
    /// A peer configured under `[remote.peers.<id>]` in `config.toml`.
    Configured(String),
    /// A peer currently bridged *into* this host from another machine's connected Rozi UI.
    Incoming(String),
}

impl PeerRowKey {
    pub fn peer_id(&self) -> &str {
        match self {
            Self::Configured(id) | Self::Incoming(id) => id.as_str(),
        }
    }

    pub fn configured_id(&self) -> Option<&str> {
        match self {
            Self::Configured(id) => Some(id.as_str()),
            Self::Incoming(_) => None,
        }
    }
}

/// Editable fields of the *Add peer* / *Edit peer* dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PeerFormField {
    PeerId,
    Remote,
    Bridge,
}

impl PeerFormField {
    pub const ORDER: [Self; 3] = [Self::PeerId, Self::Remote, Self::Bridge];

    pub const fn label(self) -> &'static str {
        match self {
            Self::PeerId => "Peer ID",
            Self::Remote => "Remote",
            Self::Bridge => "Bridge",
        }
    }

    pub const fn placeholder(self) -> &'static str {
        match self {
            Self::PeerId => "workstation",
            Self::Remote => "workstation or user@host:22",
            Self::Bridge => "",
        }
    }

    pub const fn is_text(self) -> bool {
        matches!(self, Self::PeerId | Self::Remote)
    }
}

/// Active state of the *Add peer* / *Edit peer* form inside `Agent peers…`.
#[derive(Clone, Debug)]
pub struct PeerFormState {
    /// Original peer ID when editing an existing `[remote.peers.<id>]` entry; `None` when adding.
    pub editing_id: Option<String>,
    /// Snapshot of the existing peer config when the edit dialog opened, used to detect stale saves.
    pub original_peer: Option<RemotePeerConfig>,
    pub peer_id: TextInput,
    pub remote: TextInput,
    pub bridge: bool,
    pub focus: PeerFormField,
    pub error: Option<String>,
}

impl PeerFormState {
    pub fn add(prefill_id: &str, prefill_remote: &str) -> Self {
        Self {
            editing_id: None,
            original_peer: None,
            peer_id: TextInput::new(prefill_id),
            remote: TextInput::new(prefill_remote),
            bridge: true,
            focus: PeerFormField::PeerId,
            error: None,
        }
    }

    pub fn edit(id: &str, config: &RemotePeerConfig) -> Self {
        Self {
            editing_id: Some(id.to_string()),
            original_peer: Some(config.clone()),
            peer_id: TextInput::new(id),
            remote: TextInput::new(&config.remote),
            bridge: config.bridge,
            focus: PeerFormField::Remote,
            error: None,
        }
    }

    pub fn title(&self) -> &'static str {
        if self.editing_id.is_some() {
            "Edit peer"
        } else {
            "Add peer"
        }
    }

    pub fn input(&self, field: PeerFormField) -> Option<&TextInput> {
        match field {
            PeerFormField::PeerId => Some(&self.peer_id),
            PeerFormField::Remote => Some(&self.remote),
            PeerFormField::Bridge => None,
        }
    }

    pub fn input_mut(&mut self, field: PeerFormField) -> Option<&mut TextInput> {
        match field {
            PeerFormField::PeerId => Some(&mut self.peer_id),
            PeerFormField::Remote => Some(&mut self.remote),
            PeerFormField::Bridge => None,
        }
    }

    pub fn cycle_focus(&mut self, forward: bool) {
        let len = PeerFormField::ORDER.len();
        let index = PeerFormField::ORDER
            .iter()
            .position(|field| *field == self.focus)
            .unwrap_or(0);
        let step = if forward { 1 } else { len - 1 };
        self.focus = PeerFormField::ORDER[(index + step) % len];
    }

    pub fn parse_peer(&self) -> Result<(String, RemotePeerConfig), String> {
        let id = self.peer_id.text().trim();
        if id.is_empty() {
            return Err("Enter a peer identity, such as `workstation`".into());
        }
        if !valid_peer_identity(id) {
            return Err(
                "Peer ID may use letters, digits, `_`, `-`, and `.` (up to 58 chars, not starting with `.` or `-`)"
                    .into(),
            );
        }
        let remote = self.remote.text().trim();
        if remote.is_empty() {
            return Err("Enter an SSH host alias or endpoint for this peer".into());
        }
        if !valid_peer_remote(remote) {
            return Err(format!("`{remote}` is not a valid peer remote target"));
        }
        Ok((
            id.to_string(),
            RemotePeerConfig {
                remote: remote.to_string(),
                bridge: self.bridge,
            },
        ))
    }
}

/// Single-field prompt for setting or clearing `[remote] identity` for this machine.
#[derive(Clone, Debug)]
pub struct PeerIdentityPromptState {
    pub original_identity: Option<String>,
    pub input: TextInput,
    pub error: Option<String>,
}

impl PeerIdentityPromptState {
    pub fn new(current: Option<&str>) -> Self {
        Self {
            original_identity: current.map(str::to_string),
            input: TextInput::new(current.unwrap_or("")),
            error: None,
        }
    }

    pub fn parse_identity(&self) -> Result<Option<String>, String> {
        let trimmed = self.input.text().trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        if !valid_peer_identity(trimmed) {
            return Err(
                "Peer identity may use letters, digits, `_`, `-`, and `.` (up to 58 chars, not starting with `.` or `-`)"
                    .into(),
            );
        }
        Ok(Some(trimmed.to_string()))
    }
}

/// Armed peer removal snapshot; disarms if the peer changes or disappears before confirmation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingPeerRemove {
    pub key: PeerRowKey,
    pub peer: RemotePeerConfig,
}

/// Overlay state for the active `Agent peers…` modal.
#[derive(Clone, Debug)]
pub struct AgentPeersOverlayState {
    pub query: TextInput,
    pub selected: Option<PeerRowKey>,
    pub pending_remove: Option<PendingPeerRemove>,
    pub form: Option<PeerFormState>,
    pub identity_prompt: Option<PeerIdentityPromptState>,
    /// Live incoming peer bridges on this host (including any already configured).
    pub incoming_peers: Vec<String>,
}

impl AgentPeersOverlayState {
    pub fn new(selected: Option<PeerRowKey>, incoming_peers: Vec<String>) -> Self {
        Self {
            query: TextInput::new(""),
            selected,
            pending_remove: None,
            form: None,
            identity_prompt: None,
            incoming_peers,
        }
    }
}
