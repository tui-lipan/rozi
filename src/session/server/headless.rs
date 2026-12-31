//! Headless control: running a [`ControlCommand`] against a session server with no UI attached.
//!
//! The UI control endpoint (`src/control.rs`) answers the same commands from a client's `State`.
//! This is the other half: the session server answers them from the state it already owns — the
//! PTYs, the server-side `TerminalScreen` per pane, the runtime state agent detection writes, and
//! the shared layout document. Nothing here needs a client, which is the point. A detached `dev`
//! can be inspected, captured, typed into, and grown a pane from a shell script or an SSH login
//! that never starts a terminal UI.
//!
//! Two rules keep this honest:
//!
//! - **No new authority.** Every command here is one an attached client could already send. A
//!   headless caller reaches the endpoint through the same private, per-user runtime directory a
//!   client does, and gets nothing an attached client would not.
//! - **No UI pretending.** Focus, workspace switching, popups, toasts, pickers, and actions are
//!   client-local by design (see `architecture.md`'s runtime invariants). A session server has no
//!   answer for them, so they are refused by name rather than silently accepted or faked.

mod transfer;

use super::*;
use crate::control::{
    AgentInfo, AgentTarget, CaptureRender, CaptureScrollback, ControlCommand, ControlErrorCode,
    ControlRequest, ControlResponse, LinkedAction,
};
use crate::layout::shared::{
    SHARED_LAYOUT_VERSION, SharedLayout, SharedPane, SharedWorkspace, float_rect_to_frac,
};
use crate::session::protocol::{Capabilities, MAX_FRAME_SIZE};
use tui_lipan::{FloatRect, TerminalColorPalette};

/// Geometry a headless spawn uses when the session has no live pane to copy a size from.
///
/// A pane spawned with no client attached has no layout to measure against. The first controller
/// to attach resizes it, so this only has to be a sane size for whatever the pane runs in the
/// meantime rather than a guess at anyone's terminal.
const HEADLESS_SPAWN_COLS: u16 = DEFAULT_COLS;
const HEADLESS_SPAWN_ROWS: u16 = DEFAULT_ROWS;

/// Where a headless `split` lands when neither the caller nor a `[[rules]]` entry named a
/// workspace. A client would use the one it is looking at; there is nothing to look at here, so
/// the first workspace is the only answer that is the same on every run.
const HEADLESS_DEFAULT_WORKSPACE: usize = 0;

/// `author` on a [`ServerMessage::LayoutCommitted`] the server wrote itself.
///
/// Client ids are handed out from 1 (see `SessionServer::new_named_with_settings`), so this can
/// never collide with a real client and no client mistakes a server-authored revision for the
/// echo of its own commit.
const SERVER_LAYOUT_AUTHOR: ClientId = 0;

/// The documents this endpoint answers with are the CLI's contract, not this module's. The values
/// come from somewhere else than a client's do - this side reads the authoritative server runtime
/// state directly rather than the copy a client keeps - but the shapes are shared, so a script
/// parses one document whichever endpoint answered it.
use crate::control::{
    AgentListPayload, AgentListing, CellSize, LayoutReport, NewPaneAccepted, PaneCapture, PaneInfo,
    PaneListPayload, WorkspaceLayout,
};

struct SessionAgentPrompt<'a> {
    result: bool,
    target: AgentTarget,
    prompt: &'a str,
    wait: Option<crate::control::AgentWaitCondition>,
    timeout_ms: Option<u64>,
    allow_working: bool,
    capture: Option<CaptureRender>,
}

fn validate_prompt_capture(
    capture: Option<CaptureRender>,
    wait: Option<crate::control::AgentWaitCondition>,
) -> std::result::Result<(), ControlResponse> {
    use crate::control::AgentWaitCondition;
    match (capture, wait) {
        (None, _) => Ok(()),
        (Some(CaptureRender::Text | CaptureRender::Ansi), Some(until))
            if until != AgentWaitCondition::Gone =>
        {
            Ok(())
        }
        _ => Err(ControlResponse::error_with(
            ControlErrorCode::InvalidArgument,
            "prompt capture requires text or ansi and a wait other than gone",
        )),
    }
}

/// Why a control command cannot be served by a session server.
///
/// Spelled out per command rather than as one blanket "unsupported": a script that reaches for
/// `rozi --session dev focus 3` is asking for something that does not exist off-screen, and the
/// message has to say that rather than suggest the session is broken.
pub fn session_control_unsupported(command: &ControlCommand) -> Option<&'static str> {
    match command {
        ControlCommand::Unknown => Some(control::unsupported_command_reason(true)),
        ControlCommand::Invoke { .. }
        | ControlCommand::InvocationList
        | ControlCommand::InvocationCancel { .. }
        | ControlCommand::ActionsList
        | ControlCommand::Context
        | ControlCommand::ListPanes
        | ControlCommand::LayoutGet { .. }
        | ControlCommand::LayoutSet { .. }
        | ControlCommand::PaneSet { .. }
        | ControlCommand::PaneMove { .. }
        | ControlCommand::TransferPane { .. }
        | ControlCommand::AdoptPane { .. }
        | ControlCommand::PaneSwap { .. }
        | ControlCommand::PaneClose { .. }
        | ControlCommand::AgentsList
        | ControlCommand::AgentsAvailable
        | ControlCommand::AgentGet { .. }
        | ControlCommand::AgentResponse { .. }
        | ControlCommand::AgentResponses { .. }
        | ControlCommand::AgentRead { .. }
        | ControlCommand::Metrics
        | ControlCommand::SendText { .. }
        | ControlCommand::SendKeys { .. }
        | ControlCommand::SendMouse { .. }
        | ControlCommand::NewPane { .. }
        | ControlCommand::CapturePane { .. }
        | ControlCommand::PaneLogging { .. }
        | ControlCommand::SetStatus { .. }
        | ControlCommand::AgentWait { .. }
        | ControlCommand::AgentPrompt { .. }
        | ControlCommand::AgentQuestion { .. }
        | ControlCommand::AgentAnswer { .. }
        | ControlCommand::AgentSeen { .. }
        | ControlCommand::AgentReport { .. }
        | ControlCommand::AgentRelease { .. }
        | ControlCommand::AgentSession { .. }
        | ControlCommand::RecordStart { .. }
        | ControlCommand::RecordStop { .. }
        | ControlCommand::RecordList
        | ControlCommand::RecordMark { .. }
        | ControlCommand::ExtensionsDeploy { .. }
        | ControlCommand::ExtensionsUndeploy { .. }
        | ControlCommand::ExtensionsStatus
        | ControlCommand::Notify { .. }
        | ControlCommand::Subscribe { .. }
        | ControlCommand::Publish { .. }
        | ControlCommand::AgentAsk { .. }
        | ControlCommand::AgentSent { .. }
        | ControlCommand::AgentReply { .. }
        | ControlCommand::AgentReplyLater { .. }
        | ControlCommand::AgentAwait { .. }
        | ControlCommand::AgentRequest { .. }
        | ControlCommand::AgentRequests { .. }
        | ControlCommand::AgentCancel { .. }
        | ControlCommand::AgentAttach { .. }
        | ControlCommand::AgentAttachCancel { .. }
        | ControlCommand::ShareGrant { .. }
        | ControlCommand::ShareRevoke { .. }
        | ControlCommand::ShareList => None,
        ControlCommand::Linked { operation } => match operation {
            LinkedAction::Save { links: Some(_), .. }
            | LinkedAction::Saved
            | LinkedAction::Load { .. }
            | LinkedAction::Delete { .. } => None,
            LinkedAction::Save { links: None, .. } => {
                Some("saving linked panes needs a UI or explicit --ref arguments")
            }
            _ => Some("editing or displaying a linked workspace needs a UI"),
        },
        ControlCommand::ListAttachedPanes => Some(
            "list-panes --scope attached needs a UI; a session server knows only its own panes",
        ),
        ControlCommand::Focus { .. } => Some(
            "focus is client-local; a session server has no focused pane to move (every headless command names its pane with --target instead)",
        ),
        ControlCommand::PaneReveal { .. } => Some(
            "the viewport is client-local; a session server has no view to scroll (run pane reveal from a pane inside a UI)",
        ),
        ControlCommand::SwitchWorkspace { .. } | ControlCommand::MoveToWorkspace { .. } => Some(
            "the active workspace is client-local; a session server cannot switch it (use `split --workspace` to place a pane)",
        ),
        ControlCommand::RunAction { .. } => {
            Some("actions run inside a UI; a session server has no action to run")
        }
        ControlCommand::Popup { .. } => {
            Some("popups are drawn by a UI; a session server cannot open one")
        }
        ControlCommand::CaptureUi { .. } => Some(
            "capture-ui photographs a UI; a session server draws nothing (capture one pane with `capture-pane --render png`)",
        ),
        ControlCommand::RecordUiStart { .. }
        | ControlCommand::RecordUiStop
        | ControlCommand::RecordUiMark { .. } => Some(
            "record ui records a UI; a session server draws nothing (record one pane with `record start pane`)",
        ),
        ControlCommand::CommandVisibility { .. } => {
            Some("the command palette belongs to a UI; a session server has no palette to change")
        }
        ControlCommand::Pick { .. } => {
            Some("pick opens a modal in a UI; a session server cannot show one")
        }
        ControlCommand::Prompt { .. } => {
            Some("prompt opens a modal in a UI; a session server cannot show one")
        }
        ControlCommand::MenuPublish { .. } => {
            Some("context menus belong to a UI; a session server draws no menus")
        }
        ControlCommand::SidebarPublish { .. } => {
            Some("sidebar tabs belong to a UI; a session server draws no sidebar")
        }
        ControlCommand::AgentsOverview | ControlCommand::AgentGo { .. } => Some(
            "only a UI knows other sessions and hosts; a session server knows its own agents (`agents list`)",
        ),
        ControlCommand::ExtensionRuntimeStatus => {
            Some("extension runtimes belong to a UI; a session server runs no extension processes")
        }
        ControlCommand::PortsList
        | ControlCommand::PortsForward { .. }
        | ControlCommand::PortsClose { .. } => {
            Some("port forwards belong to a running rozi UI client, not a session server")
        }
    }
}

/// Why an attached client may not have its session server run `command` for it, or `None` when it
/// may.
///
/// Deliberately a short list rather than [`session_control_unsupported`]'s inverse. An attached UI
/// answers almost every command from its own state; these are the ones only the server can serve,
/// because the server owns the recording or sees every agent state change as it happens. Each
/// command added here becomes something any client attached to the session can ask the server to do
/// on its behalf, so it is a choice, not a default.
///
/// A read-only client may look (`record-list`, `agents wait`, `agents response`) but not start, stop, or mark a
/// recording, which writes a file on the server's host, nor prompt an agent, which types. The input
/// lock is not consulted for a recording, because it reads a pane rather than typing into it; a
/// prompt still meets it where the server writes the input.
pub fn attached_control_refusal(
    command: &ControlCommand,
    read_only: bool,
) -> Option<(ControlErrorCode, &'static str)> {
    match command {
        ControlCommand::Unknown => Some((
            ControlErrorCode::Unsupported,
            control::unsupported_command_reason(true),
        )),
        ControlCommand::Linked {
            operation: LinkedAction::Load { .. } | LinkedAction::Saved,
        } => None,
        ControlCommand::Linked {
            operation: LinkedAction::Save { links: Some(_), .. } | LinkedAction::Delete { .. },
        } => read_only.then_some((
            ControlErrorCode::ReadOnly,
            "a read-only client cannot change shared linked workspaces",
        )),
        ControlCommand::TransferPane { .. } => read_only.then_some((
            ControlErrorCode::ReadOnly,
            "read-only clients cannot move panes between sessions",
        )),
        ControlCommand::InvocationList | ControlCommand::ActionsList => None,
        ControlCommand::Invoke { .. } | ControlCommand::InvocationCancel { .. } => read_only
            .then_some((
                ControlErrorCode::ReadOnly,
                "read-only clients cannot invoke or cancel actions",
            )),
        // Reading a request by its id or listing the session's requests without a caller-relative
        // direction asks nothing of the caller; `serve_control` still checks permissions
        // (`AgentContent` for a request's text, `View` for the summary list).
        ControlCommand::RecordList
        | ControlCommand::AgentsAvailable
        | ControlCommand::AgentWait { .. }
        | ControlCommand::AgentResponse { .. }
        | ControlCommand::AgentResponses { .. }
        | ControlCommand::AgentQuestion { .. }
        | ControlCommand::AgentRequest { .. }
        | ControlCommand::AgentRequests { direction: None }
        | ControlCommand::ExtensionsStatus => None,
        ControlCommand::ExtensionsDeploy { .. } | ControlCommand::ExtensionsUndeploy { .. }
            if read_only =>
        {
            Some((
                ControlErrorCode::ReadOnly,
                "read-only clients cannot change deployments",
            ))
        }
        ControlCommand::ExtensionsDeploy { .. } | ControlCommand::ExtensionsUndeploy { .. } => None,
        ControlCommand::AgentPrompt { .. } if read_only => Some((
            ControlErrorCode::ReadOnly,
            "this client is attached read-only and cannot prompt an agent",
        )),
        ControlCommand::AgentAnswer { .. } if read_only => Some((
            ControlErrorCode::ReadOnly,
            "this client is attached read-only and cannot answer an agent",
        )),
        ControlCommand::AgentSeen { .. } if read_only => Some((
            ControlErrorCode::ReadOnly,
            "this client is attached read-only and cannot mark an agent seen",
        )),
        ControlCommand::AgentPrompt { .. }
        | ControlCommand::AgentAnswer { .. }
        | ControlCommand::AgentSeen { .. } => None,
        ControlCommand::RecordStart { follow: true, .. } => Some((
            ControlErrorCode::InvalidArgument,
            "foreground recording needs --session <NAME>; a UI cannot hold its caller open until the recording ends",
        )),
        ControlCommand::RecordStart { .. }
        | ControlCommand::RecordStop { .. }
        | ControlCommand::RecordMark { .. }
            if read_only =>
        {
            Some((
                ControlErrorCode::ReadOnly,
                "this client is attached read-only and cannot start, stop, or mark a recording",
            ))
        }
        ControlCommand::RecordStart { .. }
        | ControlCommand::RecordStop { .. }
        | ControlCommand::RecordMark { .. } => None,
        // Share management stays gated on `ControlCommand::required_permission() == Admin` in
        // `serve_control`, so only the session owner's non-read-only client passes.
        ControlCommand::ShareGrant { .. }
        | ControlCommand::ShareRevoke { .. }
        | ControlCommand::ShareList => None,
        // The server derives who asks or answers from the calling pane, which a UI cannot vouch
        // for; the CLI sends these to the pane's own session.
        ControlCommand::AgentAsk { .. }
        | ControlCommand::AgentSent { .. }
        | ControlCommand::AgentReply { .. }
        | ControlCommand::AgentReplyLater { .. }
        | ControlCommand::AgentAwait { .. }
        | ControlCommand::AgentRequests { direction: Some(_) }
        | ControlCommand::AgentCancel { .. }
        | ControlCommand::AgentAttach { .. }
        | ControlCommand::AgentAttachCancel { .. } => Some((
            ControlErrorCode::Unsupported,
            "agent requests go to the calling pane's own session server, not through a UI",
        )),
        _ => Some((
            ControlErrorCode::Unsupported,
            "only recording commands and agent waits, prompts, questions, responses, and request reads are run by the session server for an attached client",
        )),
    }
}

/// Where the answer to a session-owned control command goes, which also decides whether the
/// connection ends with it.
#[derive(Clone, Debug)]
pub(super) enum ReplyTo {
    /// A headless [`ClientMessage::SessionControl`] connection, closed once its one answer has
    /// flushed.
    Headless {
        capabilities: Capabilities,
        effective_protocol: u32,
        permission: crate::session::protocol::Permission,
    },
    /// A streaming headless connection (such as [`ControlCommand::Subscribe`]), kept open across
    /// multiple frames.
    StreamingHeadless {
        capabilities: Capabilities,
        effective_protocol: u32,
        permission: crate::session::protocol::Permission,
    },
    /// An attached client's [`ClientMessage::AttachedControl`]; the connection carries on.
    Attached {
        request_id: u64,
        permission: crate::session::protocol::Permission,
    },
}

/// Measure the exact serialized JSON byte length of `value` without allocating an intermediate
/// buffer, so large control replies (such as full-scrollback captures) are not materialized twice
/// before frame encoding.
pub(super) fn serialized_json_len(value: &impl serde::Serialize) -> usize {
    struct CountingWriter(usize);

    impl std::io::Write for CountingWriter {
        #[inline]
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 = self.0.saturating_add(buf.len());
            Ok(buf.len())
        }

        #[inline]
        fn write_all(&mut self, buf: &[u8]) -> std::io::Result<()> {
            self.0 = self.0.saturating_add(buf.len());
            Ok(())
        }

        #[inline]
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let mut counter = CountingWriter(0);
    match serde_json::to_writer(&mut counter, value) {
        Ok(()) => counter.0,
        Err(_) => usize::MAX,
    }
}

impl ReplyTo {
    /// The reply carrying `response`, as long as it fits the one protocol frame it travels in.
    ///
    /// A reply too large for a frame - a PNG of a very large pane, a long scrollback export -
    /// becomes a `message-too-large` error here. Left alone, writing it would fail and drop the
    /// connection, and the caller would see a transport error instead of the reason. Measuring the
    /// serialized message rather than one field counts the envelope, the title, and whatever a
    /// reply gains later.
    pub(super) fn message(&self, response: ControlResponse) -> ServerMessage {
        let reply = self.wrap(response);
        let encoded = serialized_json_len(&reply);
        // A frame carries its kind byte alongside the body.
        if encoded < MAX_FRAME_SIZE {
            return reply;
        }
        self.wrap(ControlResponse::error_with(
            ControlErrorCode::MessageTooLarge,
            format!(
                "reply is {} KiB, over the {} KiB a session reply can carry",
                encoded / 1024,
                MAX_FRAME_SIZE / 1024
            ),
        ))
    }

    fn wrap(&self, response: ControlResponse) -> ServerMessage {
        match self {
            Self::Headless {
                capabilities,
                effective_protocol,
                ..
            }
            | Self::StreamingHeadless {
                capabilities,
                effective_protocol,
                ..
            } => ServerMessage::SessionControlResult {
                capabilities: Some(capabilities.clone()),
                effective_protocol: *effective_protocol,
                response,
            },
            Self::Attached { request_id, .. } => ServerMessage::AttachedControlResult {
                request_id: *request_id,
                response,
            },
        }
    }

    /// Which of the client's held answers this is: an attached request's id, or 0 for a headless
    /// connection, which holds one answer at most.
    pub(super) fn hold_id(&self) -> u64 {
        match self {
            Self::Headless { .. } | Self::StreamingHeadless { .. } => 0,
            Self::Attached { request_id, .. } => *request_id,
        }
    }

    /// What the request this answers needed. An answer held across a role change is authorized
    /// again against it before it goes; see [`SessionServer::answer_held`].
    pub(super) fn permission(&self) -> crate::session::protocol::Permission {
        match self {
            Self::Headless { permission, .. }
            | Self::StreamingHeadless { permission, .. }
            | Self::Attached { permission, .. } => *permission,
        }
    }

    /// Whether answering ends the connection.
    pub(super) fn closes(&self) -> bool {
        matches!(self, Self::Headless { .. })
    }
}

/// Why a session server cannot accept a request carrying extension provenance.
///
/// The generation is a fencing token a *client* mints on each config reload and injects into the
/// extension's environment, so a retired runtime definition's leftover processes stop being obeyed
/// (see [`crate::config::provenance_is_active`], which the UI endpoint checks first thing). A
/// session server never sees that token: it is minted per client process, and the server's own
/// config load would produce a different one.
///
/// So the choice is between honouring a token nobody checked and refusing. Accepting would quietly
/// turn `--session` into the way around a fence the UI endpoint enforces - a disabled extension's
/// `send-text` would keep landing in panes. Refusing costs an extension the headless path until
/// there is a real way to validate it, and says so rather than failing obscurely.
fn unverifiable_extension_provenance(provenance: &crate::control::ExtensionProvenance) -> String {
    format!(
        "a session server cannot check whether extension `{}` is still active, and will not act on its behalf; reach a running rozi instead, or clear ROZI_EXTENSION when the caller is not the extension",
        provenance.id
    )
}

impl SessionServer {
    /// Answer one headless control request.
    ///
    /// Returns the reply plus whatever the command changed for everyone else. A session with no
    /// clients broadcasts into an empty room, which is the ordinary case here; a session someone is
    /// also watching sees a headless spawn or status change exactly as it sees a client's.
    pub(super) fn handle_session_control(
        &mut self,
        client_id: ClientId,
        session: String,
        protocol_version: u32,
        min_protocol_version: u32,
        capabilities: Option<protocol::Capabilities>,
        request: ControlRequest,
    ) -> Vec<(Target, ServerMessage)> {
        let effective = match protocol::negotiate_protocol(
            protocol_version,
            min_protocol_version,
            PROTOCOL_VERSION,
            protocol::MIN_SUPPORTED_PROTOCOL,
        ) {
            Ok(effective) => effective,
            Err(mismatch) => {
                return vec![(
                    Target::Sender,
                    ServerMessage::Error {
                        code: crate::session::protocol::PROTOCOL_MISMATCH_ERROR_CODE.to_string(),
                        message: mismatch.message(),
                        peer: Some(crate::session::protocol::PeerRelease::current()),
                    },
                )];
            }
        };
        let guest_id = self
            .client(client_id)
            .and_then(|client| client.guest.as_ref().map(|g| g.id));
        if let Some(uid) = guest_id
            && self.shares.grant_for(uid).is_none()
        {
            return vec![(
                Target::Sender,
                ServerMessage::Error {
                    code: crate::session::protocol::NOT_SHARED_ERROR_CODE.to_string(),
                    message: "this session is not shared with your account".to_string(),
                    peer: None,
                },
            )];
        }
        let session_matches = if guest_id.is_some() {
            crate::session::naming::SessionAddress::parse(&session)
                .is_some_and(|address| address.name == self.session_name)
        } else {
            session == self.session_name
        };
        if !session_matches {
            return vec![(
                Target::Sender,
                ServerMessage::Error {
                    code: "session-mismatch".to_string(),
                    message: format!(
                        "client requested session {session:?}, but this server owns {:?}",
                        self.session_name
                    ),
                    peer: None,
                },
            )];
        }
        // A request that names the server it comes from must have reached that one. A pane finds
        // its own server by instance and then asks by name, and a name can change hands in between;
        // answering for a different instance would apply the pane's report to a stranger's pane.
        if let Some(source) = &request.source_session
            && source != &self.instance_id
        {
            return vec![(
                Target::Sender,
                ServerMessage::Error {
                    code: "instance-mismatch".to_string(),
                    message: format!(
                        "the request comes from a pane of another server than {:?}",
                        self.session_name
                    ),
                    peer: None,
                },
            )];
        }
        let negotiated = protocol::Capabilities::negotiated(capabilities.as_ref());
        let permission = request.command.required_permission();
        let reply = if matches!(
            request.command,
            ControlCommand::Subscribe { .. } | ControlCommand::Publish { .. }
        ) {
            ReplyTo::StreamingHeadless {
                capabilities: negotiated.clone(),
                effective_protocol: effective,
                permission,
            }
        } else {
            ReplyTo::Headless {
                capabilities: negotiated.clone(),
                effective_protocol: effective,
                permission,
            }
        };
        let required = match request.command {
            ControlCommand::TransferPane { .. } | ControlCommand::AdoptPane { .. } => {
                Some(protocol::Capability::PaneTransfer)
            }
            ControlCommand::ShareGrant { .. }
            | ControlCommand::ShareRevoke { .. }
            | ControlCommand::ShareList => Some(protocol::Capability::SessionSharing),
            ControlCommand::Linked { .. } => Some(protocol::Capability::LinkedWorkspaces),
            _ => None,
        };
        if let Some(cap) = required
            && !negotiated.supports(cap)
        {
            return vec![(
                Target::Sender,
                reply.message(ControlResponse::error_with(
                    ControlErrorCode::Unsupported,
                    format!("this client did not negotiate {cap}"),
                )),
            )];
        }
        self.serve_control(client_id, &reply, request)
    }

    /// Answer one control request an attached client sent to its session server.
    ///
    /// The same commands the headless path serves, narrowed to [`attached_control_refusal`]'s
    /// list, and answered on the open connection by `request_id` instead of closing it.
    pub(super) fn handle_attached_control(
        &mut self,
        client_id: ClientId,
        request_id: u64,
        request: ControlRequest,
    ) -> Vec<(Target, ServerMessage)> {
        let reply = ReplyTo::Attached {
            request_id,
            permission: request.command.required_permission(),
        };
        let read_only = self.client_read_only(client_id);
        if let Some((code, reason)) = attached_control_refusal(&request.command, read_only) {
            return vec![(
                Target::Sender,
                reply.message(ControlResponse::error_with(code, reason)),
            )];
        }
        self.serve_control(client_id, &reply, request)
    }

    fn caller_context_refusal(&self, request: &ControlRequest) -> Option<ControlResponse> {
        let caller = request.caller_context.as_ref()?;
        let valid = caller.session_instance == self.instance_id
            && self
                .panes
                .get(&caller.pane_id)
                .is_some_and(|pane| pane.generation == caller.generation && pane.exited.is_none());
        (!valid).then(|| {
            ControlResponse::error_with(
                ControlErrorCode::StaleReference,
                "the verified caller pane was replaced, removed, or belongs to another session",
            )
        })
    }

    fn client_access_for_control(&self, client_id: ClientId) -> protocol::ClientAccess {
        let Some(client) = self.client(client_id) else {
            // Direct unit-test calls to `handle_session_control` without a registered `ClientConn`
            // act as the session owner.
            return protocol::ClientAccess::OWNER;
        };
        if let Some(guest) = &client.guest {
            if client.attached {
                client.access
            } else if let Some(grant) = self.shares.grant_for(guest.id) {
                protocol::ClientAccess::guest(grant.role, false)
            } else {
                protocol::ClientAccess::guest(protocol::SessionRole::Viewer, true)
            }
        } else {
            client.access
        }
    }

    /// Serve one control request whose answer goes to `reply`.
    ///
    /// Returns the answer plus whatever the command changed for everyone else. A command that
    /// holds its answer - a wait, a recording's stop - returns no answer here and sends it to
    /// `reply` later.
    fn serve_control(
        &mut self,
        client_id: ClientId,
        reply: &ReplyTo,
        mut request: ControlRequest,
    ) -> Vec<(Target, ServerMessage)> {
        if !matches!(request.command, ControlCommand::Unknown) {
            let access = self.client_access_for_control(client_id);
            if !access.allows(request.command.required_permission()) {
                return vec![(
                    Target::Sender,
                    reply.message(ControlResponse::error_with(
                        ControlErrorCode::NotPermitted,
                        format!(
                            "permission denied: {} role cannot run this command",
                            access.role
                        ),
                    )),
                )];
            }
        }
        if let Err(response) = self.authorize_session_worker(client_id, &mut request) {
            return vec![(Target::Sender, reply.message(response))];
        }
        let held = if let Some(provenance) = &request.extension {
            Some(Some(ControlResponse::error(
                unverifiable_extension_provenance(provenance),
            )))
        } else if let Some(response) = self.caller_context_refusal(&request) {
            Some(Some(response))
        } else {
            match &request.command {
                command @ (ControlCommand::Invoke { .. }
                | ControlCommand::InvocationList
                | ControlCommand::InvocationCancel { .. }) => Some(self.submit_invocation(
                    client_id,
                    reply.clone(),
                    command.clone(),
                    request.credential.clone(),
                )),
                ControlCommand::AgentWait {
                    target,
                    until,
                    timeout_ms,
                } => Some(self.register_agent_wait(
                    client_id,
                    target.clone(),
                    *until,
                    *timeout_ms,
                    reply.clone(),
                )),
                ControlCommand::AgentPrompt {
                    result,
                    target,
                    prompt,
                    wait,
                    timeout_ms,
                    allow_working,
                    capture,
                } => Some(self.register_agent_prompt(
                    client_id,
                    SessionAgentPrompt {
                        result: *result,
                        target: target.clone(),
                        prompt,
                        wait: *wait,
                        timeout_ms: *timeout_ms,
                        allow_working: *allow_working,
                        capture: *capture,
                    },
                    reply.clone(),
                )),
                ControlCommand::AgentAnswer {
                    target,
                    question,
                    option,
                } => Some(self.answer_agent_question(
                    client_id,
                    target.clone(),
                    question,
                    *option,
                    reply.clone(),
                )),
                ControlCommand::AgentAwait { id, timeout_ms } => Some(self.register_request_await(
                    client_id,
                    self.caller_agent(request.source_session.as_ref(), request.source_pane),
                    id,
                    *timeout_ms,
                    reply.clone(),
                )),
                ControlCommand::AgentAttach {
                    transfer,
                    name,
                    size,
                    offset,
                    data,
                    last,
                } => Some(self.agent_attachment_chunk(
                    client_id,
                    reply.clone(),
                    super::attachments::AgentAttachmentChunk {
                        transfer: *transfer,
                        name,
                        size: *size,
                        offset: *offset,
                        data,
                        last: *last,
                    },
                )),
                ControlCommand::RecordStart { .. }
                | ControlCommand::RecordStop { .. }
                | ControlCommand::RecordList
                | ControlCommand::RecordMark { .. } => Some(self.handle_record_command(
                    client_id,
                    request.command.clone(),
                    reply.clone(),
                )),
                command @ (ControlCommand::ExtensionsDeploy { .. }
                | ControlCommand::ExtensionsUndeploy { .. }
                | ControlCommand::ExtensionsStatus) => {
                    Some(self.submit_deployment(client_id, reply.clone(), command.clone()))
                }
                ControlCommand::AgentsAvailable => {
                    Some(self.submit_agents_available(client_id, reply.clone()))
                }
                ControlCommand::Publish { .. } => Some(Some(
                    self.open_session_publisher(client_id, &request, reply),
                )),
                ControlCommand::Subscribe {
                    events,
                    snapshot,
                    after,
                } => Some(self.handle_subscribe_command(
                    client_id,
                    subscriptions::SubscribeOptions {
                        events: events.clone(),
                        snapshot: *snapshot,
                        after: after.clone(),
                    },
                    reply,
                )),
                _ if request.command.pane_wait().is_some() => {
                    Some(self.register_capture_wait(client_id, request.clone(), reply.clone()))
                }
                _ => None,
            }
        };
        if let Some(response) = held {
            return response.map_or_else(Vec::new, |response| {
                vec![(Target::Sender, reply.message(response))]
            });
        }
        if let Some(messages) = self.relay_to_controller(client_id, reply, &request) {
            return messages;
        }
        let mut broadcasts = Vec::new();
        let response = self.run_session_control(client_id, request, &mut broadcasts);
        let mut messages = vec![(Target::Sender, reply.message(response))];
        messages.extend(broadcasts);
        messages
    }

    /// Send `response` to a reply held since its request, closing a headless connection behind it.
    ///
    /// The client's access is checked again first: a guest whose role shrank while the answer was
    /// held gets a refusal instead of what its old role could read.
    pub(super) fn answer_held(
        &mut self,
        client_id: ClientId,
        reply: &ReplyTo,
        mut response: ControlResponse,
    ) {
        if !self
            .client_access_for_control(client_id)
            .allows(reply.permission())
        {
            response = ControlResponse::error_with(
                ControlErrorCode::NotPermitted,
                "permission denied: this client's role changed while the request was waiting",
            );
        }
        self.enqueue(client_id, Target::Sender, reply.message(response));
        if reply.closes() {
            self.set_close_after_flush(client_id);
        }
    }

    fn run_session_control(
        &mut self,
        client_id: ClientId,
        request: ControlRequest,
        broadcasts: &mut Vec<(Target, ServerMessage)>,
    ) -> ControlResponse {
        if let Some(provenance) = &request.extension {
            return ControlResponse::error(unverifiable_extension_provenance(provenance));
        }
        if let Some(reason) = session_control_unsupported(&request.command) {
            return ControlResponse::error_with(ControlErrorCode::Unsupported, reason);
        }
        // `source_pane` is deliberately not read here, and the CLI does not send it to a session
        // endpoint either.
        //
        // It carries a bare pane id taken from the caller's `ROZI_PANE`, with nothing saying which
        // session that id belongs to. `--session` changes the namespace, so a script run inside
        // pane 3 of `work` that says `--session dev` would arrive claiming pane 3 - and `dev`'s
        // pane 3 is a different pane, in a session the caller never looked at. Worse, an inherited
        // id looks exactly like an explicit `--target`, so the ambiguity check below never runs and
        // a five-pane session gets typed into silently instead of refusing.
        //
        // A name would not do as that identity: a session can be renamed (`ClientMessage::Rename`)
        // long after a pane's environment was fixed, and a stale name could later match a
        // *different* session. Panes do carry `ROZI_SESSION_INSTANCE`, which a UI uses to route
        // recording requests, but the CLI drops it for a session endpoint along with `source_pane`,
        // so a pane naming a pane in its own session says so with `--target "$ROZI_PANE"`.
        let include_sent = || {
            self.client(client_id).is_some_and(|client| {
                client.attached
                    && client
                        .capabilities
                        .supports(protocol::Capability::AgentSent)
            })
        };
        match request.command {
            ControlCommand::ActionsList => ControlResponse::ok(self.action_infos()),
            ControlCommand::Context => {
                self.caller_context(request.source_session.as_ref(), request.source_pane)
            }
            ControlCommand::ListPanes => {
                ControlResponse::ok(PaneListPayload(self.session_pane_report()))
            }
            ControlCommand::LayoutGet { workspace } => self.session_layout_report(workspace),
            ControlCommand::LayoutSet {
                workspace,
                layout,
                master_ratio,
                tidy,
                if_revision,
            } => match crate::control::LayoutEdit::validate(layout, master_ratio, tidy) {
                Ok(edit) => self.session_layout_set(workspace, edit, if_revision, broadcasts),
                Err(response) => response,
            },
            ControlCommand::PaneSet {
                target,
                floating,
                fullscreen,
                minimized,
                rect,
                rect_fraction,
                split_ratio,
                width_ratio,
                place,
                if_revision,
            } => {
                match crate::control::PaneEdit::validate(
                    floating,
                    fullscreen,
                    minimized,
                    rect,
                    rect_fraction,
                    split_ratio,
                    width_ratio,
                    place,
                ) {
                    Ok(edit) => self.session_pane_set(target, edit, if_revision, broadcasts),
                    Err(response) => response,
                }
            }
            ControlCommand::TransferPane {
                target,
                session,
                workspace,
                reference,
            } => self
                .transfer_pane(
                    client_id, target, reference, &session, workspace, broadcasts,
                )
                .unwrap_or_else(|refused| refused),
            ControlCommand::AdoptPane { ticket, workspace } => self
                .adopt_pane(&ticket, workspace, broadcasts)
                .unwrap_or_else(|refused| refused),
            ControlCommand::PaneMove {
                target,
                workspace,
                if_revision,
            } => self.session_pane_move(target, workspace, if_revision, broadcasts),
            ControlCommand::PaneSwap {
                target,
                with,
                if_revision,
            } => self.session_pane_swap(target, with, if_revision, broadcasts),
            ControlCommand::PaneClose {
                target,
                if_revision,
            } => self.session_pane_close(target, if_revision, broadcasts),
            ControlCommand::AgentsList => ControlResponse::ok(AgentListPayload(
                self.session_agent_report(AgentListing::Conversations),
            )),
            ControlCommand::AgentGet { target } => self.session_agent_get(target),
            ControlCommand::AgentResponse { target } => {
                match self.resolve_agent_wait_target(target) {
                    Ok(reference) => ControlResponse::ok(crate::control::AgentResponseLookup(
                        self.agent_responses
                            .latest(&reference, &self.readable_sessions(&reference))
                            .cloned(),
                    )),
                    Err(response) => response,
                }
            }
            ControlCommand::AgentResponses { target, limit } => {
                match self.resolve_agent_wait_target(target) {
                    Ok(reference) => ControlResponse::ok(crate::control::AgentResponseList {
                        responses: self.agent_responses.recent(
                            &reference,
                            &self.readable_sessions(&reference),
                            limit.unwrap_or(usize::MAX),
                        ),
                    }),
                    Err(response) => response,
                }
            }
            ControlCommand::AgentRead { target, scrollback } => {
                match self.resolve_agent_wait_target(target) {
                    Ok(reference) => match self.validate_agent_input_reference(&reference) {
                        Ok(()) => self.session_capture_pane(
                            Some(reference.pane.pane_id),
                            scrollback,
                            CaptureRender::Text,
                            None,
                            false,
                        ),
                        Err(response) => response,
                    },
                    Err(response) => response,
                }
            }
            // A headless sample is taken now rather than read from a client's cache, so it is
            // never stale; the wrapper keeps the document shape `rozi metrics` already renders.
            ControlCommand::Metrics => ControlResponse::ok(crate::control::SessionMetricsReport {
                sampled_at_unix_ms: crate::runtime_metrics::unix_time_millis(),
                server: crate::runtime_metrics::CachedServerRuntimeMetrics {
                    sample: self.runtime_metrics(),
                    age_ms: 0,
                    stale: false,
                },
            }),
            ControlCommand::CapturePane {
                target,
                scrollback,
                render,
                scale,
                wait: _,
                image_pixels,
            } => self.session_capture_pane(target, scrollback, render, scale, image_pixels),
            ControlCommand::SendText { target, text, .. } => {
                self.session_send_bytes(target, text.into_bytes())
            }
            ControlCommand::SendKeys {
                target,
                keys,
                literal,
                ..
            } => self.session_send_keys(target, &keys, literal),
            ControlCommand::SendMouse { target, action, .. } => {
                self.session_send_mouse(target, &action)
            }
            ControlCommand::NewPane {
                command,
                argv,
                local_cwd,
                cwd,
                title,
                keep_open,
                focus,
                workspace,
                size,
                target,
                split_ratio,
                direction,
            } => match crate::control::SplitPlacement::validate(
                target,
                workspace,
                split_ratio,
                direction,
            ) {
                Ok(placement) => self.session_new_pane(
                    SessionSpawn {
                        caller_env: self.caller_ssh_environment(request.caller_context.as_deref()),
                        command,
                        argv,
                        cwd: local_cwd.or(cwd),
                        title,
                        keep_open,
                        focus,
                        workspace,
                        size,
                        placement,
                    },
                    broadcasts,
                ),
                Err(response) => response,
            },
            ControlCommand::SetStatus {
                target,
                status,
                reason,
            } => self.session_set_status(target, status, reason, broadcasts),
            ControlCommand::PaneLogging { target, enabled } => {
                self.session_pane_logging(target, enabled, broadcasts)
            }
            ControlCommand::AgentAsk {
                target,
                prompt,
                parent,
                follows,
                asker_label,
                asker_address,
                attachments,
                now,
                no_reply,
            } => match self.attached_prompt(prompt, &attachments) {
                Err(refusal) => refusal,
                Ok(prompt) => {
                    let response = self.ask_agent(
                        self.caller_agent(request.source_session.as_ref(), request.source_pane),
                        target,
                        prompt,
                        super::agent_requests::AskOptions {
                            parent: parent.as_deref(),
                            follows: follows.as_deref(),
                            asker_label,
                            asker_address: asker_address.map(|address| *address),
                            now,
                            no_reply,
                        },
                    );
                    // Only a request that exists keeps its files; a refused ask leaves them
                    // for the asker to cancel or for expiry.
                    if response.ok {
                        self.claim_attachments(&attachments);
                    }
                    response
                }
            },
            ControlCommand::AgentAttachCancel { transfers } => {
                self.cancel_agent_attachments(&transfers)
            }
            ControlCommand::AgentReply { id, text } => self.reply_to_request(
                self.caller_agent(request.source_session.as_ref(), request.source_pane),
                &id,
                text,
            ),
            ControlCommand::AgentReplyLater { id } => self.reply_later(
                self.caller_agent(request.source_session.as_ref(), request.source_pane),
                &id,
            ),
            ControlCommand::AgentSent {
                session,
                host,
                sender,
                request: info,
            } => self.record_sent(
                self.caller_agent(request.source_session.as_ref(), request.source_pane),
                sender.map(|sender| *sender),
                session,
                host,
                *info,
            ),
            ControlCommand::AgentRequest { id } if include_sent() => self.conversation_request(&id),
            ControlCommand::AgentRequest { id } => self.agent_request(&id),
            ControlCommand::AgentRequests { direction } => self.agent_request_list(
                self.caller_agent(request.source_session.as_ref(), request.source_pane),
                direction,
                include_sent(),
            ),
            ControlCommand::AgentCancel { id } => self.cancel_request(
                self.caller_agent(request.source_session.as_ref(), request.source_pane),
                &id,
            ),
            ControlCommand::AgentWait { .. } | ControlCommand::AgentAwait { .. } => {
                unreachable!("agent waits are registered above")
            }
            ControlCommand::RecordStart { .. }
            | ControlCommand::RecordStop { .. }
            | ControlCommand::RecordList
            | ControlCommand::RecordMark { .. } => {
                unreachable!("record commands are served above")
            }
            ControlCommand::AgentsAvailable => {
                unreachable!("available agents are looked for above")
            }
            ControlCommand::AgentQuestion { target } => self.agent_question(target),
            ControlCommand::AgentSeen { target, runs } => {
                self.session_agent_seen(target, runs, broadcasts)
            }
            ControlCommand::AgentPrompt { .. } | ControlCommand::AgentAnswer { .. } => {
                unreachable!("agent prompts and answers are submitted above")
            }
            ControlCommand::AgentReport {
                response,
                target,
                agent,
                integration,
                state,
                reason,
                native_session,
                unless_quiet,
                ended,
                seq,
            } => self.session_agent_report_update(
                target,
                runtime::AgentIntegrationUpdate {
                    response,
                    agent: Some(agent),
                    integration,
                    state: Some(state),
                    reason,
                    native_session,
                    unless_quiet,
                    ended,
                    seq,
                },
                broadcasts,
            ),
            ControlCommand::AgentSession {
                target,
                agent,
                native_session,
                from_hook,
                response,
            } => self.session_agent_session(
                client_id,
                target,
                &agent,
                native_session,
                from_hook,
                response,
            ),
            ControlCommand::AgentRelease {
                target,
                integration,
                seq,
            } => self.session_agent_report_update(
                target,
                runtime::AgentIntegrationUpdate {
                    response: None,
                    agent: None,
                    integration,
                    state: None,
                    reason: None,
                    native_session: None,
                    unless_quiet: None,
                    ended: false,
                    seq,
                },
                broadcasts,
            ),
            ControlCommand::Notify {
                message,
                title,
                level,
            } => self.session_notify(message, title, level),
            ControlCommand::ShareGrant { user, role } => self.share_grant(&user, role, broadcasts),
            ControlCommand::ShareRevoke { user } => self.share_revoke(user.as_deref(), broadcasts),
            ControlCommand::Linked { operation } => self.linked_workspace(operation),
            ControlCommand::ShareList => self.share_list(),
            // Every remaining variant was refused above by `session_control_unsupported`, or is
            // held for its answer by `serve_control`, as deployments are.
            other => ControlResponse::error(
                session_control_unsupported(&other).unwrap_or("unsupported control command"),
            ),
        }
    }

    fn linked_workspace(&mut self, operation: LinkedAction) -> ControlResponse {
        let invalid =
            |message| ControlResponse::error_with(ControlErrorCode::InvalidArgument, message);
        let mut report = control::LinkedReport {
            links: Vec::new(),
            visible: None,
            names: None,
        };
        match &operation {
            LinkedAction::Save { name, .. }
            | LinkedAction::Delete { name }
            | LinkedAction::Load { name }
                if name.is_empty()
                    || name.len() > 64
                    || !name
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')) =>
            {
                return invalid(
                    "use 1 to 64 letters, digits, underscores or hyphens for the workspace name",
                );
            }
            _ => {}
        }
        let missing = || {
            ControlResponse::error_with(
                ControlErrorCode::Unavailable,
                "this session has no linked workspace by that name",
            )
        };
        let sets = &mut self.linked_workspaces;
        match operation {
            LinkedAction::Save {
                name,
                links: Some(links),
            } => {
                if links.is_empty() {
                    return invalid("choose at least one pane to save");
                }
                if let Err(message) = control::validate_links(&links) {
                    return invalid(message);
                }
                if sets.len() >= 64 && !sets.contains_key(&name) {
                    return invalid("a session holds up to 64 linked workspaces");
                }
                sets.insert(name, links.clone());
                report.links = links;
            }
            LinkedAction::Load { name } => {
                let Some(links) = sets.get(&name) else {
                    return missing();
                };
                report.links = links.clone();
            }
            LinkedAction::Delete { .. } | LinkedAction::Saved => {
                if let LinkedAction::Delete { name } = operation
                    && sets.remove(&name).is_none()
                {
                    return missing();
                }
                report.names = Some(sets.keys().cloned().collect());
            }
            _ => return invalid("editing or displaying a linked workspace needs a UI"),
        }
        ControlResponse::ok(report)
    }

    /// `layout get` from the shared layout document alone.
    ///
    /// The document is exactly what every client reconciles to, so this is the whole shared answer
    /// with nothing attached. What it cannot say - focus, the active workspace, where a client
    /// draws a pane - is client-local and left out rather than guessed.
    pub(super) fn session_layout_report(&self, workspace: Option<usize>) -> ControlResponse {
        self.layout_report_for(workspace, None)
    }

    pub(super) fn layout_report_for(
        &self,
        workspace: Option<usize>,
        subscriber: Option<&Capabilities>,
    ) -> ControlResponse {
        if let Err(response) = crate::control::validate_layout_workspace(workspace) {
            return response;
        }
        let placed = self.layout_workspace_index();
        let mut unplaced_panes: Vec<PaneId> = self
            .panes
            .keys()
            .filter(|id| !placed.contains_key(id))
            .copied()
            .collect();
        unplaced_panes.sort_unstable();
        let mut fallback;
        let layout = match (self.layout.as_ref(), subscriber) {
            (Some(layout), Some(caps)) if !caps.supports(protocol::Capability::SpatialLayout) => {
                fallback = layout.clone();
                fallback.strip_unsupported(caps);
                Some(&fallback)
            }
            (layout, _) => layout,
        };
        ControlResponse::ok(LayoutReport {
            session: self.session_name.clone(),
            revision: layout.map(|_| self.layout_rev),
            canvas: layout.map(|layout| CellSize {
                cols: layout.canvas_cols,
                rows: layout.canvas_rows,
            }),
            workspaces: layout.map_or_else(Vec::new, |layout| {
                WorkspaceLayout::from_shared(layout, workspace, Some(&self.instance_id))
            }),
            unplaced_panes,
            client: None,
        })
    }

    /// Commit `layout` as a revision the server authored, and tell every attached client.
    ///
    /// Ordinary headless edits only reach this with a free lease. A live transfer
    /// also runs with an owner controller. It changes the pane set, so stale
    /// proposals cannot replace its layout.
    fn commit_server_layout(
        &mut self,
        layout: SharedLayout,
        broadcasts: &mut Vec<(Target, ServerMessage)>,
    ) {
        broadcasts.extend(self.publish_shared_layout(layout, SERVER_LAYOUT_AUTHOR, false));
    }

    /// The document a headless layout write starts from, once the write is allowed at all.
    ///
    /// A client holding the lease is arranging this session right now, and a revision from here
    /// would reflow its screen and race its next commit - the rule `split` follows, and what keeps
    /// "no new authority" true. A session with panes but no document has panes this server cannot
    /// place, so there is nothing sound to edit. An empty session starts from the same empty
    /// document a headless `split` would.
    fn layout_for_headless_write(
        &self,
        if_revision: Option<u64>,
    ) -> std::result::Result<SharedLayout, ControlResponse> {
        if let Some(controller) = self.controller {
            return Err(ControlResponse::error_with(
                ControlErrorCode::NotController,
                format!(
                    "client {controller} holds layout control of session `{}`; change the layout there, or detach it first",
                    self.session_name
                ),
            ));
        }
        if self
            .layout
            .as_ref()
            .is_some_and(crate::layout::shared::has_window_workspaces)
        {
            return Err(ControlResponse::error_with(
                ControlErrorCode::NotController,
                format!(
                    "a desktop window arranges part of session `{}`; change the layout there, or close the window first",
                    self.session_name
                ),
            ));
        }
        let revision = self.layout.as_ref().map(|_| self.layout_rev);
        crate::control::check_if_revision(if_revision, revision)?;
        match &self.layout {
            Some(layout) => Ok(layout.clone()),
            None if self.panes.is_empty() => Ok(SharedLayout {
                version: SHARED_LAYOUT_VERSION,
                pane_geometry: Default::default(),
                canvas_cols: HEADLESS_SPAWN_COLS,
                canvas_rows: HEADLESS_SPAWN_ROWS,
                workspaces: Vec::new(),
            }),
            None => Err(ControlResponse::error_with(
                ControlErrorCode::Unavailable,
                format!(
                    "session `{}` has panes but no shared layout; restore a valid session snapshot or recreate the invalid session",
                    self.session_name
                ),
            )),
        }
    }

    /// Answer a layout write: commit when it changed something, and describe the workspace.
    fn headless_layout_change(
        &mut self,
        layout: SharedLayout,
        changed: bool,
        workspace: usize,
        broadcasts: &mut Vec<(Target, ServerMessage)>,
    ) -> ControlResponse {
        if changed {
            if let Err(error) = layout.validate() {
                return ControlResponse::error_with(
                    ControlErrorCode::InvalidArgument,
                    error.to_string(),
                );
            }
            if let Err(response) = self.apply_spatial_sizes(&layout, broadcasts) {
                return response;
            }
            self.commit_server_layout(layout.clone(), broadcasts);
        }
        let revision = self.layout.as_ref().map(|_| self.layout_rev);
        let Some(workspace) =
            WorkspaceLayout::from_shared(&layout, Some(workspace + 1), Some(&self.instance_id))
                .pop()
        else {
            return ControlResponse::error(format!("workspace {} is missing", workspace + 1));
        };
        ControlResponse::ok(crate::control::LayoutChange {
            changed,
            revision,
            committed: true,
            workspace,
        })
    }

    /// Nobody is attached to report widget dimensions. A changed place must still resize
    /// its program and server screen together, or a borrower’s return grid during a fit.
    fn apply_spatial_sizes(
        &mut self,
        layout: &SharedLayout,
        broadcasts: &mut Vec<(Target, ServerMessage)>,
    ) -> std::result::Result<(), ControlResponse> {
        use super::connection::PaneGrid;
        let mut changes = Vec::new();
        for pane in layout
            .workspaces
            .iter()
            .filter(|w| w.spatial)
            .flat_map(|w| &w.panes)
        {
            if pane.floating || pane.fullscreen {
                continue;
            }
            let Some(place) = pane.place else {
                continue;
            };
            let Some(server) = self
                .panes
                .get(&pane.pane_id)
                .filter(|p| p.generation == pane.generation && p.exited.is_none())
            else {
                continue;
            };
            let (cols, rows) = layout.pane_geometry.spatial_grid(place);
            let base = server.base_grid();
            if (cols, rows) == (base.cols, base.rows) {
                continue;
            }
            if self.agent_history.contains_key(&pane.pane_id) {
                return Err(ControlResponse::error_with(
                    ControlErrorCode::Conflict,
                    "cannot resize a pane while reading its history",
                ));
            }
            changes.push((
                pane.pane_id,
                pane.generation,
                PaneGrid {
                    cols,
                    rows,
                    cell: None,
                },
            ));
        }
        for (id, generation, grid) in changes {
            if !self.note_base_grid(id, generation, grid) {
                broadcasts.extend(self.apply_pane_grid(None, id, generation, grid, |pane| {
                    pane.pty.as_ref().map_or(Ok(()), |pty| {
                        pty.resize_with_cell_size(pane.cols, pane.rows, pane.cell)
                    })
                }));
            }
        }
        Ok(())
    }

    fn session_layout_set(
        &mut self,
        workspace: usize,
        edit: crate::control::LayoutEdit,
        if_revision: Option<u64>,
        broadcasts: &mut Vec<(Target, ServerMessage)>,
    ) -> ControlResponse {
        if let Err(response) = crate::control::validate_layout_workspace(Some(workspace)) {
            return response;
        }
        let mut layout = match self.layout_for_headless_write(if_revision) {
            Ok(layout) => layout,
            Err(response) => return response,
        };
        let index = workspace - 1;
        if let Err(response) = edit.check(layout.layout_kind_of(index)) {
            return response;
        }
        let mut changed = edit.kind.is_some_and(|kind| {
            layout.set_layout_with_grids(index, kind, |id| {
                let grid = self.panes.get(&id)?.base_grid();
                Some((grid.cols, grid.rows))
            })
        });
        if edit.tidy {
            changed |= layout.tidy(index);
        }
        if let Some(ratio) = edit.master_ratio {
            changed |= layout.set_master_ratio(index, ratio);
        }
        self.headless_layout_change(layout, changed, index, broadcasts)
    }

    fn session_pane_set(
        &mut self,
        target: PaneId,
        edit: crate::control::PaneEdit,
        if_revision: Option<u64>,
        broadcasts: &mut Vec<(Target, ServerMessage)>,
    ) -> ControlResponse {
        let mut layout = match self.layout_for_headless_write(if_revision) {
            Ok(layout) => layout,
            Err(response) => return response,
        };
        let Some(position) = layout.workspace_position_of(target) else {
            return ControlResponse::error_with(
                ControlErrorCode::PaneNotFound,
                if self.panes.contains_key(&target) {
                    format!("pane {target} is not placed in the session's layout")
                } else {
                    format!("pane {target} not found in session `{}`", self.session_name)
                },
            );
        };
        let floating_now = layout.workspaces[position]
            .panes
            .iter()
            .any(|pane| pane.pane_id == target && pane.floating);
        if let Err(response) = edit.check_rect_target(floating_now).and_then(|()| {
            edit.check_sizes(
                floating_now,
                layout.workspaces[position].layout_kind(),
                layout.pane_in_split(target),
            )
        }) {
            return response;
        }
        let index = layout.workspaces[position].index;
        match layout.edit_pane(target, edit) {
            Ok(changed) => self.headless_layout_change(layout, changed, index, broadcasts),
            Err(error) => ControlResponse::error_with(
                ControlErrorCode::InvalidArgument,
                format!("the edited layout would not be valid: {error}"),
            ),
        }
    }

    /// The refusal for an edit that named a pane the document cannot act on.
    fn shared_edit_refusal(
        &self,
        error: crate::layout::shared::SharedEditError,
    ) -> ControlResponse {
        use crate::layout::shared::SharedEditError;
        match error {
            SharedEditError::PaneNotPlaced(id) => ControlResponse::error_with(
                ControlErrorCode::PaneNotFound,
                if self.panes.contains_key(&id) {
                    format!("pane {id} is not placed in the session's layout")
                } else {
                    format!("pane {id} not found in session `{}`", self.session_name)
                },
            ),
            SharedEditError::NotSwappable(..) => {
                ControlResponse::error_with(ControlErrorCode::InvalidArgument, error.to_string())
            }
            SharedEditError::InvalidDocument(_) => ControlResponse::error_with(
                ControlErrorCode::InvalidArgument,
                format!("the edited layout would not be valid: {error}"),
            ),
        }
    }

    fn session_pane_move(
        &mut self,
        target: PaneId,
        workspace: usize,
        if_revision: Option<u64>,
        broadcasts: &mut Vec<(Target, ServerMessage)>,
    ) -> ControlResponse {
        if let Err(response) = crate::control::validate_layout_workspace(Some(workspace)) {
            return response;
        }
        let mut layout = match self.layout_for_headless_write(if_revision) {
            Ok(layout) => layout,
            Err(response) => return response,
        };
        match layout.move_pane(target, workspace - 1) {
            Ok(changed) => self.headless_layout_change(layout, changed, workspace - 1, broadcasts),
            Err(error) => self.shared_edit_refusal(error),
        }
    }

    fn session_pane_swap(
        &mut self,
        target: PaneId,
        with: PaneId,
        if_revision: Option<u64>,
        broadcasts: &mut Vec<(Target, ServerMessage)>,
    ) -> ControlResponse {
        let mut layout = match self.layout_for_headless_write(if_revision) {
            Ok(layout) => layout,
            Err(response) => return response,
        };
        let index = layout
            .workspace_position_of(target)
            .map(|position| layout.workspaces[position].index);
        match (index, layout.swap_panes(target, with)) {
            (Some(index), Ok(changed)) => {
                self.headless_layout_change(layout, changed, index, broadcasts)
            }
            (_, Err(error)) => self.shared_edit_refusal(error),
            (None, Ok(_)) => unreachable!("a swap succeeds only for a placed pane"),
        }
    }

    /// `pane close` with nobody attached: take the pane out of the layout, end its process, and
    /// commit the layout without it.
    ///
    /// Ordered so nothing is killed on a request that then fails: the document without the pane is
    /// built and validated first, the process is ended only once that succeeded, and the revision
    /// is committed last. A pane no document places - one this server runs but nothing has laid
    /// out - can still be closed; there is simply no revision to write for it.
    fn session_pane_close(
        &mut self,
        target: PaneId,
        if_revision: Option<u64>,
        broadcasts: &mut Vec<(Target, ServerMessage)>,
    ) -> ControlResponse {
        if let Some(controller) = self.controller {
            return ControlResponse::error_with(
                ControlErrorCode::NotController,
                format!(
                    "client {controller} holds layout control of session `{}`; close the pane there, or detach it first",
                    self.session_name
                ),
            );
        }
        let revision = self.layout.as_ref().map(|_| self.layout_rev);
        if let Err(response) = crate::control::check_if_revision(if_revision, revision) {
            return response;
        }
        if !self.panes.contains_key(&target) {
            return ControlResponse::error_with(
                ControlErrorCode::PaneNotFound,
                format!("pane {target} not found in session `{}`", self.session_name),
            );
        }
        let mut layout = self.layout.clone();
        let left = layout
            .as_mut()
            .and_then(|layout| layout.remove_pane(target));
        if let Some(layout) = layout.as_ref().filter(|_| left.is_some())
            && let Err(error) = layout.validate()
        {
            return ControlResponse::error_with(
                ControlErrorCode::InvalidArgument,
                format!("the layout without pane {target} would not be valid: {error}"),
            );
        }

        if let Some(pane) = self.panes.remove(&target)
            && let Some(pty) = &pane.pty
        {
            let _ = pty.kill();
        }
        self.retire_session_publishers(target);
        self.mark_dirty();
        self.resolve_agent_waits();

        let workspace = match (layout, left) {
            (Some(layout), Some(index)) => {
                self.commit_server_layout(layout.clone(), broadcasts);
                WorkspaceLayout::from_shared(&layout, Some(index + 1), Some(&self.instance_id))
                    .pop()
            }
            _ => None,
        };
        ControlResponse::ok(crate::control::PaneClosed {
            id: target,
            revision: self.layout.as_ref().map(|_| self.layout_rev),
            committed: true,
            workspace,
        })
    }

    fn caller_context(
        &self,
        source: Option<&protocol::SessionInstanceId>,
        id: Option<PaneId>,
    ) -> ControlResponse {
        use crate::control::{CallerContext, CallerSession, CallerUi};
        let pane = self.source_pane(source, id);
        let reference = pane.map(|(id, pane)| protocol::PaneRef {
            session_instance: self.instance_id.clone(),
            pane_id: id,
            generation: pane.generation,
        });
        let agent = pane.and_then(|(id, pane)| self.pane_named_agent(id, pane));
        ControlResponse::ok(CallerContext {
            inside_rozi: reference.is_some(),
            status: if reference.is_some() {
                "verified"
            } else if id.is_none() {
                "incomplete"
            } else {
                "stale-pane"
            }
            .into(),
            session: Some(CallerSession {
                name: self.session_name.clone(),
                instance: self.instance_id.clone(),
                terminal_engine: Some(crate::pane::TERMINAL_ENGINE.into()),
            }),
            pane: reference,
            agent,
            ui: CallerUi::default(),
        })
    }

    /// The live pane a request comes from, when it names this server's instance as its own.
    fn source_pane(
        &self,
        source: Option<&protocol::SessionInstanceId>,
        id: Option<PaneId>,
    ) -> Option<(PaneId, &ServerPane)> {
        let id = id.filter(|_| source == Some(&self.instance_id))?;
        self.panes
            .get(&id)
            .filter(|pane| pane.exited.is_none())
            .map(|pane| (id, pane))
    }

    /// The agent a pane id names: its own, or the published row on screen.
    fn pane_named_agent(&self, id: PaneId, pane: &ServerPane) -> Option<protocol::AgentRuntime> {
        match protocol::pane_agent(self.agent_runtimes_for(id, pane), &pane.runtime.rows) {
            protocol::PaneAgent::One(agent) => Some(*agent),
            _ => None,
        }
    }

    /// The agent a request comes from, verified as [`Self::caller_context`] verifies it.
    pub(super) fn caller_agent(
        &self,
        source: Option<&protocol::SessionInstanceId>,
        id: Option<PaneId>,
    ) -> Option<protocol::AgentRef> {
        let (id, pane) = self.source_pane(source, id)?;
        self.pane_named_agent(id, pane).map(|agent| agent.reference)
    }

    pub(super) fn session_pane_report(&self) -> Vec<PaneInfo> {
        let workspaces = self.layout_workspace_index();
        let names = self.layout_pane_names();
        let placed: std::collections::HashMap<PaneId, &crate::layout::shared::SharedPane> = self
            .layout
            .iter()
            .flat_map(|layout| &layout.workspaces)
            .flat_map(|workspace| &workspace.panes)
            .map(|pane| (pane.pane_id, pane))
            .collect();
        let mut panes: Vec<PaneInfo> = self
            .panes
            .iter()
            .map(|(id, pane)| {
                let reference = protocol::PaneRef {
                    session_instance: self.instance_id.clone(),
                    pane_id: *id,
                    generation: pane.generation,
                };
                let records = pane.agent.records(reference.clone());
                // The agent a pane id names: its own, or the published row on screen.
                let runtime = match protocol::pane_agent(
                    protocol::effective_agent_runtimes(&pane.runtime, &records),
                    &pane.runtime.rows,
                ) {
                    protocol::PaneAgent::One(runtime) => Some(*runtime),
                    _ => None,
                };
                PaneInfo {
                    session: self.session_name.clone(),
                    id: *id,
                    reference: Some(reference),
                    link: control::LinkedPaneRef::from_launch(
                        &self.instance_id,
                        *id,
                        pane.generation,
                        pane.runtime.link_launch,
                    ),
                    agent_ref: runtime.as_ref().map(|runtime| runtime.reference.clone()),
                    // The user's name for the pane wins, as on a UI endpoint. The layout carries a
                    // rename or a cleared name; the pane only the name it was started with, which
                    // counts only for a pane no layout places yet.
                    title: names
                        .get(id)
                        .cloned()
                        .unwrap_or_else(|| pane.title.clone())
                        .or_else(|| pane.program_title())
                        .unwrap_or_else(|| format!("pane {id}")),
                    program_title: pane.program_title(),
                    workspace: workspaces.get(id).copied().unwrap_or(0),
                    command: pane
                        .launch
                        .as_ref()
                        .and_then(crate::pane::launch::PaneLaunch::shell_command)
                        .map(str::to_string),
                    argv: pane
                        .launch
                        .as_ref()
                        .and_then(crate::pane::launch::PaneLaunch::argv)
                        .map(<[String]>::to_vec),
                    on_screen: true,
                    foreground_program: pane.runtime.foreground_program.clone(),
                    foreground_programs: pane.runtime.foreground_programs.to_vec(),
                    foreground_arguments: pane.runtime.foreground_arguments.clone(),
                    foreground_pid: pane.runtime.foreground_pid,
                    cwd: pane.runtime.cwd.clone().or_else(|| pane.cwd.clone()),
                    status: match pane.exited {
                        None => "ready".to_string(),
                        Some(code) => format!("exited ({code})"),
                    },
                    reported_status: pane
                        .runtime
                        .status
                        .as_ref()
                        .map(|status| status.value.clone()),
                    status_reason: pane
                        .runtime
                        .status
                        .as_ref()
                        .and_then(|status| status.reason.clone()),
                    agent: runtime.as_ref().map(|runtime| runtime.identity.id.clone()),
                    agent_state: runtime
                        .as_ref()
                        .map(|runtime| runtime.state.as_str().to_string()),
                    agent_session: pane
                        .runtime
                        .integration
                        .as_ref()
                        .and_then(|report| report.native_session.clone()),
                    recording: pane.runtime.recording,
                    floating: placed.get(id).is_some_and(|placed| placed.floating),
                    pinned: placed.get(id).is_some_and(|placed| placed.pinned),
                    minimized: placed.get(id).is_some_and(|placed| placed.minimized),
                }
            })
            .collect();
        // A HashMap iteration order would reshuffle the table between two identical calls.
        panes.sort_by_key(|pane| pane.id);
        panes
    }

    fn session_agent_report(&self, listing: AgentListing) -> Vec<AgentInfo> {
        let workspaces = self.layout_workspace_index();
        let mut agents = Vec::new();
        for (&pane_id, pane) in &self.panes {
            if pane.exited.is_some() {
                continue;
            }
            for runtime in
                listing.runtimes(self.agent_runtimes_for(pane_id, pane), &pane.runtime.rows)
            {
                agents.push(AgentInfo {
                    session: self.session_name.clone(),
                    pane: pane_id,
                    workspace: workspaces.get(&pane_id).copied().unwrap_or(0),
                    agent: runtime.identity.id,
                    label: runtime.label,
                    handle: runtime.handle,
                    state: runtime.state,
                    reason: runtime.reason,
                    blocker: runtime.blocker,
                    task: runtime.task,
                    task_updated_at_unix_ms: runtime.task_updated_at_unix_ms,
                    completions: runtime.completions,
                    answered: runtime.answered,
                    seen: runtime.seen,
                    held: runtime.held,
                    awaiting: runtime.awaiting,
                    helper: runtime.helper,
                    follow_ups: runtime.follow_ups,
                    cwd: protocol::occupant_cwd(
                        &pane.runtime.rows,
                        runtime.reference.slot.as_ref(),
                        pane.runtime.cwd.clone(),
                    ),
                    native_session: protocol::occupant_native_session(
                        &pane.runtime.rows,
                        pane.runtime.integration.as_deref(),
                        runtime.reference.slot.as_ref(),
                    ),
                    reference: runtime.reference,
                    source: runtime.source,
                });
            }
        }
        agents.sort_by(|left, right| {
            left.pane
                .cmp(&right.pane)
                .then_with(|| left.reference.slot.cmp(&right.reference.slot))
        });
        agents
    }

    fn session_agent_get(&self, target: AgentTarget) -> ControlResponse {
        let reference = match self.resolve_agent_wait_target(target) {
            Ok(reference) => reference,
            Err(response) => return response,
        };
        self.session_agent_report(AgentListing::AllSlots)
            .into_iter()
            .find(|agent| agent.reference == reference)
            .map(ControlResponse::ok)
            .unwrap_or_else(|| {
                ControlResponse::error_with(
                    ControlErrorCode::AgentGone,
                    "agent is no longer present",
                )
            })
    }

    fn session_agent_seen(
        &mut self,
        target: AgentTarget,
        runs: Option<u64>,
        broadcasts: &mut Vec<(Target, ServerMessage)>,
    ) -> ControlResponse {
        let reference = match self.resolve_agent_wait_target(target) {
            Ok(reference) => reference,
            Err(response) => return response,
        };
        match self.mark_agent_seen(&reference, runs) {
            Some((seen, noticed, message)) => {
                if let Some(message) = message {
                    broadcasts.push((Target::Broadcast, message));
                }
                ControlResponse::ok(crate::control::AgentSeenResult {
                    reference,
                    seen,
                    noticed,
                })
            }
            None => ControlResponse::error_with(
                ControlErrorCode::AgentGone,
                "agent is no longer present",
            ),
        }
    }

    fn prepare_agent_prompt(
        &self,
        client_id: ClientId,
        request: &SessionAgentPrompt<'_>,
        attached: bool,
    ) -> std::result::Result<protocol::AgentRef, ControlResponse> {
        validate_prompt_capture(request.capture, request.wait)?;
        if request.result
            && (request.wait.is_none()
                || request.wait == Some(crate::control::AgentWaitCondition::Gone))
        {
            return Err(ControlResponse::error_with(
                ControlErrorCode::InvalidArgument,
                "agent prompt result requires a wait with an outcome other than gone",
            ));
        }
        if request.prompt.is_empty() {
            return Err(ControlResponse::error_with(
                ControlErrorCode::InvalidArgument,
                "agent prompt cannot be empty",
            ));
        }
        self.validate_prompt_authority(client_id, attached)?;
        let reference = self.resolve_agent_wait_target(request.target.clone())?;
        self.validate_agent_input_reference(&reference)?;
        if self.has_conflicting_prompt(&reference, request.result) {
            return Err(ControlResponse::error_with(
                ControlErrorCode::Conflict,
                "agent already has a pending prompt wait; wait for it before requesting another result",
            ));
        }
        let pane = self.panes.get(&reference.pane.pane_id).ok_or_else(|| {
            ControlResponse::error_with(ControlErrorCode::AgentGone, "agent pane is gone")
        })?;
        let runtime = self
            .agent_runtimes_for(reference.pane.pane_id, pane)
            .into_iter()
            .find(|runtime| runtime.reference == reference)
            .ok_or_else(|| {
                ControlResponse::error_with(
                    ControlErrorCode::AgentReplaced,
                    "agent incarnation was replaced",
                )
            })?;
        // A launching agent's working is its loading, and a prompt is the work it is waiting for.
        let loading = runtime.state == protocol::AgentState::Working
            && reference.slot.is_none()
            && pane.agent.launch.is_some();
        let state = if loading {
            protocol::AgentState::Idle
        } else {
            runtime.state
        };
        validate_agent_result_state(state, request.result)?;
        // A usage-limit notice is not a dialog: what is typed reaches the composer. Only the
        // `blocked` it causes is excused; a working agent still needs `--allow-working`.
        let at_usage_limit =
            state == protocol::AgentState::Blocked && runtime.usage_limit().is_some();
        if !at_usage_limit {
            validate_agent_prompt_state(state, request.allow_working)?;
        }
        Ok(reference)
    }

    /// Read the live screen for blockers that an agent report may miss.
    pub(super) fn refuse_blocked_agent_screen(
        &mut self,
        pane_id: PaneId,
    ) -> std::result::Result<(), ControlResponse> {
        match self.agent_screen_block(pane_id) {
            Some(crate::agent_detection::ScreenBlock::Dialog) => Err(ControlResponse::error_with(
                ControlErrorCode::AgentBlocked,
                "the agent's screen is blocked",
            )),
            Some(crate::agent_detection::ScreenBlock::UsageLimit(_)) | None => Ok(()),
        }
    }

    /// What the live screen of `pane_id`'s agent shows that its report may miss: a dialog, which
    /// typing would answer, or a usage limit that has not reset, which no turn can get past.
    pub(super) fn agent_screen_block(
        &mut self,
        pane_id: PaneId,
    ) -> Option<crate::agent_detection::ScreenBlock> {
        let agents = self.settings.agents.clone();
        let pane = self.panes.get_mut(&pane_id)?;
        let definition = pane
            .agent
            .identity
            .as_deref()
            .and_then(|id| agents.by_id(id))?;
        let title = pane.effective_title().unwrap_or_default();
        let snapshot = pane.screen_without_change().render_snapshot();
        crate::agent_detection::screen_block_snapshot(
            definition,
            &snapshot,
            &title,
            pane.agent.limit_clock(),
        )
    }

    pub(super) fn validate_prompt_authority(
        &self,
        client_id: ClientId,
        attached: bool,
    ) -> std::result::Result<(), ControlResponse> {
        // A forwarded prompt types with its UI's authority. Headless input meets the session's
        // input lock in `session_write_input`, just as an ordinary headless send does.
        if !attached || self.client_may_input(client_id) {
            return Ok(());
        }
        Err(if self.client_read_only(client_id) {
            ControlResponse::error_with(
                ControlErrorCode::ReadOnly,
                "this client is attached read-only and cannot prompt an agent",
            )
        } else {
            ControlResponse::error_with(
                ControlErrorCode::InputLocked,
                format!(
                    "session `{}` has input locked; only its controller may prompt",
                    self.session_name
                ),
            )
        })
    }

    fn arm_prompt_wait(
        &mut self,
        client_id: ClientId,
        reference: &protocol::AgentRef,
        request: &SessionAgentPrompt<'_>,
        reply: ReplyTo,
    ) -> std::result::Result<(), ControlResponse> {
        if let Some(until) = request.wait {
            self.register_post_prompt_wait(
                client_id,
                reference.clone(),
                until,
                request.timeout_ms,
                request.capture,
                request.result,
                reply,
            )?;
        }
        Ok(())
    }

    fn register_agent_prompt(
        &mut self,
        client_id: ClientId,
        request: SessionAgentPrompt<'_>,
        reply: ReplyTo,
    ) -> Option<ControlResponse> {
        let reply_id = reply.hold_id();
        let attached = matches!(reply, ReplyTo::Attached { .. });
        let reference = match self.prepare_agent_prompt(client_id, &request, attached) {
            Ok(reference) => reference,
            Err(response) => return Some(response),
        };
        if let Err(response) = self.refuse_blocked_agent_screen(reference.pane.pane_id) {
            return Some(response);
        }
        let input = match self.session_prompt_input(reference.pane.pane_id, request.prompt) {
            Ok(input) => input,
            Err(response) => return Some(response),
        };
        if let Err(response) = self.arm_prompt_wait(client_id, &reference, &request, reply) {
            return Some(response);
        }

        if let Err(response) = self.write_prompt(reference.pane.pane_id, input, attached) {
            self.agent_waits.remove(&(client_id, reply_id));
            return Some(response);
        }
        if request.wait.is_some() {
            None
        } else {
            Some(ControlResponse::ok(crate::control::AgentPromptAccepted {
                accepted: true,
                reference,
            }))
        }
    }

    pub(super) fn validate_agent_input_reference(
        &self,
        reference: &protocol::AgentRef,
    ) -> std::result::Result<(), ControlResponse> {
        let Some(slot) = reference.slot.as_ref() else {
            return Ok(());
        };
        let rows = self
            .panes
            .get(&reference.pane.pane_id)
            .map_or(&[][..], |pane| &pane.runtime.rows);
        match protocol::slot_input_refusal(rows, slot) {
            None => Ok(()),
            Some(message) => Err(ControlResponse::error_with(
                ControlErrorCode::Conflict,
                message,
            )),
        }
    }

    /// One-based workspace number per pane, read from the shared layout document.
    /// The name the user gives each pane the layout places, `None` for one they left unnamed or
    /// whose name they cleared.
    fn layout_pane_names(&self) -> HashMap<PaneId, Option<String>> {
        self.layout
            .iter()
            .flat_map(|layout| &layout.workspaces)
            .flat_map(|workspace| &workspace.panes)
            .map(|pane| (pane.pane_id, pane.title.clone()))
            .collect()
    }

    fn layout_workspace_index(&self) -> HashMap<PaneId, usize> {
        let mut index = HashMap::new();
        let Some(layout) = &self.layout else {
            return index;
        };
        for workspace in &layout.workspaces {
            for pane in &workspace.panes {
                index.insert(pane.pane_id, workspace.index + 1);
            }
        }
        index
    }

    /// The pane a headless command without an explicit target addresses.
    ///
    /// There is no focused pane to fall back to, so a session with exactly one pane resolves to it
    /// and anything else is an error naming the ids to choose from. Guessing would be worse than
    /// failing: typing into the wrong pane of a detached session is invisible until someone
    /// attaches and finds it.
    pub(super) fn session_target_pane(
        &self,
        target: Option<PaneId>,
    ) -> std::result::Result<PaneId, ControlResponse> {
        if let Some(id) = target {
            return if self.panes.contains_key(&id) {
                Ok(id)
            } else {
                Err(ControlResponse::missing_pane(
                    id,
                    self.recent_pane_exits.code(id, None),
                ))
            };
        }
        let mut ids: Vec<PaneId> = self.panes.keys().copied().collect();
        ids.sort_unstable();
        match ids.as_slice() {
            [only] => Ok(*only),
            [] => Err(ControlResponse::error_with(
                ControlErrorCode::PaneNotFound,
                format!("session `{}` has no panes", self.session_name),
            )),
            many => Err(ControlResponse::error_with(
                ControlErrorCode::TargetRequired,
                format!(
                    "session `{}` has {} panes and no focused pane; pass --target (ids: {})",
                    self.session_name,
                    many.len(),
                    many.iter()
                        .map(PaneId::to_string)
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            )),
        }
    }

    fn session_capture_pane(
        &mut self,
        target: Option<PaneId>,
        scrollback: Option<CaptureScrollback>,
        render: CaptureRender,
        scale: Option<u8>,
        image_pixels: bool,
    ) -> ControlResponse {
        let id = match self.session_target_pane(target) {
            Ok(id) => id,
            Err(response) => return response,
        };
        let Some(pane) = self.panes.get_mut(&id) else {
            return ControlResponse::error_with(
                ControlErrorCode::PaneNotFound,
                format!("pane {id} not found"),
            );
        };
        // Reading a snapshot does not change what a replay would contain, so this must not bump
        // `content_generation` and make every snapshot re-export the pane it just captured.
        let content = match crate::pane::capture_screen(
            pane.screen_without_change(),
            scrollback,
            render,
            scale,
            image_pixels,
        ) {
            Ok(content) => content,
            Err(response) => return response,
        };
        let title = pane.screen().title();
        PaneCapture { id, title, content }.into_response()
    }

    fn session_send_bytes(&mut self, target: Option<PaneId>, bytes: Vec<u8>) -> ControlResponse {
        let id = match self.session_target_pane(target) {
            Ok(id) => id,
            Err(response) => return response,
        };
        match self.session_write_input(id, bytes) {
            Ok(()) => ControlResponse::empty(),
            Err(response) => response,
        }
    }

    /// Write `bytes` to pane `id`'s program, as a headless caller.
    pub(super) fn session_write_input(
        &mut self,
        id: PaneId,
        bytes: Vec<u8>,
    ) -> std::result::Result<(), ControlResponse> {
        self.ensure_headless_input_unlocked()?;
        self.write_running_pane(id, bytes)?;
        self.note_human_pane_input(id);
        self.yield_answer_to_typing(id);
        Ok(())
    }

    pub(super) fn ensure_headless_input_unlocked(
        &self,
    ) -> std::result::Result<(), ControlResponse> {
        // The input lock is the session saying nobody but its controller types right now — a
        // presenter's guard against the audience. A headless caller is not the controller and has
        // no screen to notice it, so it is refused rather than quietly allowed through.
        if self.input_locked {
            return Err(ControlResponse::error_with(
                ControlErrorCode::InputLocked,
                format!(
                    "session `{}` has input locked; unlock it from the attached client",
                    self.session_name
                ),
            ));
        }
        Ok(())
    }

    /// Write `bytes` to pane `id`'s program once the caller's authority to type is settled.
    pub(super) fn write_running_pane(
        &mut self,
        id: PaneId,
        bytes: Vec<u8>,
    ) -> std::result::Result<(), ControlResponse> {
        if self.agent_history.contains_key(&id) {
            return Err(ControlResponse::error_with(
                ControlErrorCode::Conflict,
                "pane is reading agent history; retry after viewport restoration",
            ));
        }
        let Some(pane) = self.panes.get(&id) else {
            return Err(ControlResponse::error_with(
                ControlErrorCode::PaneNotFound,
                format!("pane {id} not found"),
            ));
        };
        if pane.exited.is_some() || pane.pty.is_none() {
            return Err(ControlResponse::error_with(
                ControlErrorCode::PaneNotRunning,
                format!("pane {id} PTY is not running"),
            ));
        }
        let generation = pane.generation;
        self.handle_pane_input(None, id, generation, &bytes);
        Ok(())
    }

    fn session_send_keys(
        &mut self,
        target: Option<PaneId>,
        keys: &[String],
        literal: bool,
    ) -> ControlResponse {
        let id = match self.session_target_pane(target) {
            Ok(id) => id,
            Err(response) => return response,
        };
        match self
            .session_key_bytes(id, keys, literal)
            .and_then(|bytes| self.session_write_input(id, bytes))
        {
            Ok(()) => ControlResponse::empty(),
            Err(response) => response,
        }
    }

    /// Encode `keys` for pane `id`, all of them or none.
    pub(super) fn session_key_bytes(
        &self,
        id: PaneId,
        keys: &[String],
        literal: bool,
    ) -> std::result::Result<Vec<u8>, ControlResponse> {
        let Some(pane) = self.panes.get(&id) else {
            return Err(ControlResponse::error_with(
                ControlErrorCode::PaneNotFound,
                format!("pane {id} not found"),
            ));
        };
        // The server's own parser holds the child's key modes, so `C-c` and the arrow keys encode
        // against what the program actually enabled rather than a default.
        let modes = pane.screen().key_modes();
        // Encode everything before writing anything, so an unrepresentable key later in the batch
        // cannot leave half a command line in the pane.
        let mut bytes = Vec::new();
        for key in keys {
            match crate::input::send_keys::parse_send_keys_arg(key, literal) {
                Ok(crate::input::send_keys::SendKeysItem::Text(text)) => {
                    bytes.extend(text.into_bytes());
                }
                Ok(crate::input::send_keys::SendKeysItem::Key(event)) => {
                    let Some(encoded) = tui_lipan::key_event_to_bytes(event, modes) else {
                        return Err(ControlResponse::error(
                            "key is not representable for session forwarding yet",
                        ));
                    };
                    bytes.extend(encoded);
                }
                Err(message) => return Err(ControlResponse::error(message)),
            }
        }
        Ok(bytes)
    }

    fn session_send_mouse(
        &mut self,
        target: Option<PaneId>,
        action: &crate::control::MouseAction,
    ) -> ControlResponse {
        let id = match self.session_target_pane(target) {
            Ok(id) => id,
            Err(response) => return response,
        };
        match self.session_write_mouse(id, action) {
            Ok(()) => ControlResponse::empty(),
            Err(response) => response,
        }
    }

    /// Encode and write a synthetic mouse gesture to shared pane `id` for a headless caller.
    ///
    /// Unlike keyboard input, synthetic mouse gestures are viewport-dependent and acknowledged, so
    /// they are never queued behind a held prompt submission and propagate PTY write failures.
    pub(super) fn session_write_mouse(
        &mut self,
        id: PaneId,
        action: &crate::control::MouseAction,
    ) -> std::result::Result<(), ControlResponse> {
        self.ensure_headless_input_unlocked()?;
        self.deliver_mouse_checked(None, id, None, action, false)
    }

    /// Validate, encode, and write a synthetic mouse gesture against live server parser state.
    ///
    /// Refuses shared panes that are reading agent history or holding a pending prompt submission
    /// so viewport-dependent coordinates are never queued behind deferred input, and acknowledges
    /// only after the PTY accepts the encoded bytes.
    pub(super) fn deliver_mouse_checked(
        &mut self,
        owner: Option<ClientId>,
        pane_id: PaneId,
        expected_generation: Option<u64>,
        action: &crate::control::MouseAction,
        mark: bool,
    ) -> std::result::Result<(), ControlResponse> {
        if owner.is_none() && self.agent_history.contains_key(&pane_id) {
            return Err(ControlResponse::error_with(
                ControlErrorCode::Conflict,
                "pane is reading agent history; retry after viewport restoration",
            ));
        }
        let Some(pane) = self
            .pane(owner, pane_id)
            .filter(|pane| expected_generation.is_none_or(|expected| pane.generation == expected))
        else {
            return Err(ControlResponse::error_with(
                ControlErrorCode::PaneNotFound,
                format!("pane {pane_id} not found"),
            ));
        };
        let generation = pane.generation;
        if pane.exited.is_some() || pane.pty.is_none() {
            return Err(ControlResponse::error_with(
                ControlErrorCode::PaneNotRunning,
                format!("pane {pane_id} PTY is not running"),
            ));
        }
        if owner.is_none() && self.has_live_held_submit(pane_id, generation) {
            return Err(ControlResponse::error_with(
                ControlErrorCode::Conflict,
                "pane has a pending prompt submission; retry after it finishes",
            ));
        }
        let pane = self
            .pane(owner, pane_id)
            .filter(|pane| pane.generation == generation)
            .ok_or_else(|| {
                ControlResponse::error_with(
                    ControlErrorCode::PaneNotFound,
                    format!("pane {pane_id} not found"),
                )
            })?;
        let bytes = Self::encode_mouse_for_pane(pane_id, pane, action)?;
        self.write_pane_now_checked(owner, pane_id, generation, &bytes)?;
        if mark
            && let Some(pane) = self
                .pane_mut(owner, pane_id)
                .filter(|pane| pane.generation == generation)
        {
            pane.output_coalesce_epoch = pane.output_coalesce_epoch.saturating_add(1);
        }
        if owner.is_none() {
            self.note_human_pane_input(pane_id);
            self.yield_answer_to_typing(pane_id);
        }
        Ok(())
    }

    /// Encode `action` for `pane` using its live parser mouse mode, cell dimensions, and grid size.
    pub(super) fn encode_mouse_for_pane(
        id: PaneId,
        pane: &ServerPane,
        action: &crate::control::MouseAction,
    ) -> std::result::Result<Vec<u8>, ControlResponse> {
        let mode = pane.screen().mouse_mode();
        crate::input::send_mouse::encode_mouse_action(
            id, action, pane.cols, pane.rows, pane.cell, mode,
        )
    }

    fn session_set_status(
        &mut self,
        target: Option<PaneId>,
        status: Option<String>,
        reason: Option<String>,
        broadcasts: &mut Vec<(Target, ServerMessage)>,
    ) -> ControlResponse {
        let id = match self.session_target_pane(target) {
            Ok(id) => id,
            Err(response) => return response,
        };
        let Some(generation) = self.panes.get(&id).map(|pane| pane.generation) else {
            return ControlResponse::error_with(
                ControlErrorCode::PaneNotFound,
                format!("pane {id} not found"),
            );
        };
        match self.apply_pane_status(None, id, generation, status, reason) {
            Ok(Some(message)) => {
                broadcasts.push((Target::Broadcast, message));
                ControlResponse::empty()
            }
            Ok(None) => ControlResponse::empty(),
            Err((_, message)) => ControlResponse::error(message),
        }
    }

    fn session_agent_report_update(
        &mut self,
        target: Option<PaneId>,
        update: runtime::AgentIntegrationUpdate,
        broadcasts: &mut Vec<(Target, ServerMessage)>,
    ) -> ControlResponse {
        let id = match self.session_target_pane(target) {
            Ok(id) => id,
            Err(response) => return response,
        };
        let Some(generation) = self.panes.get(&id).map(|pane| pane.generation) else {
            return ControlResponse::error_with(
                ControlErrorCode::PaneNotFound,
                format!("pane {id} not found"),
            );
        };
        match self.apply_agent_integration(None, id, generation, update) {
            Ok(Some(message)) => {
                broadcasts.push((Target::Broadcast, message));
                ControlResponse::empty()
            }
            Ok(None) => ControlResponse::empty(),
            Err((code, message)) => {
                ControlResponse::error_with(runtime::integration_error_code(code), message)
            }
        }
    }

    fn session_agent_session(
        &mut self,
        client_id: ClientId,
        target: Option<PaneId>,
        agent: &str,
        native_session: String,
        from_hook: bool,
        response: Option<crate::control::AgentResponsePayload>,
    ) -> ControlResponse {
        if response.is_some() && !from_hook {
            return ControlResponse::error_with(
                ControlErrorCode::InvalidArgument,
                "a response without a state comes from the agent's own hook",
            );
        }
        let hook_peer = if from_hook {
            let Some(pid) = self
                .client(client_id)
                .and_then(|client| client.stream.peer_pid())
            else {
                return ControlResponse::error_with(
                    ControlErrorCode::Unsupported,
                    "a startup hook must connect directly to its local session",
                );
            };
            Some(pid)
        } else {
            None
        };
        let id = match self.session_target_pane(target) {
            Ok(id) => id,
            Err(response) => return response,
        };
        let Some(generation) = self.panes.get(&id).map(|pane| pane.generation) else {
            return ControlResponse::error_with(
                ControlErrorCode::PaneNotFound,
                format!("pane {id} not found"),
            );
        };
        let named = self
            .apply_agent_session(
                None,
                id,
                generation,
                agent,
                native_session.clone(),
                hook_peer,
            )
            .and_then(|()| match response {
                Some(response) => self.store_hook_response(None, id, &native_session, response),
                None => Ok(()),
            });
        match named {
            Ok(()) => ControlResponse::empty(),
            Err((code, message)) => {
                ControlResponse::error_with(runtime::integration_error_code(code), message)
            }
        }
    }

    fn session_pane_logging(
        &mut self,
        target: Option<PaneId>,
        enabled: Option<bool>,
        broadcasts: &mut Vec<(Target, ServerMessage)>,
    ) -> ControlResponse {
        let id = match self.session_target_pane(target) {
            Ok(id) => id,
            Err(response) => return response,
        };
        let Some(pane) = self.panes.get(&id) else {
            return ControlResponse::error_with(
                ControlErrorCode::PaneNotFound,
                format!("pane {id} not found"),
            );
        };
        let generation = pane.generation;
        let enabled = enabled.unwrap_or(pane.log.is_none());
        let message = self.set_pane_logging(None, id, generation, enabled);
        let data = match &message {
            ServerMessage::PaneLoggingChanged {
                enabled,
                path,
                error: None,
                ..
            } => serde_json::to_value(crate::control::PaneLoggingState {
                id,
                enabled: *enabled,
                path: path.clone(),
            })
            .unwrap_or(serde_json::Value::Null),
            ServerMessage::PaneLoggingChanged {
                error: Some(error), ..
            } => return ControlResponse::error(error.clone()),
            _ => serde_json::Value::Null,
        };
        broadcasts.push((Target::Broadcast, message));
        ControlResponse::ok(data)
    }

    /// What a new pane takes from the verified pane that asked for it: its `SSH_CONNECTION`, and
    /// nothing else. The pane is that command's child in every way that matters here, so it gets the
    /// value the caller was launched with, not that of whichever client is watching now. Without a
    /// verified caller there is no connection to speak of.
    fn caller_ssh_environment(&self, caller: Option<&protocol::PaneRef>) -> Vec<(String, String)> {
        caller
            .and_then(|caller| self.panes.get(&caller.pane_id))
            .into_iter()
            .flat_map(|pane| &pane.env)
            .filter(|(key, _)| key == "SSH_CONNECTION")
            .cloned()
            .collect()
    }

    pub(super) fn start_detached_shell(&mut self, cwd: &str) -> std::io::Result<()> {
        if !std::path::Path::new(cwd).is_dir() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotADirectory,
                format!("first pane directory `{cwd}` is unavailable"),
            ));
        }
        let mut broadcasts = Vec::new();
        let response = self.session_new_pane(
            SessionSpawn {
                cwd: Some(cwd.to_owned()),
                ..SessionSpawn::default()
            },
            &mut broadcasts,
        );
        if !response.ok {
            return Err(std::io::Error::other(
                response
                    .error
                    .unwrap_or_else(|| "could not start the first pane".into()),
            ));
        }
        Ok(())
    }

    fn session_new_pane(
        &mut self,
        spawn: SessionSpawn,
        broadcasts: &mut Vec<(Target, ServerMessage)>,
    ) -> ControlResponse {
        if spawn.focus {
            return ControlResponse::error(
                "split --focus needs a UI; a session server has no focus to move",
            );
        }
        // Opening a shared pane means committing a layout revision, and the lease says who may do
        // that. A client holding it is arranging this session right now; a revision arriving from
        // somewhere else would reflow its screen and race its next commit. The same rule the
        // protocol already applies to `SpawnPane` from a non-controller applies here, and it is
        // what keeps "no new authority" true: nothing reaches this server headlessly that an
        // attached client could not have sent.
        if let Some(controller) = self.controller {
            return ControlResponse::error_with(
                ControlErrorCode::NotController,
                format!(
                    "client {controller} holds layout control of session `{}`; run `rozi --here split ...` from a local pane in that session or `rozi --socket PATH split ...` through the controlling window on its host",
                    self.session_name
                ),
            );
        }
        // `[[rules]]`, the shell, and the command runner used here were re-read from config just
        // before this ran - see the `SessionControl` arm in `connection.rs`, which does it for
        // every request that opens a pane. They describe the pane about to exist, not the ones
        // this server opened when it started.
        if let Some(Err(error)) = spawn.size.map(crate::control::PaneSize::validate) {
            return ControlResponse::error(error);
        }
        let launch = match crate::pane::spawn_policy::requested_launch(spawn.command, spawn.argv) {
            Ok(launch) => launch,
            Err(error) => return ControlResponse::error(error),
        };
        let requested_workspace = match spawn
            .workspace
            .map(crate::pane::spawn_policy::workspace_index)
        {
            Some(Ok(index)) => Some(index),
            Some(Err(error)) => return ControlResponse::error(error),
            None => None,
        };
        // A named pane puts the new one in its own workspace, whatever a rule says.
        let requested_workspace = match spawn.placement.target {
            Some(target) => match self.layout.as_ref().and_then(|layout| {
                layout
                    .workspace_position_of(target)
                    .map(|position| layout.workspaces[position].index)
            }) {
                Some(index) => Some(index),
                None => {
                    return ControlResponse::error_with(
                        ControlErrorCode::PaneNotFound,
                        format!("pane {target} not found"),
                    );
                }
            },
            None => requested_workspace,
        };
        // `[[rules]]` decide float, fullscreen, and - unless the caller named one - the workspace,
        // exactly as they do for a pane a person opens. `focus` is resolved and then ignored:
        // there is no focus here, which is why `--focus` was refused above.
        let rule_command = launch
            .as_ref()
            .map(crate::pane::launch::PaneLaunch::display);
        let (placement_workspace, placement) = crate::pane::spawn_policy::resolve_placement(
            &self.settings.rules,
            rule_command.as_deref(),
            requested_workspace,
            Some(false),
        );
        let workspace_index = placement_workspace.unwrap_or(HEADLESS_DEFAULT_WORKSPACE);

        // A layout is the only thing that makes a pane visible to a client, and a session that has
        // panes but no layout document is one whose panes were placed by something this server
        // cannot reconstruct. Adding a pane there would commit a document claiming the others do
        // not exist, so refuse instead and say what would fix it.
        if self.layout.is_none() && !self.panes.is_empty() {
            return ControlResponse::error(format!(
                "session `{}` has panes but no shared layout; restore a valid session snapshot or recreate the invalid session",
                self.session_name
            ));
        }
        let Some(pane_id) = self.next_headless_pane_id() else {
            return ControlResponse::error(format!(
                "session `{}` has no free pane id below the reserved {}",
                self.session_name,
                crate::pane::id::POPUP_PANE_ID
            ));
        };
        // `spawn_pane` raises `next_generation` past whatever it is handed, so nothing is consumed
        // by a request that turns out to be refused below.
        let generation = self.next_generation;

        // Build and validate the document *before* the PTY exists. A layout this server would
        // itself reject leaves the old revision standing, and a pane committed to nothing is a
        // process no client can see and nobody asked to keep.
        let Some(mut layout) = self.headless_layout_with_pane(
            pane_id,
            generation,
            workspace_index,
            &placement,
            spawn.placement.target,
            spawn.size,
            launch.clone(),
            spawn.cwd.clone(),
            spawn.title.clone(),
            spawn.keep_open,
        ) else {
            return ControlResponse::error(format!(
                "placing pane {pane_id} in workspace {} would produce an invalid layout",
                workspace_index + 1
            ));
        };
        // With no focus to follow, a direction alone divides the tile the pane is appended after.
        let target = spawn.placement.target.or_else(|| {
            spawn.placement.direction?;
            layout.last_tile_before(pane_id)
        });
        let split = target.is_some_and(|target| {
            placement.float.is_none()
                && layout.split_tile_for_spawn(
                    pane_id,
                    target,
                    spawn.placement.direction.map_or(
                        crate::layout::SplitRule::LongerSide(self.settings.split_width_multiplier),
                        |direction| crate::layout::SplitRule::Axis(direction.axis()),
                    ),
                )
        });
        if let Err(response) = spawn.placement.check_direction(
            placement.float.is_some(),
            layout.layout_kind_of(workspace_index),
            split,
        ) {
            return response;
        }
        if let Some(edit) = spawn.placement.ratio_edit() {
            if let Err(response) = spawn.placement.check_ratio(
                placement.float.is_some(),
                layout.layout_kind_of(workspace_index),
                layout.pane_in_split(pane_id),
            ) {
                return response;
            }
            if let Err(error) = layout.edit_pane(pane_id, edit) {
                return ControlResponse::error(error.to_string());
            }
        }

        let (cols, rows) = spawn
            .size
            .map(|size| (size.cols, size.rows))
            .or_else(|| {
                layout
                    .workspaces
                    .iter()
                    .find_map(|ws| ws.spatial_place(pane_id))
                    .map(|place| layout.pane_geometry.spatial_grid(place))
            })
            .unwrap_or_else(|| self.headless_spawn_size());
        let palette = self
            .panes
            .values()
            .next()
            .map(|pane| pane.palette)
            .unwrap_or_else(|| WirePalette::from(TerminalColorPalette::default()));
        // No client prepared this pane, so the shell gets the owner's integration here, as a
        // restored or guest pane does; without it the shell never reports its prompt.
        let (shell, integration_env) = self.owner_interactive_shell();
        // Integration first, so a value the caller passed still wins.
        let per_spawn: Vec<_> = integration_env
            .into_iter()
            .chain(spawn.caller_env.iter().cloned())
            .collect();
        let command_shell = self.settings.command_shell.clone();
        let result = self.spawn_shared_pane(
            SpawnRequest {
                pane_id,
                owner: None,
                generation,
                launch,
                agent_resume: None,
                program_resume: None,
                cwd: spawn.cwd,
                title: spawn.title,
                cols,
                rows,
                keep_open: spawn.keep_open,
                env: crate::pane::spawn_policy::spawn_environment(
                    crate::pane::spawn_policy::SpawnOrigin::Headless,
                    pane_id,
                    &per_spawn,
                ),
                palette,
                shell,
                command_shell,
                cell: None,
            },
            Some(protocol::SpawnPlacementCommit {
                base_rev: self.layout_rev,
                layout,
            }),
            0,
            broadcasts,
        );
        // `SpawnResult` answers the client that asked; a follower learns about a new pane from
        // the layout revision below, exactly as it does for a controller's split. Broadcasting it
        // would hand every client a reply to a request it never made.
        let pty_ready = match result {
            ServerMessage::SpawnResult { ok: true, .. } => true,
            ServerMessage::SpawnResult { error, .. } => {
                return ControlResponse::error(error.unwrap_or_else(|| "spawn failed".to_string()));
            }
            _ => false,
        };

        ControlResponse::ok(NewPaneAccepted {
            id: pane_id,
            accepted: true,
            pty_ready,
        })
    }

    /// A pane id no live pane, exited pane, or layout entry is using.
    ///
    /// Always above every id in use rather than filling a gap a closed pane left. Clients raise
    /// their own counter past whatever the shared layout carries when they reconcile, so climbing
    /// is what guarantees the next client-side spawn cannot land on this id; reusing a gap would
    /// also hand a stale reference to a pane that is not the one it meant.
    ///
    /// `None` once the climb would reach [`crate::pane::id::POPUP_PANE_ID`], which is
    /// [`PaneId::MAX`] and reserved: there is no id above it, so the honest answer is that the
    /// session has none left rather than a reserved id a layout would reject.
    fn next_headless_pane_id(&self) -> Option<PaneId> {
        let highest = self
            .panes
            .keys()
            .copied()
            .chain(self.local_panes.keys().map(|(_, id)| *id))
            .chain(
                self.layout
                    .iter()
                    .flat_map(|layout| &layout.workspaces)
                    .flat_map(|workspace| &workspace.panes)
                    .map(|pane| pane.pane_id),
            )
            .max()
            .unwrap_or(0);
        highest
            .checked_add(1)
            .filter(|next| *next != crate::pane::id::POPUP_PANE_ID)
    }

    /// Geometry for a headless spawn: whatever the session's panes are already using, so a new pane
    /// lands the same size as its neighbours instead of forcing a reflow when a client attaches.
    fn headless_spawn_size(&self) -> (u16, u16) {
        self.panes
            .values()
            .find(|pane| pane.exited.is_none())
            .map(|pane| (pane.base_grid().cols, pane.base_grid().rows))
            .unwrap_or((HEADLESS_SPAWN_COLS, HEADLESS_SPAWN_ROWS))
    }

    /// The shared layout with the new pane appended to `workspace_index`, or `None` when the
    /// result would not validate.
    ///
    /// The workspace's tiling tree is deliberately left alone: a client places a pane missing from
    /// the tree through `effective_tile_tree`, which appends it in the workspace's own start axis.
    /// Splitting the tree here instead would have the server guess at a geometry no one asked for
    /// and overwrite a deliberate ratio.
    #[allow(clippy::too_many_arguments)]
    fn headless_layout_with_pane(
        &self,
        pane_id: PaneId,
        generation: u64,
        workspace_index: usize,
        placement: &crate::pane::lifecycle::SpawnPlacement,
        target: Option<PaneId>,
        size: Option<crate::control::PaneSize>,
        launch: Option<crate::pane::launch::PaneLaunch>,
        cwd: Option<String>,
        title: Option<String>,
        keep_open: bool,
    ) -> Option<SharedLayout> {
        let mut layout = self.layout.clone().unwrap_or_else(|| SharedLayout {
            version: SHARED_LAYOUT_VERSION,
            pane_geometry: Default::default(),
            canvas_cols: HEADLESS_SPAWN_COLS,
            canvas_rows: HEADLESS_SPAWN_ROWS,
            workspaces: Vec::new(),
        });
        let shared_pane = SharedPane {
            place: None,
            pane_id,
            generation,
            title,
            profile_name: None,
            cwd,
            launch,
            replay: false,
            keep_open,
            floating: placement.float.is_some(),
            pinned: false,
            minimized: false,
            fullscreen: placement.fullscreen,
            // A floating pane must carry a rect, and `SpawnFloat::rect` is the one implementation
            // of where a float lands. It works in canvas cells, so it is run against the canvas
            // this document declares and divided back into the fractions the document stores -
            // the same round trip a client's own float makes on its way onto the wire.
            rect: placement.float.map(|float| {
                float_rect_to_frac(
                    float.rect(FloatRect {
                        x: 0.0,
                        y: 0.0,
                        w: f32::from(layout.canvas_cols.max(1)),
                        h: f32::from(layout.canvas_rows.max(1)),
                    }),
                    layout.canvas_cols,
                    layout.canvas_rows,
                )
            }),
            scrollable_width: crate::layout::model::DEFAULT_SCROLLABLE_WIDTH,
        };
        match layout
            .workspaces
            .iter_mut()
            .find(|workspace| workspace.index == workspace_index)
        {
            Some(workspace) => {
                // At most one pane per workspace is fullscreen: two would stack, and which one a
                // client drew would come down to order. Same rule `spawn_pane_in_workspace` keeps.
                if placement.fullscreen {
                    for other in &mut workspace.panes {
                        other.fullscreen = false;
                    }
                }
                workspace.panes.push(shared_pane);
                if workspace.spatial {
                    let geometry = layout.pane_geometry;
                    workspace.insert_places(
                        target,
                        (
                            layout.canvas_cols,
                            layout
                                .canvas_rows
                                .saturating_sub(u16::from(geometry.top_gap.unsigned_abs())),
                        ),
                        size.map(|size| geometry.tile_size((size.cols, size.rows))),
                    );
                }
            }
            None => layout.workspaces.push(SharedWorkspace {
                spatial: false,
                index: workspace_index,
                name: None,
                synchronized: false,
                layout: crate::layout::shared::SharedLayoutKind::default(),
                start_axis: crate::layout::shared::SharedSplitAxis::default(),
                split_ratios: Vec::new(),
                tree: None,
                panes: vec![shared_pane],
                window: None,
                reopen: None,
                canvas: None,
            }),
        }
        // A document the server would itself reject is worse than no document: the caller is told
        // so before a PTY exists, and the revision every attached client holds is left standing.
        layout.validate().ok()?;
        Some(layout)
    }
}

fn validate_agent_result_state(
    state: protocol::AgentState,
    result: bool,
) -> std::result::Result<(), ControlResponse> {
    if result && state == protocol::AgentState::Working {
        return Err(ControlResponse::error_with(
            ControlErrorCode::Conflict,
            "agent is working; a response result requires a new turn from a ready agent",
        ));
    }
    Ok(())
}

fn validate_agent_prompt_state(
    state: protocol::AgentState,
    allow_working: bool,
) -> std::result::Result<(), ControlResponse> {
    match state {
        protocol::AgentState::Blocked => Err(ControlResponse::error_with(
            ControlErrorCode::AgentBlocked,
            "agent is blocked; refusing to type into a prompt or approval dialog",
        )),
        protocol::AgentState::Working if !allow_working => Err(ControlResponse::error_with(
            ControlErrorCode::Conflict,
            "agent is working; pass --allow-working to submit anyway",
        )),
        _ => Ok(()),
    }
}

/// What a headless `split` asked for.
#[derive(Default)]
struct SessionSpawn {
    /// Inherited from a verified caller pane; see [`SessionServer::caller_ssh_environment`].
    caller_env: Vec<(String, String)>,
    command: Option<String>,
    argv: Option<Vec<String>>,
    cwd: Option<String>,
    title: Option<String>,
    keep_open: bool,
    focus: bool,
    workspace: Option<usize>,
    size: Option<crate::control::PaneSize>,
    placement: crate::control::SplitPlacement,
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::control::ControlRequest;
    use crate::layout::shared::{SharedSplitAxis, SharedTree};

    fn request(command: ControlCommand) -> ControlRequest {
        ControlRequest {
            command,
            source_pane: None,
            source_session: None,
            extension: None,
            caller_context: None,
            credential: None,
        }
    }

    #[test]
    fn a_reply_too_large_for_one_frame_becomes_message_too_large() {
        let headless = ReplyTo::Headless {
            capabilities: Capabilities::current(),
            effective_protocol: PROTOCOL_VERSION,
            permission: crate::session::protocol::Permission::View,
        };
        let attached = ReplyTo::Attached {
            request_id: 7,
            permission: crate::session::protocol::Permission::View,
        };
        for to in [headless, attached] {
            let reply = |response| match to.message(response) {
                ServerMessage::SessionControlResult { response, .. } => response,
                ServerMessage::AttachedControlResult {
                    request_id: 7,
                    response,
                } => response,
                other => panic!("expected a control result, got {other:?}"),
            };
            let fits = ControlResponse::ok(serde_json::json!({"text": "hello"}));
            assert_eq!(reply(fits.clone()), fits);

            let oversized =
                ControlResponse::ok(serde_json::json!({"text": "x".repeat(MAX_FRAME_SIZE)}));
            let refused = reply(oversized);
            assert!(!refused.ok);
            assert_eq!(refused.code, Some(ControlErrorCode::MessageTooLarge));
            // The refusal itself goes out, so it has to fit the frame the original could not.
            let message = to.message(ControlResponse::ok(
                serde_json::json!({"text": "x".repeat(MAX_FRAME_SIZE)}),
            ));
            crate::session::protocol::write_frame(&mut Vec::new(), &message)
                .expect("the refusal fits a frame");
        }
    }

    #[test]
    fn a_spans_capture_with_the_pixels_of_a_large_image_is_refused_as_too_large() {
        use base64::Engine as _;

        // Noise does not compress, so its PNG is about as large as its pixels: 1300x1300 RGBA
        // is 6.4 MiB, and more than 8 MiB once base64 carries it.
        let (width, height) = (1300u32, 1300u32);
        let mut seed = 0x2545_f491_u32;
        let pixels: Vec<u8> = (0..width * height * 4)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                seed as u8
            })
            .collect();
        let mut server = SessionServer::new_named("spans");
        let mut pane = super::super::tests::test_pane(1);
        // Room for the whole image: a capture crops one to the grid.
        pane.screen_mut().resize(70, 140);
        pane.screen_mut()
            .set_cell_size(tui_lipan::TerminalCellSize {
                width: 10,
                height: 20,
            });
        let command = format!(
            "\x1b_Ga=T,f=32,s={width},v={height},t=d,i=1;{}\x1b\\",
            base64::engine::general_purpose::STANDARD.encode(&pixels)
        );
        pane.screen_mut().process_bytes(command.as_bytes());
        server.panes.insert(3, pane);
        let capture = |image_pixels| ControlCommand::CapturePane {
            target: Some(3),
            scrollback: None,
            render: CaptureRender::Spans,
            scale: None,
            wait: None,
            image_pixels,
        };

        let (plain, _) = control(&mut server, capture(false));
        assert!(plain.ok, "{:?}", plain.error);
        let frame = &plain.data.expect("a capture")["frame"];
        assert_eq!(frame["images"][0]["pixel_width"], width);
        assert_eq!(frame["images"][0]["pixel_height"], height);
        assert!(frame["images"][0].get("png_base64").is_none());

        let (refused, _) = control(&mut server, capture(true));
        assert_eq!(refused.code, Some(ControlErrorCode::MessageTooLarge));
    }

    /// Run a headless command against `server` and return its `{ok, data, error}` answer plus
    /// everything else the command broadcast.
    fn control(
        server: &mut SessionServer,
        command: ControlCommand,
    ) -> (ControlResponse, Vec<(Target, ServerMessage)>) {
        let deployment = matches!(
            command,
            ControlCommand::ExtensionsDeploy { .. }
                | ControlCommand::ExtensionsUndeploy { .. }
                | ControlCommand::ExtensionsStatus
        );
        let connection = deployment.then(|| super::super::tests::add_client(server));
        let client_id = connection.as_ref().map_or(1, |(id, _)| *id);
        let mut messages = server.handle_session_control(
            client_id,
            server.session_name.clone(),
            PROTOCOL_VERSION,
            protocol::MIN_SUPPORTED_PROTOCOL,
            None,
            request(command),
        );
        if deployment && messages.is_empty() {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                server.drain_deployment_results();
                let frames =
                    super::super::tests::decode_outbox_frames(server.client(client_id).unwrap());
                if let Some(response) = frames.into_iter().find_map(|frame| match frame {
                    super::super::tests::DecodedOutboxFrame::Control(message) => Some(*message),
                    _ => None,
                }) {
                    messages.push((Target::Sender, response));
                    break;
                }
                assert!(Instant::now() < deadline, "deployment response timed out");
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        let response = match messages.remove(0) {
            (Target::Sender, ServerMessage::SessionControlResult { response, .. }) => response,
            other => panic!("expected a control result, got {other:?}"),
        };
        (response, messages)
    }

    #[test]
    fn deployment_writes_require_a_writable_named_session() {
        let mut temporary = SessionServer::new_named("eph-deployment");
        let reply = ReplyTo::Attached {
            request_id: 1,
            permission: crate::session::protocol::Permission::View,
        };
        let response = temporary
            .submit_deployment(1, reply, ControlCommand::ExtensionsStatus)
            .unwrap();
        assert_eq!(response.code, Some(ControlErrorCode::NotPermitted));
        for command in [
            ControlCommand::ExtensionsUndeploy { id: "demo".into() },
            ControlCommand::ExtensionsDeploy {
                id: "demo".into(),
                digest: "a".repeat(64),
                size: 1,
                offset: 0,
                data: "YQ==".into(),
                last: true,
            },
        ] {
            assert_eq!(
                attached_control_refusal(&command, true).map(|(code, _)| code),
                Some(ControlErrorCode::ReadOnly)
            );
            assert!(attached_control_refusal(&command, false).is_none());
        }
        assert!(attached_control_refusal(&ControlCommand::ExtensionsStatus, true).is_none());
    }

    /// A deployable extension bundle: a manifest naming `demo` and one executable file.
    fn demo_bundle(body: &str) -> crate::extension_runtime::bundle::Bundle {
        use crate::extension_runtime::bundle::BundleFile;

        crate::extension_runtime::bundle::Bundle::from_files(vec![
            BundleFile {
                path: "extension.toml".to_string(),
                executable: false,
                contents:
                    b"[extension]\nid = \"demo\"\ntitle = \"Demo\"\nversion = \"0.1.0\"\napi = 1\n"
                        .to_vec(),
            },
            BundleFile {
                path: "bin/run".to_string(),
                executable: true,
                contents: body.as_bytes().to_vec(),
            },
        ])
        .expect("a valid bundle")
    }

    /// A deployment reaches the session's own store and is reported back by its own status.
    #[test]
    fn a_deployment_is_stored_by_the_session_and_can_be_removed() {
        use base64::Engine as _;

        let temp = tempfile::tempdir().unwrap();
        let mut server = SessionServer::new_named("deploy");
        server.set_deployment_root(temp.path().join("deployments"));
        let bundle = demo_bundle("#!/bin/sh\necho hello\n");
        let archive = bundle.archive();
        let split = archive.len() / 2;
        let chunk = |start: usize, end: usize, offset: usize| ControlCommand::ExtensionsDeploy {
            id: "demo".to_string(),
            digest: bundle.digest().to_string(),
            size: archive.len() as u64,
            offset: offset as u64,
            data: base64::engine::general_purpose::STANDARD.encode(&archive[start..end]),
            last: end == archive.len(),
        };

        let (first, _) = control(&mut server, chunk(0, split, 0));
        assert!(first.ok, "{:?}", first.error);
        let upload: crate::control::ExtensionDeploymentUpload =
            serde_json::from_value(first.data.expect("an upload report")).unwrap();
        assert!(!upload.complete);
        assert_eq!(upload.generation, None);

        let (second, _) = control(&mut server, chunk(split, archive.len(), split));
        assert!(second.ok, "{:?}", second.error);
        let upload: crate::control::ExtensionDeploymentUpload =
            serde_json::from_value(second.data.expect("an upload report")).unwrap();
        assert!(upload.complete);
        assert!(upload.generation.is_some());

        let (status, _) = control(&mut server, ControlCommand::ExtensionsStatus);
        let report: crate::control::ExtensionDeploymentReport =
            serde_json::from_value(status.data.expect("a report")).unwrap();
        assert_eq!(report.session, "deploy");
        assert_eq!(report.deployments.len(), 1);
        assert_eq!(report.deployments[0].extension, "demo");
        assert_eq!(
            report.deployments[0].status,
            crate::control::ExtensionDeploymentStatus::Deployed
        );
        assert_eq!(report.deployments[0].title.as_deref(), Some("Demo"));

        let (removed, _) = control(
            &mut server,
            ControlCommand::ExtensionsUndeploy {
                id: "demo".to_string(),
            },
        );
        let report: crate::control::ExtensionUndeployReport =
            serde_json::from_value(removed.data.expect("a report")).unwrap();
        assert!(report.removed);
        let (status, _) = control(&mut server, ControlCommand::ExtensionsStatus);
        let report: crate::control::ExtensionDeploymentReport =
            serde_json::from_value(status.data.expect("a report")).unwrap();
        assert!(report.deployments.is_empty());
    }

    /// Checking what a session runs hashes everything deployed and discards what fails, so a chunk
    /// of an upload must not do it. The last chunk and `status` do.
    #[test]
    fn only_a_finished_upload_or_status_rechecks_what_is_deployed() {
        use base64::Engine as _;

        let temp = tempfile::tempdir().unwrap();
        let mut server = SessionServer::new_named("deploy");
        let root = temp.path().join("deployments");
        server.set_deployment_root(root.clone());
        let deployed = demo_bundle("#!/bin/sh\necho deployed\n");
        let chunk = |bundle: &crate::extension_runtime::bundle::Bundle, end: usize| {
            let archive = bundle.archive();
            ControlCommand::ExtensionsDeploy {
                id: "demo".to_string(),
                digest: bundle.digest().to_string(),
                size: archive.len() as u64,
                offset: 0,
                data: base64::engine::general_purpose::STANDARD.encode(&archive[..end]),
                last: end == archive.len(),
            }
        };
        let (done, _) = control(&mut server, chunk(&deployed, deployed.archive().len()));
        assert!(done.ok, "{:?}", done.error);

        let directory = root.join("bundles").join(deployed.digest());
        let file = directory.join("bin/run");
        let mut permissions = std::fs::metadata(&file).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        // Deliberately tamper with a scratch bundle.
        permissions.set_readonly(false);
        std::fs::set_permissions(&file, permissions).unwrap();

        let next = demo_bundle("#!/bin/sh\necho next\n");
        let (partial, _) = control(&mut server, chunk(&next, 4));
        assert!(partial.ok, "{:?}", partial.error);
        assert!(directory.exists(), "a partial chunk checked the deployment");

        let (status, _) = control(&mut server, ControlCommand::ExtensionsStatus);
        assert!(status.ok, "{:?}", status.error);
        assert!(
            !directory.exists(),
            "status left a tampered bundle in place"
        );
    }

    /// A chunk that does not continue the upload is refused with the argument code, not stored.
    #[test]
    fn a_chunk_out_of_order_is_refused() {
        use base64::Engine as _;

        let temp = tempfile::tempdir().unwrap();
        let mut server = SessionServer::new_named("deploy");
        server.set_deployment_root(temp.path().join("deployments"));
        let bundle = demo_bundle("#!/bin/sh\necho hello\n");
        let archive = bundle.archive();
        let (refused, _) = control(
            &mut server,
            ControlCommand::ExtensionsDeploy {
                id: "demo".to_string(),
                digest: bundle.digest().to_string(),
                size: archive.len() as u64,
                offset: 4,
                data: base64::engine::general_purpose::STANDARD.encode(&archive[..4]),
                last: false,
            },
        );
        assert!(!refused.ok);
        assert_eq!(refused.code, Some(ControlErrorCode::InvalidArgument));
    }

    fn pane_with_screen(server: &mut SessionServer, id: PaneId, bytes: &[u8]) {
        let mut pane = super::super::tests::test_pane(1);
        pane.screen_mut().process_bytes(bytes);
        server.panes.insert(id, pane);
    }

    #[test]
    fn a_named_pane_reports_its_name_and_its_programs_title_apart() {
        let mut server = SessionServer::new_named("titles");
        let mut pane = super::super::tests::test_pane(1);
        pane.title = Some("ci".to_string());
        server.panes.insert(1, pane);

        // A client attaching now must not take the name for a title the program set.
        let meta = server.pane_metadata(None, 1).expect("pane metadata");
        assert_eq!(meta.title.as_deref(), Some("ci"));
        assert_eq!(meta.program_title, None);

        server
            .panes
            .get_mut(&1)
            .unwrap()
            .screen_mut()
            .process_bytes(b"\x1b]0;build\x07");
        let report = server.session_pane_report();
        assert_eq!(report[0].title, "ci");
        assert_eq!(report[0].program_title.as_deref(), Some("build"));

        // The user cleared the name it started with: the layout places the pane unnamed.
        server.layout = Some(one_pane_layout(1));
        assert_eq!(server.session_pane_report()[0].title, "build");
    }

    fn pane_with_agent(server: &mut SessionServer, id: PaneId) {
        let mut pane = super::super::tests::test_pane(1);
        pane.runtime.cwd = Some("/repo".into());
        pane.runtime.detected_agent = Some(protocol::DetectedAgent {
            blocker: None,
            agent: protocol::AgentIdentity::new("claude", "Claude Code").into(),
            state: protocol::DetectedAgentState::Idle,
        });
        pane.agent.sync_references(&pane.runtime);
        server.panes.insert(id, pane);
    }

    fn one_pane_layout(pane_id: PaneId) -> SharedLayout {
        SharedLayout {
            version: SHARED_LAYOUT_VERSION,
            pane_geometry: Default::default(),
            canvas_cols: 80,
            canvas_rows: 24,
            workspaces: vec![SharedWorkspace {
                spatial: false,
                index: 0,
                name: None,
                synchronized: false,
                layout: crate::layout::shared::SharedLayoutKind::default(),
                start_axis: SharedSplitAxis::default(),
                split_ratios: Vec::new(),
                tree: Some(SharedTree::Leaf { pane: pane_id }),
                panes: vec![SharedPane {
                    place: None,
                    pane_id,
                    generation: 1,
                    title: None,
                    profile_name: None,
                    cwd: None,
                    launch: None,
                    replay: false,
                    keep_open: false,
                    floating: false,
                    pinned: false,
                    minimized: false,
                    fullscreen: false,
                    rect: None,
                    scrollable_width: crate::layout::model::DEFAULT_SCROLLABLE_WIDTH,
                }],
                canvas: None,
                window: None,
                reopen: None,
            }],
        }
    }

    fn shared_pane(pane_id: PaneId, rect: Option<crate::layout::shared::FracRect>) -> SharedPane {
        SharedPane {
            place: None,
            pane_id,
            generation: 3,
            title: None,
            profile_name: None,
            cwd: None,
            launch: None,
            replay: false,
            keep_open: false,
            floating: rect.is_some(),
            pinned: false,
            minimized: false,
            fullscreen: false,
            rect,
            scrollable_width: crate::layout::model::DEFAULT_SCROLLABLE_WIDTH,
        }
    }

    #[test]
    fn layout_get_reports_the_shared_document_with_nothing_attached() {
        let mut server = SessionServer::new_named("dev");
        for id in [4, 5, 6] {
            pane_with_screen(&mut server, id, b"");
        }
        let mut layout = one_pane_layout(4);
        let workspace = &mut layout.workspaces[0];
        // A deliberate 60/40 split beside a float, listed floating-first so the report has to put
        // the tiled panes back in tiling order.
        workspace.tree = Some(SharedTree::Split {
            axis: SharedSplitAxis::Horizontal,
            ratio: 0.6,
            first: Box::new(SharedTree::Leaf { pane: 4 }),
            second: Box::new(SharedTree::Leaf { pane: 5 }),
        });
        workspace.panes = vec![
            shared_pane(
                6,
                Some(crate::layout::shared::FracRect {
                    x: 0.25,
                    y: 0.25,
                    w: 0.5,
                    h: 0.5,
                }),
            ),
            shared_pane(4, None),
            shared_pane(5, None),
        ];
        layout.validate().expect("the fixture is a valid document");
        server.layout = Some(layout);
        server.layout_rev = 7;

        let (response, broadcasts) =
            control(&mut server, ControlCommand::LayoutGet { workspace: None });
        assert!(response.ok, "{:?}", response.error);
        assert!(broadcasts.is_empty(), "reading the layout commits nothing");
        let report: LayoutReport =
            serde_json::from_value(response.data.expect("layout data")).expect("a LayoutReport");

        assert_eq!(report.session, "dev");
        assert_eq!(report.revision, Some(7));
        assert_eq!(report.canvas, Some(CellSize { cols: 80, rows: 24 }));
        assert!(report.client.is_none(), "a session server has no screen");
        assert!(report.unplaced_panes.is_empty());
        let [workspace] = report.workspaces.as_slice() else {
            panic!("expected the document's one workspace");
        };
        assert_eq!(workspace.index, 1);
        assert_eq!(workspace.layout, crate::control::ControlLayoutKind::Dwindle);
        let rows: Vec<_> = workspace
            .panes
            .iter()
            .map(|pane| (pane.id, pane.order, pane.floating, pane.rect))
            .collect();
        let rect = |x, y, width, height| crate::control::CellRect {
            x,
            y,
            width,
            height,
        };
        assert_eq!(
            rows,
            vec![
                (4, Some(0), false, rect(0, 0, 48, 24)),
                (5, Some(1), false, rect(48, 0, 32, 24)),
                (6, None, true, rect(20, 6, 40, 12)),
            ]
        );
        assert_eq!(workspace.panes[0].rect_fraction.width, 0.6);
        assert_eq!(
            workspace.panes[2].rect_fraction,
            crate::control::FractionRect {
                x: 0.25,
                y: 0.25,
                width: 0.5,
                height: 0.5,
            },
            "a float reports the fractions it was stored with, not their f32 rounding"
        );
        assert_eq!(
            workspace.panes[2].reference,
            Some(protocol::PaneRef {
                session_instance: server.instance_id.clone(),
                pane_id: 6,
                generation: 3,
            })
        );
        assert!(workspace.panes.iter().all(|pane| pane.view_rect.is_none()));
    }

    #[test]
    fn layout_get_names_panes_no_document_places_and_refuses_a_workspace_that_does_not_exist() {
        let mut server = SessionServer::new_named("dev");
        pane_with_screen(&mut server, 2, b"");
        pane_with_screen(&mut server, 9, b"");

        let (response, _) = control(&mut server, ControlCommand::LayoutGet { workspace: None });
        assert!(response.ok, "{:?}", response.error);
        let report: LayoutReport =
            serde_json::from_value(response.data.expect("layout data")).expect("a LayoutReport");
        assert_eq!(report.revision, None);
        assert_eq!(report.canvas, None);
        assert!(report.workspaces.is_empty());
        assert_eq!(report.unplaced_panes, vec![2, 9]);

        server.layout = Some(one_pane_layout(2));
        let (narrowed, _) = control(
            &mut server,
            ControlCommand::LayoutGet { workspace: Some(1) },
        );
        let report: LayoutReport =
            serde_json::from_value(narrowed.data.expect("layout data")).expect("a LayoutReport");
        assert_eq!(report.workspaces.len(), 1);
        assert_eq!(report.unplaced_panes, vec![9]);

        let (refused, _) = control(
            &mut server,
            ControlCommand::LayoutGet {
                workspace: Some(crate::layout::model::WORKSPACE_COUNT + 1),
            },
        );
        assert!(!refused.ok);
        assert_eq!(refused.code, Some(ControlErrorCode::InvalidArgument));
    }

    fn pane_set(
        target: PaneId,
        floating: Option<bool>,
        if_revision: Option<u64>,
    ) -> ControlCommand {
        ControlCommand::PaneSet {
            target,
            floating,
            fullscreen: None,
            minimized: None,
            rect: None,
            rect_fraction: None,
            split_ratio: None,
            width_ratio: None,
            place: None,
            if_revision,
        }
    }

    #[test]
    fn a_headless_pane_set_commits_a_server_revision_only_when_something_changed() {
        let mut server = SessionServer::new_named("dev");
        pane_with_screen(&mut server, 4, b"");
        server.layout = Some(one_pane_layout(4));
        server.layout_rev = 9;

        let (floated, broadcasts) = control(&mut server, pane_set(4, Some(true), Some(9)));
        assert!(floated.ok, "{:?}", floated.error);
        let change: crate::control::LayoutChange =
            serde_json::from_value(floated.data.expect("change")).expect("a LayoutChange");
        assert!(change.changed);
        assert_eq!(change.revision, Some(10));
        assert!(
            change.committed,
            "the server's own commit needs no acknowledgement"
        );
        assert!(change.workspace.panes[0].floating);
        match broadcasts.as_slice() {
            [
                (
                    Target::Broadcast,
                    ServerMessage::LayoutCommitted {
                        rev,
                        author,
                        layout,
                        live: _,
                    },
                ),
            ] => {
                assert_eq!(*rev, 10);
                assert_eq!(*author, SERVER_LAYOUT_AUTHOR);
                assert_eq!(Some(layout), server.layout.as_ref());
            }
            other => panic!("expected one server-authored commit, got {other:?}"),
        }

        let (again, broadcasts) = control(&mut server, pane_set(4, Some(true), None));
        let again: crate::control::LayoutChange =
            serde_json::from_value(again.data.expect("change")).expect("a LayoutChange");
        assert!(!again.changed);
        assert_eq!(again.revision, Some(10));
        assert!(broadcasts.is_empty(), "a no-op commits nothing");

        let (stale, _) = control(&mut server, pane_set(4, Some(false), Some(9)));
        assert_eq!(stale.code, Some(ControlErrorCode::Conflict));
        assert!(
            server.layout.as_ref().unwrap().workspaces[0].panes[0].floating,
            "a refused write leaves the document alone"
        );

        let (kind, broadcasts) = control(
            &mut server,
            ControlCommand::LayoutSet {
                workspace: 1,
                layout: Some(crate::control::ControlLayoutKind::Monocle),
                master_ratio: None,
                tidy: false,
                if_revision: Some(10),
            },
        );
        assert!(kind.ok, "{:?}", kind.error);
        assert_eq!(server.layout_rev, 11);
        assert_eq!(broadcasts.len(), 1);
    }

    #[test]
    fn a_headless_pane_set_minimizes_only_a_float_and_restores_it() {
        let mut server = SessionServer::new_named("dev");
        pane_with_screen(&mut server, 4, b"");
        server.layout = Some(one_pane_layout(4));
        let minimize = |minimized| ControlCommand::PaneSet {
            target: 4,
            floating: None,
            fullscreen: None,
            minimized: Some(minimized),
            rect: None,
            rect_fraction: None,
            split_ratio: None,
            width_ratio: None,
            place: None,
            if_revision: None,
        };

        let (tiled, broadcasts) = control(&mut server, minimize(true));
        assert_eq!(tiled.code, Some(ControlErrorCode::Unsupported));
        assert!(broadcasts.is_empty());

        let (floated, _) = control(&mut server, pane_set(4, Some(true), None));
        assert!(floated.ok, "{:?}", floated.error);
        let (minimized, broadcasts) = control(&mut server, minimize(true));
        assert!(minimized.ok, "{:?}", minimized.error);
        let change: crate::control::LayoutChange =
            serde_json::from_value(minimized.data.expect("change")).expect("a LayoutChange");
        assert!(change.changed && change.workspace.panes[0].minimized);
        assert_eq!(broadcasts.len(), 1, "every client hears of it");
        assert!(server.layout.as_ref().unwrap().workspaces[0].panes[0].minimized);

        let (restored, _) = control(&mut server, minimize(false));
        assert!(restored.ok, "{:?}", restored.error);
        assert!(!server.layout.as_ref().unwrap().workspaces[0].panes[0].minimized);
    }

    #[test]
    fn a_headless_layout_write_is_refused_where_a_split_would_be() {
        let mut server = SessionServer::new_named("dev");
        pane_with_screen(&mut server, 4, b"");
        pane_with_screen(&mut server, 5, b"");

        let (no_document, _) = control(&mut server, pane_set(4, Some(true), None));
        assert_eq!(no_document.code, Some(ControlErrorCode::Unavailable));

        server.layout = Some(one_pane_layout(4));
        let (unplaced, _) = control(&mut server, pane_set(5, Some(true), None));
        assert_eq!(unplaced.code, Some(ControlErrorCode::PaneNotFound));

        let (tiled_rect, _) = control(
            &mut server,
            ControlCommand::PaneSet {
                target: 4,
                floating: None,
                fullscreen: None,
                minimized: None,
                rect: Some(crate::control::CellRect {
                    x: 1,
                    y: 1,
                    width: 20,
                    height: 8,
                }),
                rect_fraction: None,
                split_ratio: None,
                width_ratio: None,
                place: None,
                if_revision: None,
            },
        );
        assert_eq!(tiled_rect.code, Some(ControlErrorCode::InvalidArgument));

        server.controller = Some(3);
        let (leased, broadcasts) = control(&mut server, pane_set(4, Some(true), None));
        assert_eq!(leased.code, Some(ControlErrorCode::NotController));
        assert!(broadcasts.is_empty());
    }

    /// Panes 4 and 5 tiled in workspace 1, as a controller would have committed them.
    fn two_tiled(server: &mut SessionServer) {
        pane_with_screen(server, 4, b"");
        pane_with_screen(server, 5, b"");
        let mut layout = one_pane_layout(4);
        layout.workspaces[0].panes.push(shared_pane(5, None));
        layout.workspaces[0].panes[0].generation = 3;
        layout.workspaces[0].tree = Some(SharedTree::Split {
            axis: SharedSplitAxis::Horizontal,
            ratio: 0.5,
            first: Box::new(SharedTree::Leaf { pane: 4 }),
            second: Box::new(SharedTree::Leaf { pane: 5 }),
        });
        layout.validate().expect("valid fixture");
        server.layout = Some(layout);
        server.layout_rev = 2;
    }

    #[test]
    fn headless_moves_and_swaps_commit_server_revisions() {
        let mut server = SessionServer::new_named("dev");
        two_tiled(&mut server);

        let (swapped, broadcasts) = control(
            &mut server,
            ControlCommand::PaneSwap {
                target: 4,
                with: 5,
                if_revision: Some(2),
            },
        );
        assert!(swapped.ok, "{:?}", swapped.error);
        assert_eq!(broadcasts.len(), 1);
        let change: crate::control::LayoutChange =
            serde_json::from_value(swapped.data.expect("change")).expect("change");
        assert_eq!(
            change
                .workspace
                .panes
                .iter()
                .map(|pane| pane.id)
                .collect::<Vec<_>>(),
            vec![5, 4]
        );

        let (moved, _) = control(
            &mut server,
            ControlCommand::PaneMove {
                target: 4,
                workspace: 7,
                if_revision: Some(3),
            },
        );
        assert!(moved.ok, "{:?}", moved.error);
        assert_eq!(server.layout_rev, 4);
        let change: crate::control::LayoutChange =
            serde_json::from_value(moved.data.expect("change")).expect("change");
        assert_eq!(change.workspace.index, 7);

        let (swap_apart, _) = control(
            &mut server,
            ControlCommand::PaneSwap {
                target: 4,
                with: 5,
                if_revision: None,
            },
        );
        assert_eq!(swap_apart.code, Some(ControlErrorCode::InvalidArgument));
    }

    #[test]
    fn headless_ratios_size_the_layout_that_uses_them() {
        let mut server = SessionServer::new_named("dev");
        two_tiled(&mut server);
        let split = |ratio| ControlCommand::PaneSet {
            target: 5,
            floating: None,
            fullscreen: None,
            minimized: None,
            rect: None,
            rect_fraction: None,
            split_ratio: Some(ratio),
            width_ratio: None,
            place: None,
            if_revision: None,
        };

        let (response, broadcasts) = control(&mut server, split(0.3));
        assert!(response.ok, "{:?}", response.error);
        assert_eq!(broadcasts.len(), 1);
        let change: crate::control::LayoutChange =
            serde_json::from_value(response.data.expect("change")).expect("change");
        let shares: Vec<_> = change
            .workspace
            .panes
            .iter()
            .map(|pane| (pane.id, pane.split_ratio))
            .collect();
        assert_eq!(shares, vec![(4, Some(0.7)), (5, Some(0.3))]);
        assert_eq!(
            change.workspace.panes[0].rect.width, 56,
            "70% of the 80-column canvas"
        );

        let (master, _) = control(
            &mut server,
            ControlCommand::LayoutSet {
                workspace: 1,
                layout: None,
                master_ratio: Some(0.6),
                tidy: false,
                if_revision: None,
            },
        );
        assert_eq!(master.code, Some(ControlErrorCode::Unsupported));

        let (master, _) = control(
            &mut server,
            ControlCommand::LayoutSet {
                workspace: 1,
                layout: Some(crate::control::ControlLayoutKind::Master),
                master_ratio: Some(0.6),
                tidy: false,
                if_revision: None,
            },
        );
        let change: crate::control::LayoutChange =
            serde_json::from_value(master.data.expect("change")).expect("change");
        assert_eq!(change.workspace.master_ratio, Some(0.6));
        let (refused, _) = control(&mut server, split(0.5));
        assert_eq!(
            refused.code,
            Some(ControlErrorCode::Unsupported),
            "no split ratio outside Dwindle"
        );
    }

    #[test]
    fn a_headless_close_ends_the_pane_and_commits_the_layout_without_it() {
        let mut server = SessionServer::new_named("dev");
        two_tiled(&mut server);

        server.controller = Some(3);
        let (leased, _) = control(
            &mut server,
            ControlCommand::PaneClose {
                target: 5,
                if_revision: None,
            },
        );
        assert_eq!(leased.code, Some(ControlErrorCode::NotController));
        assert!(
            server.panes.contains_key(&5),
            "a refused close kills nothing"
        );
        server.controller = None;

        let (stale, _) = control(
            &mut server,
            ControlCommand::PaneClose {
                target: 5,
                if_revision: Some(1),
            },
        );
        assert_eq!(stale.code, Some(ControlErrorCode::Conflict));
        assert!(server.panes.contains_key(&5));

        let (closed, broadcasts) = control(
            &mut server,
            ControlCommand::PaneClose {
                target: 5,
                if_revision: Some(2),
            },
        );
        assert!(closed.ok, "{:?}", closed.error);
        assert!(!server.panes.contains_key(&5));
        let layout = server.layout.as_ref().expect("layout");
        assert!(layout.workspace_position_of(5).is_none());
        assert_eq!(server.layout_rev, 3);
        assert!(matches!(
            broadcasts.as_slice(),
            [(
                Target::Broadcast,
                ServerMessage::LayoutCommitted { rev: 3, .. }
            )]
        ));
        let closed: crate::control::PaneClosed =
            serde_json::from_value(closed.data.expect("closed")).expect("PaneClosed");
        assert_eq!(closed.revision, Some(3));
        assert_eq!(
            closed
                .workspace
                .expect("the workspace it left")
                .panes
                .iter()
                .map(|pane| pane.id)
                .collect::<Vec<_>>(),
            vec![4]
        );

        // A pane no document places can still be closed; there is no revision to write for it.
        pane_with_screen(&mut server, 9, b"");
        let (orphan, broadcasts) = control(
            &mut server,
            ControlCommand::PaneClose {
                target: 9,
                if_revision: None,
            },
        );
        assert!(orphan.ok, "{:?}", orphan.error);
        assert!(broadcasts.is_empty());
        assert!(!server.panes.contains_key(&9));
        assert_eq!(server.layout_rev, 3);
    }

    #[test]
    fn layout_set_on_an_empty_session_starts_its_document() {
        let mut server = SessionServer::new_named("dev");
        let (response, broadcasts) = control(
            &mut server,
            ControlCommand::LayoutSet {
                workspace: 3,
                layout: Some(crate::control::ControlLayoutKind::Columns),
                master_ratio: None,
                tidy: false,
                if_revision: None,
            },
        );
        assert!(response.ok, "{:?}", response.error);
        assert_eq!(broadcasts.len(), 1);
        let layout = server.layout.as_ref().expect("a document now exists");
        layout.validate().expect("valid");
        assert_eq!(layout.workspaces[0].index, 2);
        assert_eq!(
            crate::layout::model::LayoutKind::from(layout.workspaces[0].layout),
            crate::layout::model::LayoutKind::Columns
        );
    }

    #[test]
    fn a_headless_request_for_another_session_is_refused_before_anything_runs() {
        let mut server = SessionServer::new_named("dev");
        let messages = server.handle_session_control(
            1,
            "other".to_string(),
            PROTOCOL_VERSION,
            protocol::MIN_SUPPORTED_PROTOCOL,
            None,
            request(ControlCommand::ListPanes),
        );
        assert!(matches!(
            messages.as_slice(),
            [(Target::Sender, ServerMessage::Error { code, .. })] if code == "session-mismatch"
        ));
    }

    /// What an agent says about itself over OSC 7501 speaks for it like a hook report: in the
    /// pane's one agent state, or for the row on screen. A hook outranks it: its claim takes the
    /// pane over without a conflict, and releasing it hands the pane back to the agent's word.
    #[test]
    fn an_agents_own_program_status_speaks_for_it_until_a_hook_claims_the_pane() {
        use protocol::AgentState::{Blocked, Idle, Working};
        let mut server = SessionServer::new_named("dev");
        pane_with_agent(&mut server, 7);
        let print = |server: &mut SessionServer, bytes: &[u8]| {
            let screen = server.panes.get_mut(&7).unwrap().screen_mut();
            screen.set_program_status_enabled(true);
            screen.process_bytes(bytes);
            server.sync_pane_runtime(None, 7, 1);
        };
        let states = |server: &SessionServer| {
            protocol::agent_signature(&server.panes[&7].runtime)
                .into_iter()
                .map(|(slot, _, state)| (slot.map(|slot| slot.id), state))
                .collect::<Vec<_>>()
        };
        let report = |integration: &str, state: Option<protocol::AgentState>, seq| {
            super::super::runtime::AgentIntegrationUpdate {
                response: None,
                agent: state.map(|_| "claude".to_string()),
                integration: integration.into(),
                state,
                reason: None,
                native_session: None,
                unless_quiet: None,
                ended: false,
                seq,
            }
        };

        // A report from another program in the pane is not the agent's word.
        print(&mut server, b"\x1b]7501;state=blocked:app=cargo\x07");
        assert_eq!(states(&server), [(None, Idle)]);
        print(
            &mut server,
            b"\x1b]7501;state=clear\x07\x1b]7501;state=blocked:app=claude-code:kind=permission:msg=YXBwcm92ZSBCYXNo\x07",
        );
        assert_eq!(states(&server), [(None, Blocked)]);
        let own = server.panes[&7].runtime.integration.clone().unwrap();
        assert_eq!(own.reason.as_deref(), Some("approve Bash"));

        // No hook can pose as the agent's own report.
        let posing = report(
            super::super::runtime::PROGRAM_STATUS_INTEGRATION,
            Some(Working),
            9,
        );
        assert!(server.apply_agent_integration(None, 7, 1, posing).is_err());
        assert!(
            server
                .apply_agent_integration(None, 7, 1, report("hook-a", Some(Working), 1))
                .is_ok()
        );
        print(&mut server, b"\x1b]7501;state=done:app=claude-code\x07");
        assert_eq!(
            states(&server),
            [(None, Working)],
            "the hook outranks the agent's word"
        );
        assert!(
            server
                .apply_agent_integration(None, 7, 1, report("hook-a", None, 2))
                .is_ok()
        );
        // Released, the agent's word speaks again in that same change, with no poll in between.
        assert_eq!(states(&server), [(None, protocol::AgentState::Done)]);

        // With rows, it speaks for the conversation on screen only.
        let row = |id: &str, active| protocol::PublishedRow {
            publisher: "1/sessions".into(),
            kind: protocol::PublisherKind::Agent,
            id: id.into(),
            title: id.into(),
            status: "idle".into(),
            reason: None,
            active,
            work_started_at: None,
            cwd: None,
            project: None,
            native_session: Some(format!("conversation-{id}")),
            live_session: None,
            reported: false,
        };
        server.panes.get_mut(&7).unwrap().runtime.rows =
            vec![row("shown", true), row("other", false)];
        print(&mut server, b"\x1b]7501;state=working:app=claude-code\x07");
        assert_eq!(
            states(&server),
            [
                (Some("shown".into()), Working),
                (Some("other".into()), Idle)
            ]
        );
        // A hook of the conversation in the background reports for its own row, and leaves the
        // pane to the one on screen.
        let background = super::super::runtime::AgentIntegrationUpdate {
            native_session: Some("conversation-other".into()),
            ..report("hook-b", Some(Blocked), 1)
        };
        assert!(
            server
                .apply_agent_integration(None, 7, 1, background)
                .is_ok()
        );
        assert_eq!(
            states(&server),
            [
                (Some("shown".into()), Working),
                (Some("other".into()), Blocked)
            ]
        );
        assert!(
            server.panes[&7]
                .runtime
                .integration
                .as_deref()
                .is_some_and(|report| report.integration
                    == super::super::runtime::PROGRAM_STATUS_INTEGRATION)
        );

        // Claude's foreground turn can end while both its root and a background shell
        // still report working. Only the conversation at the prompt has completed.
        server
            .panes
            .get_mut(&7)
            .unwrap()
            .screen_mut()
            .resize(24, 100);
        let prompt = crate::agent_detection::fixtures::captured_screen(
            "claude",
            "idle-with-background-shell",
        );
        let shell = "\x1b]7501;state=working:id=dev-server:app=claude-code\x07";
        let draw = |server: &mut SessionServer, frame: &str| {
            print(
                server,
                format!("\x1b[2J\x1b[H{shell}{}", frame.replace('\n', "\r\n")).as_bytes(),
            );
        };
        draw(&mut server, &prompt);
        assert_eq!(
            states(&server),
            [
                (Some("shown".into()), protocol::AgentState::Done),
                (Some("other".into()), Blocked)
            ]
        );
        let interrupt = prompt.replace(" · ↓ to manage", " · esc to interrupt · ↓ to manage");
        draw(&mut server, &interrupt);
        assert_eq!(
            states(&server),
            [
                (Some("shown".into()), Working),
                (Some("other".into()), Blocked)
            ]
        );
        // A usage-limit banner above the shell counter keeps the pane from reading as done
        // while the limit is still active.
        server.panes.get_mut(&7).unwrap().agent.identity = Some("claude".into());
        let usage_limit = crate::agent_detection::fixtures::captured_screen(
            "claude",
            "usage-limit-with-background-shell",
        );
        draw(&mut server, &usage_limit);
        assert_eq!(
            states(&server),
            [
                (Some("shown".into()), Working),
                (Some("other".into()), Blocked)
            ]
        );

        // A client showing none of its conversations: nothing to attach the report to.
        server.panes.get_mut(&7).unwrap().runtime.rows =
            vec![row("shown", false), row("other", false)];
        server.sync_pane_runtime(None, 7, 1);
        assert_eq!(
            states(&server),
            [(Some("shown".into()), Idle), (Some("other".into()), Idle)]
        );
    }

    /// Claude reports `working` for as long as a background shell runs, and typing at its prompt
    /// hides the footer that says its turn is over. A draft neither starts a run nor ends one.
    #[test]
    fn typing_at_claudes_prompt_beside_a_background_shell_is_not_a_run() {
        use protocol::AgentState::{Done, Working};
        // The OSC messages Claude Code 2.1.354 sent: `Run the tests`, `1 shell still running`.
        const TURN: &str = "\x1b]7501;state=working:app=claude-code:msg=UnVuIHRoZSB0ZXN0cw==\x07";
        const SHELL: &str = "\x1b]7501;state=working:id=b59kgsmdw:app=claude-code\x07";
        const WAITING: &str =
            "\x1b]7501;state=working:app=claude-code:msg=MSBzaGVsbCBzdGlsbCBydW5uaW5n\x07";
        const SILENT: &str = "\x1b]7501;state=working:app=claude-code\x07";
        let screen = |name| crate::agent_detection::fixtures::captured_screen("claude", name);
        let draft = screen("background-shell-under-a-draft");
        let empty = screen("idle-with-background-shell");
        let live = screen("working-with-draft-input");

        // Claude says what it waits for, or, without a message, only its empty prompt does.
        for (after_turn, typed_before_the_end) in
            [(WAITING, true), (WAITING, false), (SILENT, false)]
        {
            let mut server = SessionServer::new_named("dev");
            pane_with_agent(&mut server, 7);
            let pane = server.panes.get_mut(&7).unwrap();
            pane.screen_mut().resize(24, 100);
            pane.screen_mut().set_program_status_enabled(true);
            let mut draw = |report: &str, frame: &str| {
                let bytes = format!("{report}\x1b[2J\x1b[H{}", frame.replace('\n', "\r\n"));
                let screen = server.panes.get_mut(&7).unwrap().screen_mut();
                screen.process_bytes(bytes.as_bytes());
                server.sync_pane_runtime(None, 7, 1);
                (
                    protocol::agent_signature(&server.panes[&7].runtime)[0].2,
                    server.agent_records(None, 7)[0].completions,
                )
            };

            assert_eq!(draw(&format!("{TURN}{SHELL}"), &live), (Working, 0));
            let first = if typed_before_the_end { &draft } else { &empty };
            assert_eq!(draw(after_turn, first), (Done, 1));
            for _ in 0..2 {
                assert_eq!(draw("", &draft), (Done, 1), "typing");
                assert_eq!(draw("", &empty), (Done, 1), "clearing");
            }
            // The next turn shows on screen before Claude reports what it does, then keeps running
            // under a draft that hides everything but the report.
            assert_eq!(draw("", &live), (Working, 1), "a new turn");
            assert_eq!(draw(TURN, &draft), (Working, 1), "a draft over a live turn");
            assert_eq!(draw(after_turn, &empty), (Done, 2), "its end");
        }
    }

    /// Codex reports `working` over OSC 7501 while it starts, then `idle`. The agent's own word
    /// goes through the same launch as its screen: shown as it is, but no run finished.
    #[test]
    fn an_agents_own_working_report_at_launch_is_not_a_run() {
        use protocol::AgentState::{Idle, Working};
        let mut server = SessionServer::new_named("dev");
        pane_with_agent(&mut server, 7);
        server.panes.get_mut(&7).unwrap().agent.launch = Some(Default::default());
        let print = |server: &mut SessionServer, state: &str| {
            let screen = server.panes.get_mut(&7).unwrap().screen_mut();
            screen.set_program_status_enabled(true);
            screen.process_bytes(format!("\x1b]7501;state={state}:app=claude-code\x07").as_bytes());
            server.sync_pane_runtime(None, 7, 1);
            protocol::agent_signature(&server.panes[&7].runtime)[0].2
        };
        let completions = |server: &SessionServer| server.agent_records(None, 7)[0].completions;

        assert_eq!(print(&mut server, "working"), Working);
        assert_eq!(server.panes[&7].runtime.work_started_at, None);
        assert_eq!(print(&mut server, "idle"), Idle);
        assert_eq!(completions(&server), 0);

        print(&mut server, "working");
        print(&mut server, "idle");
        assert_eq!(completions(&server), 1, "after the launch, work is a run");
    }

    /// A launching agent's loading reads as working, and a prompt is the work it is waiting for:
    /// neither a plain prompt nor one asking for its result is refused for it.
    #[test]
    fn a_prompt_to_a_launching_agent_is_not_refused_as_working() {
        for (launching, result, refused) in [
            (true, false, false),
            (true, true, false),
            (false, true, true),
        ] {
            let mut server = SessionServer::new_named("dev");
            pane_with_agent(&mut server, 7);
            let pane = server.panes.get_mut(&7).unwrap();
            pane.runtime.detected_agent = Some(protocol::DetectedAgent {
                blocker: None,
                agent: protocol::AgentIdentity::new("claude", "Claude Code").into(),
                state: protocol::DetectedAgentState::Working,
            });
            pane.agent.launch = launching.then(Default::default);
            let response = server
                .register_agent_prompt(
                    1,
                    SessionAgentPrompt {
                        result,
                        target: AgentTarget::Pane(7),
                        prompt: "fix the tests",
                        wait: result.then_some(crate::control::AgentWaitCondition::Turn),
                        timeout_ms: Some(1000),
                        capture: None,
                        allow_working: false,
                    },
                    ReplyTo::Headless {
                        capabilities: protocol::Capabilities::default(),
                        effective_protocol: PROTOCOL_VERSION,
                        permission: crate::session::protocol::Permission::View,
                    },
                )
                .unwrap();
            assert_eq!(
                response.code == Some(ControlErrorCode::Conflict),
                refused,
                "launching {launching}, result {result}: {response:?}"
            );
        }
    }

    /// A hook report refused for naming another agent says nothing about the launch, whose loading
    /// still finishes no run.
    #[test]
    fn a_refused_working_report_does_not_end_a_launch() {
        let mut server = SessionServer::new_named("dev");
        pane_with_agent(&mut server, 7);
        server.panes.get_mut(&7).unwrap().agent.launch = Some(Default::default());
        let refused = server.apply_agent_integration(
            None,
            7,
            1,
            super::super::runtime::AgentIntegrationUpdate {
                response: None,
                agent: Some("codex".into()),
                integration: "hook-a".into(),
                state: Some(protocol::AgentState::Working),
                reason: None,
                native_session: None,
                unless_quiet: None,
                ended: false,
                seq: 1,
            },
        );
        assert!(refused.is_err());
        assert!(server.panes[&7].agent.launch.is_some());
    }

    /// A hook that owns the pane drives the conversation on screen through a turn, and the rows go
    /// while it is blocked. The hook's report finishing the turn still finishes that run.
    #[test]
    fn a_hooked_turn_withdrawn_while_blocked_still_finishes() {
        use protocol::AgentState::{Blocked, Idle, Working};
        let mut server = SessionServer::new_named("dev");
        pane_with_agent(&mut server, 7);
        let row = protocol::PublishedRow {
            publisher: "1/sessions".into(),
            kind: protocol::PublisherKind::Agent,
            id: "a".into(),
            title: "a".into(),
            status: "idle".into(),
            reason: None,
            active: true,
            work_started_at: None,
            cwd: None,
            project: None,
            native_session: Some("conversation-a".into()),
            live_session: None,
            reported: false,
        };
        super::super::runtime::publish_rows_for_test(server.panes.get_mut(&7).unwrap(), vec![row]);
        let report = |server: &mut SessionServer, state, seq| {
            let update = super::super::runtime::AgentIntegrationUpdate {
                response: None,
                agent: Some("claude".into()),
                integration: "hook-a".into(),
                state: Some(state),
                reason: None,
                native_session: Some("conversation-a".into()),
                unless_quiet: None,
                ended: false,
                seq,
            };
            server.apply_agent_integration(None, 7, 1, update).unwrap();
        };
        report(&mut server, Working, 1);
        report(&mut server, Blocked, 2);
        super::super::runtime::publish_rows_for_test(server.panes.get_mut(&7).unwrap(), Vec::new());
        report(&mut server, Idle, 3);
        let finished: u64 = server
            .agent_records(None, 7)
            .iter()
            .map(|record| record.completions)
            .sum();
        assert_eq!(finished, 1);
    }

    /// The hook owns one conversation while the publisher shows another of the same agent. That
    /// other conversation's turn, withdrawn mid-turn, is not the hook's to finish.
    #[test]
    fn a_withdrawn_turn_is_not_handed_to_another_conversations_hook() {
        use protocol::AgentState::Idle;
        let mut server = SessionServer::new_named("dev");
        pane_with_agent(&mut server, 7);
        let row = |id: &str, status: &str, active| protocol::PublishedRow {
            publisher: "1/sessions".into(),
            kind: protocol::PublisherKind::Agent,
            id: id.into(),
            title: id.into(),
            status: status.into(),
            reason: None,
            active,
            work_started_at: None,
            cwd: None,
            project: None,
            native_session: Some(format!("conversation-{id}")),
            live_session: None,
            reported: false,
        };
        let rows = |server: &mut SessionServer, rows| {
            super::super::runtime::publish_rows_for_test(server.panes.get_mut(&7).unwrap(), rows);
        };
        let report = |server: &mut SessionServer, seq| {
            let update = super::super::runtime::AgentIntegrationUpdate {
                response: None,
                agent: Some("claude".into()),
                integration: "hook-a".into(),
                state: Some(Idle),
                reason: None,
                native_session: Some("conversation-a".into()),
                unless_quiet: None,
                ended: false,
                seq,
            };
            server.apply_agent_integration(None, 7, 1, update).unwrap();
        };
        rows(
            &mut server,
            vec![row("a", "idle", false), row("b", "idle", true)],
        );
        report(&mut server, 1);
        rows(
            &mut server,
            vec![row("a", "idle", false), row("b", "working", true)],
        );
        rows(
            &mut server,
            vec![row("a", "idle", false), row("b", "blocked", true)],
        );
        rows(&mut server, Vec::new());
        report(&mut server, 2);
        let finished: u64 = server
            .agent_records(None, 7)
            .iter()
            .map(|record| record.completions)
            .sum();
        assert_eq!(finished, 0);
    }

    /// The agent's own report is bound to the conversation on screen at the last poll. Rows that
    /// switch conversations and are withdrawn before the next one leave it naming the old one,
    /// which did not run the new one's turn.
    #[test]
    fn a_withdrawn_turn_is_not_handed_to_a_report_bound_to_another_conversation() {
        let mut server = SessionServer::new_named("dev");
        pane_with_agent(&mut server, 7);
        let row = |id: &str, status: &str, active| protocol::PublishedRow {
            publisher: "1/sessions".into(),
            kind: protocol::PublisherKind::Agent,
            id: id.into(),
            title: id.into(),
            status: status.into(),
            reason: None,
            active,
            work_started_at: None,
            cwd: None,
            project: None,
            native_session: Some(format!("conversation-{id}")),
            live_session: None,
            reported: false,
        };
        let rows = |server: &mut SessionServer, rows| {
            super::super::runtime::publish_rows_for_test(server.panes.get_mut(&7).unwrap(), rows);
        };
        rows(
            &mut server,
            vec![row("a", "idle", true), row("b", "idle", false)],
        );
        let screen = server.panes.get_mut(&7).unwrap().screen_mut();
        screen.set_program_status_enabled(true);
        screen.process_bytes(b"\x1b]7501;state=idle:app=claude-code\x07");
        server.sync_pane_runtime(None, 7, 1);
        assert_eq!(
            server.panes[&7]
                .runtime
                .integration
                .as_ref()
                .and_then(|report| report.native_session.as_deref()),
            Some("conversation-a")
        );

        rows(
            &mut server,
            vec![row("a", "idle", false), row("b", "working", true)],
        );
        rows(
            &mut server,
            vec![row("a", "idle", false), row("b", "blocked", true)],
        );
        rows(&mut server, Vec::new());
        let finished: u64 = server
            .agent_records(None, 7)
            .iter()
            .map(|record| record.completions)
            .sum();
        assert_eq!(finished, 0);
    }

    /// A terminal keeps an agent's `error` after it exits. The next agent launched in the pane has
    /// not said anything yet, and is a new incarnation, not the one that failed.
    #[test]
    fn an_agent_launched_after_another_does_not_inherit_its_program_status() {
        let mut server = SessionServer::new_named("dev");
        pane_with_agent(&mut server, 7);
        let print = |server: &mut SessionServer, bytes: &[u8]| {
            let screen = server.panes.get_mut(&7).unwrap().screen_mut();
            screen.set_program_status_enabled(true);
            screen.process_bytes(bytes);
            server.sync_pane_runtime(None, 7, 1);
        };
        let state = |server: &SessionServer| {
            let runtime = &server.panes[&7].runtime;
            (
                protocol::agent_signature(runtime)[0].2,
                runtime
                    .integration
                    .as_deref()
                    .map(|report| report.reference.incarnation),
            )
        };
        print(&mut server, b"\x1b]7501;state=error:app=claude-code\x07");
        let (failed, first) = state(&server);
        assert_eq!(failed, protocol::AgentState::Error);

        server.panes.get_mut(&7).unwrap().agent.launches += 1;
        server.sync_pane_runtime(None, 7, 1);
        assert_eq!(state(&server), (protocol::AgentState::Idle, None));

        print(&mut server, b"\x1b]7501;state=working:app=claude-code\x07");
        let (working, second) = state(&server);
        assert_eq!(working, protocol::AgentState::Working);
        assert_ne!(first, second, "a relaunch is a new incarnation");
    }

    /// An agent relaunched in the pane is a new incarnation even when the run before it never
    /// reported over OSC 7501, and the new one reports before the server has seen it start.
    #[test]
    fn a_relaunched_agent_reporting_at_once_is_a_new_incarnation() {
        let mut server = SessionServer::new_named("dev");
        pane_with_agent(&mut server, 7);
        let incarnation =
            |server: &SessionServer| server.agent_records(None, 7)[0].reference.incarnation;
        let before = incarnation(&server);

        let pane = server.panes.get_mut(&7).unwrap();
        pane.agent.launches += 1;
        pane.screen_mut().set_program_status_enabled(true);
        pane.screen_mut()
            .process_bytes(b"\x1b]7501;state=working:app=claude-code\x07");
        server.sync_pane_runtime(None, 7, 1);

        assert_eq!(
            protocol::agent_signature(&server.panes[&7].runtime)[0].2,
            protocol::AgentState::Working
        );
        assert_ne!(incarnation(&server), before);
    }

    /// A handle names one agent for the life of the session: numbered per kind, and never given
    /// again, so a mention written before an agent exited cannot name the one that replaced it.
    #[test]
    fn agents_get_handles_that_a_replacement_never_reuses() {
        let mut server = SessionServer::new_named("dev");
        pane_with_agent(&mut server, 7);
        pane_with_agent(&mut server, 8);
        server.sync_pane_runtime(None, 7, 1);
        server.sync_pane_runtime(None, 8, 1);
        let handles = |server: &SessionServer| {
            server
                .session_agent_report(AgentListing::Conversations)
                .into_iter()
                .map(|agent| (agent.pane, agent.handle))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            handles(&server),
            [(7, Some("claude-1".into())), (8, Some("claude-2".into()))]
        );

        let pane = server.panes.get_mut(&7).unwrap();
        pane.agent.launches += 1;
        pane.screen_mut().set_program_status_enabled(true);
        pane.screen_mut()
            .process_bytes(b"\x1b]7501;state=working:app=claude-code\x07");
        server.sync_pane_runtime(None, 7, 1);

        assert_eq!(
            handles(&server),
            [(7, Some("claude-3".into())), (8, Some("claude-2".into()))]
        );
    }

    /// A pane with no UI finds its server by instance, then asks by name. A request naming another
    /// instance reached a server that took the name in between, and must not touch its panes.
    #[test]
    fn a_report_from_another_servers_pane_is_refused_and_one_from_its_own_applies() {
        let mut server = SessionServer::new_named("dev");
        pane_with_agent(&mut server, 7);
        let report = |source: protocol::SessionInstanceId| ControlRequest {
            source_session: Some(source),
            ..request(ControlCommand::AgentReport {
                response: None,
                target: Some(7),
                agent: "claude".into(),
                integration: "hook-a".into(),
                state: protocol::AgentState::Working,
                reason: None,
                native_session: None,
                seq: 1,
                unless_quiet: None,
                ended: false,
            })
        };
        let ask = |server: &mut SessionServer, request| {
            server.handle_session_control(
                1,
                "dev".to_string(),
                PROTOCOL_VERSION,
                protocol::MIN_SUPPORTED_PROTOCOL,
                None,
                request,
            )
        };

        let refused = ask(
            &mut server,
            report(protocol::SessionInstanceId::for_test("someone-else")),
        );
        assert!(matches!(
            refused.as_slice(),
            [(Target::Sender, ServerMessage::Error { code, .. })] if code == "instance-mismatch"
        ));
        assert!(server.panes[&7].runtime.integration.is_none());

        let own = server.instance_id().clone();
        let applied = ask(&mut server, report(own));
        assert!(matches!(
            applied.first(),
            Some((Target::Sender, ServerMessage::SessionControlResult { response, .. }))
                if response.ok
        ));
        assert_eq!(
            server.panes[&7].runtime.integration.as_ref().unwrap().state,
            protocol::AgentState::Working
        );

        // Nobody was attached when it arrived. The server keeps the report on the pane, so a
        // window that attaches afterwards is told it rather than having missed a broadcast.
        let (late, _stream) = super::super::tests::add_client(&mut server);
        server.handle_message(
            late,
            ClientMessage::Attach {
                capabilities: None,
                session: "dev".into(),
                protocol_version: PROTOCOL_VERSION,
                min_protocol_version: PROTOCOL_VERSION,
                label: "late".into(),
                read_only: false,
                shares_filesystem: true,
                expected_server_nonce: None,
                handoff_token: None,
                window: None,
            },
        );
        let attached = super::super::tests::attached_reply(&server, late);
        let reported = match &attached {
            ServerMessage::Attached { panes, .. } => panes
                .iter()
                .find(|meta| meta.pane_id == 7)
                .and_then(|meta| meta.runtime.integration.as_ref())
                .map(|report| report.state),
            _ => None,
        };
        assert_eq!(reported, Some(protocol::AgentState::Working));
    }

    #[test]
    fn a_session_query_names_the_server_instance_a_pane_was_told() {
        let mut server = SessionServer::new_named("dev");
        let answer = server.handle_query("dev".into(), PROTOCOL_VERSION, PROTOCOL_VERSION, None);
        assert!(matches!(
            answer.as_slice(),
            [(Target::Sender, ServerMessage::SessionInfo { instance: Some(instance), .. })]
                if instance == server.instance_id()
        ));
    }

    #[test]
    fn a_headless_request_from_an_incompatible_build_is_refused_at_the_handshake() {
        const { assert!(protocol::MIN_SUPPORTED_PROTOCOL > 34) };
        let mut server = SessionServer::new_named("dev");
        let messages = server.handle_session_control(
            1,
            "dev".to_string(),
            34,
            34,
            None,
            request(ControlCommand::Context),
        );
        assert!(matches!(
            messages.as_slice(),
            [(Target::Sender, ServerMessage::Error { code, .. })] if code == crate::session::protocol::PROTOCOL_MISMATCH_ERROR_CODE
        ));
    }

    #[test]
    fn follow_ups_use_the_session_definition() {
        let mut server = SessionServer::new_named("dev");
        pane_with_agent(&mut server, 7);
        assert_eq!(server.agent_summaries()[0].follow_ups, Some(true));
        server.settings.agents = super::super::tests::catalog_from(
            r#"[[agents]]
            id = "claude"
            match = { names = ["claude"] }
            follow_ups = false"#,
        );
        let (listed, _) = control(&mut server, ControlCommand::AgentsList);
        assert_eq!(listed.data.unwrap()[0]["follow_ups"], false);
        assert_eq!(
            server.pane_metadata(None, 7).unwrap().agents[0].follow_ups,
            Some(false)
        );
        assert_eq!(server.agent_summaries()[0].follow_ups, Some(false));
    }

    /// A script that was not watching still learns a run ended, from the session endpoint alone.
    #[test]
    fn agent_list_and_get_count_the_runs_an_agent_finished() {
        let mut server = SessionServer::new_named("dev");
        pane_with_agent(&mut server, 7);
        let (listed, _) = control(&mut server, ControlCommand::AgentsList);
        let agents: Vec<AgentInfo> = serde_json::from_value(listed.data.unwrap()).unwrap();
        assert_eq!(agents.len(), 1);
        assert_eq!(agents[0].pane, 7);
        assert_eq!(agents[0].state, protocol::AgentState::Idle);
        assert_eq!(agents[0].completions, 0);
        let (got, _) = control(
            &mut server,
            ControlCommand::AgentGet {
                target: AgentTarget::Ref(agents[0].reference.clone()),
            },
        );
        let got: AgentInfo = serde_json::from_value(got.data.unwrap()).unwrap();
        assert_eq!(got, agents[0]);

        let pane = server.panes.get_mut(&7).unwrap();
        for state in [
            protocol::DetectedAgentState::Working,
            protocol::DetectedAgentState::Idle,
        ] {
            let before = pane.agent.agent_states(&pane.runtime);
            pane.runtime.detected_agent = Some(protocol::DetectedAgent {
                blocker: None,
                agent: protocol::AgentIdentity::new("claude", "Claude Code").into(),
                state,
            });
            pane.agent.observe(before, &pane.runtime);
        }

        let (listed, _) = control(&mut server, ControlCommand::AgentsList);
        let agents: Vec<AgentInfo> = serde_json::from_value(listed.data.unwrap()).unwrap();
        assert_eq!(agents[0].completions, 1);
        let (got, _) = control(
            &mut server,
            ControlCommand::AgentGet {
                target: AgentTarget::Ref(agents[0].reference.clone()),
            },
        );
        let got: AgentInfo = serde_json::from_value(got.data.unwrap()).unwrap();
        assert_eq!(got.completions, 1);
        assert_eq!(got.seen, Some(0));
    }

    /// Headless `agents seen` tracks noticed runs with no clients attached, supports `--runs N`
    /// without hiding later finishes, clamps and stays monotonic/idempotent, rejects stale refs,
    /// and leaves raw `state` and `agents wait --until done` unchanged.
    #[test]
    fn agent_seen_tracks_runs_clamps_is_idempotent_and_rejects_stale_refs() {
        let mut server = SessionServer::new_named("dev");
        pane_with_agent(&mut server, 7);

        let finish_run = |server: &mut SessionServer, end_state: protocol::AgentState| {
            let pane = server.panes.get_mut(&7).unwrap();
            for state in [protocol::AgentState::Working, end_state] {
                let before = pane.agent.agent_states(&pane.runtime);
                pane.runtime.status = Some(protocol::PaneStatus {
                    value: state.as_str().to_string(),
                    reason: None,
                    set_at: 1,
                });
                pane.agent.observe(before, &pane.runtime);
            }
        };

        finish_run(&mut server, protocol::AgentState::Done);
        finish_run(&mut server, protocol::AgentState::Done);

        let (listed, _) = control(&mut server, ControlCommand::AgentsList);
        let agents: Vec<AgentInfo> = serde_json::from_value(listed.data.unwrap()).unwrap();
        let reference = agents[0].reference.clone();
        assert_eq!(agents[0].state, protocol::AgentState::Done);
        assert_eq!(agents[0].completions, 2);
        assert_eq!(agents[0].answered, 0);
        assert_eq!(agents[0].seen, Some(0));

        // `--runs 1` marks only the first run, leaving run #2 unseen.
        let (seen1, broadcasts) = control(
            &mut server,
            ControlCommand::AgentSeen {
                target: AgentTarget::Ref(reference.clone()),
                runs: Some(1),
            },
        );
        assert!(seen1.ok);
        let result: crate::control::AgentSeenResult =
            serde_json::from_value(seen1.data.unwrap()).unwrap();
        assert_eq!(result.seen, 1);
        assert_eq!(result.noticed, 2);
        assert_eq!(broadcasts.len(), 1);

        // Idempotent repeat does not broadcast again.
        let (repeat, broadcasts) = control(
            &mut server,
            ControlCommand::AgentSeen {
                target: AgentTarget::Pane(7),
                runs: Some(1),
            },
        );
        assert!(repeat.ok);
        assert!(broadcasts.is_empty());

        // Clamped to noticed count, and monotonic when called with a lower `--runs`.
        let (clamped, broadcasts) = control(
            &mut server,
            ControlCommand::AgentSeen {
                target: AgentTarget::Pane(7),
                runs: Some(99),
            },
        );
        let result: crate::control::AgentSeenResult =
            serde_json::from_value(clamped.data.unwrap()).unwrap();
        assert_eq!(result.seen, 2);
        assert_eq!(result.noticed, 2);
        assert_eq!(broadcasts.len(), 1);

        let (lower, broadcasts) = control(
            &mut server,
            ControlCommand::AgentSeen {
                target: AgentTarget::Pane(7),
                runs: Some(1),
            },
        );
        let result: crate::control::AgentSeenResult =
            serde_json::from_value(lower.data.unwrap()).unwrap();
        assert_eq!(result.seen, 2);
        assert!(broadcasts.is_empty());

        // Raw `state` stays `Done` after marking seen, and `agents wait --until done` still
        // resolves immediately on the raw state.
        let (got, _) = control(
            &mut server,
            ControlCommand::AgentGet {
                target: AgentTarget::Ref(reference.clone()),
            },
        );
        let got: AgentInfo = serde_json::from_value(got.data.unwrap()).unwrap();
        assert_eq!(got.state, protocol::AgentState::Done);
        assert_eq!(got.seen, Some(2));
        let (wait_reply, _) = control(
            &mut server,
            ControlCommand::AgentWait {
                target: AgentTarget::Ref(reference.clone()),
                until: crate::control::AgentWaitCondition::Done,
                timeout_ms: Some(1000),
            },
        );
        assert!(wait_reply.ok);
        let waited: crate::control::AgentWaitResult =
            serde_json::from_value(wait_reply.data.unwrap()).unwrap();
        assert_eq!(
            waited.agent.map(|agent| agent.state),
            Some(protocol::AgentState::Done)
        );

        // A later finish stays unseen until marked with no `--runs` cap.
        finish_run(&mut server, protocol::AgentState::Done);
        let (got, _) = control(
            &mut server,
            ControlCommand::AgentGet {
                target: AgentTarget::Ref(reference.clone()),
            },
        );
        let got: AgentInfo = serde_json::from_value(got.data.unwrap()).unwrap();
        assert_eq!(got.completions, 3);
        assert_eq!(got.seen, Some(2));

        let (all, _) = control(
            &mut server,
            ControlCommand::AgentSeen {
                target: AgentTarget::Ref(reference.clone()),
                runs: None,
            },
        );
        let result: crate::control::AgentSeenResult =
            serde_json::from_value(all.data.unwrap()).unwrap();
        assert_eq!(result.seen, 3);
        assert_eq!(result.noticed, 3);

        // Stale refs fail with the same error codes as other `agents` commands.
        let mut wrong_session = reference.clone();
        wrong_session.pane.session_instance = protocol::SessionInstanceId::for_test("other");
        let (err, _) = control(
            &mut server,
            ControlCommand::AgentSeen {
                target: AgentTarget::Ref(wrong_session),
                runs: None,
            },
        );
        assert_eq!(err.code, Some(ControlErrorCode::StaleReference));

        let mut wrong_gen = reference.clone();
        wrong_gen.pane.generation += 1;
        let (err, _) = control(
            &mut server,
            ControlCommand::AgentSeen {
                target: AgentTarget::Ref(wrong_gen),
                runs: None,
            },
        );
        assert_eq!(err.code, Some(ControlErrorCode::StaleReference));

        let mut wrong_incarnation = reference.clone();
        wrong_incarnation.incarnation += 1;
        let (err, _) = control(
            &mut server,
            ControlCommand::AgentSeen {
                target: AgentTarget::Ref(wrong_incarnation),
                runs: None,
            },
        );
        assert_eq!(err.code, Some(ControlErrorCode::AgentReplaced));
    }

    fn published(
        publisher: &str,
        kind: protocol::PublisherKind,
        id: &str,
    ) -> protocol::PublishedRow {
        protocol::PublishedRow {
            live_session: None,
            reported: false,
            publisher: publisher.into(),
            kind,
            id: id.into(),
            title: format!("{id} title"),
            status: "working".into(),
            reason: None,
            active: true,
            work_started_at: None,
            cwd: None,
            project: None,
            native_session: Some(format!("native-{id}")),
        }
    }

    fn listed_agents(server: &mut SessionServer) -> Vec<AgentInfo> {
        let (listed, _) = control(server, ControlCommand::AgentsList);
        serde_json::from_value(listed.data.unwrap()).unwrap()
    }

    /// A generic PR publisher beside a detected Codex: the PR rows are activities. Only Codex is
    /// listed, waited on, and prompted, and no PR row carries Codex's identity.
    #[test]
    fn a_generic_publisher_beside_a_detected_agent_is_not_an_agent() {
        let mut server = SessionServer::new_named("dev");
        pane_with_agent(&mut server, 7);
        let pane = server.panes.get_mut(&7).unwrap();
        pane.runtime.detected_agent = Some(protocol::DetectedAgent {
            blocker: None,
            agent: protocol::AgentIdentity::new("codex", "Codex").into(),
            state: protocol::DetectedAgentState::Idle,
        });
        pane.runtime.rows = vec![
            published("publish:prs", protocol::PublisherKind::Activity, "pr-1"),
            published("publish:prs", protocol::PublisherKind::Activity, "pr-2"),
        ];
        pane.agent.sync_references(&pane.runtime);

        let agents = listed_agents(&mut server);
        assert_eq!(agents.len(), 1, "only Codex is an agent: {agents:?}");
        assert_eq!(agents[0].agent, "codex");
        assert_eq!(agents[0].reference.slot, None);
        assert_eq!(
            agents[0].state,
            protocol::AgentState::Idle,
            "PR rows do not drive Codex"
        );

        // A pane target resolves to Codex alone, so waits and prompts reach it unambiguously.
        let (waited, _) = control(
            &mut server,
            ControlCommand::AgentWait {
                target: AgentTarget::Pane(7),
                until: crate::control::AgentWaitCondition::Quiescent,
                timeout_ms: None,
            },
        );
        assert!(waited.ok, "{waited:?}");
        // The PR rows are working, but they are not agents: nothing keeps the host awake.
        assert!(!server.any_agent_working());
    }

    /// An agent with no screen detection behind it, known only through an agent publisher, is
    /// listed and can be waited on.
    #[test]
    fn an_api_only_agent_publisher_is_listed_and_waitable() {
        let mut server = SessionServer::new_named("dev");
        let mut pane = super::super::tests::test_pane(1);
        pane.runtime.rows = vec![protocol::PublishedRow {
            status: "idle".into(),
            ..published("remote-agent", protocol::PublisherKind::Agent, "run-1")
        }];
        pane.agent.sync_references(&pane.runtime);
        server.panes.insert(7, pane);

        let agents = listed_agents(&mut server);
        assert_eq!(agents.len(), 1);
        assert_eq!(
            agents[0].reference.slot,
            Some(protocol::RowKey::new("remote-agent", "run-1"))
        );
        assert_eq!(agents[0].native_session.as_deref(), Some("native-run-1"));
        let (waited, _) = control(
            &mut server,
            ControlCommand::AgentWait {
                target: AgentTarget::Ref(agents[0].reference.clone()),
                until: crate::control::AgentWaitCondition::Idle,
                timeout_ms: None,
            },
        );
        assert!(waited.ok, "{waited:?}");

        let pane = server.panes.get_mut(&7).unwrap();
        pane.runtime.rows[0].status = "working".into();
        assert!(server.any_agent_working());
    }

    #[test]
    fn published_aliases_stay_waitable_and_keep_responses_when_hidden_from_discovery() {
        use crate::control::{
            AgentResponseFidelity, AgentResponsePayload, AgentResponseSource,
            PublishedAgentResponse,
        };

        let mut server = SessionServer::new_named("dev");
        server.panes.insert(7, super::super::tests::test_pane(1));
        let kind = protocol::PublisherKind::Agent;
        let publisher = "0/publish:test";
        let old = protocol::PublishedRow {
            native_session: Some("native-current".into()),
            active: false,
            status: "idle".into(),
            ..published(publisher, kind, "old")
        };
        let current = published(publisher, kind, "current");
        let separate = protocol::PublishedRow {
            title: current.title.clone(),
            active: false,
            ..published(publisher, kind, "separate")
        };
        let mut rows = vec![old, current, separate];
        let publish = |server: &mut SessionServer, rows, responses| {
            server
                .apply_pane_rows(
                    0,
                    None,
                    7,
                    1,
                    super::runtime::PanePublisher {
                        id: publisher.into(),
                        epoch: 1,
                        kind,
                        responses,
                    },
                    rows,
                )
                .unwrap();
        };
        publish(&mut server, rows.clone(), Vec::new());

        let agents = listed_agents(&mut server);
        let slots: Vec<_> = agents
            .iter()
            .map(|agent| agent.reference.slot.as_ref().unwrap().id.as_str())
            .collect();
        assert_eq!(slots, ["current", "separate"]);
        let saved = AgentTarget::Ref(agents[0].reference.clone());

        rows[0].active = true;
        rows[1].active = false;
        rows[1].status = "done".into();
        publish(
            &mut server,
            rows,
            vec![PublishedAgentResponse {
                id: "current".into(),
                seq: 1,
                response: AgentResponsePayload {
                    read_requests: Vec::new(),
                    text: "Result from the saved slot".into(),
                    turn_id: None,
                    source: AgentResponseSource::NativeApi,
                    fidelity: AgentResponseFidelity::Semantic,
                    complete: true,
                    truncated: false,
                },
            }],
        );

        let agents = listed_agents(&mut server);
        let slots: Vec<_> = agents
            .iter()
            .map(|agent| agent.reference.slot.as_ref().unwrap().id.as_str())
            .collect();
        assert_eq!(slots, ["old", "separate"]);
        let (waited, _) = control(
            &mut server,
            ControlCommand::AgentWait {
                target: saved.clone(),
                until: crate::control::AgentWaitCondition::Done,
                timeout_ms: Some(100),
            },
        );
        assert!(waited.ok, "{waited:?}");
        let (response, _) = control(&mut server, ControlCommand::AgentResponse { target: saved });
        assert_eq!(response.data.unwrap()["text"], "Result from the saved slot");
    }

    /// A generic `rozi publish` and a plain `rozi status` in a pane nothing detected are
    /// activities: not listed, not targetable by a prompt, and never keeping the host awake.
    #[test]
    fn a_status_and_a_generic_publisher_are_never_agents() {
        let mut server = SessionServer::new_named("dev");
        let mut pane = super::super::tests::test_pane(1);
        pane.runtime.status = Some(protocol::PaneStatus {
            value: "working".into(),
            reason: Some("cargo build".into()),
            set_at: 1,
        });
        pane.runtime.rows = vec![published(
            "publish:default",
            protocol::PublisherKind::Activity,
            "build",
        )];
        pane.agent.sync_references(&pane.runtime);
        server.panes.insert(7, pane);

        assert!(listed_agents(&mut server).is_empty());
        assert!(server.agent_summaries().is_empty());
        assert!(!server.any_agent_working());
        let refused = server
            .register_agent_prompt(
                1,
                SessionAgentPrompt {
                    result: false,
                    target: AgentTarget::Pane(7),
                    prompt: "hello",
                    wait: None,
                    timeout_ms: None,
                    capture: None,
                    allow_working: true,
                },
                ReplyTo::Headless {
                    capabilities: protocol::Capabilities::default(),
                    effective_protocol: PROTOCOL_VERSION,
                    permission: crate::session::protocol::Permission::View,
                },
            )
            .unwrap();
        assert_eq!(refused.code, Some(ControlErrorCode::AgentGone));
    }

    #[test]
    fn published_slot_input_requires_the_active_activity() {
        let mut server = SessionServer::new_named("dev");
        pane_with_agent(&mut server, 7);
        let pane = server.panes.get_mut(&7).unwrap();
        pane.runtime.rows = vec![
            protocol::PublishedRow {
                publisher: "sessions".into(),
                kind: crate::session::protocol::PublisherKind::Agent,
                live_session: None,
                reported: false,
                id: "visible".into(),
                title: "Visible".into(),
                status: "idle".into(),
                reason: None,
                active: true,
                work_started_at: None,
                cwd: None,
                project: None,
                native_session: None,
            },
            protocol::PublishedRow {
                publisher: "sessions".into(),
                kind: crate::session::protocol::PublisherKind::Agent,
                live_session: None,
                reported: false,
                id: "hidden".into(),
                title: "Hidden".into(),
                status: "working".into(),
                reason: None,
                active: false,
                work_started_at: None,
                cwd: None,
                project: None,
                native_session: None,
            },
        ];
        pane.agent.sync_references(&pane.runtime);
        let agents = server.session_agent_report(AgentListing::Conversations);
        let visible = &agents
            .iter()
            .find(|agent| {
                agent.reference.slot.as_ref().map(|slot| slot.id.as_str()) == Some("visible")
            })
            .unwrap()
            .reference;
        let hidden = &agents
            .iter()
            .find(|agent| {
                agent.reference.slot.as_ref().map(|slot| slot.id.as_str()) == Some("hidden")
            })
            .unwrap()
            .reference;

        assert!(server.validate_agent_input_reference(visible).is_ok());
        assert_eq!(
            server
                .validate_agent_input_reference(hidden)
                .unwrap_err()
                .code,
            Some(ControlErrorCode::Conflict)
        );
        assert!(
            server
                .session_agent_get(AgentTarget::Ref(hidden.clone()))
                .ok
        );
    }

    #[test]
    fn agent_prompt_pastes_multiline_text_and_sends_enter_outside_the_paste() {
        let mut server = SessionServer::new_named("prompt");
        pane_with_screen(&mut server, 7, b"\x1b[?2004h");
        let input = server.session_prompt_input(7, "one\ntwo").unwrap();
        assert_eq!(input.paste, b"\x1b[200~one\ntwo\x1b[201~");
        assert_eq!(input.enter, b"\r");
        // A child that did not enable paste framing must receive plain input.
        server
            .panes
            .get_mut(&7)
            .unwrap()
            .screen_mut()
            .process_bytes(b"\x1b[?2004l");
        assert_eq!(
            server.session_prompt_input(7, "hello").unwrap().paste,
            b"hello"
        );
    }

    #[test]
    fn atomic_prompt_refuses_blocked_agents_and_working_result_requests() {
        for (state, blocker, result, allow_working, expected) in [
            (
                protocol::DetectedAgentState::Blocked,
                None,
                false,
                false,
                ControlErrorCode::AgentBlocked,
            ),
            (
                protocol::DetectedAgentState::Working,
                None,
                true,
                true,
                ControlErrorCode::Conflict,
            ),
            // A usage limit excuses the `blocked` it causes, not work under way beside it.
            (
                protocol::DetectedAgentState::Working,
                Some(protocol::AgentBlocker::USAGE_LIMIT),
                false,
                false,
                ControlErrorCode::Conflict,
            ),
        ] {
            let mut server = SessionServer::new_named("dev");
            pane_with_agent(&mut server, 7);
            server.panes.get_mut(&7).unwrap().runtime.detected_agent =
                Some(protocol::DetectedAgent {
                    blocker: blocker.map(|kind| {
                        protocol::AgentBlocker {
                            kind: kind.into(),
                            reset: None,
                        }
                        .into()
                    }),
                    agent: protocol::AgentIdentity::new("claude", "Claude Code").into(),
                    state,
                });
            let response = server
                .register_agent_prompt(
                    1,
                    SessionAgentPrompt {
                        result,
                        target: AgentTarget::Pane(7),
                        prompt: "approve this",
                        wait: result.then_some(crate::control::AgentWaitCondition::Turn),
                        timeout_ms: Some(1000),
                        capture: None,
                        allow_working,
                    },
                    ReplyTo::Headless {
                        capabilities: protocol::Capabilities::default(),
                        effective_protocol: PROTOCOL_VERSION,
                        permission: crate::session::protocol::Permission::View,
                    },
                )
                .unwrap();
            assert_eq!(response.code, Some(expected));
            assert!(server.agent_waits.is_empty());
        }
    }

    #[test]
    fn integration_reports_and_releases_are_sequence_fenced() {
        let mut server = SessionServer::new_named("dev");
        pane_with_agent(&mut server, 7);
        {
            let pane = server.panes.get_mut(&7).unwrap();
            pane.runtime.rows.push(protocol::PublishedRow {
                publisher: "sessions".into(),
                kind: crate::session::protocol::PublisherKind::Agent,
                live_session: None,
                reported: false,
                id: "old-session".into(),
                title: "Old session".into(),
                status: "working".into(),
                reason: None,
                active: true,
                work_started_at: None,
                cwd: None,
                project: None,
                native_session: None,
            });
            pane.agent.sync_references(&pane.runtime);
        }
        let (accepted, _) = control(
            &mut server,
            ControlCommand::AgentReport {
                response: None,
                target: Some(7),
                agent: "claude".into(),
                integration: "hook-a".into(),
                state: protocol::AgentState::Idle,
                reason: Some("ready".into()),
                native_session: Some("native-123".into()),
                seq: 13,
                unless_quiet: None,
                ended: false,
            },
        );
        assert!(accepted.ok);
        let bound = server.panes[&7].runtime.integration.as_ref().unwrap();
        assert_eq!(bound.identity.id, "claude");
        assert!(bound.reference.incarnation > 0);
        assert_eq!(bound.seq, 13);
        // A claim no longer withdraws published rows: they belong to the publisher's stream, and
        // go when it closes. The rest of this test is about the claim alone.
        assert_eq!(server.panes[&7].runtime.rows.len(), 1);
        {
            let pane = server.panes.get_mut(&7).unwrap();
            pane.runtime.rows.clear();
            pane.agent.sync_references(&pane.runtime);
        }

        let (stale, _) = control(
            &mut server,
            ControlCommand::AgentReport {
                response: None,
                target: Some(7),
                agent: "claude".into(),
                integration: "hook-a".into(),
                state: protocol::AgentState::Blocked,
                reason: None,
                native_session: None,
                seq: 12,
                unless_quiet: None,
                ended: false,
            },
        );
        assert_eq!(stale.code, Some(ControlErrorCode::Conflict));
        assert_eq!(
            server.panes[&7].runtime.integration.as_ref().unwrap().state,
            protocol::AgentState::Idle
        );

        assert!(
            control(
                &mut server,
                ControlCommand::AgentRelease {
                    target: Some(7),
                    integration: "hook-a".into(),
                    seq: 14,
                },
            )
            .0
            .ok
        );
        assert!(server.panes[&7].runtime.integration.is_none());

        let (next, _) = control(
            &mut server,
            ControlCommand::AgentReport {
                response: None,
                target: Some(7),
                agent: "claude".into(),
                integration: "hook-b".into(),
                state: protocol::AgentState::Working,
                reason: None,
                native_session: None,
                seq: 1,
                unless_quiet: None,
                ended: false,
            },
        );
        assert!(next.ok, "{next:?}");
        let started = server.panes[&7]
            .runtime
            .work_started_at
            .expect("working integration starts the run clock");
        server.panes.get_mut(&7).unwrap().agent.summary_changed_at = 11;
        let (heartbeat, _) = control(
            &mut server,
            ControlCommand::AgentReport {
                response: None,
                target: Some(7),
                agent: "claude".into(),
                integration: "hook-b".into(),
                state: protocol::AgentState::Working,
                reason: Some("still working".into()),
                native_session: None,
                seq: 2,
                unless_quiet: None,
                ended: false,
            },
        );
        assert!(heartbeat.ok, "{heartbeat:?}");
        assert_eq!(server.panes[&7].agent.summary_changed_at, 11);
        assert_eq!(server.panes[&7].runtime.work_started_at, Some(started));

        server.panes.get_mut(&7).unwrap().agent.summary_changed_at = 0;
        let (blocked, _) = control(
            &mut server,
            ControlCommand::AgentReport {
                response: None,
                target: Some(7),
                agent: "claude".into(),
                integration: "hook-b".into(),
                state: protocol::AgentState::Blocked,
                reason: Some("x".repeat(protocol::PANE_STATUS_REASON_MAX_LEN + 10)),
                native_session: None,
                seq: 3,
                unless_quiet: None,
                ended: false,
            },
        );
        assert!(blocked.ok, "{blocked:?}");
        assert_eq!(server.panes[&7].runtime.work_started_at, Some(started));
        assert_eq!(
            server.panes[&7]
                .runtime
                .integration
                .as_ref()
                .unwrap()
                .reason
                .as_ref()
                .unwrap()
                .chars()
                .count(),
            protocol::PANE_STATUS_REASON_MAX_LEN
        );
        assert!(server.panes[&7].agent.summary_changed_at > 0);

        let (delayed, _) = control(
            &mut server,
            ControlCommand::AgentReport {
                response: None,
                target: Some(7),
                agent: "claude".into(),
                integration: "hook-a".into(),
                state: protocol::AgentState::Working,
                reason: None,
                native_session: None,
                seq: 15,
                unless_quiet: None,
                ended: false,
            },
        );
        assert_eq!(delayed.code, Some(ControlErrorCode::Conflict));
        assert_eq!(
            server.panes[&7]
                .runtime
                .integration
                .as_ref()
                .unwrap()
                .integration,
            "hook-b"
        );
        assert!(
            control(
                &mut server,
                ControlCommand::AgentRelease {
                    target: Some(7),
                    integration: "hook-b".into(),
                    seq: 4,
                },
            )
            .0
            .ok
        );
        assert_eq!(server.panes[&7].runtime.work_started_at, None);
    }

    /// One Claude client runs several conversations: a publisher lists them as rows while the
    /// client's hooks report on the one they follow. Both must hold at once, without the hooks
    /// losing their stale-token and sequence fence.
    /// The pane from the field: a client whose own hooks reported `done` on a conversation that
    /// then moved to a background process under a new id. The publisher keeps the row under the
    /// conversation's first id and names the new one as `live_session`.
    #[test]
    fn a_conversation_moved_to_the_background_reports_through_its_new_process() {
        let mut server = SessionServer::new_named("dev");
        pane_with_agent(&mut server, 7);
        let row =
            |id: &str, status: &str, active: bool, live: Option<&str>| protocol::PublishedRow {
                publisher: "sessions".into(),
                kind: crate::session::protocol::PublisherKind::Agent,
                id: id.into(),
                title: id.into(),
                status: status.into(),
                reason: None,
                active,
                work_started_at: None,
                cwd: None,
                project: None,
                native_session: Some(id.into()),
                live_session: live.map(str::to_string),
                reported: false,
            };
        let publish = |server: &mut SessionServer, mut rows: Vec<protocol::PublishedRow>| {
            let pane = server.panes.get_mut(&7).unwrap();
            super::super::runtime::fold_row_reports(&mut rows, &pane.agent.row_reports);
            pane.runtime.rows = rows;
            pane.agent.sync_references(&pane.runtime);
        };
        let report = |server: &mut SessionServer, token: &str, state, native: &str, seq| {
            control(
                server,
                ControlCommand::AgentReport {
                    response: None,
                    target: Some(7),
                    agent: "claude".into(),
                    integration: token.into(),
                    state,
                    reason: None,
                    native_session: Some(native.into()),
                    seq,
                    unless_quiet: None,
                    ended: false,
                },
            )
            .0
        };
        let state_of = |server: &SessionServer, id: &str| {
            server
                .session_agent_report(AgentListing::Conversations)
                .into_iter()
                .find(|agent| {
                    agent.reference.slot.as_ref().map(|slot| slot.id.as_str()) == Some(id)
                })
                .map(|agent| (agent.state, agent.source))
        };

        assert!(
            report(
                &mut server,
                "client",
                protocol::AgentState::Done,
                "origin",
                1
            )
            .ok
        );
        publish(
            &mut server,
            vec![
                row("origin", "working", true, Some("fork")),
                row("other", "working", false, None),
            ],
        );
        assert_eq!(
            state_of(&server, "origin"),
            Some((
                protocol::AgentState::Working,
                protocol::AgentAuthority::Published
            )),
            "the client's last word on the conversation no longer speaks for it"
        );

        assert!(
            report(
                &mut server,
                "fork-hooks",
                protocol::AgentState::Blocked,
                "fork",
                1
            )
            .ok
        );
        assert_eq!(
            state_of(&server, "origin"),
            Some((
                protocol::AgentState::Blocked,
                protocol::AgentAuthority::Reported
            ))
        );
        // The publisher's next poll does not undo the hooks' fresher word.
        publish(
            &mut server,
            vec![
                row("origin", "working", true, Some("fork")),
                row("other", "working", false, None),
            ],
        );
        assert_eq!(
            state_of(&server, "origin").map(|(state, _)| state),
            Some(protocol::AgentState::Blocked)
        );

        // A pane id names the row on screen, beside a background one.
        let reference = server
            .resolve_agent_wait_target(AgentTarget::Pane(7))
            .expect("the active row");
        assert_eq!(
            reference.slot.as_ref().map(|slot| slot.id.as_str()),
            Some("origin")
        );
        let pane = server
            .session_pane_report()
            .into_iter()
            .find(|pane| pane.id == 7)
            .unwrap();
        assert_eq!(pane.agent_state.as_deref(), Some("blocked"));
        // The pane names the conversation its own client reported, not a background one's.
        assert_eq!(pane.agent_session.as_deref(), Some("origin"));

        // With no row on screen, a pane id is ambiguous.
        publish(
            &mut server,
            vec![
                row("origin", "working", false, Some("fork")),
                row("other", "working", false, None),
            ],
        );
        assert_eq!(
            server
                .resolve_agent_wait_target(AgentTarget::Pane(7))
                .unwrap_err()
                .code,
            Some(ControlErrorCode::TargetRequired)
        );

        // A process that is not the pane's and names no row still cannot claim it.
        let stranger = report(
            &mut server,
            "stranger",
            protocol::AgentState::Working,
            "nowhere",
            1,
        );
        assert_eq!(stranger.code, Some(ControlErrorCode::Conflict));
    }

    #[test]
    fn hook_reports_and_published_session_rows_coexist() {
        let mut server = SessionServer::new_named("dev");
        pane_with_agent(&mut server, 7);
        let session_row = |id: &str, status: &str, active: bool| protocol::PublishedRow {
            publisher: "sessions".into(),
            kind: crate::session::protocol::PublisherKind::Agent,
            live_session: None,
            reported: false,
            id: id.into(),
            title: id.into(),
            status: status.into(),
            reason: None,
            active,
            work_started_at: None,
            // `b` works in its own worktree; `a` in the pane's directory.
            cwd: (id == "b").then(|| "/repo/.claude/worktrees/b".to_string()),
            project: None,
            native_session: Some(format!("native-{id}")),
        };
        let publish = |server: &mut SessionServer, mut rows: Vec<protocol::PublishedRow>| {
            let pane = server.panes.get_mut(&7).unwrap();
            // What `report_pane_rows` does to a snapshot: row reports keep speaking for their rows.
            super::super::runtime::fold_row_reports(&mut rows, &pane.agent.row_reports);
            pane.runtime.rows = rows;
            pane.agent.sync_references(&pane.runtime);
        };
        let report = |server: &mut SessionServer, token: &str, state, native: &str, seq| {
            control(
                server,
                ControlCommand::AgentReport {
                    response: None,
                    target: Some(7),
                    agent: "claude".into(),
                    integration: token.into(),
                    state,
                    reason: None,
                    native_session: Some(native.into()),
                    seq,
                    unless_quiet: None,
                    ended: false,
                },
            )
            .0
        };
        let listed = |server: &SessionServer| {
            server
                .session_agent_report(AgentListing::Conversations)
                .into_iter()
                .map(|agent| {
                    (
                        agent.reference.slot.map(|slot| slot.id).unwrap_or_default(),
                        agent.state,
                        agent.source,
                        agent.native_session,
                    )
                })
                .collect::<Vec<_>>()
        };

        publish(
            &mut server,
            vec![
                session_row("a", "idle", true),
                session_row("b", "done", false),
            ],
        );
        assert!(
            report(
                &mut server,
                "hook-1",
                protocol::AgentState::Working,
                "native-a",
                1
            )
            .ok
        );
        assert_eq!(
            listed(&server),
            vec![
                (
                    "a".into(),
                    protocol::AgentState::Working,
                    protocol::AgentAuthority::Reported,
                    Some("native-a".into())
                ),
                (
                    "b".into(),
                    protocol::AgentState::Done,
                    protocol::AgentAuthority::Published,
                    Some("native-b".into())
                ),
            ]
        );
        // Each occupant reports where it works: its row's own directory, or the pane's.
        assert_eq!(
            server
                .session_agent_report(AgentListing::Conversations)
                .into_iter()
                .map(|agent| agent.cwd)
                .collect::<Vec<_>>(),
            vec![
                Some("/repo".to_string()),
                Some("/repo/.claude/worktrees/b".to_string())
            ]
        );

        // A publisher update keeps the claim, and the claim keeps its fence.
        publish(
            &mut server,
            vec![
                session_row("a", "idle", true),
                session_row("b", "working", false),
            ],
        );
        let stale = report(
            &mut server,
            "hook-1",
            protocol::AgentState::Idle,
            "native-a",
            1,
        );
        assert_eq!(stale.code, Some(ControlErrorCode::Conflict));
        assert!(
            report(
                &mut server,
                "hook-1",
                protocol::AgentState::Blocked,
                "native-a",
                2
            )
            .ok
        );
        assert_eq!(listed(&server)[0].1, protocol::AgentState::Blocked);
        assert_eq!(listed(&server)[1].1, protocol::AgentState::Working);
        // Another process's hooks - a conversation the client runs in the background - cannot own
        // the pane, but speak for the row naming their conversation.
        assert!(
            report(
                &mut server,
                "hook-2",
                protocol::AgentState::Idle,
                "native-b",
                1,
            )
            .ok
        );
        assert_eq!(
            listed(&server)[1],
            (
                "b".into(),
                protocol::AgentState::Idle,
                protocol::AgentAuthority::Reported,
                Some("native-b".into())
            )
        );
        let second_claim = report(
            &mut server,
            "hook-3",
            protocol::AgentState::Working,
            "native-b",
            1,
        );
        assert_eq!(second_claim.code, Some(ControlErrorCode::Conflict));

        // The client switched to `b` and its hooks went quiet: the report about `a` no longer
        // matches any row, so the rows describe the pane, `b` with its own process's report.
        publish(&mut server, vec![session_row("b", "working", true)]);
        assert_eq!(
            listed(&server),
            vec![(
                "b".into(),
                protocol::AgentState::Idle,
                protocol::AgentAuthority::Reported,
                Some("native-b".into())
            )]
        );

        // Releasing the claim leaves the rows; a retired token can never claim again.
        assert!(
            control(
                &mut server,
                ControlCommand::AgentRelease {
                    target: Some(7),
                    integration: "hook-1".into(),
                    seq: 3,
                },
            )
            .0
            .ok
        );
        assert!(server.panes[&7].runtime.integration.is_none());
        assert_eq!(server.panes[&7].runtime.rows.len(), 1);
        let retired = report(
            &mut server,
            "hook-1",
            protocol::AgentState::Idle,
            "native-b",
            4,
        );
        assert_eq!(retired.code, Some(ControlErrorCode::Conflict));

        // Withdrawing the rows hands the pane back to a fresh claim alone.
        publish(&mut server, Vec::new());
        assert!(
            report(
                &mut server,
                "hook-3",
                protocol::AgentState::Working,
                "native-c",
                1
            )
            .ok
        );
        assert_eq!(
            listed(&server),
            vec![(
                String::new(),
                protocol::AgentState::Working,
                protocol::AgentAuthority::Reported,
                Some("native-c".into())
            )]
        );
    }

    #[test]
    fn capture_reads_the_server_screen_without_marking_the_pane_for_re_export() {
        let mut server = SessionServer::new_named("dev");
        pane_with_screen(&mut server, 7, b"hello\r\n");
        let before = server.panes[&7].content_generation;

        let (response, _) = control(
            &mut server,
            ControlCommand::CapturePane {
                target: Some(7),
                scrollback: None,
                render: CaptureRender::Text,
                scale: None,
                wait: None,
                image_pixels: false,
            },
        );
        assert!(response.ok, "{:?}", response.error);
        let data = response.data.expect("capture returns text");
        assert!(
            data["text"]
                .as_str()
                .is_some_and(|text| text.contains("hello")),
            "{data}"
        );
        // Capturing is a read. Bumping `content_generation` would make the next snapshot
        // re-export a pane whose replay bytes did not change.
        assert_eq!(server.panes[&7].content_generation, before);
    }

    #[test]
    fn a_locked_session_refuses_headless_input_and_still_answers_reads() {
        let mut server = SessionServer::new_named("dev");
        pane_with_screen(&mut server, 3, b"idle\r\n");
        server.input_locked = true;

        let (refused, _) = control(
            &mut server,
            ControlCommand::SendText {
                target: Some(3),
                text: "rm -rf /\n".to_string(),
                wait: None,
                capture: None,
                scale: None,
            },
        );
        assert!(!refused.ok);
        assert!(
            refused
                .error
                .unwrap_or_default()
                .contains("has input locked"),
            "a locked session must say why it refused"
        );

        let (listed, _) = control(&mut server, ControlCommand::ListPanes);
        assert!(listed.ok, "a lock stops typing, not looking");
    }

    #[test]
    fn a_headless_spawn_appends_to_the_layout_without_disturbing_the_tiling_tree() {
        let mut server = SessionServer::new_named("dev");
        pane_with_screen(&mut server, 4, b"");
        server.layout = Some(one_pane_layout(4));
        server.layout_rev = 9;
        server.next_generation = 2;

        let (response, broadcasts) = control(
            &mut server,
            ControlCommand::NewPane {
                command: None,
                argv: None,
                local_cwd: None,
                cwd: None,
                title: Some("worker".to_string()),
                keep_open: false,
                focus: false,
                workspace: None,
                size: None,
                target: None,
                split_ratio: None,
                direction: None,
            },
        );
        assert!(response.ok, "{:?}", response.error);
        let id = response.data.expect("spawn data")["id"]
            .as_u64()
            .expect("spawn reports an id") as PaneId;
        assert_eq!(id, 5, "a headless id follows the highest id in use");

        let layout = match broadcasts.as_slice() {
            [
                (_, ServerMessage::PaneMetadata { .. }),
                (
                    Target::Broadcast,
                    ServerMessage::LayoutCommitted {
                        rev,
                        author,
                        layout,
                        live: _,
                    },
                ),
            ] => {
                assert_eq!(*rev, 10);
                assert_eq!(*author, SERVER_LAYOUT_AUTHOR);
                layout.clone()
            }
            other => panic!("expected exactly one layout commit, got {other:?}"),
        };
        let workspace = &layout.workspaces[0];
        assert_eq!(
            workspace
                .panes
                .iter()
                .map(|pane| pane.pane_id)
                .collect::<Vec<_>>(),
            vec![4, 5]
        );
        // The workspace's own tree is left exactly as the controller arranged it; a client places
        // the new leaf through `effective_tile_tree` rather than inheriting a guess made here.
        assert_eq!(workspace.tree, Some(SharedTree::Leaf { pane: 4 }));
        layout.validate().expect("the committed document is valid");
    }

    #[test]
    fn a_headless_spatial_spawn_inherits_its_neighbours_size_and_only_resize_changes_the_grid() {
        use crate::layout::spatial::Place;
        let mut server = SessionServer::new_named("canvas");
        pane_with_screen(&mut server, 4, b"");
        server.next_generation = 2;
        server.layout = Some(one_pane_layout(4));
        let (response, events) = control(
            &mut server,
            ControlCommand::LayoutSet {
                workspace: 1,
                layout: Some(crate::control::ControlLayoutKind::Spatial),
                master_ratio: None,
                tidy: false,
                if_revision: None,
            },
        );
        assert!(response.ok, "{:?}", response.error);
        assert_eq!(events.len(), 1, "switching preserves the program grid");
        let (response, _) = control(
            &mut server,
            ControlCommand::NewPane {
                command: None,
                argv: None,
                local_cwd: None,
                cwd: None,
                title: None,
                keep_open: false,
                focus: false,
                workspace: None,
                size: None,
                target: Some(4),
                split_ratio: None,
                direction: None,
            },
        );
        assert!(response.ok, "{:?}", response.error);
        let panes = &server.layout.as_ref().unwrap().workspaces[0].panes;
        let a = panes[0].place.unwrap();
        let b = panes[1].place.unwrap();
        assert_eq!((b.cols, b.rows), (22, 8));
        assert!(!a.overlaps(b));
        let id = panes[1].pane_id;
        assert_eq!((server.panes[&id].cols, server.panes[&id].rows), (20, 5));
        let place = |rect| ControlCommand::PaneSet {
            target: id,
            floating: None,
            fullscreen: None,
            minimized: None,
            rect: None,
            rect_fraction: None,
            split_ratio: None,
            width_ratio: None,
            place: Some(rect),
            if_revision: None,
        };
        let (response, events) = control(&mut server, place(a));
        assert!(
            !response.ok && events.is_empty(),
            "overlap refused before commit"
        );
        let (response, events) = control(&mut server, place(Place { x: -80, ..b }));
        assert!(response.ok && events.len() == 1, "moving preserves grid");
        let (response, events) = control(
            &mut server,
            place(Place {
                x: -80,
                cols: 62,
                ..b
            }),
        );
        assert!(response.ok, "{:?}", response.error);
        assert!(matches!(
            events[0].1,
            ServerMessage::Resized {
                cols: 60,
                rows: 5,
                ..
            }
        ));
        assert_eq!((server.panes[&id].cols, server.panes[&id].rows), (60, 5));
    }

    #[test]
    fn a_headless_spawn_starts_at_the_size_it_asked_for_and_refuses_one_out_of_range() {
        let mut server = SessionServer::new_named("dev");
        pane_with_screen(&mut server, 4, b"");
        server.layout = Some(one_pane_layout(4));
        let spawn = |size| ControlCommand::NewPane {
            command: None,
            argv: None,
            local_cwd: None,
            cwd: None,
            title: None,
            keep_open: false,
            focus: false,
            workspace: None,
            size: Some(size),
            target: None,
            split_ratio: None,
            direction: None,
        };

        let (response, _) = control(
            &mut server,
            spawn(crate::control::PaneSize {
                cols: 100,
                rows: 220,
            }),
        );
        assert!(response.ok, "{:?}", response.error);
        let id = response.data.expect("spawn data")["id"]
            .as_u64()
            .expect("spawn reports an id") as PaneId;
        let pane = &server.panes[&id];
        assert_eq!((pane.cols, pane.rows), (100, 220));

        // Raw JSON never went through `PaneSize::parse`, so the server checks the range itself.
        let (refused, broadcasts) = control(
            &mut server,
            spawn(crate::control::PaneSize { cols: 0, rows: 40 }),
        );
        assert!(!refused.ok);
        assert!(broadcasts.is_empty(), "a refused spawn commits nothing");
    }

    #[test]
    fn a_headless_spawn_is_refused_when_the_session_has_panes_but_no_layout_to_place_them_in() {
        let mut server = SessionServer::new_named("dev");
        pane_with_screen(&mut server, 2, b"");
        assert!(server.layout.is_none());

        let (response, broadcasts) = control(
            &mut server,
            ControlCommand::NewPane {
                command: None,
                argv: None,
                local_cwd: None,
                cwd: None,
                title: None,
                keep_open: false,
                focus: false,
                workspace: None,
                size: None,
                target: None,
                split_ratio: None,
                direction: None,
            },
        );
        assert!(!response.ok);
        let error = response.error.unwrap_or_default();
        assert!(error.contains("no shared layout"));
        assert!(error.contains("restore a valid session snapshot"));
        assert!(!error.contains("attach a client"));
        assert!(
            broadcasts.is_empty(),
            "a refused spawn must not touch any client"
        );
        assert_eq!(server.panes.len(), 1, "and must not leave a pane behind");
    }

    #[test]
    fn a_headless_spawn_refuses_rather_than_minting_the_reserved_popup_pane_id() {
        let mut server = SessionServer::new_named("dev");
        let last = crate::pane::id::POPUP_PANE_ID - 1;
        pane_with_screen(&mut server, last, b"");
        server.layout = Some(one_pane_layout(last));
        assert_eq!(
            server.next_headless_pane_id(),
            None,
            "the popup id is reserved, and a layout carrying it would be rejected"
        );

        let (response, broadcasts) = control(
            &mut server,
            ControlCommand::NewPane {
                command: None,
                argv: None,
                local_cwd: None,
                cwd: None,
                title: None,
                keep_open: false,
                focus: false,
                workspace: None,
                size: None,
                target: None,
                split_ratio: None,
                direction: None,
            },
        );
        assert!(!response.ok);
        assert!(
            response.error.unwrap_or_default().contains("free pane id"),
            "exhaustion must be reported, not worked around"
        );
        assert!(broadcasts.is_empty());
    }

    /// Committing a layout revision is the controller's job. A headless caller is not the
    /// controller and cannot become one, so while a client holds the lease this is refused rather
    /// than racing that client's next commit and reflowing the screen it is working in.
    #[test]
    fn a_headless_spawn_is_refused_while_a_client_holds_layout_control() {
        let mut server = SessionServer::new_named("dev");
        pane_with_screen(&mut server, 1, b"");
        server.layout = Some(one_pane_layout(1));
        let before_rev = server.layout_rev;
        server.controller = Some(7);

        let (response, broadcasts) = control(
            &mut server,
            ControlCommand::NewPane {
                command: None,
                argv: None,
                local_cwd: None,
                cwd: None,
                title: None,
                keep_open: false,
                focus: false,
                workspace: None,
                size: None,
                target: None,
                split_ratio: None,
                direction: None,
            },
        );
        assert!(!response.ok);
        let error = response.error.unwrap_or_default();
        assert!(error.contains("layout control"), "{error}");
        assert_eq!(
            response.code,
            Some(ControlErrorCode::NotController),
            "the same code every other layout write refuses a leased session with"
        );
        assert!(broadcasts.is_empty(), "a refused spawn changes nothing");
        assert_eq!(server.panes.len(), 1, "and leaves no pane behind");
        assert_eq!(server.layout_rev, before_rev);

        // The lease moving away is all it takes; nothing else about the request changed.
        server.controller = None;
        let (allowed, _) = control(
            &mut server,
            ControlCommand::NewPane {
                command: None,
                argv: None,
                local_cwd: None,
                cwd: None,
                title: None,
                keep_open: false,
                focus: false,
                workspace: None,
                size: None,
                target: None,
                split_ratio: None,
                direction: None,
            },
        );
        assert!(allowed.ok, "{:?}", allowed.error);
    }

    /// A pane id is not a session. `ROZI_PANE` names pane 3 of whatever session the caller is
    /// sitting in, and `--session` says the request is for a different one, where pane 3 - if it
    /// exists at all - is a stranger. Honouring it would also disarm the ambiguity check, since an
    /// inherited id is indistinguishable from an explicit `--target`.
    #[test]
    fn an_inherited_pane_id_never_addresses_a_pane_in_the_session_being_targeted() {
        let mut server = SessionServer::new_named("dev");
        for id in [3, 4] {
            pane_with_screen(&mut server, id, b"");
        }

        // The caller is inside pane 3 of some *other* session. `dev` has a pane 3 too.
        let messages = server.handle_session_control(
            1,
            "dev".to_string(),
            PROTOCOL_VERSION,
            protocol::MIN_SUPPORTED_PROTOCOL,
            None,
            ControlRequest {
                command: ControlCommand::SendText {
                    target: None,
                    text: "cargo test\n".to_string(),
                    wait: None,
                    capture: None,
                    scale: None,
                },
                source_pane: Some(3),
                source_session: None,
                extension: None,
                caller_context: None,
                credential: None,
            },
        );
        let [(Target::Sender, ServerMessage::SessionControlResult { response, .. })] =
            messages.as_slice()
        else {
            panic!("expected one control result, got {messages:?}");
        };
        assert!(
            !response.ok,
            "an inherited pane id must not stand in for a target"
        );
        let error = response.error.clone().unwrap_or_default();
        assert!(error.contains("--target"), "{error}");
        assert!(
            error.contains("3, 4"),
            "the ambiguity check still runs: {error}"
        );

        // Naming the pane explicitly is how a caller addresses one.
        let (targeted, _) = control(
            &mut server,
            ControlCommand::SendText {
                target: Some(3),
                text: "ok".to_string(),
                wait: None,
                capture: None,
                scale: None,
            },
        );
        // Pane 3 has no PTY in this fixture, so this reaches the liveness check rather than the
        // ambiguity one - which is the point: the target resolved.
        assert!(
            targeted
                .error
                .unwrap_or_default()
                .contains("PTY is not running"),
            "an explicit target resolves"
        );
    }

    #[test]
    fn captures_and_agent_waits_explain_a_recent_exit_after_the_pane_is_removed() {
        let mut server = SessionServer::new_named("dev");
        server.panes.insert(1, super::super::tests::test_pane(1));
        server.handle_event(ServerEvent::Pty(None, 1, 1, TerminalPtyEvent::Exited(42)));
        let closed = server.session_pane_close(1, None, &mut Vec::new());
        assert!(closed.ok, "{closed:?}");

        for command in [
            ControlCommand::CapturePane {
                target: Some(1),
                scrollback: None,
                render: CaptureRender::Text,
                scale: None,
                wait: None,
                image_pixels: false,
            },
            ControlCommand::AgentWait {
                target: AgentTarget::Pane(1),
                until: crate::control::AgentWaitCondition::Idle,
                timeout_ms: Some(100),
            },
        ] {
            let (response, _) = control(&mut server, command);
            assert_eq!(response.code, Some(ControlErrorCode::PaneNotFound));
            assert_eq!(
                response.error.as_deref(),
                Some("pane 1 exited with code 42")
            );
        }
    }

    /// Reading and typing are not layout changes, so the lease does not gate them - a follower
    /// client may already do both. Only the commit is controller-only.
    #[test]
    fn a_controller_does_not_stop_headless_reads() {
        let mut server = SessionServer::new_named("dev");
        pane_with_screen(&mut server, 1, b"hello\r\n");
        server.controller = Some(7);

        let (listed, _) = control(&mut server, ControlCommand::ListPanes);
        assert!(listed.ok);
        let (captured, _) = control(
            &mut server,
            ControlCommand::CapturePane {
                target: Some(1),
                scrollback: None,
                render: CaptureRender::Text,
                scale: None,
                wait: None,
                image_pixels: false,
            },
        );
        assert!(captured.ok, "{:?}", captured.error);
    }

    /// The generation on an extension's request is a fencing token only the client that minted it
    /// can check. A server that cannot check it must not act on it, or `--session` becomes the way
    /// around a fence the UI endpoint enforces.
    #[test]
    fn a_request_carrying_extension_provenance_is_refused_rather_than_trusted() {
        let mut server = SessionServer::new_named("dev");
        pane_with_screen(&mut server, 1, b"");

        for command in [
            ControlCommand::ListPanes,
            ControlCommand::SendText {
                target: Some(1),
                text: "rm -rf /\n".to_string(),
                wait: None,
                capture: None,
                scale: None,
            },
        ] {
            let messages = server.handle_session_control(
                1,
                "dev".to_string(),
                PROTOCOL_VERSION,
                protocol::MIN_SUPPORTED_PROTOCOL,
                None,
                ControlRequest {
                    command,
                    source_pane: None,
                    source_session: None,
                    extension: Some(crate::control::ExtensionProvenance {
                        id: "git-tools".to_string(),
                        generation: "whatever-the-caller-claims".to_string(),
                    }),
                    caller_context: None,
                    credential: None,
                },
            );
            let [(Target::Sender, ServerMessage::SessionControlResult { response, .. })] =
                messages.as_slice()
            else {
                panic!("expected exactly one control result, got {messages:?}");
            };
            assert!(!response.ok);
            let error = response.error.clone().unwrap_or_default();
            assert!(error.contains("git-tools"), "{error}");
            assert!(error.contains("cannot check"), "{error}");
        }
    }

    /// `[[rules]]` are config, not UI: the same entry that floats a command for a keypress floats
    /// it for a script. The server holds its own copy precisely because no client is there to
    /// apply one.
    #[test]
    fn a_headless_spawn_obeys_the_same_rules_a_client_spawn_would() {
        let mut server = SessionServer::new_named("dev");
        server.settings.rules = vec![crate::config::RuleConfig {
            matcher: crate::config::RuleMatcher::Substring("btop".to_string()),
            float: true,
            width: Some(0.5),
            height: Some(0.4),
            workspace: Some(2),
            focus: true,
            fullscreen: false,
            position: crate::config::FloatPosition::Center,
        }];

        let (response, broadcasts) = control(
            &mut server,
            ControlCommand::NewPane {
                command: Some("btop".to_string()),
                argv: None,
                local_cwd: None,
                cwd: None,
                title: None,
                keep_open: false,
                focus: false,
                workspace: None,
                size: None,
                target: None,
                split_ratio: None,
                direction: None,
            },
        );
        assert!(response.ok, "{:?}", response.error);
        let [
            (_, ServerMessage::PaneMetadata { .. }),
            (_, ServerMessage::LayoutCommitted { layout, .. }),
        ] = broadcasts.as_slice()
        else {
            panic!("expected a layout commit, got {broadcasts:?}");
        };
        let workspace = layout
            .workspaces
            .iter()
            .find(|workspace| workspace.index == 2)
            .expect("the rule's workspace, not the headless default");
        let pane = &workspace.panes[0];
        assert!(pane.floating, "the rule floats this command");
        let rect = pane.rect.expect("a floating pane carries a rect");
        // Fractions of the document's canvas, centred, at the rule's size.
        assert!((rect.w - 0.5).abs() < 0.02, "{rect:?}");
        assert!((rect.h - 0.4).abs() < 0.02, "{rect:?}");
        assert!((rect.x - 0.25).abs() < 0.02, "{rect:?}");
        layout.validate().expect("a ruled float still validates");
    }

    /// The PTY is the expensive, visible half of a spawn. A layout that would not validate is
    /// found before one exists, so a refused request leaves no orphan process behind.
    #[test]
    fn a_layout_that_would_not_validate_is_refused_before_any_pty_is_started() {
        let mut server = SessionServer::new_named("dev");
        // A document from a future build: the server can hold it, and must not extend it.
        server.layout = Some(SharedLayout {
            version: SHARED_LAYOUT_VERSION + 1,
            pane_geometry: Default::default(),
            canvas_cols: 80,
            canvas_rows: 24,
            workspaces: Vec::new(),
        });
        let before_rev = server.layout_rev;

        let (response, broadcasts) = control(
            &mut server,
            ControlCommand::NewPane {
                command: None,
                argv: None,
                local_cwd: None,
                cwd: None,
                title: None,
                keep_open: false,
                focus: false,
                workspace: None,
                size: None,
                target: None,
                split_ratio: None,
                direction: None,
            },
        );
        assert!(!response.ok);
        assert!(
            response
                .error
                .unwrap_or_default()
                .contains("invalid layout"),
            "the refusal must name what went wrong"
        );
        assert!(server.panes.is_empty(), "no pane, and therefore no PTY");
        assert!(broadcasts.is_empty());
        assert_eq!(server.layout_rev, before_rev);
    }

    #[test]
    fn every_ui_only_command_is_refused_with_a_reason_rather_than_silently_accepted() {
        // A new `ControlCommand` variant lands in exactly one of the two halves of
        // `session_control_unsupported`, and this is what forces the author to choose.
        for command in [
            ControlCommand::Focus { target: 1 },
            ControlCommand::PaneReveal { target: 1 },
            ControlCommand::RunAction {
                action: "toggle-float".to_string(),
            },
            ControlCommand::SwitchWorkspace { index: 1 },
            ControlCommand::MoveToWorkspace { index: 1 },
            ControlCommand::Popup {
                command: "top".to_string(),
                cwd: None,
                width: None,
                height: None,
                title: None,
                keep_open: None,
            },
            ControlCommand::Pick {
                title: None,
                placeholder: None,
                empty: None,
                width: None,
                actions: Vec::new(),
                tabs: Vec::new(),
                tab: None,
                report_query: false,
                preview: false,
                multi: false,
            },
            ControlCommand::Prompt {
                title: "Name".to_string(),
                placeholder: None,
                value: None,
                masked: false,
            },
            ControlCommand::CommandVisibility {
                command: "my-extension.choose".to_string(),
                visible: false,
            },
            ControlCommand::CaptureUi {
                render: crate::control::CaptureRender::Png,
                scale: None,
                image_pixels: false,
            },
        ] {
            let reason = session_control_unsupported(&command)
                .unwrap_or_else(|| panic!("{command:?} must be refused by a session server"));
            assert!(
                !reason.is_empty() && reason.contains(' '),
                "{command:?} needs a sentence, not a code: {reason}"
            );
        }
    }
}

#[cfg(all(test, unix))]
mod compat_tests;
