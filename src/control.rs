use std::fs;
use std::io::{self, BufRead};
use std::path::{Path, PathBuf};
use std::sync::mpsc;

use serde::{Deserialize, Serialize};

use crate::pane::id::PaneId;
use crate::platform::ipc::{EndpointRegistry, IpcListener};

mod capability;
mod linked;
pub mod mouse;
pub mod pick;

pub use capability::ControlCapability;
pub(crate) use linked::validate_links;
pub use linked::{LinkedAction, LinkedPaneRef, LinkedReport, LinkedTarget, MAX_LINKED_PANES};
pub use mouse::{
    MAX_MOUSE_COUNT, MouseAction, MouseButton, MouseModifiers, MousePoint, MouseScrollDirection,
};

/// Version of the public control request and response API.
pub const CONTROL_API_VERSION: u32 = 1;

/// Version of the published JSON Schema describing that API.
///
/// Deliberately its own number, separate from [`CONTROL_API_VERSION`] and from the session
/// protocol version. The session wire protocol bumps when two rozi binaries change how they frame
/// messages to each other, which is nobody else's concern; this one tracks the compatibility of
/// the JSON third-party software reads and writes.
///
/// The schema file's name follows the control API version (`rozi-control-v1`); this number counts
/// the published revisions within it. A release whose schema differs from the previous release's
/// moves it by exactly one, however many changes went into that release: it identifies a contract
/// third-party software validates against, and no two development builds negotiate with it, so
/// intermediate commits need no revisions of their own. Any change counts; the common one is a
/// closed vocabulary such as commands, error codes, or event names gaining a value.
pub const API_SCHEMA_VERSION: u32 = 9;

/// The published JSON Schema, as `rozi api schema` prints it. CI fails when the checked-in file
/// differs from what the wire types generate, so embedding the file gives every build the schema
/// of its own API without compiling the generator into it.
pub const API_SCHEMA_DOCUMENT: &str = include_str!("../docs/schema/rozi-control-v1.schema.json");

/// Features this binary exposes to control clients and extension authors.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct ApiDescription {
    /// The rozi release this binary is (`CARGO_PKG_VERSION`).
    pub release: &'static str,
    pub api: u32,
    /// Version of the JSON Schema this binary's API is described by, published at
    /// `docs/schema/rozi-control-v1.schema.json`.
    pub schema: u32,
    /// The session wire generation this binary speaks.
    pub session_protocol: u32,
    /// The oldest session wire generation this binary still speaks.
    pub session_protocol_min: u32,
    pub capabilities: Vec<&'static str>,
}

impl ApiDescription {
    pub fn current() -> Self {
        Self {
            release: env!("CARGO_PKG_VERSION"),
            api: CONTROL_API_VERSION,
            schema: API_SCHEMA_VERSION,
            session_protocol: crate::session::protocol::PROTOCOL_VERSION,
            session_protocol_min: crate::session::protocol::MIN_SUPPORTED_PROTOCOL,
            capabilities: ControlCapability::ALL
                .iter()
                .map(|cap| cap.as_str())
                .collect(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct ControlRequest {
    #[serde(flatten)]
    pub command: ControlCommand,
    #[serde(default)]
    pub source_pane: Option<PaneId>,
    /// The session server `source_pane` belongs to, from the caller's `ROZI_SESSION_INSTANCE`.
    /// Absent when the caller is not a shared pane of a session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_session: Option<crate::session::protocol::SessionInstanceId>,
    /// Verified caller session and pane generation. A UI must still display this session when it
    /// executes the command; the session server also checks the pane generation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller_context: Option<Box<crate::session::protocol::PaneRef>>,
    /// Automatically attached by the CLI when launched from an extension process.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extension: Option<crate::control::ExtensionProvenance>,
    /// The worker credential of a placed extension process, from `ROZI_EXTENSION_CREDENTIAL`.
    /// Automatically attached by the CLI. When present, the UI identifies the caller from it alone
    /// and replaces `extension` with what the credential was issued for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
}

impl ControlCommand {
    /// What a client of a session server must be allowed before the server runs this command for
    /// it. See [`crate::session::protocol::Permission`].
    ///
    /// The match is exhaustive on purpose: a new command does not compile until its author decides
    /// who may run it. A command a session server never serves is the owner's, so that serving it
    /// one day does not open it to guests by default.
    pub fn required_permission(&self) -> crate::session::protocol::Permission {
        use crate::session::protocol::Permission;
        match self {
            Self::Linked { operation: LinkedAction::Load { .. } | LinkedAction::Saved }
            | Self::Context
            | Self::ListPanes
            | Self::LayoutGet { .. }
            | Self::AgentsList
            | Self::AgentGet { .. }
            | Self::AgentRead { .. }
            | Self::AgentQuestion { .. }
            | Self::AgentRequests { .. }
            | Self::Metrics
            | Self::CapturePane { .. }
            | Self::ActionsList
            | Self::InvocationList
            | Self::ExtensionsStatus
            | Self::RecordList
            | Self::Subscribe { .. } => Permission::View,
            Self::SendText { .. }
            | Self::SendKeys { .. }
            | Self::SendMouse { .. }
            | Self::SetStatus { .. }
            | Self::AgentPrompt { .. }
            | Self::AgentAnswer { .. }
            | Self::AgentSeen { .. }
            | Self::AgentReport { .. }
            | Self::AgentRelease { .. }
            | Self::AgentSession { .. }
            | Self::AgentAsk { .. }
            | Self::AgentReply { .. }
            | Self::AgentReplyLater { .. }
            | Self::AgentCancel { .. }
            // Files for an `agent-ask`, under the same random transfer ids the asker holds.
            | Self::AgentAttach { .. }
            | Self::AgentAttachCancel { .. }
            | Self::Notify { .. }
            // A pane's own rows, as `agents report` writes its state.
            | Self::Publish { .. } => Permission::Input,
            Self::AgentResponse { .. }
            | Self::AgentResponses { .. }
            | Self::AgentWait { .. }
            | Self::AgentAwait { .. }
            | Self::AgentRequest { .. } => Permission::AgentContent,
            Self::LayoutSet { .. }
            | Self::PaneSet { .. }
            | Self::PaneMove { .. }
            | Self::PaneSwap { .. }
            | Self::PaneClose { .. }
            | Self::NewPane { .. }
            | Self::AgentsAvailable => Permission::Layout,
            // Cross session boundaries, run automation, or write files outside a pane.
            Self::TransferPane { .. }
            | Self::AdoptPane { .. }
            | Self::Linked { .. }
            | Self::AgentSent { .. }
            | Self::Invoke { .. }
            | Self::InvocationCancel { .. }
            | Self::ExtensionsDeploy { .. }
            | Self::ExtensionsUndeploy { .. }
            | Self::PaneLogging { .. }
            | Self::RecordStart { .. }
            | Self::RecordStop { .. }
            | Self::RecordMark { .. }
            | Self::ShareGrant { .. }
            | Self::ShareRevoke { .. }
            | Self::ShareList
            // Served by a UI, never by a session server.
            | Self::ListAttachedPanes
            | Self::PaneReveal { .. }
            | Self::AgentsOverview
            | Self::AgentGo { .. }
            | Self::ExtensionRuntimeStatus
            | Self::PortsList
            | Self::PortsForward { .. }
            | Self::PortsClose { .. }
            | Self::Focus { .. }
            | Self::RunAction { .. }
            | Self::CaptureUi { .. }
            | Self::SwitchWorkspace { .. }
            | Self::MoveToWorkspace { .. }
            | Self::Popup { .. }
            | Self::SidebarPublish { .. }
            | Self::MenuPublish { .. }
            | Self::CommandVisibility { .. }
            | Self::RecordUiStart { .. }
            | Self::RecordUiStop
            | Self::RecordUiMark { .. }
            | Self::Pick { .. }
            | Self::Prompt { .. }
            | Self::Unknown => Permission::Admin,
        }
    }

    /// Optional session behavior needed before this command may be sent.
    /// Every generation-52 command is baseline. New commands must make this choice explicitly.
    pub fn required_session_capability(&self) -> Option<crate::session::protocol::Capability> {
        match self {
            Self::Linked { .. } => Some(crate::session::protocol::Capability::LinkedWorkspaces),
            Self::LayoutSet {
                layout: Some(ControlLayoutKind::Spatial),
                ..
            }
            | Self::LayoutSet { tidy: true, .. }
            | Self::PaneSet { place: Some(_), .. } => {
                Some(crate::session::protocol::Capability::SpatialLayout)
            }
            Self::Context
            | Self::ListPanes
            | Self::ListAttachedPanes
            | Self::LayoutGet { .. }
            | Self::LayoutSet { .. }
            | Self::PaneSet {
                minimized: None, ..
            }
            | Self::PaneMove { .. }
            | Self::PaneSwap { .. }
            | Self::PaneReveal { .. }
            | Self::PaneClose { .. }
            | Self::AgentsList
            | Self::AgentsOverview
            | Self::AgentGo { .. }
            | Self::AgentGet { .. }
            | Self::AgentRead { .. }
            | Self::Metrics
            | Self::ExtensionRuntimeStatus
            | Self::PortsList
            | Self::PortsForward { .. }
            | Self::PortsClose { .. }
            | Self::ExtensionsDeploy { .. }
            | Self::ExtensionsUndeploy { .. }
            | Self::ExtensionsStatus
            | Self::Focus { .. }
            | Self::SendText { .. }
            | Self::SendKeys { .. }
            | Self::NewPane {
                direction: None, ..
            }
            | Self::RunAction { .. }
            | Self::Invoke { .. }
            | Self::InvocationList
            | Self::InvocationCancel { .. }
            | Self::ActionsList
            | Self::CapturePane { .. }
            | Self::CaptureUi { .. }
            | Self::SwitchWorkspace { .. }
            | Self::MoveToWorkspace { .. }
            | Self::Popup { .. }
            | Self::MenuPublish { .. }
            | Self::SidebarPublish { .. }
            | Self::Subscribe { .. }
            | Self::PaneLogging { .. }
            | Self::SetStatus { .. }
            | Self::AgentWait { .. }
            | Self::AgentPrompt { .. }
            | Self::AgentReport { .. }
            | Self::AgentResponse { .. }
            | Self::AgentRelease { .. }
            | Self::Notify { .. }
            | Self::CommandVisibility { .. }
            | Self::RecordStart { .. }
            | Self::RecordStop { .. }
            | Self::RecordList
            | Self::RecordMark { .. }
            | Self::RecordUiStart { .. }
            | Self::RecordUiStop
            | Self::RecordUiMark { .. }
            | Self::Pick { .. }
            | Self::Prompt { .. } => None,
            Self::AgentResponses { .. }
            | Self::AgentSession {
                response: Some(_), ..
            } => Some(crate::session::protocol::Capability::AgentReplies),
            Self::AgentSession {
                from_hook: true, ..
            } => Some(crate::session::protocol::Capability::AgentHookSessionReports),
            Self::AgentSession { .. } => {
                Some(crate::session::protocol::Capability::AgentSessionReports)
            }
            // An older server would ignore `minimized` and leave the pane on screen.
            Self::PaneSet {
                minimized: Some(_), ..
            } => Some(crate::session::protocol::Capability::MinimizedPanes),
            // An older server would ignore `direction` and split along the longer side.
            Self::NewPane {
                direction: Some(_), ..
            } => Some(crate::session::protocol::Capability::SplitDirection),
            Self::TransferPane { .. } | Self::AdoptPane { .. } => {
                Some(crate::session::protocol::Capability::PaneTransfer)
            }
            Self::AgentSent { .. } => Some(crate::session::protocol::Capability::AgentSent),
            Self::AgentsAvailable => Some(crate::session::protocol::Capability::AgentLaunch),
            Self::AgentQuestion { .. } | Self::AgentAnswer { .. } => {
                Some(crate::session::protocol::Capability::AgentAnswers)
            }
            Self::AgentSeen { .. } => Some(crate::session::protocol::Capability::AgentSeen),
            Self::AgentAsk {
                asker_address: Some(address),
                ..
            } if address.peer.is_some() => {
                Some(crate::session::protocol::Capability::RemoteAskerAddress)
            }
            Self::AgentAsk { no_reply: true, .. } => {
                Some(crate::session::protocol::Capability::AgentAskNoReply)
            }
            // An older server would ignore `now` and queue the request, so it is never sent one.
            Self::AgentAsk { now: true, .. } => {
                Some(crate::session::protocol::Capability::AgentAskNow)
            }
            Self::AgentAsk {
                follows: Some(_), ..
            } => Some(crate::session::protocol::Capability::AgentConversations),
            Self::AgentAttach { .. } | Self::AgentAttachCancel { .. } => {
                Some(crate::session::protocol::Capability::AgentAttachments)
            }
            Self::AgentAsk { attachments, .. } if !attachments.is_empty() => {
                Some(crate::session::protocol::Capability::AgentAttachments)
            }
            Self::AgentReplyLater { .. }
            | Self::AgentAsk {
                parent: Some(_), ..
            } => Some(crate::session::protocol::Capability::AgentReplyLater),
            Self::AgentAsk { .. }
            | Self::AgentReply { .. }
            | Self::AgentAwait { .. }
            | Self::AgentRequest { .. }
            | Self::AgentRequests { .. }
            | Self::AgentCancel { .. } => Some(crate::session::protocol::Capability::AgentRequests),
            Self::ShareGrant { .. } | Self::ShareRevoke { .. } | Self::ShareList => {
                Some(crate::session::protocol::Capability::SessionSharing)
            }
            Self::Publish { .. } => Some(crate::session::protocol::Capability::SessionPublish),
            Self::SendMouse { .. } => Some(crate::session::protocol::Capability::SendMouse),
            Self::Unknown => {
                debug_assert!(false, "an unknown control command must never be sent");
                None
            }
        }
    }

    /// Whether this is what a pane says about itself, which a UI routes to the caller's own session,
    /// on screen or held in the background. A status naming `--target` names a pane of the session
    /// on screen, as every other target on a UI endpoint does, so only a bare status is the caller's.
    pub(crate) fn speaks_for_caller(&self) -> bool {
        matches!(
            self,
            Self::AgentReport { .. }
                | Self::AgentRelease { .. }
                | Self::AgentSession { .. }
                | Self::SetStatus { target: None, .. }
        )
    }

    /// The agent this command names, for the CLI to resolve a handle in it.
    pub(crate) fn agent_target_mut(&mut self) -> Option<&mut AgentTarget> {
        match self {
            Self::AgentGet { target }
            | Self::AgentRead { target, .. }
            | Self::AgentWait { target, .. }
            | Self::AgentPrompt { target, .. }
            | Self::AgentQuestion { target }
            | Self::AgentAnswer { target, .. }
            | Self::AgentSeen { target, .. }
            | Self::AgentResponse { target }
            | Self::AgentResponses { target, .. }
            | Self::AgentAsk { target, .. } => Some(target),
            _ => None,
        }
    }

    /// The agent a UI routes this to by its reference: an `AgentTarget::Ref` goes to the session it
    /// names, on screen or held in the background.
    pub(crate) fn routed_agent_target(&self) -> Option<&AgentTarget> {
        match self {
            Self::AgentResponse { target }
            | Self::AgentResponses { target, .. }
            | Self::AgentQuestion { target }
            | Self::AgentAnswer { target, .. }
            | Self::AgentSeen { target, .. }
            | Self::AgentWait { target, .. }
            | Self::AgentPrompt { target, .. } => Some(target),
            _ => None,
        }
    }

    /// Whether a UI resolves this command's pane in the session it shows, so a pane of the caller's
    /// own session can be missing there. Deliberately a short list of the capture and agent commands
    /// a pane id targets, since other commands route to the caller's session or a session they
    /// name.
    pub(crate) fn targets_displayed_session(&self) -> bool {
        match self {
            Self::CapturePane { .. } => true,
            Self::AgentGet { target }
            | Self::AgentRead { target, .. }
            | Self::AgentWait { target, .. }
            | Self::AgentPrompt { target, .. }
            | Self::AgentQuestion { target }
            | Self::AgentAnswer { target, .. }
            | Self::AgentSeen { target, .. }
            | Self::AgentResponse { target }
            | Self::AgentResponses { target, .. } => matches!(target, AgentTarget::Pane(_)),
            _ => false,
        }
    }

    /// Whether `--here` sends this to the UI showing the caller's session, when there is one,
    /// rather than to the session server.
    pub(crate) fn uses_ui_authority(&self) -> bool {
        matches!(
            self,
            Self::NewPane { .. }
                | Self::LayoutSet { .. }
                | Self::PaneSet { .. }
                | Self::PaneMove { .. }
                | Self::PaneSwap { .. }
                | Self::PaneClose { .. }
                | Self::SendText { .. }
                | Self::SendKeys { .. }
                | Self::SendMouse { .. }
                | Self::AgentPrompt { .. }
                | Self::AgentAnswer { .. }
                | Self::AgentSeen { .. }
                // Only a UI has a view to scroll or focus to move. A pane in a background session
                // must not reach the one on screen, whose pane with the same id is another pane.
                | Self::PaneReveal { .. }
                | Self::Linked { .. }
                | Self::Focus { .. }
        )
    }

    /// The layout writes a session server hands to the client holding layout control, rather than
    /// refusing them while that client arranges the session.
    ///
    /// Each one changes only the shared layout and the panes in it, so the controller can make the
    /// change itself without racing its own commits. Nothing that acts on the controller's host
    /// (actions, pickers, focus, scratch panes) is on the list: the request may come from any
    /// process on the server's host, which is not necessarily the controller's.
    pub(crate) fn relays_to_controller(&self) -> bool {
        matches!(
            self,
            Self::NewPane { .. }
                | Self::LayoutSet { .. }
                | Self::PaneSet { .. }
                | Self::PaneMove { .. }
                | Self::PaneSwap { .. }
                | Self::PaneClose { .. }
        )
    }

    /// The panes a relayed layout write names, the calling pane included for a split, so a client
    /// can refuse one that would land on a pane of its own instead of the session's.
    pub(crate) fn relayed_targets(&self, source: Option<PaneId>) -> Vec<PaneId> {
        match self {
            Self::NewPane { target, .. } => source.into_iter().chain(*target).collect(),
            Self::PaneSet { target, .. }
            | Self::PaneMove { target, .. }
            | Self::PaneClose { target, .. } => vec![*target],
            Self::PaneSwap { target, with, .. } => vec![*target, *with],
            _ => Vec::new(),
        }
    }
}

/// How many scrollback lines `capture-pane` should include when not using the visible grid.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub enum CaptureScrollback {
    /// Trailing line count from the retained scrollback + live grid.
    Lines(usize),
    /// Named capture modes (`"full"`, `"last-output"`).
    Named(CaptureScrollbackNamed),
}

/// What form `capture-pane` returns a pane in, and `capture-ui` the whole client.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub enum CaptureRender {
    /// Plain text, the only form that can include scrollback.
    #[default]
    Text,
    /// The visible grid as text with SGR color and style sequences: no cursor movement or screen
    /// clearing, every row at the full width.
    Ansi,
    /// The visible grid as a PNG image, in the theme's colors, with the images a program displayed
    /// drawn over their cells.
    Png,
    /// The visible grid as a [`SpanFrame`]: each row's styled runs, the cursor, and the images a
    /// program displayed, as JSON.
    Spans,
}

impl CaptureRender {
    pub fn parse_cli(value: &str) -> std::result::Result<Self, String> {
        match value {
            "text" => Ok(Self::Text),
            "ansi" => Ok(Self::Ansi),
            "png" => Ok(Self::Png),
            "spans" => Ok(Self::Spans),
            other => Err(format!(
                "--render must be text, ansi, png, or spans, got `{other}`"
            )),
        }
    }
}

/// Whether a capture includes its images' pixels, checked: only a `spans` capture takes them.
pub fn capture_image_pixels(
    render: CaptureRender,
    image_pixels: bool,
) -> std::result::Result<bool, ControlResponse> {
    if image_pixels && render != CaptureRender::Spans {
        return Err(ControlResponse::error_with(
            ControlErrorCode::InvalidArgument,
            "image_pixels applies to spans captures only",
        ));
    }
    Ok(image_pixels)
}

/// Largest PNG `scale` a capture accepts. Three times a large terminal is already an image past
/// most displays, and a session reply must still fit one protocol frame.
pub const MAX_CAPTURE_SCALE: u8 = 3;

/// The PNG scale a capture request asks for, checked: `None` is 1, and only a PNG takes one.
pub fn capture_scale(
    render: CaptureRender,
    scale: Option<u8>,
) -> std::result::Result<u8, ControlResponse> {
    match scale {
        None => Ok(1),
        Some(_) if render != CaptureRender::Png => Err(ControlResponse::error_with(
            ControlErrorCode::InvalidArgument,
            "scale applies to png captures only",
        )),
        Some(scale @ 1..=MAX_CAPTURE_SCALE) => Ok(scale),
        Some(scale) => Err(ControlResponse::error_with(
            ControlErrorCode::InvalidArgument,
            format!("scale must be 1 to {MAX_CAPTURE_SCALE}, got {scale}"),
        )),
    }
}

/// Longest `timeout_ms` a pane wait accepts: one hour.
///
/// A wait holds a connection and a registered waiter for its whole life, and a caller that means
/// "forever" wants `agents wait` or a loop, not a capture nobody collects.
pub const MAX_PANE_WAIT_MS: u64 = 60 * 60 * 1000;

/// Hold a `capture-pane`, `send-text`, or `send-keys` reply until the pane's visible screen shows
/// `text`, stops changing for `settle_ms`, or both, in that order.
///
/// Both conditions read the screen as it is drawn - its grid of cells - rather than the bytes the
/// program wrote. A redraw that paints the same cells again, a cursor that only moves, and a title
/// change are not changes, which is what "the screen settled" has to mean for a program that
/// repaints on a timer.
///
/// `text` is a literal substring of one visible row, matched against the untrimmed row. For
/// `capture-pane` it matches whatever is on screen, including text that was already there. For
/// `send-text` and `send-keys` it matches only rows the input's answer produced: text on screen
/// when the input was written does not count, even after it scrolls.
///
/// A wait that outlives `timeout_ms` fails with `timeout`; a pane whose program exits, or that
/// closes, fails with `pane-not-running`. Both carry the pane's capture in `data` when the pane is
/// still there to capture.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct PaneWait {
    /// Literal text to wait for on one visible row. Must be non-empty, with no line break.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// How long the visible screen must stay unchanged, in milliseconds. With `text`, the clock
    /// starts once the text has appeared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settle_ms: Option<u64>,
    /// Deadline for the whole wait, in milliseconds, at most [`MAX_PANE_WAIT_MS`].
    pub timeout_ms: u64,
}

impl PaneWait {
    /// Refuse a wait that cannot mean anything: no condition, an empty or multi-line `text`, a
    /// timeout of zero or past the maximum, or a settle period that cannot fit inside it.
    pub fn validate(&self) -> std::result::Result<(), ControlResponse> {
        let refuse = |message: String| {
            Err(ControlResponse::error_with(
                ControlErrorCode::InvalidArgument,
                message,
            ))
        };
        if self.text.is_none() && self.settle_ms.is_none() {
            return refuse("a wait needs text to wait for, a settle period, or both".to_string());
        }
        if let Some(text) = &self.text {
            if text.is_empty() {
                return refuse("wait text must not be empty".to_string());
            }
            if text.contains(['\n', '\r']) {
                return refuse("wait text matches within one row; drop the line break".to_string());
            }
        }
        if self.timeout_ms == 0 || self.timeout_ms > MAX_PANE_WAIT_MS {
            return refuse(format!(
                "wait timeout must be 1ms to {}m, got {}ms",
                MAX_PANE_WAIT_MS / 60_000,
                self.timeout_ms
            ));
        }
        if let Some(settle) = self.settle_ms
            && (settle == 0 || settle >= self.timeout_ms)
        {
            return refuse(format!(
                "settle must be more than 0ms and less than the {}ms timeout, got {settle}ms",
                self.timeout_ms
            ));
        }
        Ok(())
    }
}

impl ControlCommand {
    /// The pane wait this command holds its reply for, if it holds it at all.
    pub fn pane_wait(&self) -> Option<&PaneWait> {
        match self {
            Self::CapturePane { wait, .. }
            | Self::SendText { wait, .. }
            | Self::SendKeys { wait, .. }
            | Self::SendMouse { wait, .. } => wait.as_ref(),
            _ => None,
        }
    }
}

/// The capture a `send-text` or `send-keys` reply should carry, checked: `None` when none was
/// asked for, refused when one was asked for without a wait to take it after.
pub fn send_capture(
    wait: Option<&PaneWait>,
    capture: Option<CaptureRender>,
    scale: Option<u8>,
) -> std::result::Result<Option<(CaptureRender, u8)>, ControlResponse> {
    match capture {
        None if scale.is_some() => Err(ControlResponse::error_with(
            ControlErrorCode::InvalidArgument,
            "scale applies to a capture; ask for one",
        )),
        None => Ok(None),
        Some(_) if wait.is_none() => Err(ControlResponse::error_with(
            ControlErrorCode::InvalidArgument,
            "capturing a send's answer needs a wait for it",
        )),
        Some(render) => Ok(Some((render, capture_scale(render, scale)?))),
    }
}

/// Named `capture-pane` scrollback modes. Serde maps these to kebab-case strings so
/// validation lives in the type instead of string compares at each call site.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub enum CaptureScrollbackNamed {
    Full,
    LastOutput,
}

impl CaptureScrollback {
    pub fn parse_cli(value: &str) -> std::result::Result<Self, String> {
        if value.eq_ignore_ascii_case("full") {
            return Ok(Self::Named(CaptureScrollbackNamed::Full));
        }
        if value.eq_ignore_ascii_case("last-output") {
            return Ok(Self::Named(CaptureScrollbackNamed::LastOutput));
        }
        value
            .parse::<usize>()
            .map(Self::Lines)
            .map_err(|_| "--scrollback requires a line count or `full`".to_string())
    }
}

/// Who a session is shared with: the `data` of `share-grant`, `share-revoke`, and `share-list`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct ShareState {
    /// The endpoint other accounts connect to, absent while the session is shared with no one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(default)]
    pub grants: Vec<ShareGrantInfo>,
}

/// One account a session is shared with.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct ShareGrantInfo {
    /// The account's name on the session's host.
    pub user: String,
    /// The account's numeric id on the session's host.
    pub uid: u32,
    pub role: crate::session::protocol::SessionRole,
    /// How many of this account's clients are attached now.
    pub connected: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "cmd", rename_all = "kebab-case")]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub enum ControlCommand {
    /// Verified caller identity on a server; attachment metadata on a UI.
    Context,
    /// List the panes this endpoint can see.
    ListPanes,
    /// The panes of every session this UI has attached, on screen or not.
    ListAttachedPanes,
    /// Manage a linked workspace or a named set of exact references on this session.
    Linked { operation: LinkedAction },
    /// Report workspaces and where each pane sits. `workspace` is one-based and narrows the report
    /// to that workspace.
    LayoutGet {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace: Option<usize>,
    },
    /// Choose a layout, set the master share or tidy a Spatial workspace. `workspace` is one-based.
    LayoutSet {
        workspace: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        layout: Option<ControlLayoutKind>,
        /// The master pane's share of a Master workspace, from 0.2 to 0.8.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        master_ratio: Option<f64>,
        /// Pack Spatial tiles together without resizing them.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        tidy: bool,
        /// Refuse with `conflict` unless the layout is still at this revision.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        if_revision: Option<u64>,
    },
    /// Set one pane's state, size or position. Omitted fields are left as
    /// they are; a request that changes nothing succeeds with `changed: false`.
    PaneSet {
        target: PaneId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        floating: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fullscreen: Option<bool>,
        /// Minimize a floating pane to the corner tray, or restore it where it was.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        minimized: Option<bool>,
        /// Floating rect in canonical-canvas cells. Mutually exclusive with `rect_fraction`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rect: Option<CellRect>,
        /// Floating rect as fractions of the canonical canvas.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rect_fraction: Option<FractionRect>,
        /// The pane's share of the Dwindle split directly holding it, from 0.2 to 0.8.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        split_ratio: Option<f64>,
        /// The pane's Scrollable column width as a fraction of the viewport, from 0.2 to 0.8.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        width_ratio: Option<f64>,
        /// Absolute place of a Spatial tile in canvas cells.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        place: Option<crate::layout::spatial::Place>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        if_revision: Option<u64>,
    },
    /// Move a pane to another workspace, at the end of its tiling order. `workspace` is one-based.
    PaneMove {
        target: PaneId,
        workspace: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        if_revision: Option<u64>,
    },
    /// Move a running pane to another session on this host. Workspace numbers start at one.
    TransferPane {
        target: PaneId,
        session: String,
        workspace: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reference: Option<LinkedPaneRef>,
    },
    /// Private, single-use offer from the source server of a pane transfer.
    AdoptPane { ticket: String, workspace: usize },
    /// Exchange the places of two tiled panes in one workspace.
    PaneSwap {
        target: PaneId,
        with: PaneId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        if_revision: Option<u64>,
    },
    /// Bring a pane into view in Scrollable or Spatial, without moving focus. The viewport is
    /// client-local, so only a UI answers; the shared layout and its revision do not change.
    PaneReveal { target: PaneId },
    /// Close a pane, ending its process. The request is the confirmation; `[confirm]` does not
    /// apply.
    PaneClose {
        target: PaneId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        if_revision: Option<u64>,
    },
    /// List the agents detected in panes.
    AgentsList,
    /// Every agent this UI knows about: the session on screen, its other local sessions, and every
    /// connected host, the ones that want attention first. Reached through `agents list --all`.
    AgentsOverview,
    /// Go to an agent wherever it runs: focus its pane in the session on screen, or switch to or
    /// attach its session first. Takes a `location` from `agents-overview`.
    AgentGo { location: AgentLocationSpec },
    /// Read one agent's record.
    AgentGet { target: AgentTarget },
    /// Capture the text of an agent's pane.
    AgentRead {
        target: AgentTarget,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scrollback: Option<CaptureScrollback>,
    },
    /// Report runtime metrics.
    Metrics,
    /// Report this client's extension runtimes and the placed extension processes running through
    /// them: where each runs, under which generation and bundle, and why one that is not running
    /// is unavailable.
    ExtensionRuntimeStatus,
    /// List active and failed client-owned SSH port forwards in the running UI.
    PortsList,
    /// Open or reuse a client-owned SSH local port forward in the running UI.
    PortsForward {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        remote: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
        port: u16,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        local_port: Option<u16>,
    },
    /// Close a client-owned SSH local port forward in the running UI.
    PortsClose {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        remote: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
        port: u16,
    },
    /// Upload a chunk of an extension bundle to a session server. `offset` is the byte in the
    /// canonical archive this chunk starts at; `last` finishes the upload and verifies it. A chunk
    /// that does not continue where the stored upload ended is refused rather than guessed at.
    ExtensionsDeploy {
        /// The extension ID the bundle must declare. Named `id`, not `extension`, because that name
        /// belongs to the caller's provenance on the request around this command.
        id: String,
        digest: String,
        size: u64,
        offset: u64,
        /// Base64 of the archive bytes in this chunk.
        data: String,
        #[serde(default)]
        last: bool,
    },
    /// Forget a session's deployment of one extension. The files stay if another deployment uses
    /// the same digest.
    ExtensionsUndeploy {
        /// The extension ID to forget; see [`Self::ExtensionsDeploy`] for why it is not `extension`.
        id: String,
    },
    /// List the extensions a session server holds, with the digest and generation each was
    /// deployed under and whether its files still verify.
    ExtensionsStatus,
    /// Move this client's focus to a pane.
    Focus { target: PaneId },
    /// Send literal text to a pane. `wait` holds the reply until the pane answers; see
    /// [`PaneWait`].
    SendText {
        target: Option<PaneId>,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wait: Option<PaneWait>,
        /// Return the pane's screen in this render once `wait` resolves. Needs `wait`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        capture: Option<CaptureRender>,
        /// Enlarges a `png` capture, from 1 (the default) to 3.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scale: Option<u8>,
    },
    /// Send named keys and/or literal text chunks to a pane (tmux-style key names). `wait`,
    /// `capture`, and `scale` mean what they do for `send-text`.
    SendKeys {
        #[serde(default)]
        target: Option<PaneId>,
        keys: Vec<String>,
        /// When true, every entry in `keys` is forwarded as literal UTF-8 (no key-name parsing).
        #[serde(default)]
        literal: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wait: Option<PaneWait>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        capture: Option<CaptureRender>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scale: Option<u8>,
    },
    /// Send a synthetic mouse gesture to a pane, encoded on the session server against its mouse
    /// tracking state. `wait`, `capture`, and `scale` mean what they do for `send-text`.
    SendMouse {
        #[serde(default)]
        target: Option<PaneId>,
        action: MouseAction,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wait: Option<PaneWait>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        capture: Option<CaptureRender>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scale: Option<u8>,
    },
    /// Open a pane.
    NewPane {
        /// Shell command line interpreted by the configured command runner.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        command: Option<String>,
        /// Direct executable and arguments. Mutually exclusive with `command`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        argv: Option<Vec<String>>,
        /// CLI-resolved directory on the caller's host. Used only for local spawns;
        /// a UI attached to a remote session uses `cwd` on that host instead.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        local_cwd: Option<String>,
        cwd: Option<String>,
        title: Option<String>,
        #[serde(default)]
        keep_open: bool,
        /// Move focus (and the active workspace) to the new pane. Defaults to `false`: the control
        /// endpoint is an automation surface, and a pane spawned by an agent must not pull the
        /// cursor out from under whoever is typing. Overrides a matched `[[rules]]` `focus`; the
        /// rule still decides workspace, float, and fullscreen.
        #[serde(default)]
        focus: bool,
        /// One-based workspace to spawn into, instead of the caller's. Overrides a matched
        /// `[[rules]]` workspace, which is a default for panes a person opens.
        ///
        /// What this is for: a script that opens panes into the workspace someone is working in
        /// re-tiles their layout on every spawn. Naming a workspace of its own keeps the spawn
        /// entirely out of the way, and gives each pane the same geometry as the last.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace: Option<usize>,
        /// The terminal size the pane starts at, instead of the size its tile will get.
        ///
        /// What this is for: a pane no UI draws - one in a workspace nobody is looking at, or one a
        /// detached session opened - never gets a tile to measure, so it keeps its spawn size. A
        /// script that captures such a pane chooses that size here, including sizes no window
        /// could show. Once a UI draws the pane, the tile decides its size as it does for any other.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        size: Option<PaneSize>,
        /// The pane to split, as if it had focus, instead of the caller's or the focused pane. Its
        /// workspace is the one the pane opens in, so it cannot go with `workspace`. The split's
        /// direction still follows the tile's shape, and a layout that orders its panes rather
        /// than splitting them adds the pane at the end, as it does for a person's split.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<PaneId>,
        /// The new pane's share of the Dwindle split it opens, committed with the spawn: the same
        /// share `pane-set` sets with `split_ratio`, and refused wherever that one is.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        split_ratio: Option<f64>,
        /// Which side of the pane it splits the new one opens on, instead of following the tile's
        /// shape. Refused where no tile is split: outside Dwindle, for a pane a rule floats, and
        /// where the new pane would be alone.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        direction: Option<SplitDirection>,
    },
    /// Run any keybindable `Action` by its stable id (see `Action::id`/`Action::from_id`).
    RunAction { action: String },
    /// Call a deployed action with JSON arguments and answer with its JSON result.
    Invoke {
        action: String,
        #[serde(default = "empty_action_args")]
        args: serde_json::Value,
        /// Shortens the action's own deadline. It can never lengthen it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_ms: Option<u64>,
    },
    /// The action calls running in this session.
    InvocationList,
    /// Stop a running action call. The call itself answers `invocation-cancelled`.
    InvocationCancel { invocation_id: String },
    /// Every action deployed in this session, with its schemas.
    ActionsList,
    /// Capture a pane. Without `scrollback`, returns the current visible snapshot grid.
    /// With `scrollback`, returns scrollback history (`"full"` or a trailing line count).
    /// `render` picks plain text, an ANSI-styled document, a PNG, or styled runs as JSON; the
    /// styled forms capture the visible grid only. `scale` enlarges a PNG, from 1 (the default) to
    /// 3. `image_pixels` adds each image's pixels to a `spans` capture. `wait` holds the capture
    /// until the visible screen shows some text or stops changing; see [`PaneWait`].
    CapturePane {
        #[serde(default)]
        target: Option<PaneId>,
        #[serde(default)]
        scrollback: Option<CaptureScrollback>,
        #[serde(default)]
        render: CaptureRender,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scale: Option<u8>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wait: Option<PaneWait>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        image_pixels: bool,
    },
    /// Capture the whole client as it is drawn: the bar, borders, overlays, and every visible
    /// pane. Answered from the next frame the UI paints, so it needs a UI; a session server
    /// draws nothing.
    CaptureUi {
        #[serde(default)]
        render: CaptureRender,
        /// Enlarges a PNG, from 1 (the default) to 3.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scale: Option<u8>,
        /// Adds each image's pixels to a `spans` capture.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        image_pixels: bool,
    },
    /// Switch the active workspace. `index` is 1-based (1-9), matching the on-screen tabs.
    SwitchWorkspace { index: usize },
    /// Move the focused pane to another workspace. `index` is 1-based (1-9).
    MoveToWorkspace { index: usize },
    /// Open a command in this client's popup pane.
    Popup {
        command: String,
        cwd: Option<String>,
        width: Option<f32>,
        height: Option<f32>,
        title: Option<String>,
        /// Hold the popup open after the command exits, matching the `[keys]` `popup` default; set
        /// `false` for a program that owns the popup for its whole life.
        #[serde(default)]
        keep_open: Option<bool>,
    },
    /// Publish the logical agents or activities running inside the calling pane, and receive
    /// activations for them. Unlike every other command this connection stays open in both
    /// directions; closing it withdraws this publisher's rows. Reached through `rozi publish`.
    Publish {
        /// What the publisher is: `activity` (the default) or `agent`. Only an agent publisher's
        /// rows are agents.
        #[serde(default)]
        kind: crate::session::protocol::PublisherKind,
        /// Distinguishes several publishers of one caller in the same pane; see
        /// [`crate::state::PublisherIdentity`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    /// Publish rows into a sidebar stream tab and receive activations, expansions, actions, and
    /// visibility for them. Like `publish`, the connection stays open both ways, and closing it
    /// withdraws this producer's rows. Reached through `rozi sidebar publish`.
    SidebarPublish {
        /// The tab: an extension names its own tab's local name, anything else a `config.toml`
        /// stream tab's id.
        tab: String,
        /// Distinguishes several producers of one caller in the same place.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    /// Publish rows into one of the calling extension's right-click stream menus. Each line is a
    /// complete snapshot, and closing the connection withdraws this producer's rows. Choosing a row
    /// runs the menu's command. Reached through `rozi menu publish`.
    MenuPublish {
        /// The menu's local name in the extension's manifest.
        menu: String,
        /// Distinguishes several producers of one extension in the same place.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    /// Stream events as line-delimited JSON until the endpoint closes.
    Subscribe {
        #[serde(default)]
        events: Vec<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        snapshot: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<String>,
    },
    /// Turn logging of a pane's output on or off.
    PaneLogging {
        #[serde(default)]
        target: Option<PaneId>,
        #[serde(default)]
        enabled: Option<bool>,
    },
    /// Set or clear a pane's reported status.
    SetStatus {
        #[serde(default)]
        target: Option<PaneId>,
        #[serde(default)]
        status: Option<String>,
        #[serde(default)]
        reason: Option<String>,
    },
    /// Wait for an agent to reach a condition.
    AgentWait {
        target: AgentTarget,
        until: AgentWaitCondition,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_ms: Option<u64>,
    },
    /// Type a prompt into an agent, optionally waiting for it to reach a condition.
    AgentPrompt {
        #[serde(default)]
        result: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        capture: Option<CaptureRender>,
        target: AgentTarget,
        prompt: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wait: Option<AgentWaitCondition>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_ms: Option<u64>,
        #[serde(default)]
        allow_working: bool,
    },
    /// List the coding agents the session's host can start, and what to give `new-pane` for each.
    AgentsAvailable,
    /// Read the question an agent's dialog waits at, and the options it offers.
    AgentQuestion { target: AgentTarget },
    /// Pick one option of an agent's question. Refused unless the agent still asks exactly that.
    AgentAnswer {
        target: AgentTarget,
        /// The [`AgentQuestion::id`] being answered.
        question: String,
        /// The number of the chosen option, counting from 1.
        option: usize,
    },
    /// Mark finished runs of an agent as looked at, up to `runs` noticed runs when given,
    /// otherwise all noticed runs finished so far.
    AgentSeen {
        target: AgentTarget,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        runs: Option<u64>,
    },
    /// Read the latest response for one exact agent incarnation.
    AgentResponse { target: AgentTarget },
    /// Read the latest responses kept for one exact agent incarnation, oldest first.
    AgentResponses {
        target: AgentTarget,
        /// At most this many. All that are kept when left out.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<usize>,
    },
    /// Ask another agent of the caller's session, without waiting: the session delivers the prompt
    /// when the agent is ready and keeps the answer. The caller is derived from the request's
    /// `source_session` and `source_pane`. `parent` names the request the caller asks on behalf
    /// of; without it, the session infers it when the caller owes exactly one.
    AgentAsk {
        target: AgentTarget,
        prompt: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent: Option<String>,
        /// An earlier request whose conversation this one continues, for an asker the session
        /// cannot place in one itself: a person, a script, or a caller on another host.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        follows: Option<String>,
        /// Who is asking, as the caller describes itself, when it is not an agent of this
        /// session. Shown only, and always marked as coming from outside the session.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        asker_label: Option<String>,
        /// Where an asker outside this session can be reached on the same machine, as the caller
        /// describes itself. Shown only, so an agent can write back; never used to route.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        asker_address: Option<Box<AskerAddress>>,
        /// Files uploaded with `agent-attach`, by transfer id, that go with this request. The
        /// session lists their paths after the prompt and keeps them once the request exists; a
        /// refused ask leaves them unclaimed.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<u64>,
        /// Type the request in at once, even while the agent is working or another request is
        /// being answered, for an agent that takes typed input mid-turn as a follow-up. Refused
        /// when the agent shows a dialog or someone has just typed into its pane.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        now: bool,
        /// Deliver a message without keeping a request open for an answer.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        no_reply: bool,
    },
    /// Answer a request sent to the calling agent.
    AgentReply { id: String, text: String },
    /// Keep a request sent to the calling agent open for a reply after its turn ends, instead of
    /// answering it from the terminal when the turn ends.
    AgentReplyLater { id: String },
    /// Hold the reply until a request is answered, failed, or cancelled.
    AgentAwait {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_ms: Option<u64>,
    },
    /// Record a cross-session ask in the sending agent's conversation view. Only the original
    /// ask names the sender. Later reads can refresh an existing copy but cannot create one.
    AgentSent {
        session: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sender: Option<Box<crate::session::protocol::AgentRef>>,
        request: Box<AgentRequestInfo>,
    },
    /// Read one request.
    AgentRequest { id: String },
    /// List the session's requests, or those to or from the calling agent.
    AgentRequests {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        direction: Option<AgentRequestDirection>,
    },
    /// Cancel a request the caller made.
    AgentCancel { id: String },
    /// Store one chunk of a file in the session, for a request to one of its agents. `transfer`
    /// is the caller's id for the file. The chunk at `offset` 0 starts it, each later one must
    /// continue where the stored file ends, and `last` finishes it. A finished file waits for an
    /// `agent-ask` that names it in `attachments`, which keeps it until the session stops;
    /// one no request claims is deleted after a while.
    AgentAttach {
        transfer: u64,
        name: String,
        size: u64,
        offset: u64,
        /// Base64 of the bytes in this chunk.
        data: String,
        #[serde(default)]
        last: bool,
    },
    /// Drop uploads no request claimed, finished or not, so a failed ask frees their space at once.
    AgentAttachCancel { transfers: Vec<u64> },
    /// Share this session with another operating-system account, or change the role of one it
    /// is already shared with. Answers with the [`ShareState`] after the change.
    ShareGrant {
        /// The account's name or numeric id on the session's host.
        user: String,
        role: crate::session::protocol::SessionRole,
    },
    /// Stop sharing this session with one account, or with every account when `user` is absent,
    /// and disconnect its clients. Answers with the [`ShareState`] after the change.
    ShareRevoke {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        user: Option<String>,
    },
    /// Report who this session is shared with, as a [`ShareState`].
    ShareList,
    /// Report an agent's state from its own integration, for a pane.
    AgentReport {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        response: Option<AgentResponsePayload>,
        #[serde(default)]
        target: Option<PaneId>,
        agent: String,
        integration: String,
        state: crate::session::protocol::AgentState,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        native_session: Option<String>,
        /// With `working`: the state to fall to once the screen shows the agent has stopped, for
        /// a reporter that cannot know a later report will follow. `reason` describes that state.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unless_quiet: Option<crate::session::protocol::AgentState>,
        /// With `unless_quiet`: the agent has confirmed the turn ended, so a report no screen
        /// speaks for falls to that state instead of holding `working`.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        ended: bool,
        seq: u64,
    },
    /// Withdraw an integration's agent report from a pane.
    AgentRelease {
        #[serde(default)]
        target: Option<PaneId>,
        integration: String,
        seq: u64,
    },
    /// Name the conversation the pane's agent is in, so restoring the session reopens it, without
    /// reporting its state: screen detection keeps reading the pane.
    AgentSession {
        #[serde(default)]
        target: Option<PaneId>,
        agent: String,
        native_session: String,
        /// Use the agent's resume command for conversations reported by its own hooks.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        from_hook: bool,
        /// With `from_hook`: the reply that ended the turn.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        response: Option<AgentResponsePayload>,
    },
    /// Raise a toast from a script.
    ///
    /// The automation surface can act but not report: a command that closes its own picker, or
    /// runs under `[keys] exec` with no pane, finishes invisibly. This is the "useful off-screen
    /// result" toasts are reserved for - not a receipt for something already on screen.
    Notify {
        message: String,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        level: NotifyLevel,
    },
    /// Show or hide one of the calling extension's own commands in the command palette.
    ///
    /// Only an extension process may send it, for a command its own manifest declares. The choice
    /// lasts as long as the extension's runtime generation, even after the calling command exits.
    /// A process-facing change rotates the generation and restarts its services, resetting the
    /// choice to the manifest's `hidden`. A presentation-only or no-op reload keeps both the
    /// generation and the choice. A hidden command still runs from its key binding and
    /// `run-action`: the palette lists what is worth
    /// offering now, and the extension knows that better than the manifest can.
    CommandVisibility {
        /// The command's ID: its manifest `id`, or the public `<extension>.<id>`.
        command: String,
        visible: bool,
    },
    /// Start recording a pane's screen to a file on the session server's host. Served by a session
    /// server, which records the pane's canonical screen with or without a UI; a UI forwards it.
    /// Every change is written, at most `max_fps` times a second, until `record-stop`, the pane
    /// exiting, the session ending, or a limit. `follow` holds the reply until the recording ends
    /// and stops it when the request's connection closes. Limits left out come from the server's
    /// `[recording]` config.
    RecordStart {
        #[serde(default)]
        target: Option<PaneId>,
        /// An absolute path. The CLI resolves a relative one against its working directory. Left
        /// out, the server names a new file in `[recording] dir`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_fps: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_ms: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_bytes: Option<u64>,
        /// Replace an existing regular file at `output`.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        force: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        follow: bool,
    },
    /// Stop recordings and answer once every file is complete: recording `id`, or every recording
    /// of pane `target`, or, with neither, the only recording running.
    RecordStop {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<PaneId>,
    },
    /// List the recordings running in the session.
    RecordList,
    /// Add a labelled mark to recording `id`, or to every recording of pane `target`, or, with
    /// neither, to every running recording.
    RecordMark {
        label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<PaneId>,
    },
    /// Start recording the UI that serves the request: every frame it paints, chrome included, at
    /// most `max_fps` times a second, into a file on the UI's host, until `record-ui-stop`, the UI
    /// exiting, or a limit. Served by a UI only; limits left out come from its `[recording]`
    /// config.
    RecordUiStart {
        /// An absolute path. The CLI resolves a relative one against its working directory. Left
        /// out, the UI names a new file in `[recording] dir`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_fps: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_ms: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_bytes: Option<u64>,
        /// Replace an existing regular file at `output`.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        force: bool,
        /// Leave the `REC` chip off the screen while this recording runs, and so out of it. Off,
        /// `[recording] ui_indicator` decides.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        hide_indicator: bool,
    },
    /// Stop the UI's recording and answer once its file is complete.
    RecordUiStop,
    /// Add a labelled mark to the UI's recording.
    RecordUiMark { label: String },
    /// Show a picker in this client and stream the selection back.
    Pick {
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        placeholder: Option<String>,
        /// Copy shown when the row list is empty and the filter is empty.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        empty: Option<String>,
        /// Modal width in columns, clamped to a readable range. Omitted uses the shared default.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        width: Option<u16>,
        /// Extra chords offered beside select and cancel, advertised in the footer.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        actions: Vec<crate::control::pick::PickAction>,
        /// Pages shown as a tab strip, each with its own rows, filter, and highlight. Omitted is
        /// one untitled page and no strip.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tabs: Vec<crate::control::pick::PickTab>,
        /// Id of the tab to open on. Omitted or unknown opens the first.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tab: Option<String>,
        /// Report the filter text as `{"query":…,"query_seq":N}` each time it changes, so the
        /// caller can send rows for it: the way past the row limit for a list too long to send
        /// whole. A row snapshot that echoes an older `query_seq` is dropped.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        report_query: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        preview: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        multi: bool,
    },
    /// Ask for one line of text in a modal prompt, with no picker behind it.
    Prompt {
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        placeholder: Option<String>,
        /// Initial contents.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value: Option<String>,
        /// Hide typed characters on screen. The submitted `input` is still plaintext on the stream.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        masked: bool,
    },
    /// A command introduced by a peer that this build cannot execute. Receive-only.
    #[serde(other, skip_serializing)]
    #[cfg_attr(feature = "schema-gen", schemars(skip))]
    Unknown,
}

/// Wire command name and sample builder for commands refused on the session wire.
pub type ClientOnlyWireSpec = (&'static str, fn() -> ControlCommand);

impl ControlCommand {
    /// Commands added after session generation 52 that belong exclusively to a running UI client
    /// and are refused before any session-wire send.
    pub const CLIENT_ONLY_WIRE_NAMES: &[ClientOnlyWireSpec] = &[
        ("ports-list", || Self::PortsList),
        ("ports-forward", || Self::PortsForward {
            remote: None,
            host: None,
            port: 5173,
            local_port: None,
        }),
        ("ports-close", || Self::PortsClose {
            remote: None,
            host: None,
            port: 5173,
        }),
        ("menu-publish", || Self::MenuPublish {
            menu: "agents".to_string(),
            name: None,
        }),
    ];

    /// Make a `record-start` or `record-ui-start` path absolute against `base`, the directory it was typed in. The
    /// session server takes only absolute paths, since its own working directory means nothing to
    /// the caller.
    pub fn resolve_output_against(&mut self, base: &Path) {
        if let Self::RecordStart {
            output: Some(output),
            ..
        }
        | Self::RecordUiStart {
            output: Some(output),
            ..
        } = self
        {
            let path = Path::new(output.as_str());
            if path.is_relative() {
                *output = base.join(path).display().to_string();
            }
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub enum AgentTarget {
    Pane(PaneId),
    Ref(crate::session::protocol::AgentRef),
    /// An agent's handle, such as `codex-2`, as `--target` takes it. Never sent: the CLI looks the
    /// handle up and sends the agent's reference instead.
    #[serde(skip)]
    Handle(String),
}

/// Which of the session's requests `agent-requests` lists, relative to the calling agent.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub enum AgentRequestDirection {
    /// Sent to the caller.
    Incoming,
    /// Sent by the caller.
    Outgoing,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub enum AgentWaitCondition {
    Working,
    Blocked,
    Idle,
    Done,
    Error,
    Quiescent,
    /// A prompted turn finished or needs intervention.
    Turn,
    Gone,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct AgentInfo {
    pub session: String,
    pub pane: PaneId,
    pub workspace: usize,
    pub agent: String,
    pub label: String,
    /// What other agents and `--target` call this agent, such as `codex-2`; written
    /// `rozi:codex-2` in free text. Absent from a session that predates handles.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    pub state: crate::session::protocol::AgentState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// A blocker recognized in the live screen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocker: Option<std::sync::Arc<crate::session::protocol::AgentBlocker>>,
    /// The agent's last delivered request or the task named by its published row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_updated_at_unix_ms: Option<u64>,
    /// Runs this agent has finished. A new `ref` starts again from zero, so compare two values only
    /// for the same `ref`.
    #[serde(default)]
    pub completions: u64,
    /// Of `completions`, the runs that answered another agent's request. See
    /// [`crate::session::protocol::AgentRecord::answered`].
    #[serde(default, skip_serializing_if = "is_zero")]
    pub answered: u64,
    /// Of noticed runs (`completions - answered`), how many have already been looked at. Absent
    /// when the session server does not track seen runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seen: Option<u64>,
    /// Of noticed runs, those whose finish is not news yet. See [`crate::session::protocol::AgentRecord::held`].
    #[serde(default, skip_serializing_if = "is_zero")]
    pub held: u64,
    /// How many of its own requests this agent waits on right now.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub awaiting: u32,
    /// Whether another agent's request started its current or latest run. See
    /// [`crate::session::protocol::AgentRecord::helper`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub helper: bool,
    /// Whether the agent accepts mid-turn input, according to the server's definition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow_ups: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_session: Option<String>,
    #[serde(rename = "ref")]
    pub reference: crate::session::protocol::AgentRef,
    pub source: crate::session::protocol::AgentAuthority,
}

/// One pane as `list-panes` reports it.
///
/// Both control surfaces fill this same type. A UI endpoint reads it out of the client's `State`
/// and a session server reads it out of its own authoritative runtime, but the document a script
/// parses is the contract, not either implementation - so there is one type describing it rather
/// than two that have to be kept in step by hand.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct PaneInfo {
    /// Session that answered. A remote one is qualified with its host, so two same-name sessions
    /// do not look interchangeable.
    pub session: String,
    pub id: PaneId,
    /// Absent only from a UI endpoint that has no session behind it.
    pub reference: Option<crate::session::protocol::PaneRef>,
    /// Exact reference for `linked add --ref`, available only for launches identified by the server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<LinkedPaneRef>,
    /// Whether this pane's session is the one on screen. Pane ids repeat across sessions, so a
    /// command naming a pane by id reaches this pane only while this is true.
    pub on_screen: bool,
    pub agent_ref: Option<crate::session::protocol::AgentRef>,
    pub title: String,
    /// The title the running program set, when it set one. `title` shows a name the user gave the
    /// pane instead, so a script that reads what the program says about itself reads this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program_title: Option<String>,
    /// One-based workspace, or `0` when the session has no layout document yet - nothing has
    /// placed the pane, so there is no workspace to name.
    pub workspace: usize,
    /// Initial launch intent, retained for automation and profile diagnostics.
    pub command: Option<String>,
    pub argv: Option<Vec<String>>,
    /// Live foreground process: what the pane is running now, rather than what launched it.
    pub foreground_program: Option<String>,
    pub foreground_programs: Vec<String>,
    pub foreground_arguments: Vec<String>,
    /// Process group id of the running foreground job, while one runs and where the platform can
    /// read it. A program that lists its own processes by pid matches them against this to find
    /// the one in a pane. A UI endpoint omits it for a remote attachment, whose processes are on
    /// another machine; a session endpoint answers for its own host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foreground_pid: Option<u32>,
    pub cwd: Option<String>,
    /// Lifecycle text in the vocabulary a client's terminal reports: `ready`, or `exited (N)` for
    /// a pane whose process is gone but whose screen is still readable.
    pub status: String,
    pub reported_status: Option<String>,
    pub status_reason: Option<String>,
    /// The agent detection recognized behind this pane, by definition id, and what it reads the
    /// pane as doing. Both absent when no definition matched. This is detection's own answer, not
    /// the pane's `reported_status` - a script capturing screens to test the rules against needs
    /// to see what the rules currently say about the screen it just took.
    pub agent: Option<String>,
    pub agent_state: Option<String>,
    /// The conversation the pane's own agent integration last reported through `agents report
    /// --native-session`, while one owns the pane. A client that runs several conversations shows
    /// this one; a publisher listing the others places each in the pane that shows it from this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_session: Option<String>,
    /// The session server is recording this pane; `record list` says where.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub recording: bool,
    /// The pane floats above the tiling. `layout get` says where.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub floating: bool,
    /// The pane floats and follows the controlling client to every workspace.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
    /// The pane floats and shows only as a pill in the corner tray until it is restored.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub minimized: bool,
}

/// The whole `data` value of a `list-panes` reply.
///
/// A named type for the array rather than for its element alone, because `ControlResponse::data`
/// is untyped on the wire and the schema is where a consumer finds out what a given command's
/// `data` is. Without this, the published schema describes one pane and leaves the shape actually
/// returned - a list of them - unnamed.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(transparent)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct PaneListPayload(pub Vec<PaneInfo>);

/// What `layout get` answers with.
///
/// Two views of one arrangement, kept apart because they are different facts. The workspaces and
/// each pane's `rect` describe the session's shared layout document, which the server owns and
/// every client reconciles to: the same answer whichever endpoint is asked. `client`, and each
/// pane's `view_rect`, describe what one UI actually draws, which depends on its own viewport,
/// chrome, and focus, and so exists only when a UI answered.
///
/// A public document rather than the internal `SharedLayout` itself: that one is a synchronization
/// format versioned with the session protocol, and this is the contract scripts read.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct LayoutReport {
    /// Session that answered, qualified with its host when remote.
    pub session: String,
    /// Layout revision this report describes. Absent while no layout document exists, which is the
    /// case for a session whose panes nothing has placed yet.
    pub revision: Option<u64>,
    /// The canonical canvas every `rect` is measured against, in cells. It is the canvas of the
    /// client that last controlled the layout. Absent with `revision`.
    pub canvas: Option<CellSize>,
    pub workspaces: Vec<WorkspaceLayout>,
    /// Panes the session runs that no layout document places yet. Only a session endpoint reports
    /// these; a UI places every pane it knows about.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unplaced_panes: Vec<PaneId>,
    /// This UI's own view of the layout. Absent from a session endpoint, which has no screen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<ClientLayoutView>,
}

/// A size in terminal cells.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct CellSize {
    pub cols: u16,
    pub rows: u16,
}

/// A rectangle in terminal cells. The origin can be negative or lie past the canvas: a Scrollable
/// strip is wider than the canvas it scrolls across, and a follower letterboxes a larger canonical
/// canvas into a smaller screen.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct CellRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// A rectangle as fractions of the canonical canvas, so `0.5` is half its width or height.
/// Fractions outside `0.0..=1.0` mean the same thing as an out-of-canvas [`CellRect`].
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct FractionRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// Where a split opens the new pane.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub enum SplitDirection {
    Right,
    Down,
}

impl SplitDirection {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "right" => Some(Self::Right),
            "down" => Some(Self::Down),
            _ => None,
        }
    }

    pub(crate) fn axis(self) -> crate::layout::model::SplitAxis {
        match self {
            Self::Right => crate::layout::model::SplitAxis::Horizontal,
            Self::Down => crate::layout::model::SplitAxis::Vertical,
        }
    }
}

/// A tiling algorithm, as `layout get` names it.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub enum ControlLayoutKind {
    Dwindle,
    Master,
    Grid,
    Columns,
    Rows,
    Scrollable,
    Monocle,
    Spatial,
    #[serde(other)]
    Unknown,
}

impl ControlLayoutKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dwindle => "dwindle",
            Self::Master => "master",
            Self::Grid => "grid",
            Self::Columns => "columns",
            Self::Rows => "rows",
            Self::Scrollable => "scrollable",
            Self::Monocle => "monocle",
            Self::Spatial => "spatial",
            Self::Unknown => "unknown",
        }
    }
}

impl ControlLayoutKind {
    pub fn parse(value: &str) -> Option<Self> {
        [
            Self::Dwindle,
            Self::Master,
            Self::Grid,
            Self::Columns,
            Self::Rows,
            Self::Scrollable,
            Self::Monocle,
            Self::Spatial,
        ]
        .into_iter()
        .find(|kind| kind.as_str().eq_ignore_ascii_case(value))
    }
}

impl TryFrom<ControlLayoutKind> for crate::layout::model::LayoutKind {
    type Error = ControlResponse;
    fn try_from(kind: ControlLayoutKind) -> Result<Self, Self::Error> {
        Ok(match kind {
            ControlLayoutKind::Dwindle => Self::Dwindle,
            ControlLayoutKind::Master => Self::Master,
            ControlLayoutKind::Grid => Self::Grid,
            ControlLayoutKind::Columns => Self::Columns,
            ControlLayoutKind::Rows => Self::Rows,
            ControlLayoutKind::Scrollable => Self::Scrollable,
            ControlLayoutKind::Monocle => Self::Monocle,
            ControlLayoutKind::Spatial => Self::Spatial,
            ControlLayoutKind::Unknown => {
                return Err(ControlResponse::error_with(
                    ControlErrorCode::Unsupported,
                    "unknown layout",
                ));
            }
        })
    }
}

impl From<crate::layout::model::LayoutKind> for ControlLayoutKind {
    fn from(kind: crate::layout::model::LayoutKind) -> Self {
        use crate::layout::model::LayoutKind;
        match kind {
            LayoutKind::Dwindle => Self::Dwindle,
            LayoutKind::Master => Self::Master,
            LayoutKind::Grid => Self::Grid,
            LayoutKind::Columns => Self::Columns,
            LayoutKind::Rows => Self::Rows,
            LayoutKind::Scrollable => Self::Scrollable,
            LayoutKind::Monocle => Self::Monocle,
            LayoutKind::Spatial => Self::Spatial,
        }
    }
}

/// One workspace in a [`LayoutReport`].
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct WorkspaceLayout {
    /// One-based, matching the workbar and `--workspace`.
    pub index: usize,
    pub name: Option<String>,
    pub layout: ControlLayoutKind,
    /// Whether typed input is broadcast to every pane in the workspace.
    pub synchronized: bool,
    /// The master pane's share of the width. Present only for a Master workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub master_ratio: Option<f64>,
    /// The desktop window that shows the workspace when it is not the session's main view. Every
    /// workspace one window shows carries the same id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<u64>,
    /// Tiled panes in tiling order, then floating panes.
    pub panes: Vec<PaneLayout>,
}

/// Where one pane sits.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct PaneLayout {
    pub id: PaneId,
    /// Exact pane incarnation. Absent only from a UI with no session behind it.
    pub reference: Option<crate::session::protocol::PaneRef>,
    /// Position in the workspace's tiling order, from `0`. This is the order Master, Grid, Columns,
    /// Rows, Scrollable, and Monocle lay panes out in; absent for a floating pane.
    pub order: Option<usize>,
    pub floating: bool,
    /// A pinned pane is floating and moves with the controlling client to every workspace it
    /// switches to.
    #[serde(default)]
    pub pinned: bool,
    /// A minimized pane is floating and shown only as a pill in the corner tray. `rect` stays the
    /// place it returns to.
    #[serde(default)]
    pub minimized: bool,
    /// A fullscreen pane covers the whole screen while it is fullscreen; `rect` stays the place it
    /// returns to.
    pub fullscreen: bool,
    /// Placement on the canonical canvas, in cells, without gaps, borders, or the workbar - those
    /// are each client's own presentation. Every pane in Monocle shares one rect.
    pub rect: CellRect,
    /// `rect` as fractions of the canonical canvas.
    pub rect_fraction: FractionRect,
    /// The pane's share of the Dwindle split directly holding it. Present only for a tiled pane
    /// that shares a split in a Dwindle workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split_ratio: Option<f64>,
    /// The pane's column width as a fraction of the viewport. Present only for a tiled pane in a
    /// Scrollable workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width_ratio: Option<f64>,
    /// Saved position and size on the Spatial canvas, retained in other layouts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub place: Option<crate::layout::spatial::Place>,
    /// Where the answering UI draws the pane, in its own terminal's cells, including gaps and
    /// chrome. Present only for panes in the UI's active workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view_rect: Option<CellRect>,
}

/// What one UI is looking at. Nothing here is shared with other clients.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct ClientLayoutView {
    /// One-based workspace this UI shows.
    pub active_workspace: usize,
    pub focused_pane: Option<PaneId>,
    /// Whether this UI holds the session's layout-control lease.
    pub controller: bool,
    /// False while this UI has layout changes the server has not yet accepted, so `revision` does
    /// not describe them. Always true for a follower.
    pub committed: bool,
    /// This UI's terminal size.
    pub viewport: CellSize,
}

impl WorkspaceLayout {
    /// Describe the workspaces of a shared layout document, optionally only the one-based
    /// `workspace`.
    ///
    /// Both endpoints report through this, so a script reads one set of rects whichever answered.
    pub(crate) fn from_shared(
        layout: &crate::layout::shared::SharedLayout,
        workspace: Option<usize>,
        session_instance: Option<&crate::session::protocol::SessionInstanceId>,
    ) -> Vec<Self> {
        let canvas = (layout.canvas_cols.max(1), layout.canvas_rows.max(1));
        let mut workspaces: Vec<Self> = layout
            .workspaces
            .iter()
            .filter(|shared| workspace.is_none_or(|wanted| wanted == shared.index + 1))
            .map(|shared| {
                let placements = crate::layout::shared::shared_workspace_placements(shared, canvas);
                let source = crate::layout::shared::SharedTileSource::new(shared, canvas);
                let tiled = crate::layout::ordered_tiled_ids(&source);
                let kind = shared.layout_kind();
                let tree = (kind == crate::layout::model::LayoutKind::Dwindle)
                    .then(|| crate::layout::effective_tile_tree(&source, None))
                    .flatten();
                let mut panes: Vec<PaneLayout> = shared
                    .panes
                    .iter()
                    .filter_map(|pane| {
                        let rect = crate::layout::placement_for(&placements, pane.pane_id)?;
                        Some(PaneLayout {
                            id: pane.pane_id,
                            reference: session_instance.map(|instance| {
                                crate::session::protocol::PaneRef {
                                    session_instance: instance.clone(),
                                    pane_id: pane.pane_id,
                                    generation: pane.generation,
                                }
                            }),
                            order: tiled.iter().position(|id| *id == pane.pane_id),
                            floating: pane.floating,
                            pinned: pane.pinned,
                            minimized: pane.minimized,
                            fullscreen: pane.fullscreen,
                            rect: CellRect::from_float(rect),
                            rect_fraction: FractionRect::of_canvas(rect, canvas),
                            split_ratio: tree
                                .as_ref()
                                .filter(|_| !pane.floating)
                                .and_then(|tree| {
                                    crate::layout::tiling::leaf_share(tree, pane.pane_id)
                                })
                                .map(report_ratio),
                            width_ratio: (kind == crate::layout::model::LayoutKind::Scrollable
                                && !pane.floating)
                                .then(|| report_ratio(pane.scrollable_width)),
                            place: pane.place,
                            view_rect: None,
                        })
                    })
                    .collect();
                panes.sort_by_key(|pane| pane.order.unwrap_or(usize::MAX));
                Self {
                    index: shared.index + 1,
                    name: shared.name.clone(),
                    layout: kind.into(),
                    synchronized: shared.synchronized,
                    master_ratio: (kind == crate::layout::model::LayoutKind::Master).then(|| {
                        report_ratio(crate::layout::tiling::ratio_at(&shared.split_ratios, 0))
                    }),
                    window: shared.window,
                    panes,
                }
            })
            .collect();
        workspaces.sort_by_key(|workspace| workspace.index);
        workspaces
    }
}

/// What `layout set` and `pane set` answer with.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct LayoutChange {
    /// False when the layout already matched the request. Nothing was committed then, and
    /// `revision` is unchanged.
    pub changed: bool,
    /// The revision the layout has with this change applied.
    pub revision: Option<u64>,
    /// False until the session server has accepted `revision`. A session endpoint commits the
    /// change itself, so it always answers true; a UI sends its commit and answers before the
    /// server's acknowledgement arrives.
    pub committed: bool,
    /// The affected workspace as it now stands, in the same shape `layout get` reports.
    pub workspace: WorkspaceLayout,
}

/// What `pane reveal` answers with.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct PaneRevealed {
    /// False when the pane was already in view, floats, or sits in a layout that shows every tile.
    pub changed: bool,
    /// The one-based workspace holding the pane.
    pub workspace: usize,
}

/// The pane at its new address after a live transfer.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct TransferResult {
    pub pane: crate::session::protocol::PaneRef,
    pub workspace: usize,
}

/// What `pane close` answers with.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct PaneClosed {
    pub id: PaneId,
    /// The layout revision without the pane. Unchanged when the layout never placed it.
    pub revision: Option<u64>,
    /// See [`LayoutChange::committed`].
    pub committed: bool,
    /// The workspace the pane left, as it now stands. Absent when no layout placed the pane.
    pub workspace: Option<WorkspaceLayout>,
}

/// A floating rect asked for in either unit, before it is measured against a canvas.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum RequestedRect {
    Cells(CellRect),
    Fraction(FractionRect),
}

impl RequestedRect {
    /// The rect in canvas cells.
    pub(crate) fn to_cells(self, canvas: (u16, u16)) -> tui_lipan::FloatRect {
        let cols = f32::from(canvas.0.max(1));
        let rows = f32::from(canvas.1.max(1));
        match self {
            Self::Cells(rect) => tui_lipan::FloatRect {
                x: rect.x as f32,
                y: rect.y as f32,
                w: rect.width as f32,
                h: rect.height as f32,
            },
            Self::Fraction(rect) => tui_lipan::FloatRect {
                x: rect.x as f32 * cols,
                y: rect.y as f32 * rows,
                w: rect.width as f32 * cols,
                h: rect.height as f32 * rows,
            },
        }
    }
}

/// A validated `pane set`: every check that does not depend on the pane's current state has
/// already passed, so applying it can only fail on the pane itself.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub(crate) struct PaneEdit {
    pub floating: Option<bool>,
    pub fullscreen: Option<bool>,
    pub minimized: Option<bool>,
    pub rect: Option<RequestedRect>,
    /// The pane's share of the Dwindle split directly holding it.
    pub split_ratio: Option<f32>,
    /// The pane's Scrollable column width, as a fraction of the tile viewport.
    pub width_ratio: Option<f32>,
    pub place: Option<crate::layout::spatial::Place>,
}

/// The range every ratio a layout write sets must lie in: the same bounds dragging a divider stops
/// at, so a script cannot make a tile a person could not.
pub(crate) fn validate_ratio(flag: &str, value: f64) -> std::result::Result<f32, ControlResponse> {
    let (low, high) = (
        f64::from(crate::layout::model::MIN_SPLIT_RATIO),
        f64::from(crate::layout::model::MAX_SPLIT_RATIO),
    );
    if value.is_finite() && (low..=high).contains(&value) {
        Ok(value as f32)
    } else {
        Err(ControlResponse::error_with(
            ControlErrorCode::InvalidArgument,
            format!("{flag} must be between {low} and {high}"),
        ))
    }
}

impl PaneEdit {
    #[allow(clippy::too_many_arguments)] // The fields of a pane set request.
    pub(crate) fn validate(
        floating: Option<bool>,
        fullscreen: Option<bool>,
        minimized: Option<bool>,
        rect: Option<CellRect>,
        rect_fraction: Option<FractionRect>,
        split_ratio: Option<f64>,
        width_ratio: Option<f64>,
        place: Option<crate::layout::spatial::Place>,
    ) -> std::result::Result<Self, ControlResponse> {
        let invalid = |message: &str| {
            Err(ControlResponse::error_with(
                ControlErrorCode::InvalidArgument,
                message,
            ))
        };
        let rect = match (rect, rect_fraction) {
            (Some(_), Some(_)) => return invalid("pass --rect or --rect-fraction, not both"),
            (Some(rect), None) => {
                if rect.width == 0 || rect.height == 0 {
                    return invalid("--rect needs a positive width and height");
                }
                Some(RequestedRect::Cells(rect))
            }
            (None, Some(rect)) => {
                let finite = [rect.x, rect.y, rect.width, rect.height]
                    .iter()
                    .all(|value| value.is_finite());
                if !finite || rect.width <= 0.0 || rect.height <= 0.0 {
                    return invalid(
                        "--rect-fraction needs finite values and a positive width and height",
                    );
                }
                Some(RequestedRect::Fraction(rect))
            }
            (None, None) => None,
        };
        if rect.is_some() && floating == Some(false) {
            return invalid("a rect places a floating pane; it cannot go with --floating false");
        }
        let split_ratio = split_ratio
            .map(|value| validate_ratio("--split-ratio", value))
            .transpose()?;
        let width_ratio = width_ratio
            .map(|value| validate_ratio("--width-ratio", value))
            .transpose()?;
        let sizes = split_ratio.is_some() || width_ratio.is_some();
        if let Some(place) = place {
            if !place.valid() {
                return invalid("--place needs a valid canvas position and positive dimensions");
            }
            if sizes || floating.is_some() || rect.is_some() || minimized.is_some() {
                return invalid("--place sets a Spatial tile alone or with --fullscreen");
            }
        }
        if sizes && (floating.is_some() || rect.is_some()) {
            return invalid(
                "a ratio sizes a pane where it is tiled; float or re-tile it in a separate request",
            );
        }
        if minimized == Some(true) && (floating == Some(false) || fullscreen == Some(true)) {
            return invalid(
                "only a floating pane that is not fullscreen is minimized; drop --floating false or --fullscreen true",
            );
        }
        if minimized.is_some() && sizes {
            return invalid(
                "a ratio sizes a pane where it is tiled; minimize or restore it in a separate request",
            );
        }
        if floating.is_none()
            && fullscreen.is_none()
            && minimized.is_none()
            && rect.is_none()
            && !sizes
            && place.is_none()
        {
            return invalid(
                "pane set needs --floating, --fullscreen, --minimized, --rect, --rect-fraction, --split-ratio, --width-ratio, or --place",
            );
        }
        Ok(Self {
            floating,
            fullscreen,
            minimized,
            rect,
            split_ratio,
            width_ratio,
            place,
        })
    }

    /// Refuse a ratio the pane's layout does not use, before anything changes. `in_split` is
    /// whether the pane shares a Dwindle split with anything - a lone tile has no divider to move.
    pub(crate) fn check_sizes(
        self,
        floating: bool,
        layout: crate::layout::model::LayoutKind,
        in_split: bool,
    ) -> std::result::Result<(), ControlResponse> {
        use crate::layout::model::LayoutKind;
        let unsupported = |message: &str| {
            Err(ControlResponse::error_with(
                ControlErrorCode::Unsupported,
                message,
            ))
        };
        if self.place.is_some() && (floating || layout != LayoutKind::Spatial) {
            return unsupported("--place requires a tiled pane in a Spatial workspace");
        }
        if (self.split_ratio.is_some() || self.width_ratio.is_some()) && floating {
            return unsupported("a floating pane has no tile to size");
        }
        if self.split_ratio.is_some() {
            if layout != LayoutKind::Dwindle {
                return unsupported(
                    "--split-ratio sizes a Dwindle split; this workspace is not Dwindle",
                );
            }
            if !in_split {
                return unsupported(
                    "the pane is the workspace's only tile, so it has no split to size",
                );
            }
        }
        if self.width_ratio.is_some() && layout != LayoutKind::Scrollable {
            return unsupported(
                "--width-ratio sizes a Scrollable column; this workspace is not Scrollable",
            );
        }
        Ok(())
    }

    /// Whether the pane ends up floating, given whether it floats now.
    pub(crate) fn floats(self, floating_now: bool) -> bool {
        self.floating.unwrap_or(floating_now)
    }

    /// The refusal for a rect on a pane that stays tiled, or for minimizing one.
    pub(crate) fn check_rect_target(
        self,
        floating_now: bool,
    ) -> std::result::Result<(), ControlResponse> {
        if self.rect.is_some() && !self.floats(floating_now) {
            return Err(ControlResponse::error_with(
                ControlErrorCode::InvalidArgument,
                "a rect places a floating pane; pass --floating true to float a tiled one",
            ));
        }
        if self.minimized == Some(true) && !self.floats(floating_now) {
            return Err(ControlResponse::error_with(
                ControlErrorCode::Unsupported,
                "only a floating pane is minimized; pass --floating true to float a tiled one",
            ));
        }
        Ok(())
    }
}

/// A validated `new-pane` placement: every check that does not depend on the session has passed.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub(crate) struct SplitPlacement {
    /// The pane to split, instead of the caller's or the focused one.
    pub target: Option<PaneId>,
    /// The new pane's share of the split it opens.
    pub split_ratio: Option<f32>,
    /// Which way the split goes, instead of along the tile's longer side.
    pub direction: Option<SplitDirection>,
}

impl SplitPlacement {
    pub(crate) fn validate(
        target: Option<PaneId>,
        workspace: Option<usize>,
        split_ratio: Option<f64>,
        direction: Option<SplitDirection>,
    ) -> std::result::Result<Self, ControlResponse> {
        if target.is_some() && workspace.is_some() {
            return Err(ControlResponse::error_with(
                ControlErrorCode::InvalidArgument,
                "--target opens the pane in that pane's workspace; pass --target or --workspace, not both",
            ));
        }
        let split_ratio = split_ratio
            .map(|value| validate_ratio("--split-ratio", value))
            .transpose()?;
        Ok(Self {
            target,
            split_ratio,
            direction,
        })
    }

    /// Refuse a direction where the new pane would split no tile, before it exists. `floats` is
    /// whether a rule floats the new pane, and `splits_tile` whether the pane it would split is a
    /// tile of the workspace it lands in.
    pub(crate) fn check_direction(
        self,
        floats: bool,
        layout: crate::layout::model::LayoutKind,
        splits_tile: bool,
    ) -> std::result::Result<(), ControlResponse> {
        let refusal = if self.direction.is_none() {
            return Ok(());
        } else if floats {
            "a floating pane splits no tile, so it has no --direction"
        } else if layout != crate::layout::model::LayoutKind::Dwindle {
            "--direction splits a Dwindle tile; this workspace is not Dwindle"
        } else if !splits_tile {
            "there is no tile to split, so --direction has nothing to act on"
        } else {
            return Ok(());
        };
        Err(ControlResponse::error_with(
            ControlErrorCode::Unsupported,
            refusal,
        ))
    }

    /// Refuse a ratio the new pane would have nothing to apply to, before it exists. The rules are
    /// `pane set --split-ratio`'s, for the pane as it would land: `floats` when a rule floats it,
    /// and `in_split` when it would share a split with another tile.
    pub(crate) fn check_ratio(
        self,
        floats: bool,
        layout: crate::layout::model::LayoutKind,
        in_split: bool,
    ) -> std::result::Result<(), ControlResponse> {
        self.ratio_edit()
            .map_or(Ok(()), |edit| edit.check_sizes(floats, layout, in_split))
    }

    /// The `pane set` edit that sizes the new pane, applied in the same layout change as the spawn.
    pub(crate) fn ratio_edit(self) -> Option<PaneEdit> {
        self.split_ratio.map(|share| PaneEdit {
            split_ratio: Some(share),
            ..PaneEdit::default()
        })
    }
}

/// A validated `layout set`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct LayoutEdit {
    pub kind: Option<crate::layout::model::LayoutKind>,
    pub master_ratio: Option<f32>,
    pub tidy: bool,
}

impl LayoutEdit {
    pub(crate) fn validate(
        layout: Option<ControlLayoutKind>,
        master_ratio: Option<f64>,
        tidy: bool,
    ) -> std::result::Result<Self, ControlResponse> {
        let master_ratio = master_ratio
            .map(|value| validate_ratio("--master-ratio", value))
            .transpose()?;
        if layout.is_none() && master_ratio.is_none() && !tidy {
            return Err(ControlResponse::error_with(
                ControlErrorCode::InvalidArgument,
                "layout set needs a layout, --master-ratio, or --tidy",
            ));
        }
        Ok(Self {
            kind: layout.map(TryInto::try_into).transpose()?,
            tidy,
            master_ratio,
        })
    }

    /// Refuse a master ratio for a workspace that will not be Master, before anything changes.
    pub(crate) fn check(
        self,
        current: crate::layout::model::LayoutKind,
    ) -> std::result::Result<(), ControlResponse> {
        if self.tidy && self.kind.unwrap_or(current) != crate::layout::model::LayoutKind::Spatial {
            return Err(ControlResponse::error_with(
                ControlErrorCode::Unsupported,
                "--tidy requires a Spatial workspace",
            ));
        }
        if self.master_ratio.is_some()
            && self.kind.unwrap_or(current) != crate::layout::model::LayoutKind::Master
        {
            return Err(ControlResponse::error_with(
                ControlErrorCode::Unsupported,
                "--master-ratio sizes a Master workspace; pass `master` or set it on one",
            ));
        }
        Ok(())
    }
}

/// Refuse a write whose `--if-revision` the layout has moved past.
pub(crate) fn check_if_revision(
    if_revision: Option<u64>,
    current: Option<u64>,
) -> std::result::Result<(), ControlResponse> {
    match if_revision {
        Some(expected) if current != Some(expected) => Err(ControlResponse::error_with(
            ControlErrorCode::Conflict,
            match current {
                Some(current) => format!(
                    "the layout is at revision {current}, not {expected}; read it again with `layout get`"
                ),
                None => format!("the layout has no revision yet, not {expected}"),
            },
        )),
        _ => Ok(()),
    }
}

/// Refuse a `layout get --workspace` that names no workspace, rather than answering with an empty
/// list a script would read as "that workspace has no panes".
pub(crate) fn validate_layout_workspace(
    workspace: Option<usize>,
) -> std::result::Result<(), ControlResponse> {
    match workspace {
        Some(index) if !(1..=crate::layout::model::WORKSPACE_COUNT).contains(&index) => {
            Err(ControlResponse::error_with(
                ControlErrorCode::InvalidArgument,
                format!(
                    "workspace {index} does not exist; expected 1-{}",
                    crate::layout::model::WORKSPACE_COUNT
                ),
            ))
        }
        _ => Ok(()),
    }
}

/// A stored `f32` ratio as the report prints it: rounded to six places, so a share set to `0.6`
/// reads back as `0.6` rather than as its nearest `f32`.
fn report_ratio(value: f32) -> f64 {
    (f64::from(value) * 1e6).round() / 1e6
}

impl CellRect {
    /// Whole cells, rounded the way a rendered rect lands on the grid.
    pub(crate) fn from_float(rect: tui_lipan::FloatRect) -> Self {
        Self {
            x: rect.x.round() as i32,
            y: rect.y.round() as i32,
            width: rect.w.round().max(0.0) as u32,
            height: rect.h.round().max(0.0) as u32,
        }
    }
}

impl FractionRect {
    /// Rounded to six decimal places, which is finer than one cell of any canvas a terminal has.
    ///
    /// Geometry is `f32` internally - a stored float of `0.42` comes back as `0.41999998` - and
    /// JSON widens it to `f64`, so without rounding a script reads `0.4199999784811949` for a pane
    /// that is plainly 42% wide.
    pub(crate) fn of_canvas(rect: tui_lipan::FloatRect, canvas: (u16, u16)) -> Self {
        let fraction = |value: f32, extent: u16| {
            let fraction = f64::from(value) / f64::from(extent.max(1));
            (fraction * 1e6).round() / 1e6
        };
        Self {
            x: fraction(rect.x, canvas.0),
            y: fraction(rect.y, canvas.1),
            width: fraction(rect.w, canvas.0),
            height: fraction(rect.h, canvas.1),
        }
    }
}

/// The whole `data` value of an `agents list` reply. See [`PaneListPayload`].
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(transparent)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct AgentListPayload(pub Vec<AgentInfo>);

/// Discovery lists choose one row per native conversation within a publisher. Commands targeting
/// an exact reference can still resolve the other rows.
#[derive(Clone, Copy)]
pub(crate) enum AgentListing {
    Conversations,
    AllSlots,
}

impl AgentListing {
    pub(crate) fn runtimes(
        self,
        runtimes: Vec<crate::session::protocol::AgentRuntime>,
        rows: &[crate::session::protocol::PublishedRow],
    ) -> impl Iterator<Item = crate::session::protocol::AgentRuntime> {
        let hidden = match self {
            Self::Conversations => crate::session::protocol::hidden_agent_slots(rows),
            Self::AllSlots => Default::default(),
        };
        runtimes.into_iter().filter(move |runtime| {
            runtime
                .reference
                .slot
                .as_ref()
                .is_none_or(|slot| !hidden.contains(slot))
        })
    }
}

/// Where an agent runs, as `agents-overview` reports it and `agent-go` takes it back.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct AgentLocationSpec {
    /// The connected host, spelled the way `--remote` takes it. Absent for this machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    pub session: String,
    pub pane: PaneId,
    /// The published row, for a program running several agents in one pane.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub row: Option<crate::session::protocol::RowKey>,
}

/// One agent anywhere this UI knows about.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct GlobalAgentInfo {
    pub location: AgentLocationSpec,
    /// Whether the agent accepts mid-turn input, according to the server's definition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow_ups: Option<bool>,
    /// The agent's name (`Codex`, `Claude Code`). Several runs of one program share it.
    pub label: String,
    /// What the agent works on, when it named its work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// `working`, `blocked`, `done`, `idle`, `error`, or a publisher's own word, as the agent
    /// reported it. Looking at the agent does not change it; see [`Self::unseen`].
    pub state: String,
    /// The agent is idle or done after a run the user has not looked at yet.
    #[serde(default)]
    pub unseen: bool,
    /// Why the agent is in its state, as it said (`Permission required`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// A blocker recognized in the live screen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocker: Option<std::sync::Arc<crate::session::protocol::AgentBlocker>>,
    /// The repository the agent works in, named after its primary checkout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// The branch checked out where the agent works.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// In the session on screen.
    pub here: bool,
}

/// `agents-overview`: most urgent first, the order the Agents view and tab use.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(transparent)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct GlobalAgentListPayload(pub Vec<GlobalAgentInfo>);

/// `extensions-status` on a session endpoint: the extensions that session holds itself.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct ExtensionDeploymentReport {
    pub session: String,
    pub deployments: Vec<ExtensionDeploymentInfo>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct ExtensionDeploymentInfo {
    pub extension: String,
    /// Content digest of the files the deployment runs from.
    pub digest: String,
    /// Increases with every deployment this session records.
    pub generation: u64,
    pub deployed_at_unix_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub files: usize,
    pub size: u64,
    pub status: ExtensionDeploymentStatus,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub services: Vec<SessionServiceStatus>,
    /// Comparison made by the CLI against its installed copy, absent on the session endpoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_copy: Option<ExtensionLocalCopy>,
    /// Why the deployment cannot run, when it cannot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct SessionServiceStatus {
    pub name: String,
    pub state: SessionServiceState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub enum SessionServiceState {
    /// Asked to start; no process has been reported yet.
    Starting,
    Running,
    /// Exited, and waiting out its backoff before the next start.
    Restarting,
    /// Not running and not due to start again. `reason` says why.
    Stopped,
}

impl SessionServiceState {
    pub fn id(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Restarting => "restarting",
            Self::Stopped => "stopped",
        }
    }
}

/// How a deployment compares with the copy installed where the CLI runs.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub enum ExtensionLocalCopy {
    Matches,
    Differs,
    NotInstalled,
    /// Installed, but there is no one readable copy to compare: its files could not be read, or
    /// more than one installation declares the ID.
    Unavailable,
}

impl ExtensionLocalCopy {
    pub fn id(self) -> &'static str {
        match self {
            Self::Matches => "matches",
            Self::Differs => "differs",
            Self::NotInstalled => "not-installed",
            Self::Unavailable => "unavailable",
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub enum ExtensionDeploymentStatus {
    /// Stored, verified, and ready for the session to run.
    Deployed,
    /// Recorded, but its files no longer verify. The reason says what changed.
    Unavailable,
}

/// The most file bytes one `agent-attach` chunk carries. Each chunk over `--remote` is an SSH
/// round trip of its own, so chunks are large, and still well inside [`MAX_CONTROL_MESSAGE`] once
/// encoded.
pub const AGENT_ATTACH_CHUNK_BYTES: usize = 2 * 1024 * 1024;

/// One chunk's answer to `agent-attach`: how much of the file the session holds, and once the
/// last chunk is in, where it keeps the file.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct AgentAttachmentUpload {
    pub received: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// One chunk's answer to `extensions-deploy`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct ExtensionDeploymentUpload {
    pub extension: String,
    pub digest: String,
    pub received: u64,
    pub size: u64,
    pub complete: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<u64>,
    /// The session already runs these files with these settings, so nothing was restarted.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unchanged: bool,
}

/// `extensions-undeploy`: whether anything was removed.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct ExtensionUndeployReport {
    pub extension: String,
    pub removed: bool,
}

/// Lifecycle state of a client-owned SSH port forward.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub enum PortForwardStatus {
    Starting,
    Ready,
    Reconnecting,
    AuthRequired,
    Failed,
}

/// One client-owned SSH port forward reported by `ports-list` and `ports-forward`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct PortForwardInfo {
    /// Target host specification (`alias` or `ssh://[user@]host[:port]`).
    pub target: String,
    /// Human-readable target label shown in the UI.
    pub target_label: String,
    /// Remote host forwarded on the far end (`localhost` for remote loopback, or explicit host).
    pub remote_host: String,
    /// Destination TCP port on the remote host.
    pub remote_port: u16,
    /// Local loopback TCP port on `127.0.0.1`, if reserved or listening.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_port: Option<u16>,
    pub state: PortForwardStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// `ports-list`: active and failed client-owned port forwards.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(transparent)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct PortForwardListPayload(pub Vec<PortForwardInfo>);

/// `ports-close`: whether a matching forward was closed.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct PortForwardClosed {
    pub removed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forward: Option<PortForwardInfo>,
}

/// `extension-runtime-status`: what this client runs where.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct ExtensionRuntimeReport {
    /// One per host this client runs placed processes on: `local`, or a remote host.
    pub runtimes: Vec<ExtensionRuntimeInfo>,
    /// Instances of placed services, one per host or session their placement asks for.
    pub instances: Vec<PlacedInstanceInfo>,
    /// Every placed process that is starting or running, services, commands, and tab listings
    /// alike.
    pub processes: Vec<PlacedProcessInfo>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct ExtensionRuntimeInfo {
    pub host: String,
    /// The connection's epoch. A reconnect is a new epoch.
    pub epoch: u64,
    /// `connecting`, `ready`, or `unavailable`.
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<String>,
    /// The host's Rozi version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<UnavailableInfo>,
}

/// Why something placed is not running.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct UnavailableInfo {
    /// `unsupported-platform`, `runtime-unsupported`, `missing-executable`, `bundle-failed`,
    /// `runtime-unreachable`, `no-session`, or `spawn-failed`.
    pub code: String,
    pub message: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct PlacedInstanceInfo {
    /// Public service name, `<extension>.<service>`.
    pub service: String,
    pub extension: String,
    /// `active-session`, `each-host`, or `each-session`.
    pub placement: String,
    pub host: String,
    /// The session this instance is bound to, for a per-session or active-session placement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    pub generation: String,
    /// Content digest of the files the instance runs from.
    pub bundle: String,
    /// `running`, `restarting`, `stopped`, or `unavailable`.
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<UnavailableInfo>,
    pub failures: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct PlacedProcessInfo {
    pub extension: String,
    /// `service`, `command`, or `tab`.
    pub kind: String,
    /// The service, command, or tab id.
    pub id: String,
    pub host: String,
    pub generation: String,
    pub bundle: String,
    /// `pending`, `starting`, or `running`.
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
}

/// One pane's captured screen, as `capture-pane` and `agents read` report it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct PaneCapture {
    pub id: PaneId,
    /// The terminal title, which several detection rules match instead of the screen. A capture
    /// without it cannot stand in for what the detector saw.
    pub title: Option<String>,
    #[serde(flatten)]
    pub content: CaptureContent,
}

impl PaneCapture {
    /// Let serde encode the envelope, then move the large payload into
    /// the JSON value. Serializing the full capture would copy every line.
    pub(crate) fn into_response(mut self) -> ControlResponse {
        let payload = self.content.take_payload();
        CaptureContent::restore_payload(ControlResponse::ok(self), payload)
    }
}

/// A capture's content, tagged by `render` as the request asked for it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "render", rename_all = "kebab-case")]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub enum CaptureContent {
    /// Plain text.
    Text { text: String },
    /// SGR-styled text; print it to a terminal to see the captured colors.
    Ansi { text: String },
    /// A PNG image. The control protocol carries JSON, so the bytes travel base64-encoded; the
    /// CLI decodes them before writing.
    Png { png_base64: String },
    /// Styled runs, the cursor, and images, as JSON.
    Spans { frame: SpanFrame },
}

impl CaptureContent {
    /// Take the text or PNG payload out, with the JSON key it is written under. Spans are left in
    /// place: they are structured, not one large string.
    fn take_payload(&mut self) -> Option<(&'static str, String)> {
        match self {
            Self::Text { text } | Self::Ansi { text } => Some(("text", std::mem::take(text))),
            Self::Png { png_base64 } => Some(("png_base64", std::mem::take(png_base64))),
            Self::Spans { .. } => None,
        }
    }

    /// Move a payload [`take_payload`](Self::take_payload) took into the encoded reply.
    fn restore_payload(
        mut response: ControlResponse,
        payload: Option<(&'static str, String)>,
    ) -> ControlResponse {
        if let (Some((key, payload)), Some(data)) = (payload, response.data.as_mut()) {
            data[key] = serde_json::Value::String(payload);
        }
        response
    }
}

/// [`SpanFrame::format`]: what a consumer checks before reading the rest.
pub const SPAN_FRAME_FORMAT: &str = "rozi-spans";
/// [`SpanFrame::version`]. Bump when older consumers cannot preserve frame semantics, including
/// required additive fields. Version 2 preserves image stacking and underlying glyphs.
pub const SPAN_FRAME_VERSION: u32 = 2;

/// The visible grid as styled runs, from a `spans` capture.
///
/// Versioned on its own, apart from the control API, so the frame can change without the requests
/// around it. Consumers must ignore fields they do not know.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct SpanFrame {
    /// Always `"rozi-spans"`.
    pub format: String,
    /// The frame format's version, currently 2.
    pub version: u32,
    /// The grid's size in cells.
    pub width: u16,
    pub height: u16,
    /// The colors a color name, and an absent color, stand for in this capture.
    pub palette: SpanPalette,
    /// Absent when the frame has no cursor: a UI capture whose focused widget places none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<SpanCursor>,
    /// One entry per row, top to bottom, each the row's runs left to right. The runs tile the row
    /// from column 0 without gaps or overlaps, except that blank cells in the default style at the
    /// end of a row are left out: a column past the last run is a space in default colors, and a
    /// blank row is `[]`.
    pub rows: Vec<Vec<SpanRun>>,
    /// Images a program displayed, back to front.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<SpanImage>,
}

/// Adjacent cells of one row that share a style. Only what differs from the default is present:
/// a run with no `fg` is drawn in the default foreground, and one with no `bold` is not bold.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct SpanRun {
    /// First column the run covers.
    pub x: u16,
    /// Columns the run covers. A wide glyph counts two, so `width` can exceed the number of
    /// characters in `text`; map columns with `x` and `width`, not by counting characters.
    pub width: u16,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fg: Option<SpanColor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bg: Option<SpanColor>,
    /// Absent when an underline takes the text's color.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub underline_color: Option<SpanColor>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bold: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dim: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub italic: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub underline: Option<SpanUnderline>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reverse: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub strikethrough: bool,
}

/// A color, kept symbolic rather than resolved: an ANSI name, a 256-color index from 16 to 255, or
/// `"#rrggbb"`. ANSI slots 0-15 are always names, however the program asked for them. Resolve a
/// name through [`SpanFrame::palette`]; indexes 16-255 are the standard xterm cube and gray ramp.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub enum SpanColor {
    Indexed(u8),
    Named(AnsiColorName),
    Rgb(String),
}

/// The 16 ANSI colors, in slot order: slot 7 is `white`, slot 15 `bright-white`.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub enum AnsiColorName {
    Black,
    Red,
    Green,
    Yellow,
    Blue,
    Magenta,
    Cyan,
    White,
    BrightBlack,
    BrightRed,
    BrightGreen,
    BrightYellow,
    BrightBlue,
    BrightMagenta,
    BrightCyan,
    BrightWhite,
}

/// What a capture's colors resolve to, each `"#rrggbb"`: the same colors a PNG of it is drawn in.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct SpanPalette {
    /// What a run without `fg` is drawn in.
    pub foreground: String,
    /// What a run without `bg` is drawn on.
    pub background: String,
    /// The 16 ANSI colors, in [`AnsiColorName`] order.
    pub ansi: Vec<String>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub enum SpanUnderline {
    Single,
    Double,
    Curly,
    Dotted,
    Dashed,
}

/// Where the cursor is and how it is drawn.
///
/// A pane capture takes the shape and blink from what the program asked for, a blinking block
/// until it asks; a UI capture from the focused widget. A blinking cursor is reported as lit.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct SpanCursor {
    pub x: u16,
    pub y: u16,
    /// `false` when the program hid the cursor.
    pub visible: bool,
    pub shape: SpanCursorShape,
    pub blinking: bool,
    /// Absent when the cursor takes the color of the text under it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<SpanColor>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub enum SpanCursorShape {
    Block,
    HollowBlock,
    Underline,
    Bar,
}

/// An image a program displayed, such as through the Kitty graphics protocol.
///
/// Covered cells may hold a stand-in, `▀` in the image's top and bottom colors. Negative planes
/// preserve glyphs above the image; underlying cells retain the text replaced by stand-ins.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct SpanImage {
    /// The cells the image is laid out over. It is scaled to fit inside, keeping its shape, from
    /// the top-left corner.
    pub x: i16,
    pub y: i16,
    pub width: u16,
    pub height: u16,
    /// The size of the pixels the capture holds. An image that runs past the grid is cropped to
    /// it first, so this can be less than what the program sent.
    pub pixel_width: u32,
    pub pixel_height: u32,
    /// Stretch pixels to their cell box, preserving terminal tile coverage across capture fonts.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fill_cell_box: bool,
    /// Kitty stacking order. Negative values draw beneath text; defaults to zero.
    #[serde(default)]
    pub z_index: i32,
    /// Original cells beneath image stand-ins, row-major in the image's cell area. Each entry
    /// uses a run's text and style, with width 1 and x relative to the image's left edge. A wide
    /// glyph's continuation is a separate entry with empty text. Hidden/offscreen cells and text
    /// fully covered by opaque non-negative image planes are null.
    /// Glyph room and visible block cursors can keep text contributing beyond an opaque cell.
    /// Other cursor shapes retain anonymous whitespace with the original span and styles.
    /// Absent when no original cells were captured. Required to reconstruct glyphs and their
    /// backgrounds before compositing translucent images in PNG exports.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub underlying_cells: Vec<Option<SpanRun>>,
    /// Absent when the image shows in every cell of its area. Otherwise one entry per row of the
    /// area, each the `[x, width]` column ranges of that row still showing it; whatever is drawn
    /// over an image, such as an overlay or another pane, hides it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visible: Option<Vec<Vec<(i16, u16)>>>,
    /// Those pixels as a base64 PNG at `pixel_width` x `pixel_height`, with alpha, when the
    /// capture asked for `image_pixels`. Pixels on a cell that does not show the image are
    /// transparent, so the PNG holds only what the capture shows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub png_base64: Option<String>,
    /// In a recording, the content id of the `image` event holding these pixels. Never set in a
    /// capture.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

/// The whole client's frame, as `capture-ui` reports it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct UiCapture {
    /// The frame's size in terminal cells.
    pub width: u16,
    pub height: u16,
    #[serde(flatten)]
    pub content: CaptureContent,
}

impl UiCapture {
    /// Like [`PaneCapture::into_response`]: a full-screen capture moves its payload, not copies it.
    pub(crate) fn into_response(mut self) -> ControlResponse {
        let payload = self.content.take_payload();
        CaptureContent::restore_payload(ControlResponse::ok(self), payload)
    }
}

/// What `split` answers with once the pane exists.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct NewPaneAccepted {
    pub id: PaneId,
    pub accepted: bool,
    pub pty_ready: bool,
}

/// Largest width or height `split --size` accepts, in cells.
///
/// Far beyond any screen, so a script can lay out everything it wants to capture at once, but
/// bounded because every cell is allocated up front in both the server's and each client's parser.
pub const MAX_PANE_SIZE_CELLS: u16 = 1000;

/// A terminal size in cells, as `split --size COLSxROWS` spells it.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct PaneSize {
    #[cfg_attr(feature = "schema-gen", schemars(range(min = 1, max = MAX_PANE_SIZE_CELLS)))]
    pub cols: u16,
    #[cfg_attr(feature = "schema-gen", schemars(range(min = 1, max = MAX_PANE_SIZE_CELLS)))]
    pub rows: u16,
}

impl PaneSize {
    /// Parse `COLSxROWS`, for example `100x220`.
    pub fn parse(value: &str) -> std::result::Result<Self, String> {
        let invalid = || format!("--size takes COLSxROWS, for example 100x220, not `{value}`");
        let (cols, rows) = value.split_once(['x', 'X']).ok_or_else(invalid)?;
        let size = Self {
            cols: cols.parse().map_err(|_| invalid())?,
            rows: rows.parse().map_err(|_| invalid())?,
        };
        size.validate()?;
        Ok(size)
    }

    /// Refuse a size with an empty or oversized side. Checked again where the pane is spawned,
    /// because a request can arrive as raw JSON without passing through [`PaneSize::parse`].
    pub fn validate(self) -> std::result::Result<(), String> {
        let range = 1..=MAX_PANE_SIZE_CELLS;
        if range.contains(&self.cols) && range.contains(&self.rows) {
            Ok(())
        } else {
            Err(format!(
                "pane size {}x{} is out of range; each side must be 1 to {MAX_PANE_SIZE_CELLS} cells",
                self.cols, self.rows
            ))
        }
    }
}

/// What `pane-logging` answers with.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct PaneLoggingState {
    pub id: PaneId,
    pub enabled: bool,
    /// Where the log is being written, absent once logging is off.
    pub path: Option<String>,
}

/// Longest label `record-mark` keeps, in characters.
pub const MAX_RECORDING_MARK_CHARS: usize = 256;
/// `record-start`'s frame-rate ceiling when none is given, and the range one may take.
pub const DEFAULT_RECORDING_MAX_FPS: u32 = 30;
pub const MAX_RECORDING_MAX_FPS: u32 = 120;
/// How long a recording runs when no `duration_ms` is given, and the longest one may be.
pub const DEFAULT_RECORDING_DURATION_MS: u64 = 24 * 60 * 60 * 1000;
pub const MAX_RECORDING_DURATION_MS: u64 = 7 * 24 * 60 * 60 * 1000;
/// How large a recording grows when no `max_bytes` is given.
pub const DEFAULT_RECORDING_MAX_BYTES: u64 = 1024 * 1024 * 1024;

/// A running recording, as `record-start` and `record-list` report it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct RecordingInfo {
    pub id: u64,
    pub session: String,
    pub pane: PaneId,
    /// Where the file is, on the session server's host.
    pub path: String,
    pub started_at_unix_ms: u64,
    pub elapsed_ms: u64,
    pub max_fps: u32,
    pub duration_ms: u64,
    pub max_bytes: u64,
    /// Held by a foreground `record pane`, which stops it on exit.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub follow: bool,
    #[serde(flatten)]
    pub totals: crate::recording::RecordingTotals,
}

/// A finished recording, as `record-stop` and a followed `record-start` report it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct RecordingStopped {
    pub id: u64,
    pub pane: PaneId,
    pub path: String,
    pub reason: crate::recording::EndReason,
    pub elapsed_ms: u64,
    /// Why writing failed, for a `write-failed` reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(flatten)]
    pub totals: crate::recording::RecordingTotals,
}

/// What `record-stop` answers with: every recording it stopped, in id order.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct RecordingStopList {
    pub stopped: Vec<RecordingStopped>,
}

/// What `record-list` answers with.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(transparent)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct RecordingListPayload(pub Vec<RecordingInfo>);

/// What `record-mark` answers with: the recordings that got the mark.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct RecordingMarked {
    pub ids: Vec<u64>,
}

/// A UI recording, as `record-ui-start` reports it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct UiRecordingInfo {
    /// Where the file is, on the UI's host.
    pub path: String,
    pub started_at_unix_ms: u64,
    pub max_fps: u32,
    pub duration_ms: u64,
    pub max_bytes: u64,
}

/// A finished UI recording, as `record-ui-stop` reports it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct UiRecordingStopped {
    pub path: String,
    pub reason: crate::recording::EndReason,
    pub elapsed_ms: u64,
    /// Why writing failed, for a `write-failed` reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(flatten)]
    pub totals: crate::recording::RecordingTotals,
}

/// What `agents prompt` answers with when it was asked not to wait.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct AgentPromptAccepted {
    pub accepted: bool,
    #[serde(rename = "ref")]
    pub reference: crate::session::protocol::AgentRef,
}

/// The coding agents `agents-available` found.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct LaunchableAgentList {
    pub agents: Vec<LaunchableAgent>,
}

/// One agent a pane can start. Exactly one of `argv` and `command` is set, to pass on to
/// `new-pane` as it is.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct LaunchableAgent {
    /// The agent definition's id, or `custom:<label>` for an entry of the user's own.
    pub id: String,
    pub label: String,
    /// The program's absolute path on the session's host and its configured arguments.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub argv: Option<Vec<String>>,
    /// A command line for the shell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
}

/// A question an agent's dialog waits at, read from its screen.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct AgentQuestion {
    /// Names this asking of the question, for `agents answer`.
    pub id: String,
    #[serde(rename = "ref")]
    pub reference: crate::session::protocol::AgentRef,
    /// What the dialog says above its options, a line per row.
    pub text: String,
    /// Whether `text` is all of it. When false, the start of the dialog was not found on screen,
    /// so part of what it asks may be missing.
    pub complete: bool,
    pub options: Vec<AgentQuestionOption>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct AgentQuestionOption {
    /// The number to answer with, counting from 1.
    pub number: usize,
    pub label: String,
    /// What the dialog says about the option beside or below its label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Whether the agent's own cursor is at this option.
    #[serde(default)]
    pub selected: bool,
}

/// The question an agent waits at, or null when its screen shows none that can be read.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(transparent)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct AgentQuestionLookup(pub Option<AgentQuestion>);

/// What `agents answer` answers with once the option was picked.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct AgentAnswered {
    #[serde(rename = "ref")]
    pub reference: crate::session::protocol::AgentRef,
    pub option: usize,
    pub label: String,
    /// Whether the question left the screen. When false, Enter was sent but the agent still shows
    /// it.
    pub closed: bool,
}

/// What `agents seen` answers with once finished runs were marked as looked at.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct AgentSeenResult {
    #[serde(rename = "ref")]
    pub reference: crate::session::protocol::AgentRef,
    /// Noticed runs now marked as seen.
    pub seen: u64,
    /// Total noticed runs (`completions - answered`) finished so far.
    pub noticed: u64,
}

/// The id an asker's session keeps its copy of a request under, once the session `instance`
/// accepted it as `id`.
pub(crate) fn sent_request_id(
    instance: &crate::session::protocol::SessionInstanceId,
    id: &str,
) -> String {
    format!("sent/{instance}/{id}")
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

/// What a resolved `agents wait` - or an `agents prompt --wait` - answers with.
///
/// `agent` is absent when the condition that resolved the wait is the agent no longer being there
/// (`gone`), which is the one outcome with nothing left to describe.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct AgentWaitResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response: Option<AgentResponse>,
    #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
    pub reference: Option<crate::session::protocol::AgentRef>,
    pub condition: AgentWaitCondition,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<AgentPromptResult>,
    pub agent: Option<crate::session::protocol::AgentRuntime>,
}

/// The requested terminal representation of a prompted turn. Semantic content is returned
/// separately in [`AgentWaitResult::response`].
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "kebab-case")]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub enum AgentPromptResult {
    Terminal { capture: PaneCapture },
}

/// The latest retained response, or null when this agent has not published one.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(transparent)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct AgentResponseLookup(pub Option<AgentResponse>);

/// The latest responses kept for an agent's conversation, oldest first.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct AgentResponseList {
    pub responses: Vec<AgentResponse>,
}

/// One response for a row owned by an open agent publisher. Sent beside, never inside, rows.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct PublishedAgentResponse {
    pub id: String,
    pub seq: u64,
    pub response: AgentResponsePayload,
}

impl PublishedAgentResponse {
    /// Bytes this response takes on the wire, which the per-update budget counts.
    pub fn wire_len(&self) -> usize {
        serde_json::to_vec(self).map_or(usize::MAX, |bytes| bytes.len())
    }
}

/// Content supplied by an integration, separate from lifecycle metadata.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct AgentResponsePayload {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub read_requests: Vec<String>,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    #[serde(deserialize_with = "crate::session::protocol::tolerant::deserialize")]
    #[cfg_attr(feature = "schema-gen", schemars(with = "AgentResponseSource"))]
    pub source: AgentResponseSource,
    pub fidelity: AgentResponseFidelity,
    pub complete: bool,
    #[serde(default)]
    pub truncated: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct AgentResponse {
    pub response_id: u64,
    #[serde(flatten)]
    pub content: AgentResponsePayload,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub enum AgentResponseSource {
    NativeHook,
    NativeApi,
    Transcript,
    Acp,
    Terminal,
    AlternateScreenHistory,
    // An explicit `agents reply` to a request. (A plain comment, as for `ControlErrorCode`.)
    AgentCli,
}

impl AgentResponseSource {
    /// Whether the text was read off the agent's screen, rather than given as a message.
    pub fn is_screen(self) -> bool {
        matches!(self, Self::Terminal | Self::AlternateScreenHistory)
    }
}

/// Strongest evidence of delivery observed by the session.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub enum AgentRequestDelivery {
    Typed,
    Shown,
    Read,
    #[serde(other)]
    Unknown,
}

/// Where an agent request is.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub enum AgentRequestState {
    /// Waiting to be delivered; `reason` says why.
    Queued,
    /// Typed into the agent and not yet answered.
    Active,
    Answered,
    /// Delivery of a one-way message was confirmed.
    Delivered,
    Failed,
    Cancelled,
    #[serde(other)]
    Unknown,
}

impl AgentRequestState {
    pub fn is_resolved(self) -> bool {
        matches!(
            self,
            Self::Answered | Self::Delivered | Self::Failed | Self::Cancelled | Self::Unknown
        )
    }
}

/// How many lowercase hex digits follow `rq_` in a request id. Ids live in one session's store,
/// which never holds two alike, so this only has to keep an id an agent remembers from before a
/// restart from naming a new request.
pub(crate) const AGENT_REQUEST_ID_HEX_LEN: usize = 6;

/// An agent in another session, on this machine or on a trusted remote peer: optional peer
/// identity (absent for this machine), that session's name, the agent's handle there, and the
/// exact agent, which `rozi [--peer <PEER>] --session <SESSION> agents ask --ref <AGENT>` reaches.
/// A session recreated under the same name numbers its handles afresh, so only `agent`, whose
/// session instance and incarnation no later agent shares, keeps a reply from reaching another.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct AskerAddress {
    /// Trusted peer identity of the machine the asking agent runs on. Absent when the asker is on
    /// the same machine as the receiving session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer: Option<String>,
    pub session: String,
    pub handle: String,
    /// The asking agent, without the published row it was listed in, which does not change who
    /// it is.
    pub agent: crate::session::protocol::AgentRef,
}

/// One request from an agent, or from a script, to another agent of the same session.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct AgentRequestInfo {
    pub id: String,
    /// The request this one descends from at the top of its chain, or its own id.
    pub root: String,
    /// The request the asking agent was answering when it asked this one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// The back-and-forth this request belongs to, named by its first request: every exchange
    /// between the same two agents in the same native conversations, with what each one asked
    /// on its behalf. Absent from servers that predate conversations; read it as `root` then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation: Option<String>,
    /// The asking agent, absent when the caller was not an agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<crate::session::protocol::AgentRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_native_session: Option<String>,
    pub to: crate::session::protocol::AgentRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_native_session: Option<String>,
    /// What the asking and asked agents were called when the request was asked, such as
    /// `Claude Code`, so the request keeps naming them after they exit or are replaced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_label: Option<String>,
    /// The asking and asked agents' handles when the request was asked, such as `claude-1`. Absent
    /// for an asker outside the session, and from servers that predate handles.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_handle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_handle: Option<String>,
    /// Where an asker outside the session said it can be reached on this machine. It is the
    /// asker's own claim: shown, never used to route. Absent for an agent of the session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_address: Option<AskerAddress>,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_reply: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<AgentRequestDelivery>,
    pub state: AgentRequestState,
    /// Why the request is still queued, what became of it once typed in, or why it failed or
    /// was cancelled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response: Option<AgentResponse>,
    pub created_at_unix_ms: u64,
    pub updated_at_unix_ms: u64,
    /// When the request was typed into its agent; absent while it has not been.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivered_at_unix_ms: Option<u64>,
}

/// Where a request in the sending session's conversation view went.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct AgentDestination {
    pub session: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Whether the sender is watching the request for changes.
    pub tracking: bool,
}

/// A request without its prompt and answer, as `agent-requests` lists it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct AgentRequestSummary {
    pub id: String,
    pub root: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<crate::session::protocol::AgentRef>,
    pub to: crate::session::protocol::AgentRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_handle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_handle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_address: Option<AskerAddress>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_reply: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<AgentRequestDelivery>,
    pub state: AgentRequestState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Where the answer came from, so a list shows a terminal fallback without reading each one.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::session::protocol::tolerant::deserialize_option"
    )]
    #[cfg_attr(feature = "schema-gen", schemars(with = "Option<AgentResponseSource>"))]
    pub response_source: Option<AgentResponseSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_complete: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_truncated: Option<bool>,
    pub created_at_unix_ms: u64,
    pub updated_at_unix_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivered_at_unix_ms: Option<u64>,
    /// Destination shown on a read-only copy in the sending session's conversation view.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_session: Option<AgentDestination>,
    /// Earlier requests of this conversation were evicted from the session server's history.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub earlier_evicted: bool,
}

impl AgentRequestInfo {
    /// The conversation this request belongs to; a request from an older server is its chain's.
    pub fn conversation(&self) -> &str {
        self.conversation.as_deref().unwrap_or(&self.root)
    }
}

/// The reason of a request whose agent promised to reply after the turn it was delivered in.
pub const REPLY_LATER_REASON: &str = "the agent will reply later";

impl AgentRequestSummary {
    /// An accepted ask for which the sender has no live delivery or reply status.
    pub fn sent_only(&self) -> bool {
        !self.state.is_resolved() && self.to_session.as_ref().is_some_and(|dest| !dest.tracking)
    }

    pub fn waiting(&self) -> bool {
        !self.no_reply && !self.state.is_resolved() && !self.sent_only()
    }

    /// The conversation this request belongs to; a request from an older server is its chain's.
    pub fn conversation(&self) -> &str {
        self.conversation.as_deref().unwrap_or(&self.root)
    }

    /// Whether its agent promised to reply after the turn it was delivered in.
    pub fn answering_later(&self) -> bool {
        self.state == AgentRequestState::Active
            && self.reason.as_deref() == Some(REPLY_LATER_REASON)
    }
}

impl From<&AgentRequestInfo> for AgentRequestSummary {
    fn from(request: &AgentRequestInfo) -> Self {
        Self {
            id: request.id.clone(),
            root: request.root.clone(),
            parent: request.parent.clone(),
            conversation: request.conversation.clone(),
            from: request.from.clone(),
            to: request.to.clone(),
            from_label: request.from_label.clone(),
            to_label: request.to_label.clone(),
            from_handle: request.from_handle.clone(),
            to_handle: request.to_handle.clone(),
            from_address: request.from_address.clone(),
            state: request.state,
            no_reply: request.no_reply,
            reason: request.reason.clone(),
            response_source: request
                .response
                .as_ref()
                .map(|response| response.content.source),
            response_complete: request
                .response
                .as_ref()
                .map(|response| response.content.complete),
            response_truncated: request
                .response
                .as_ref()
                .map(|response| response.content.truncated),
            created_at_unix_ms: request.created_at_unix_ms,
            updated_at_unix_ms: request.updated_at_unix_ms,
            delivery: request.delivery,
            delivered_at_unix_ms: request.delivered_at_unix_ms,
            to_session: None,
            earlier_evicted: false,
        }
    }
}

/// What `agent-requests` answers with, oldest first. `agent-request` returns one in full.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(transparent)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct AgentRequestList(pub Vec<AgentRequestSummary>);

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub enum AgentResponseFidelity {
    Semantic,
    Rendered,
}

/// Caller identity verified by the session server. Environment hints alone never fill `pane`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct CallerContext {
    pub inside_rozi: bool,
    pub status: String,
    pub session: Option<CallerSession>,
    pub pane: Option<crate::session::protocol::PaneRef>,
    pub agent: Option<crate::session::protocol::AgentRuntime>,
    pub ui: CallerUi,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct CallerSession {
    pub name: String,
    pub instance: crate::session::protocol::SessionInstanceId,
    /// The session server's terminal engine. Older servers can report a different engine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_engine: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct CallerUi {
    pub available: bool,
    pub displays_session: Option<bool>,
    pub holds_session: Option<bool>,
    /// The emulator engine the UI draws panes with, fixed when the UI started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_engine: Option<String>,
}

/// Attachment identities supplied by a UI, independent of verified caller identity.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct UiContextMetadata {
    pub displayed_session: Option<crate::session::protocol::SessionInstanceId>,
    pub held_sessions: Vec<crate::session::protocol::SessionInstanceId>,
    /// Whether this window controls the layout of its displayed session.
    #[serde(default)]
    pub controls_layout: bool,
    /// The emulator engine this UI draws panes with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_engine: Option<String>,
}

/// What `metrics` answers with from a session server.
///
/// Deliberately not the same document a UI endpoint returns
/// ([`RuntimeMetrics`](crate::runtime_metrics::RuntimeMetrics)): a session server has no client
/// queues, no piped remote, and no orphan-output buffer to describe, so it reports the half of the
/// picture it actually owns rather than padding the other half with nulls.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct SessionMetricsReport {
    pub sampled_at_unix_ms: u64,
    pub server: crate::runtime_metrics::CachedServerRuntimeMetrics,
}

/// Largest action arguments and result, as encoded JSON.
pub const ACTION_PAYLOAD_BYTES: usize = 512 * 1024;
/// Longest deadline an action may declare.
pub const ACTION_DEADLINE_MAX_MS: u64 = 600_000;

/// How long an `invoke` can take at most. The server ends a call by its deadline, which a caller can
/// shorten but not lengthen.
pub(crate) fn longest_invoke_ms(timeout_ms: Option<u64>) -> u64 {
    timeout_ms
        .unwrap_or(ACTION_DEADLINE_MAX_MS)
        .min(ACTION_DEADLINE_MAX_MS)
}

fn empty_action_args() -> serde_json::Value {
    serde_json::Value::Object(serde_json::Map::new())
}

/// What a successful `invoke` answers with.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct InvocationResult {
    pub invocation_id: String,
    pub result: serde_json::Value,
}

/// One running action call.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct InvocationInfo {
    pub invocation_id: String,
    pub action: String,
    pub generation: u64,
    /// 1 for a call from outside an action, one more for each action calling another.
    pub depth: u8,
    pub deadline_unix_ms: u64,
}

/// An action a client may offer in its palette: it needs no arguments.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct PaletteAction {
    pub id: String,
    pub title: String,
}

/// A deployed action, callable with `invoke`. Separate from keybindable commands, which `run-action`
/// runs and which answer nothing.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct ActionInfo {
    pub id: String,
    pub title: String,
    pub args_schema: serde_json::Value,
    pub result_schema: serde_json::Value,
    pub deadline_ms: u64,
    pub concurrency: ActionConcurrency,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub enum ActionConcurrency {
    /// Calls may overlap.
    #[default]
    Parallel,
    /// A call while another runs answers `action-busy`.
    Singleton,
}

/// A notification retained by its session and presented independently by each client.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct SessionNotification {
    pub id: String,
    pub level: NotifyLevel,
    pub title: Option<String>,
    pub message: String,
    pub seq: u64,
}

/// How prominent a [`ControlCommand::Notify`] toast is.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub enum NotifyLevel {
    #[default]
    Info,
    Error,
}

impl NotifyLevel {
    pub fn parse_cli(value: &str) -> std::result::Result<Self, String> {
        match value.to_ascii_lowercase().as_str() {
            "info" => Ok(Self::Info),
            "error" => Ok(Self::Error),
            other => Err(format!(
                "unknown level `{other}`; expected `info` or `error`"
            )),
        }
    }
}

/// The answer to one control request, in the `{ok, data, error}` shape every control surface
/// speaks.
///
/// `Deserialize` because this crosses the session wire as well as the UI endpoint: a headless
/// [`ClientMessage::SessionControl`](crate::session::protocol::ClientMessage::SessionControl)
/// reply carries one of these, and the CLI reads it back as the same type the UI produced.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct ControlResponse {
    pub ok: bool,
    /// Stable failure category for scripts. Absent on successful replies and on replies from
    /// older Rozi versions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<ControlErrorCode>,
    /// The command's result. Absent when the command has none; a `null` result, such as an agent
    /// with no retained response, is `null`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present_data"
    )]
    pub data: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Keep a present `"data": null` as `Some(Value::Null)`; plain `Option` would read it as absent.
fn deserialize_present_data<'de, D>(deserializer: D) -> Result<Option<serde_json::Value>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    serde_json::Value::deserialize(deserializer).map(Some)
}

/// Why an unrecognized command cannot be served by this binary.
pub fn unsupported_command_reason(session: bool) -> &'static str {
    if session {
        concat!(
            "this session runs rozi ",
            env!("CARGO_PKG_VERSION"),
            ", which does not support this command"
        )
    } else {
        concat!(
            "this rozi ",
            env!("CARGO_PKG_VERSION"),
            " does not support this command"
        )
    }
}

impl ControlResponse {
    /// Typed refusal for a command this binary does not recognize.
    pub fn unsupported_command(session: bool) -> Self {
        Self::error_with(
            ControlErrorCode::Unsupported,
            unsupported_command_reason(session),
        )
    }

    pub fn ok(data: impl Serialize) -> Self {
        Self {
            ok: true,
            code: None,
            data: Some(serde_json::to_value(data).unwrap_or(serde_json::Value::Null)),
            error: None,
        }
    }
    pub fn empty() -> Self {
        Self {
            ok: true,
            code: None,
            data: None,
            error: None,
        }
    }
    pub fn error(message: impl Into<String>) -> Self {
        Self::error_with(ControlErrorCode::RequestFailed, message)
    }

    pub(crate) fn missing_pane(pane: PaneId, exit_code: Option<i32>) -> Self {
        Self::error_with(
            ControlErrorCode::PaneNotFound,
            exit_code.map_or_else(
                || format!("pane {pane} not found"),
                |code| format!("pane {pane} exited with code {code}"),
            ),
        )
    }

    pub fn error_with(code: ControlErrorCode, message: impl Into<String>) -> Self {
        Self {
            ok: false,
            code: Some(code),
            data: None,
            error: Some(message.into()),
        }
    }
}

/// Machine-readable control failure categories.
///
/// Human text may gain context or be reworded. These kebab-case values are the contract scripts
/// should branch on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub enum ControlErrorCode {
    InvalidRequest,
    RequestTimeout,
    MessageTooLarge,
    ExtensionInactive,
    UnknownEvent,
    PaneNotFound,
    TargetRequired,
    PaneNotRunning,
    SessionNotAttached,
    SessionNotConnected,
    InputLocked,
    ReadOnly,
    NotController,
    Unsupported,
    InvalidArgument,
    SpawnFailed,
    Conflict,
    Unavailable,
    AgentGone,
    AgentBlocked,
    AgentReplaced,
    StaleReference,
    Timeout,
    CursorExpired,
    RequestFailed,
    // A placed extension process asked for something no placed process may do, wherever it runs.
    // (Plain comments: a documented variant would turn the schema's closed enum into a `oneOf`.)
    NotPermitted,
    // A placed extension process asked about a session outside the host or session it was placed
    // for.
    OutOfScope,
    ActionNotFound,
    ActionBusy,
    ActionFailed,
    InvalidArguments,
    InvalidResult,
    InvocationCancelled,
    InvocationDepth,
    InvocationLimit,
    InvocationNotFound,
    InvocationTimeout,
}

/// Where a control request came from. Never part of the wire format: it is what the UI knows about
/// the connection, not anything the caller claims.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RequestOrigin {
    /// This machine's control endpoint.
    #[default]
    Local,
    /// The extension bridge of a remote runtime, by the epoch of the runtime connection it arrived
    /// over.
    Bridged { runtime: u64 },
}

/// Provenance carried automatically by the CLI for a process launched by an extension.
///
/// The opaque generation is a fencing token, not authentication: it rejects processes from a
/// retired runtime definition, but another process running as the same user is inside Rozi's trust
/// boundary and may be able to observe it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct ExtensionProvenance {
    pub id: String,
    pub generation: String,
}

/// Identifies one extension worker the server tracks for a caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct WorkerId(pub u64);

/// What authorizing a request established about its caller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtensionGrant {
    pub provenance: crate::control::ExtensionProvenance,
    /// Set when the caller presented a worker credential.
    pub worker: Option<crate::control::WorkerId>,
}

#[derive(Clone, Debug)]
pub struct ControlEnvelope {
    pub request: ControlRequest,
    pub reply: mpsc::Sender<ControlResponse>,
    /// The placed worker that sent this, as its credential established. Re-checked when the request
    /// is handled, so a worker revoked in between is refused.
    pub worker: Option<crate::control::WorkerId>,
    /// Names this request in a later [`Msg::ControlCallerGone`], when it should end with its caller.
    pub caller: Option<u64>,
}

impl ControlEnvelope {
    /// A request made by this client itself, or by an unplaced local process.
    pub fn local(request: ControlRequest, reply: mpsc::Sender<ControlResponse>) -> Self {
        Self {
            request,
            reply,
            worker: None,
            caller: None,
        }
    }
}

#[derive(Debug)]
pub struct ControlSocketGuard {
    path: PathBuf,
}

impl ControlSocketGuard {
    pub fn path(&self) -> &Path {
        &self.path
    }
}
impl Drop for ControlSocketGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Runtime endpoint directory. Delegates to [`crate::platform::paths::runtime_dir`] (cross-
/// platform plan Phase 3); the private-directory creation/validation policy itself lives in
/// [`crate::platform::fs_security`].
pub fn runtime_dir() -> std::io::Result<PathBuf> {
    crate::platform::paths::runtime_dir(&crate::platform::paths::PlatformEnv::from_process())
}

#[cfg(all(test, unix))]
fn runtime_dir_with_base(base: Option<PathBuf>) -> std::io::Result<PathBuf> {
    let env = crate::platform::paths::PlatformEnv {
        xdg_runtime_dir: base.filter(|path| path.is_absolute()),
        ..Default::default()
    };
    crate::platform::paths::runtime_dir(&env)
}

pub fn socket_path_for_pid(pid: u32) -> std::io::Result<PathBuf> {
    Ok(EndpointRegistry::control_endpoint(&runtime_dir()?, pid)
        .path()
        .to_path_buf())
}

pub fn bind_control_socket() -> std::io::Result<(IpcListener, ControlSocketGuard)> {
    let path = socket_path_for_pid(std::process::id())?;
    let bound = crate::platform::ipc::IpcEndpoint::at_path(&path).bind()?;
    Ok((bound.into_listener(), ControlSocketGuard { path }))
}

/// Largest UTF-8 JSON line a client may send to Rozi, including the trailing newline.
///
/// This bound is for incoming request and stream-update lines. Replies Rozi writes, including
/// `capture-pane --scrollback full`, are read without it.
pub const MAX_CONTROL_MESSAGE: usize = 8 * 1024 * 1024;

pub(crate) const OVERSIZED_CONTROL_MESSAGE: &str = "control message exceeds maximum size";
pub(crate) const MAX_PICK_ROWS: usize = 512;

pub(crate) fn read_control_line<R: BufRead>(reader: &mut R) -> io::Result<Option<String>> {
    read_delimited_line(reader, Some(MAX_CONTROL_MESSAGE))
}

/// Read one control line Rozi wrote. Capture replies can exceed [`MAX_CONTROL_MESSAGE`].
pub(crate) fn read_control_reply_line<R: BufRead>(reader: &mut R) -> io::Result<Option<String>> {
    read_delimited_line(reader, None)
}

fn read_delimited_line<R: BufRead>(
    reader: &mut R,
    limit: Option<usize>,
) -> io::Result<Option<String>> {
    let mut buf = Vec::new();
    let found_newline = append_until_newline(reader, &mut buf, limit)?;
    if buf.is_empty() && !found_newline {
        return Ok(None);
    }
    if found_newline {
        trim_trailing_newline(&mut buf);
    }
    let line = String::from_utf8(buf).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "control message is not valid UTF-8",
        )
    })?;
    Ok(Some(line))
}

fn append_until_newline<R: BufRead>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    limit: Option<usize>,
) -> io::Result<bool> {
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(false);
        }
        if let Some(newline) = available.iter().position(|&byte| byte == b'\n') {
            let take = newline + 1;
            reject_if_over_limit(buf.len() + take, limit)?;
            buf.extend_from_slice(&available[..take]);
            reader.consume(take);
            return Ok(true);
        }
        reject_if_over_limit(buf.len() + available.len(), limit)?;
        buf.extend_from_slice(available);
        let consumed = available.len();
        reader.consume(consumed);
    }
}

fn reject_if_over_limit(size: usize, limit: Option<usize>) -> io::Result<()> {
    match limit {
        Some(max) if size > max => Err(oversized_control_line()),
        _ => Ok(()),
    }
}

fn trim_trailing_newline(buf: &mut Vec<u8>) {
    if buf.last() == Some(&b'\n') {
        buf.pop();
        if buf.last() == Some(&b'\r') {
            buf.pop();
        }
    }
}

fn oversized_control_line() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, OVERSIZED_CONTROL_MESSAGE)
}

pub(crate) fn is_oversized_control_line(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::InvalidData && error.to_string() == OVERSIZED_CONTROL_MESSAGE
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    #[test]
    fn unknown_commands_decode_through_flatten_and_cannot_be_sent() {
        for wire in [
            r#"{"cmd":"future-command"}"#,
            r#"{"cmd":"future-command","future":{"values":[1,2]},"source_pane":7}"#,
        ] {
            let request: ControlRequest = serde_json::from_str(wire).unwrap();
            assert_eq!(request.command, ControlCommand::Unknown);
            assert!(serde_json::to_vec(&request).is_err());
            let mut sent = Vec::new();
            assert!(crate::session::protocol::write_frame(&mut sent, &request).is_err());
            assert!(sent.is_empty());
        }
        assert!(
            serde_json::from_str::<ControlRequest>(r#"{"cmd":"send-text","text":42}"#).is_err()
        );
        let baseline: ControlRequest = serde_json::from_str(r#"{"cmd":"list-panes"}"#).unwrap();
        assert_eq!(baseline.command.required_session_capability(), None);
        // An older server would ignore `parent` and guess the lineage, so it is never sent one.
        let ask = |parent: Option<&str>| ControlCommand::AgentAsk {
            target: AgentTarget::Pane(3),
            prompt: "why?".into(),
            parent: parent.map(Into::into),
            follows: None,
            asker_label: None,
            asker_address: None,
            attachments: Vec::new(),
            now: false,
            no_reply: false,
        };
        assert_eq!(
            ask(None).required_session_capability(),
            Some(crate::session::protocol::Capability::AgentRequests)
        );
        // Nor would it type in a request asked `now`; it would queue it.
        let mut now = ask(Some("r1"));
        if let ControlCommand::AgentAsk { now, .. } = &mut now {
            *now = true;
        }
        assert_eq!(
            now.required_session_capability(),
            Some(crate::session::protocol::Capability::AgentAskNow)
        );
        assert_eq!(
            ask(Some("r1")).required_session_capability(),
            Some(crate::session::protocol::Capability::AgentReplyLater)
        );
        // Nor would it split in a direction; it would follow the tile's shape.
        let directed: ControlCommand =
            serde_json::from_str(r#"{"cmd":"new-pane","direction":"down"}"#).unwrap();
        assert_eq!(
            directed.required_session_capability(),
            Some(crate::session::protocol::Capability::SplitDirection)
        );
        // Nor would it keep a pane minimized.
        let minimize: ControlCommand =
            serde_json::from_str(r#"{"cmd":"pane-set","target":3,"minimized":true}"#).unwrap();
        assert_eq!(
            minimize.required_session_capability(),
            Some(crate::session::protocol::Capability::MinimizedPanes)
        );
        let float: ControlCommand =
            serde_json::from_str(r#"{"cmd":"pane-set","target":3,"floating":true}"#).unwrap();
        assert_eq!(float.required_session_capability(), None);
        let hook: ControlCommand = serde_json::from_str(
            r#"{"cmd":"agent-session","agent":"codex","native_session":"thread","from_hook":true}"#,
        )
        .unwrap();
        assert_eq!(
            hook.required_session_capability(),
            Some(crate::session::protocol::Capability::AgentHookSessionReports)
        );
        let remote_ask: ControlCommand = serde_json::from_str(
            r#"{"cmd":"agent-ask","target":3,"prompt":"hi","asker_address":{"peer":"laptop","session":"dev","handle":"codex-1","agent":{"pane":{"session_instance":"a2b9c4d5e6f708192a3b4c5d6e7f8091","pane_id":7,"generation":1},"incarnation":1}}}"#,
        )
        .unwrap();
        assert_eq!(
            remote_ask.required_session_capability(),
            Some(crate::session::protocol::Capability::RemoteAskerAddress)
        );
        for cap in crate::session::protocol::Capability::ALL {
            let expected = match cap {
                crate::session::protocol::Capability::DragAndDrop => "0.0.46",
                crate::session::protocol::Capability::AgentRequests => "0.0.47",
                crate::session::protocol::Capability::AgentReplyLater
                | crate::session::protocol::Capability::AgentRequestUpdates
                | crate::session::protocol::Capability::PaneProgramTitle => "0.0.48",
                crate::session::protocol::Capability::SessionSharing
                | crate::session::protocol::Capability::SessionPublish
                | crate::session::protocol::Capability::AgentConversations
                | crate::session::protocol::Capability::AgentAttachments => "0.0.50",
                crate::session::protocol::Capability::SpawnAgentResume => "0.1.1",
                crate::session::protocol::Capability::AgentAskNow
                | crate::session::protocol::Capability::AgentAskNoReply
                | crate::session::protocol::Capability::AgentSessionReports
                | crate::session::protocol::Capability::SendMouse => "0.1.2",
                crate::session::protocol::Capability::GitDiff
                | crate::session::protocol::Capability::SplitDirection => "0.2.2",
                crate::session::protocol::Capability::AgentHookSessionReports => "0.3.0",
                crate::session::protocol::Capability::WindowWorkspaces
                | crate::session::protocol::Capability::RemoteAskerAddress
                | crate::session::protocol::Capability::NativePaneSnapshot1
                | crate::session::protocol::Capability::MinimizedPanes => "0.3.2",
                crate::session::protocol::Capability::AgentSent
                | crate::session::protocol::Capability::ControllerRelay
                | crate::session::protocol::Capability::WorktreeRemovalCheck => "0.4.1",
                crate::session::protocol::Capability::PaneFit
                | crate::session::protocol::Capability::AgentAnswers
                | crate::session::protocol::Capability::GitDiffContext
                | crate::session::protocol::Capability::SpatialLayout
                | crate::session::protocol::Capability::AgentReplies => "0.5.2",
                crate::session::protocol::Capability::LinkedWorkspaces
                | crate::session::protocol::Capability::PaneTransfer
                | crate::session::protocol::Capability::ShutdownForUpgrade
                | crate::session::protocol::Capability::AgentLaunch
                | crate::session::protocol::Capability::AgentSeen
                | crate::session::protocol::Capability::Presence
                | crate::session::protocol::Capability::WorktreeRemoveIgnored => "0.5.3",
                _ => "0.0.44",
            };
            assert_eq!(cap.introduced_in(), expected, "{cap}");
        }
        assert!(
            ApiDescription::current()
                .capabilities
                .contains(&"agent-seen")
        );
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "an unknown control command must never be sent")]
    fn unknown_control_capability_panics_in_debug() {
        ControlCommand::Unknown.required_session_capability();
    }

    #[test]
    fn unknown_ui_control_command_gets_typed_unsupported_response() {
        crate::test_support::on_large_stack(|| {
            crate::test_support::isolate_user_dirs();
            let mut backend = tui_lipan::TestBackend::new(crate::AppRoot::default());
            let (reply, response) = mpsc::channel();
            let request =
                serde_json::from_str(r#"{"cmd":"future-command","future":true}"#).unwrap();
            backend
                .dispatch(crate::Msg::ControlRequest(ControlEnvelope::local(
                    request, reply,
                )))
                .unwrap();
            let response = response
                .recv_timeout(std::time::Duration::from_secs(1))
                .unwrap();
            assert!(!response.ok);
            assert_eq!(response.code, Some(ControlErrorCode::Unsupported));
            assert_eq!(
                response.error.as_deref(),
                Some(unsupported_command_reason(false))
            );
        });
    }

    #[cfg(unix)]
    fn temp_base(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("rozi-test-{name}-{}", std::process::id()))
    }

    /// Per-uid, in the temp directory - unless the temp directory has no room for an endpoint, the
    /// macOS case `paths::fallback_runtime_dir_leaves_a_temp_dir_too_small_for_an_endpoint` covers.
    /// Whichever it picks, the point of the directory is that a session can be served from it.
    #[test]
    #[cfg(unix)]
    fn runtime_dir_uses_per_user_temp_fallback_without_xdg() {
        let dir = crate::platform::paths::fallback_runtime_dir_path();
        let name = format!("rozi-{}", crate::platform::fs_security::current_uid());
        assert_eq!(dir.file_name().unwrap().to_string_lossy(), name);

        let longest_endpoint = dir.join(format!(
            "session-{}.sock",
            "a".repeat(crate::session::discovery::MAX_SESSION_NAME_LEN)
        ));
        assert!(
            longest_endpoint.as_os_str().len() <= crate::platform::ipc::MAX_ENDPOINT_PATH_LEN,
            "the fallback runtime directory cannot hold a session endpoint: {}",
            longest_endpoint.display()
        );

        // Where the temp directory has the room - every ordinary Linux and Windows machine - that
        // is still where it goes, rather than a short path nobody asked for.
        let in_temp_dir = std::env::temp_dir().join(&name);
        let temp_dir_has_room = in_temp_dir.as_os_str().len() + longest_endpoint.as_os_str().len()
            - dir.as_os_str().len()
            <= crate::platform::ipc::MAX_ENDPOINT_PATH_LEN;
        if temp_dir_has_room {
            assert_eq!(dir, in_temp_dir);
        }
    }

    #[test]
    #[cfg(unix)]
    fn runtime_dir_rejects_unsafe_existing_directory_without_chmod() {
        let base = temp_base("unsafe");
        let dir = base.join("rozi");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o777)).unwrap();

        let err = runtime_dir_with_base(Some(base.clone())).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        let mode = fs::symlink_metadata(&dir).unwrap().mode() & 0o777;
        assert_eq!(mode, 0o777);

        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn run_action_command_round_trips_through_json() {
        let request = ControlRequest {
            command: ControlCommand::RunAction {
                action: "toggle-float".to_string(),
            },
            source_pane: Some(3),
            source_session: None,
            extension: None,
            caller_context: None,
            credential: None,
        };
        let json = serde_json::to_string(&request).unwrap();
        assert_eq!(
            json,
            r#"{"cmd":"run-action","action":"toggle-float","source_pane":3}"#
        );
        let round_tripped: ControlRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(round_tripped, request);
    }

    /// The deployment commands carry their extension ID as `id`, never `extension`: the request
    /// around them already uses `extension` for the caller's provenance, and a command field of that
    /// name is swallowed by it, so the server cannot decode the command at all.
    #[test]
    fn deployment_commands_round_trip_through_json_without_the_provenance_field() {
        let request = ControlRequest {
            command: ControlCommand::ExtensionsUndeploy {
                id: "git-tools".to_string(),
            },
            source_pane: None,
            source_session: None,
            extension: None,
            caller_context: None,
            credential: None,
        };
        let json = serde_json::to_string(&request).unwrap();
        assert_eq!(
            json,
            r#"{"cmd":"extensions-undeploy","id":"git-tools","source_pane":null}"#
        );
        assert_eq!(
            serde_json::from_str::<ControlRequest>(&json).unwrap(),
            request
        );

        let deploy = ControlRequest {
            command: ControlCommand::ExtensionsDeploy {
                id: "git-tools".to_string(),
                digest: "0".repeat(64),
                size: 1024,
                offset: 0,
                data: "aGVsbG8=".to_string(),
                last: true,
            },
            source_pane: None,
            source_session: None,
            extension: None,
            caller_context: None,
            credential: None,
        };
        let json = serde_json::to_string(&deploy).unwrap();
        assert_eq!(
            serde_json::from_str::<ControlRequest>(&json).unwrap(),
            deploy
        );
    }

    #[test]
    fn metrics_command_has_deterministic_json_shape() {
        let request = ControlRequest {
            command: ControlCommand::Metrics,
            source_pane: None,
            source_session: None,
            extension: None,
            caller_context: None,
            credential: None,
        };
        assert_eq!(
            serde_json::to_string(&request).unwrap(),
            r#"{"cmd":"metrics","source_pane":null}"#
        );
        assert_eq!(
            serde_json::from_str::<ControlRequest>(r#"{"cmd":"metrics"}"#).unwrap(),
            request
        );
    }

    /// A bare `publish` is an anonymous activity publisher. A client can write the declared form
    /// below by hand over the socket, so its exact shape is pinned here.
    #[test]
    fn publish_requests_declare_their_kind_and_name() {
        let bare = serde_json::from_str::<ControlRequest>(r#"{"cmd":"publish"}"#).unwrap();
        assert_eq!(
            bare.command,
            ControlCommand::Publish {
                kind: crate::session::protocol::PublisherKind::Activity,
                name: None,
            }
        );
        let declared = serde_json::from_str::<ControlRequest>(
            r#"{"cmd":"publish","kind":"agent","name":"opencode","source_pane":7,"source_session":"abc"}"#,
        )
        .unwrap();
        assert_eq!(
            declared.command,
            ControlCommand::Publish {
                kind: crate::session::protocol::PublisherKind::Agent,
                name: Some("opencode".into()),
            }
        );
        assert_eq!(declared.source_pane, Some(7));
        assert!(
            serde_json::from_str::<ControlRequest>(r#"{"cmd":"publish","kind":"robot"}"#).is_err()
        );
    }

    /// `list-panes` is one document whichever endpoint answered it. Both surfaces now fill this
    /// type, so the field set is pinned here rather than drifting apart in two modules - renaming
    /// or dropping one of these is an API change, not an implementation detail.
    #[test]
    fn a_pane_record_has_one_field_set() {
        let pane = PaneInfo {
            session: "dev".to_string(),
            id: 3,
            reference: None,
            link: None,
            agent_ref: None,
            title: "pane 3".to_string(),
            program_title: None,
            workspace: 1,
            command: None,
            on_screen: true,
            argv: None,
            foreground_program: None,
            foreground_programs: Vec::new(),
            foreground_arguments: Vec::new(),
            foreground_pid: None,
            cwd: None,
            status: "ready".to_string(),
            reported_status: None,
            status_reason: None,
            agent: None,
            agent_state: None,
            agent_session: None,
            recording: false,
            floating: false,
            pinned: false,
            minimized: false,
        };

        let value = serde_json::to_value(&pane).expect("a pane record serializes");
        let mut keys = value
            .as_object()
            .expect("a pane record is an object")
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>();
        keys.sort_unstable();

        assert_eq!(
            keys,
            [
                "agent",
                "agent_ref",
                "agent_state",
                "argv",
                "command",
                "cwd",
                "foreground_arguments",
                "foreground_program",
                "foreground_programs",
                "id",
                "on_screen",
                "reference",
                "reported_status",
                "session",
                "status",
                "status_reason",
                "title",
                "workspace",
            ]
        );
    }

    #[test]
    fn api_description_is_sorted_and_names_the_session_protocol() {
        let description = ApiDescription::current();
        assert_eq!(description.api, CONTROL_API_VERSION);
        assert_eq!(
            description.session_protocol,
            crate::session::protocol::PROTOCOL_VERSION
        );
        assert!(
            description
                .capabilities
                .windows(2)
                .all(|pair| pair[0] < pair[1])
        );
    }

    #[test]
    fn error_response_carries_a_stable_code_and_success_does_not() {
        assert_eq!(
            serde_json::to_string(&ControlResponse::error_with(
                ControlErrorCode::PaneNotFound,
                "pane 3 not found",
            ))
            .unwrap(),
            r#"{"ok":false,"code":"pane-not-found","error":"pane 3 not found"}"#
        );
        assert_eq!(
            serde_json::to_string(&ControlResponse::empty()).unwrap(),
            r#"{"ok":true}"#
        );

        let old: ControlResponse =
            serde_json::from_str(r#"{"ok":false,"error":"old server"}"#).unwrap();
        assert_eq!(old.code, None);
    }

    #[test]
    fn capture_replies_tag_their_content_with_the_render_asked_for() {
        let text = PaneCapture {
            id: 3,
            title: Some("shell".to_string()),
            content: CaptureContent::Text {
                text: "hi".to_string(),
            },
        };
        // Text replies keep `text` where scripts already read it.
        assert_eq!(
            serde_json::to_value(&text).unwrap(),
            serde_json::json!({"id": 3, "title": "shell", "render": "text", "text": "hi"})
        );
        let png = PaneCapture {
            id: 3,
            title: None,
            content: CaptureContent::Png {
                png_base64: "iVBO".to_string(),
            },
        };
        let encoded = serde_json::to_value(&png).unwrap();
        assert_eq!(
            encoded,
            serde_json::json!({"id": 3, "title": null, "render": "png", "png_base64": "iVBO"})
        );
        assert_eq!(serde_json::from_value::<PaneCapture>(encoded).unwrap(), png);

        let request: ControlRequest =
            serde_json::from_str(r#"{"cmd":"capture-pane","render":"ansi"}"#).unwrap();
        assert!(matches!(
            request.command,
            ControlCommand::CapturePane {
                render: CaptureRender::Ansi,
                ..
            }
        ));
        assert!(
            serde_json::from_str::<ControlRequest>(r#"{"cmd":"capture-pane","render":"svg"}"#)
                .is_err()
        );
    }

    #[test]
    fn capture_scale_is_one_by_default_and_only_a_png_takes_another() {
        assert_eq!(capture_scale(CaptureRender::Text, None), Ok(1));
        assert_eq!(capture_scale(CaptureRender::Png, None), Ok(1));
        assert_eq!(capture_scale(CaptureRender::Png, Some(2)), Ok(2));
        assert_eq!(
            capture_scale(CaptureRender::Png, Some(MAX_CAPTURE_SCALE)),
            Ok(3)
        );
        for (render, scale) in [
            (CaptureRender::Png, Some(0)),
            (CaptureRender::Png, Some(4)),
            (CaptureRender::Ansi, Some(2)),
            (CaptureRender::Text, Some(1)),
        ] {
            let refused = capture_scale(render, scale).expect_err("refused");
            assert_eq!(refused.code, Some(ControlErrorCode::InvalidArgument));
        }

        // Absent on the wire unless asked for, so older peers see the request they know.
        let plain = serde_json::to_value(ControlCommand::CaptureUi {
            render: CaptureRender::Png,
            scale: None,
            image_pixels: false,
        })
        .unwrap();
        assert_eq!(
            plain,
            serde_json::json!({"cmd": "capture-ui", "render": "png"})
        );
        let request: ControlRequest =
            serde_json::from_str(r#"{"cmd":"capture-pane","render":"png","scale":2}"#).unwrap();
        assert!(matches!(
            request.command,
            ControlCommand::CapturePane { scale: Some(2), .. }
        ));
    }

    #[test]
    fn a_request_without_a_wait_keeps_its_old_wire_shape() {
        let unchanged = [
            (
                ControlCommand::CapturePane {
                    target: Some(3),
                    scrollback: None,
                    render: CaptureRender::Text,
                    scale: None,
                    image_pixels: false,
                    wait: None,
                },
                r#"{"cmd":"capture-pane","target":3,"scrollback":null,"render":"text"}"#,
            ),
            (
                ControlCommand::SendText {
                    target: Some(3),
                    text: "ls\r".to_string(),
                    wait: None,
                    capture: None,
                    scale: None,
                },
                r#"{"cmd":"send-text","target":3,"text":"ls\r"}"#,
            ),
            (
                ControlCommand::SendKeys {
                    target: None,
                    keys: vec!["Enter".to_string()],
                    literal: false,
                    wait: None,
                    capture: None,
                    scale: None,
                },
                r#"{"cmd":"send-keys","target":null,"keys":["Enter"],"literal":false}"#,
            ),
        ];
        for (command, wire) in unchanged {
            assert_eq!(serde_json::to_string(&command).unwrap(), wire);
            assert_eq!(
                serde_json::from_str::<ControlCommand>(wire).unwrap(),
                command
            );
            assert!(command.pane_wait().is_none());
        }

        let waiting: ControlCommand = serde_json::from_str(
            r#"{"cmd":"send-keys","keys":["Enter"],"wait":{"text":"$ ","timeout_ms":5000},"capture":"ansi"}"#,
        )
        .unwrap();
        assert_eq!(
            waiting.pane_wait(),
            Some(&PaneWait {
                text: Some("$ ".to_string()),
                settle_ms: None,
                timeout_ms: 5_000,
            })
        );
        assert!(
            serde_json::from_str::<ControlCommand>(r#"{"cmd":"capture-pane","wait":{"text":"x"}}"#)
                .is_err(),
            "a wait always carries its deadline"
        );
    }

    #[test]
    fn a_pane_wait_refuses_what_cannot_resolve() {
        let wait = |text: Option<&str>, settle_ms, timeout_ms| PaneWait {
            text: text.map(str::to_string),
            settle_ms,
            timeout_ms,
        };
        assert!(wait(Some("ok"), None, 1).validate().is_ok());
        assert!(wait(None, Some(10), MAX_PANE_WAIT_MS).validate().is_ok());
        for refused in [
            wait(None, None, 1_000),
            wait(Some(""), None, 1_000),
            wait(Some("a\r"), None, 1_000),
            wait(Some("ok"), None, 0),
            wait(Some("ok"), None, MAX_PANE_WAIT_MS + 1),
            wait(None, Some(0), 1_000),
            wait(None, Some(1_000), 1_000),
        ] {
            let response = refused.validate().expect_err("refused");
            assert_eq!(response.code, Some(ControlErrorCode::InvalidArgument));
        }

        let some_wait = wait(Some("ok"), None, 1_000);
        assert_eq!(send_capture(None, None, None), Ok(None));
        assert_eq!(
            send_capture(Some(&some_wait), Some(CaptureRender::Png), Some(2)),
            Ok(Some((CaptureRender::Png, 2)))
        );
        for (wait, capture, scale) in [
            (None, Some(CaptureRender::Text), None),
            (Some(&some_wait), None, Some(2)),
            (Some(&some_wait), Some(CaptureRender::Text), Some(2)),
        ] {
            assert!(send_capture(wait, capture, scale).is_err());
        }
    }

    #[test]
    fn a_spans_capture_names_its_render_and_asks_for_pixels_only_when_it_wants_them() {
        let pixels = serde_json::to_value(ControlCommand::CapturePane {
            target: None,
            scrollback: None,
            render: CaptureRender::Spans,
            scale: None,
            wait: None,
            image_pixels: true,
        })
        .unwrap();
        assert_eq!(
            pixels,
            serde_json::json!({
                "cmd": "capture-pane", "target": null, "scrollback": null,
                "render": "spans", "image_pixels": true
            })
        );
        let request: ControlRequest =
            serde_json::from_str(r#"{"cmd":"capture-ui","render":"spans"}"#).unwrap();
        assert!(matches!(
            request.command,
            ControlCommand::CaptureUi {
                render: CaptureRender::Spans,
                image_pixels: false,
                ..
            }
        ));
        assert_eq!(
            capture_image_pixels(CaptureRender::Png, true)
                .unwrap_err()
                .code,
            Some(ControlErrorCode::InvalidArgument)
        );

        // A reply's frame reads back whole, and a color keeps its symbolic form.
        let content = CaptureContent::Spans {
            frame: SpanFrame {
                format: SPAN_FRAME_FORMAT.into(),
                version: SPAN_FRAME_VERSION,
                width: 3,
                height: 1,
                palette: SpanPalette {
                    foreground: "#ffffff".into(),
                    background: "#000000".into(),
                    ansi: Vec::new(),
                },
                cursor: None,
                rows: vec![vec![SpanRun {
                    x: 0,
                    width: 3,
                    text: "abc".into(),
                    fg: Some(SpanColor::Named(AnsiColorName::BrightBlack)),
                    bg: Some(SpanColor::Indexed(236)),
                    underline_color: Some(SpanColor::Rgb("#102030".into())),
                    ..SpanRun::default()
                }]],
                images: Vec::new(),
            },
        };
        let encoded = serde_json::to_value(&content).unwrap();
        assert_eq!(encoded["render"], "spans");
        assert_eq!(
            encoded["frame"]["rows"][0][0],
            serde_json::json!({
                "x": 0, "width": 3, "text": "abc",
                "fg": "bright-black", "bg": 236, "underline_color": "#102030"
            })
        );
        assert_eq!(
            serde_json::from_value::<CaptureContent>(encoded).unwrap(),
            content
        );
    }

    #[test]
    fn capture_ui_replies_carry_the_frame_size_beside_the_capture() {
        let capture = UiCapture {
            width: 120,
            height: 36,
            content: CaptureContent::Png {
                png_base64: "iVBO".to_string(),
            },
        };
        let encoded = serde_json::to_value(&capture).unwrap();
        assert_eq!(
            encoded,
            serde_json::json!({"width": 120, "height": 36, "render": "png", "png_base64": "iVBO"})
        );
        assert_eq!(
            serde_json::from_value::<UiCapture>(encoded).unwrap(),
            capture
        );

        let request: ControlRequest = serde_json::from_str(r#"{"cmd":"capture-ui"}"#).unwrap();
        assert_eq!(
            request.command,
            ControlCommand::CaptureUi {
                render: CaptureRender::Text,
                scale: None,
                image_pixels: false,
            }
        );
    }

    #[test]
    fn capture_pane_command_round_trips_through_json() {
        let request = ControlRequest {
            command: ControlCommand::CapturePane {
                target: Some(5),
                scrollback: None,
                render: CaptureRender::Text,
                scale: None,
                wait: None,
                image_pixels: false,
            },
            source_pane: None,
            source_session: None,
            extension: None,
            caller_context: None,
            credential: None,
        };
        let json = serde_json::to_string(&request).unwrap();
        let round_tripped: ControlRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(round_tripped, request);

        let defaulted: ControlRequest = serde_json::from_str(r#"{"cmd":"capture-pane"}"#).unwrap();
        assert_eq!(
            defaulted.command,
            ControlCommand::CapturePane {
                target: None,
                scrollback: None,
                render: CaptureRender::Text,
                scale: None,
                wait: None,
                image_pixels: false,
            }
        );

        let with_scrollback: ControlRequest =
            serde_json::from_str(r#"{"cmd":"capture-pane","scrollback":"full"}"#).unwrap();
        assert_eq!(
            with_scrollback.command,
            ControlCommand::CapturePane {
                target: None,
                scrollback: Some(CaptureScrollback::Named(CaptureScrollbackNamed::Full)),
                render: CaptureRender::Text,
                scale: None,
                wait: None,
                image_pixels: false,
            }
        );

        let with_last_output: ControlRequest =
            serde_json::from_str(r#"{"cmd":"capture-pane","scrollback":"last-output"}"#).unwrap();
        assert_eq!(
            with_last_output.command,
            ControlCommand::CapturePane {
                target: None,
                scrollback: Some(CaptureScrollback::Named(CaptureScrollbackNamed::LastOutput)),
                render: CaptureRender::Text,
                scale: None,
                wait: None,
                image_pixels: false,
            }
        );

        assert!(
            serde_json::from_str::<ControlRequest>(r#"{"cmd":"capture-pane","scrollback":"100"}"#)
                .is_err()
        );

        let send_keys: ControlRequest =
            serde_json::from_str(r#"{"cmd":"send-keys","keys":["C-c","Enter"]}"#).unwrap();
        assert_eq!(
            send_keys.command,
            ControlCommand::SendKeys {
                target: None,
                keys: vec!["C-c".into(), "Enter".into()],
                literal: false,
                wait: None,
                capture: None,
                scale: None,
            }
        );
    }

    #[test]
    fn set_status_command_round_trips_through_json() {
        let request = ControlRequest {
            command: ControlCommand::SetStatus {
                target: Some(7),
                status: Some("blocked".into()),
                reason: Some("needs approval".into()),
            },
            source_pane: Some(3),
            source_session: None,
            extension: None,
            caller_context: None,
            credential: None,
        };
        let json = serde_json::to_string(&request).unwrap();
        assert_eq!(
            serde_json::from_str::<ControlRequest>(&json).unwrap(),
            request
        );
        assert_eq!(
            serde_json::from_str::<ControlRequest>(r#"{"cmd":"set-status"}"#)
                .unwrap()
                .command,
            ControlCommand::SetStatus {
                target: None,
                status: None,
                reason: None,
            }
        );
    }

    #[test]
    fn pick_command_round_trips_through_json() {
        let request = ControlRequest {
            command: ControlCommand::Pick {
                title: Some("Branch".into()),
                placeholder: Some("Search branches…".into()),
                empty: None,
                width: None,
                actions: Vec::new(),
                tabs: Vec::new(),
                tab: None,
                report_query: false,
                preview: false,
                multi: false,
            },
            source_pane: None,
            source_session: None,
            extension: None,
            caller_context: None,
            credential: None,
        };
        let json = serde_json::to_string(&request).unwrap();
        assert_eq!(
            json,
            r#"{"cmd":"pick","title":"Branch","placeholder":"Search branches…","source_pane":null}"#
        );
        let round_tripped: ControlRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(round_tripped, request);
    }

    #[test]
    #[cfg(unix)]
    fn runtime_dir_rejects_symlink() {
        let base = temp_base("symlink");
        let dir = base.join("rozi");
        let target = temp_base("symlink-target");
        let _ = fs::remove_dir_all(&base);
        let _ = fs::remove_dir_all(&target);
        fs::create_dir_all(&base).unwrap();
        fs::create_dir_all(&target).unwrap();
        std::os::unix::fs::symlink(&target, &dir).unwrap();

        let err = runtime_dir_with_base(Some(base.clone())).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);

        let _ = fs::remove_dir_all(base);
        let _ = fs::remove_dir_all(target);
    }

    #[test]
    fn read_control_line_accepts_a_json_line() {
        let mut reader = io::Cursor::new(b"{\"cmd\":\"metrics\"}\n");
        assert_eq!(
            read_control_line(&mut reader).unwrap().as_deref(),
            Some("{\"cmd\":\"metrics\"}")
        );
        assert_eq!(read_control_line(&mut reader).unwrap(), None);
    }

    #[test]
    fn read_control_line_rejects_an_oversized_line() {
        let mut payload = vec![b'x'; MAX_CONTROL_MESSAGE];
        payload.push(b'\n');
        let mut reader = io::Cursor::new(payload);
        let error = read_control_line(&mut reader).unwrap_err();
        assert!(is_oversized_control_line(&error));
    }

    #[test]
    fn capture_pane_reply_larger_than_the_request_limit_still_reads() {
        let text = "x".repeat(MAX_CONTROL_MESSAGE);
        let mut line = serde_json::to_string(&serde_json::json!({
            "ok": true,
            "data": { "id": 1, "text": text, "title": null }
        }))
        .unwrap();
        assert!(
            line.len() > MAX_CONTROL_MESSAGE,
            "the encoded capture must exceed the incoming request cap"
        );
        line.push('\n');
        let bytes = line.into_bytes();

        let error = read_control_line(&mut io::Cursor::new(bytes.clone())).unwrap_err();
        assert!(is_oversized_control_line(&error));

        let got = read_control_reply_line(&mut io::Cursor::new(bytes))
            .unwrap()
            .expect("reply line");
        let value: serde_json::Value = serde_json::from_str(&got).unwrap();
        assert_eq!(
            value["data"]["text"].as_str().unwrap().len(),
            MAX_CONTROL_MESSAGE
        );
    }
}
