//! Client side of headless session control: sending one [`ControlRequest`] straight to a named
//! session server and reading its answer.
//!
//! The UI control endpoint is discovered by pid and belongs to a running rozi (see
//! [`crate::control`]). This one is addressed by *session name*, which is the whole difference: a
//! script reaches `dev` because `dev` is what it means, whether or not anybody is looking at it.
//!
//! Nothing here attaches. The connection sends a single
//! [`ClientMessage::SessionControl`] frame, reads one
//! reply, and closes — the same shape as the discovery probe next door, for the same reason: a
//! session must not look occupied because a shell script asked it a question.

use std::time::Duration;

use crate::control::ControlRequest;
use crate::control::ControlResponse;
use crate::platform::ipc::IpcConnection;
use crate::session::protocol::{self, ClientMessage, ServerMessage};

/// How long a headless request waits on the session pump.
///
/// Generous next to discovery's 60 ms probe budget, and for a different reason: a probe is one of
/// many in a sweep and a slow answer just costs a row, while this is a single deliberate command
/// whose failure is the script's failure. A server busy draining a large burst of PTY output can
/// take a few pump iterations to reach the request.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a server may take to pick an option of an agent's question.
const ANSWER_LIMIT: Duration = Duration::from_secs(7);

/// How long a layout write may take to answer. The server gives the controller it relays one to
/// ten seconds, and this leaves room for that refusal to arrive.
const RELAYED_REPLY_TIMEOUT: Duration = Duration::from_secs(15);

/// How long a wait's answer may lag the deadline the caller set.
///
/// The server resolves an expired wait on a pump iteration and sends `timeout` itself, so this is
/// only there to let that answer win the race against the socket giving up on it.
const WAIT_REPLY_SLACK: Duration = REQUEST_TIMEOUT;

/// How long `record stop` may take to answer: the writer finishes what it has queued and syncs
/// the file first, which a slow disk can stretch past an ordinary request's budget.
pub(crate) const RECORDING_STOP_TIMEOUT: Duration = Duration::from_secs(60);

/// Why a headless control request did not produce an answer.
#[derive(Debug)]
pub enum SessionControlError {
    /// No live server owns this name.
    NoSuchSession(String),
    /// The endpoint was reached, but the exchange failed.
    Transport(String),
    /// A handshake refusal (`protocol-mismatch`, `session-mismatch`), or a local refusal
    /// because the negotiated session lacks a command's required capability.
    Refused {
        session: String,
        code: String,
        message: String,
    },
}

impl std::fmt::Display for SessionControlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoSuchSession(name) if crate::session::naming::is_shared_target(name) => {
                write!(f, "no session `{name}` is running and shared with you")
            }
            Self::NoSuchSession(name) => write!(
                f,
                "no running session named `{name}` (run `rozi sessions list`)"
            ),
            Self::Transport(message) => write!(f, "{message}"),
            // The one refusal a user can act on is a server from another rozi build, and the
            // remedy is the same one an attach gives.
            Self::Refused {
                session,
                code,
                message,
            } if code == protocol::PROTOCOL_MISMATCH_ERROR_CODE => write!(
                f,
                "session `{session}` runs an incompatible rozi version ({message}); {}",
                crate::session::discovery::incompatible_session_advice(session)
            ),
            Self::Refused {
                session,
                code,
                message,
            } if code == protocol::NOT_SHARED_ERROR_CODE => {
                if message.trim().is_empty() || message.contains(code) {
                    write!(f, "session `{session}` is not shared with you")
                } else {
                    write!(f, "{message}")
                }
            }
            Self::Refused {
                session,
                code,
                message,
            } if code == protocol::PERMISSION_DENIED_ERROR_CODE => {
                if message.trim().is_empty() || message.contains(code) {
                    write!(f, "permission denied for session `{session}`")
                } else {
                    write!(f, "{message}")
                }
            }
            Self::Refused { code, message, .. } => write!(f, "{code}: {message}"),
        }
    }
}

impl std::error::Error for SessionControlError {}

/// A headless session-control connection. Each exchange opens its own stream because a
/// headless reply closes it. Baseline commands avoid the optional capability probe.
pub struct SessionControlConnection {
    name: String,
    endpoint: crate::platform::ipc::IpcEndpoint,
    offered: protocol::Capabilities,
    capabilities: Option<protocol::Capabilities>,
    rozi_version: Option<String>,
    pub(crate) instance: Option<protocol::SessionInstanceId>,
}

impl SessionControlConnection {
    pub fn new(name: &str) -> Result<Self, SessionControlError> {
        Self::with_capabilities(name, protocol::Capabilities::current())
    }

    pub fn with_capabilities(
        name: &str,
        offered: protocol::Capabilities,
    ) -> Result<Self, SessionControlError> {
        if crate::session::naming::SessionAddress::parse(name).is_none() {
            return Err(SessionControlError::Transport(
                "invalid session name".into(),
            ));
        }
        let endpoint = crate::session::server::attach_endpoint(name).map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                SessionControlError::NoSuchSession(name.into())
            } else {
                SessionControlError::Transport(err.to_string())
            }
        })?;
        if !endpoint.is_live() {
            return Err(SessionControlError::NoSuchSession(name.into()));
        }
        Ok(Self {
            name: name.into(),
            endpoint,
            offered,
            capabilities: None,
            rozi_version: None,
            instance: None,
        })
    }

    pub fn supports(&self, capability: protocol::Capability) -> bool {
        self.capabilities
            .as_ref()
            .is_some_and(|caps| caps.supports(capability))
    }

    fn connect(&self) -> Result<IpcConnection, SessionControlError> {
        connect_patiently(&self.endpoint).map_err(|err| {
            if matches!(
                err.kind(),
                std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::NotFound
            ) {
                SessionControlError::NoSuchSession(self.name.clone())
            } else {
                SessionControlError::Transport(format!(
                    "could not reach session `{}`: {err}",
                    self.name
                ))
            }
        })
    }

    /// Negotiate the capability set and learn the server's release without attaching.
    pub fn probe(&mut self) -> Result<(), SessionControlError> {
        let mut stream = self.connect()?;
        let probe = query_capabilities(&self.name, &mut stream, &self.offered)?;
        self.capabilities = Some(probe.capabilities);
        self.rozi_version = probe.rozi_version;
        self.instance = probe.instance;
        Ok(())
    }

    /// Refuse before sending an optional command when the negotiated peer cannot serve it.
    pub fn require_capability(
        &mut self,
        capability: protocol::Capability,
    ) -> Result<(), SessionControlError> {
        if self.rozi_version.is_none() {
            self.probe()?;
        }
        capability_requirement(
            &self.name,
            self.capabilities
                .as_ref()
                .expect("probe negotiated capabilities"),
            self.rozi_version.as_deref(),
            capability,
        )
    }

    fn check_request(&mut self, request: &ControlRequest) -> Result<(), SessionControlError> {
        if matches!(request.command, crate::control::ControlCommand::Unknown) {
            return Err(SessionControlError::Transport(
                "an unknown control command must never be sent".into(),
            ));
        }
        if let Some(capability) = request.command.required_session_capability() {
            self.require_capability(capability)?;
        }
        Ok(())
    }

    pub fn run(&mut self, request: ControlRequest) -> Result<ControlResponse, SessionControlError> {
        self.check_request(&request)?;
        let mut stream = self.connect()?;
        let (response, capabilities) = exchange(&self.name, &mut stream, request, &self.offered)?;
        self.capabilities = Some(capabilities);
        Ok(response)
    }
}

struct SessionProbe {
    capabilities: protocol::Capabilities,
    rozi_version: Option<String>,
    instance: Option<protocol::SessionInstanceId>,
}

fn query_capabilities(
    name: &str,
    stream: &mut IpcConnection,
    offered: &protocol::Capabilities,
) -> Result<SessionProbe, SessionControlError> {
    let _ = stream.set_read_timeout(Some(REQUEST_TIMEOUT));
    let _ = stream.set_write_timeout(Some(REQUEST_TIMEOUT));
    protocol::write_frame(
        stream,
        &ClientMessage::Query {
            capabilities: Some(offered.clone()),
            session: name.to_owned(),
            protocol_version: protocol::PROTOCOL_VERSION,
            min_protocol_version: protocol::MIN_SUPPORTED_PROTOCOL,
        },
    )
    .map_err(|err| SessionControlError::Transport(format!("could not probe session: {err}")))?;
    match protocol::read_frame::<_, ServerMessage>(stream).map_err(|err| {
        SessionControlError::Transport(format!("no answer from `{}`: {err}", name))
    })? {
        ServerMessage::SessionInfo {
            capabilities,
            rozi_version,
            instance,
            ..
        } => Ok(SessionProbe {
            capabilities: protocol::Capabilities::negotiated(capabilities.as_ref()),
            rozi_version,
            instance,
        }),
        ServerMessage::Error { code, message, .. } => Err(SessionControlError::Refused {
            session: name.to_owned(),
            code,
            message,
        }),
        other => Err(SessionControlError::Transport(format!(
            "session `{}` answered with an unexpected {} message",
            name,
            message_kind(&other)
        ))),
    }
}

/// Query a remote session's negotiated capabilities and release version over an existing-session
/// byte proxy. The probe never attaches or starts a session.
pub fn session_capabilities_over(
    name: &str,
    stream: &mut IpcConnection,
) -> Result<(protocol::Capabilities, Option<String>), SessionControlError> {
    let probe = query_capabilities(name, stream, &protocol::Capabilities::current())?;
    Ok((probe.capabilities, probe.rozi_version))
}

/// Check that a previously queried capability set offers `capability`.
pub fn check_session_capability(
    name: &str,
    capabilities: &protocol::Capabilities,
    version: Option<&str>,
    capability: protocol::Capability,
) -> Result<(), SessionControlError> {
    capability_requirement(name, capabilities, version, capability)
}

/// Check an optional command through a remote session's existing-session byte proxy.
/// The probe never attaches or starts a session.
pub fn require_session_capability_over(
    name: &str,
    stream: &mut IpcConnection,
    capability: protocol::Capability,
) -> Result<(), SessionControlError> {
    let (capabilities, version) = session_capabilities_over(name, stream)?;
    check_session_capability(name, &capabilities, version.as_deref(), capability)
}

fn capability_requirement(
    name: &str,
    capabilities: &protocol::Capabilities,
    version: Option<&str>,
    capability: protocol::Capability,
) -> Result<(), SessionControlError> {
    if capabilities.supports(capability) {
        return Ok(());
    }
    Err(SessionControlError::Refused {
        session: name.into(),
        code: "unsupported".into(),
        message: format!(
            "needs this session on rozi ≥ {} (missing {}; session runs rozi {})",
            capability.introduced_in(),
            capability,
            version.unwrap_or("unknown")
        ),
    })
}

/// Run one control command against the named session server and return its response.
///
/// A successful return means the server answered, not that the command succeeded — a refused
/// command comes back as a [`ControlResponse`] with `ok: false`, exactly as it does from a UI
/// endpoint, so callers report both the same way.
pub fn run_session_control(
    name: &str,
    request: ControlRequest,
) -> std::result::Result<ControlResponse, SessionControlError> {
    let mut connection = SessionControlConnection::new(name)?;
    connection.run(request)
}

/// Open a long-lived control stream - a subscription or a `publish` - against the named session
/// server, and return the open connection with the server's answer to the request.
pub fn open_session_stream(
    name: &str,
    request: ControlRequest,
) -> std::result::Result<(IpcConnection, ControlResponse), SessionControlError> {
    let mut connection = SessionControlConnection::new(name)?;
    connection.check_request(&request)?;
    let mut stream = connection.connect()?;
    let _ = stream.set_read_timeout(Some(REQUEST_TIMEOUT));
    let _ = stream.set_write_timeout(Some(REQUEST_TIMEOUT));
    protocol::write_frame(
        &mut stream,
        &ClientMessage::SessionControl {
            capabilities: Some(protocol::Capabilities::current()),
            session: name.to_string(),
            protocol_version: protocol::PROTOCOL_VERSION,
            min_protocol_version: protocol::MIN_SUPPORTED_PROTOCOL,
            request,
        },
    )
    .map_err(|err| SessionControlError::Transport(format!("could not send request: {err}")))?;
    match protocol::read_frame::<_, ServerMessage>(&mut stream)
        .map_err(|err| SessionControlError::Transport(format!("no answer from `{name}`: {err}")))?
    {
        ServerMessage::SessionControlResult { response, .. } => {
            // The answer came promptly. The events after it arrive whenever they happen.
            let _ = stream.set_read_timeout(None);
            Ok((stream, response))
        }
        ServerMessage::Error { code, message, .. } => Err(SessionControlError::Refused {
            session: name.to_string(),
            code,
            message,
        }),
        other => Err(SessionControlError::Transport(format!(
            "session `{name}` answered with an unexpected {} message",
            message_kind(&other)
        ))),
    }
}

/// Write one stream line and flush it, so it arrives when it happens. `false` means the reader has
/// gone, which ends a stream normally.
pub(crate) fn write_stream_line(
    out: &mut impl std::io::Write,
    line: &str,
) -> std::result::Result<bool, String> {
    match writeln!(out, "{line}").and_then(|()| out.flush()) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == std::io::ErrorKind::BrokenPipe => Ok(false),
        Err(err) => Err(format!("could not write a record: {err}")),
    }
}

/// How a session subscription's stream stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamEnd {
    /// The session said it stopped cleanly.
    Ended,
    /// The session said this subscriber fell too far behind.
    Lagged,
    /// Whoever reads the output has gone.
    ReaderGone,
    /// The connection closed with no last word: the session crashed or the link was cut.
    Cut,
}

/// The end a record announces, if it is a stream's last.
pub fn stream_end_of(
    record: &crate::session::protocol::SessionSubscribeRecord,
) -> Option<StreamEnd> {
    use crate::session::protocol::SessionSubscribeRecord as Record;
    match record {
        Record::Ended => Some(StreamEnd::Ended),
        Record::Lagged => Some(StreamEnd::Lagged),
        Record::Snapshot(_) | Record::Event { .. } => None,
    }
}

/// Write a session subscription's records to `out`, one JSON object per line, until it stops.
/// `Err` is a failure on the connection or writing the output.
pub fn pump_session_records(
    stream: &mut IpcConnection,
    out: &mut impl std::io::Write,
) -> std::result::Result<StreamEnd, String> {
    use std::io::ErrorKind;

    loop {
        match protocol::read_frame::<_, ServerMessage>(stream) {
            Ok(ServerMessage::SessionSubscribeRecord { record }) => {
                let line = serde_json::to_string(&record)
                    .map_err(|err| format!("could not encode a record: {err}"))?;
                if !write_stream_line(out, &line)? {
                    return Ok(StreamEnd::ReaderGone);
                }
                if let Some(end) = stream_end_of(&record) {
                    return Ok(end);
                }
            }
            Ok(ServerMessage::Error { code, message, .. }) => {
                return Err(format!("{code}: {message}"));
            }
            Ok(_) => {}
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::UnexpectedEof | ErrorKind::ConnectionReset | ErrorKind::BrokenPipe
                ) =>
            {
                return Ok(StreamEnd::Cut);
            }
            Err(err) => return Err(format!("subscription failed: {err}")),
        }
    }
}

/// How long a busy endpoint is retried before the request gives up on it.
const BUSY_PATIENCE: std::time::Duration = std::time::Duration::from_secs(2);

/// Connect, retrying while the endpoint reports itself busy. A Windows pipe is momentarily busy
/// between one client taking its waiting instance - a liveness probe, a discovery sweep - and the
/// server creating the next, and on a loaded machine that moment outlasts the one wait `connect`
/// allows. A server that stays busy past the patience is reported as before.
fn connect_patiently(
    endpoint: &crate::platform::ipc::IpcEndpoint,
) -> std::io::Result<crate::platform::ipc::IpcConnection> {
    let deadline = std::time::Instant::now() + BUSY_PATIENCE;
    loop {
        match endpoint.connect() {
            Err(err)
                if crate::platform::ipc::is_busy_error(&err)
                    && std::time::Instant::now() < deadline =>
            {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            result => return result,
        }
    }
}

/// How long to wait for the server's answer, which is a different question per command.
///
/// An ordinary command is served from the server's next pump iteration, so anything slower than
/// [`REQUEST_TIMEOUT`] is a wedged server rather than a busy one.
///
/// A wait is the opposite: taking a long time is the whole point of it. The server holds the
/// request open until its condition resolves or its own deadline expires, so the socket has to
/// outlast that deadline - and a wait given no deadline waits as long as the caller does. Holding
/// every wait to the short budget instead turned each one longer than five seconds into a
/// transport failure rather than the answer it was about to get.
fn reply_timeout(command: &crate::control::ControlCommand) -> Option<Duration> {
    use crate::control::ControlCommand;

    let deadline_ms = match command {
        // A foreground recording answers when it ends, which is whenever the caller stops it.
        ControlCommand::RecordStart { follow: true, .. } => None,
        // Answered once the file is finished: queued frames written and the file synced.
        ControlCommand::RecordStop { .. } => return Some(RECORDING_STOP_TIMEOUT),
        // The server ends a call by its deadline, which a caller cannot lengthen past the maximum.
        ControlCommand::Invoke { timeout_ms, .. } => {
            Some(crate::control::longest_invoke_ms(*timeout_ms))
        }
        ControlCommand::AgentWait { timeout_ms, .. }
        | ControlCommand::AgentAwait { timeout_ms, .. } => *timeout_ms,
        ControlCommand::AgentPrompt {
            wait: Some(_),
            timeout_ms,
            ..
        } => *timeout_ms,
        // The server moves the agent's cursor and watches the question close, seven seconds at most.
        ControlCommand::AgentAnswer { .. } => return Some(WAIT_REPLY_SLACK + ANSWER_LIMIT),
        // A server may hand a layout write to the client holding layout control, on another
        // machine, and that client answers a split once its PTY is ready.
        command if command.relays_to_controller() => return Some(RELAYED_REPLY_TIMEOUT),
        // The source probes and then asks the destination, each with its own request timeout.
        ControlCommand::TransferPane { .. } => return Some(RELAYED_REPLY_TIMEOUT),
        command => match command.pane_wait() {
            Some(wait) => Some(wait.timeout_ms),
            None => return Some(REQUEST_TIMEOUT),
        },
    };
    // `None` here, and on overflow, means "no read timeout": an unbounded wait, as asked for.
    deadline_ms.and_then(|ms| Duration::from_millis(ms).checked_add(WAIT_REPLY_SLACK))
}

fn exchange(
    name: &str,
    stream: &mut IpcConnection,
    request: ControlRequest,
    offered: &protocol::Capabilities,
) -> std::result::Result<(ControlResponse, protocol::Capabilities), SessionControlError> {
    let _ = stream.set_read_timeout(reply_timeout(&request.command));
    let _ = stream.set_write_timeout(Some(REQUEST_TIMEOUT));
    protocol::write_frame(
        stream,
        &ClientMessage::SessionControl {
            capabilities: Some(offered.clone()),
            session: name.to_string(),
            protocol_version: protocol::PROTOCOL_VERSION,
            min_protocol_version: protocol::MIN_SUPPORTED_PROTOCOL,
            request,
        },
    )
    .map_err(|err| SessionControlError::Transport(format!("could not send request: {err}")))?;
    match protocol::read_frame::<_, ServerMessage>(stream)
        .map_err(|err| SessionControlError::Transport(format!("no answer from `{name}`: {err}")))?
    {
        ServerMessage::SessionControlResult {
            response,
            capabilities,
            ..
        } => Ok((
            response,
            protocol::Capabilities::negotiated(capabilities.as_ref()),
        )),
        ServerMessage::Error { code, message, .. } => Err(SessionControlError::Refused {
            session: name.to_string(),
            code,
            message,
        }),
        other => Err(SessionControlError::Transport(format!(
            "session `{name}` answered with an unexpected {} message",
            message_kind(&other)
        ))),
    }
}

/// The wire tag of a message, for an error that has to name what arrived without printing it.
fn message_kind(message: &ServerMessage) -> String {
    serde_json::to_value(message)
        .ok()
        .and_then(|value| {
            value
                .get("type")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| "unknown".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A control command against a server from another build gets the same way out an attach does,
    /// not the bare refusal code; every other refusal keeps its code.
    #[test]
    fn an_incompatible_server_refusal_says_how_to_keep_or_restart_the_session() {
        let refusal = |code: &str| {
            SessionControlError::Refused {
                session: "dev".to_string(),
                code: code.to_string(),
                message: "client protocol 51-51 is incompatible with server protocol 41-41"
                    .to_string(),
            }
            .to_string()
        };
        let mismatch = refusal(protocol::PROTOCOL_MISMATCH_ERROR_CODE);
        assert!(
            mismatch
                .starts_with("session `dev` runs an incompatible rozi version (client protocol"),
            "{mismatch}"
        );
        assert!(
            mismatch.contains(
                "`rozi sessions upgrade dev` reopens it on this rozi from its last snapshot and ends its programs"
            ),
            "{mismatch}"
        );
        let other = refusal("session-mismatch");
        assert!(other.starts_with("session-mismatch: "), "{other}");
    }

    /// A wait that outlives the ordinary request budget must still be waited for. Holding it to
    /// [`REQUEST_TIMEOUT`] reported `Resource temporarily unavailable` a few seconds in, while the
    /// server was still perfectly willing to answer.
    #[test]
    fn a_wait_outlasts_its_own_deadline_and_an_ordinary_command_does_not() {
        use crate::control::{AgentTarget, AgentWaitCondition, ControlCommand};

        let target = || AgentTarget::Pane(3);
        let wait = |timeout_ms| ControlCommand::AgentWait {
            target: target(),
            until: AgentWaitCondition::Idle,
            timeout_ms,
        };
        let prompt = |wait, timeout_ms| ControlCommand::AgentPrompt {
            result: false,
            target: target(),
            prompt: "go".to_string(),
            wait,
            timeout_ms,
            capture: None,
            allow_working: false,
        };

        assert_eq!(
            reply_timeout(&wait(Some(300_000))),
            Some(Duration::from_secs(300) + WAIT_REPLY_SLACK)
        );
        assert_eq!(
            reply_timeout(&prompt(Some(AgentWaitCondition::Idle), Some(300_000))),
            Some(Duration::from_secs(300) + WAIT_REPLY_SLACK)
        );
        assert_eq!(
            reply_timeout(&ControlCommand::AgentAwait {
                id: "rq_1".to_string(),
                timeout_ms: Some(300_000),
            }),
            Some(Duration::from_secs(300) + WAIT_REPLY_SLACK),
            "awaiting another agent's answer waits as long as the caller asked"
        );
        assert_eq!(
            reply_timeout(&wait(None)),
            None,
            "a wait with no deadline waits as long as the caller does"
        );
        assert_eq!(
            reply_timeout(&prompt(None, None)),
            Some(REQUEST_TIMEOUT),
            "a prompt that does not wait is an ordinary command"
        );
        assert_eq!(
            reply_timeout(&ControlCommand::ListPanes),
            Some(REQUEST_TIMEOUT)
        );

        let pane_wait = Some(crate::control::PaneWait {
            text: Some("done".to_string()),
            settle_ms: None,
            timeout_ms: 60_000,
        });
        for command in [
            ControlCommand::CapturePane {
                target: None,
                scrollback: None,
                render: crate::control::CaptureRender::Text,
                scale: None,
                image_pixels: false,
                wait: pane_wait.clone(),
            },
            ControlCommand::SendKeys {
                target: None,
                keys: vec!["Enter".to_string()],
                literal: false,
                wait: pane_wait.clone(),
                capture: None,
                scale: None,
            },
        ] {
            assert_eq!(
                reply_timeout(&command),
                Some(Duration::from_secs(60) + WAIT_REPLY_SLACK)
            );
        }
    }

    #[test]
    fn a_hostile_session_name_is_refused_before_any_endpoint_is_touched() {
        for name in ["../escape", "dev;rm -rf /", "", "dev\npanes"] {
            let error = run_session_control(
                name,
                ControlRequest {
                    command: crate::control::ControlCommand::ListPanes,
                    source_pane: None,
                    source_session: None,
                    extension: None,
                    caller_context: None,
                    credential: None,
                },
            )
            .expect_err("hostile name must be refused");
            assert!(
                matches!(&error, SessionControlError::Transport(message) if message == "invalid session name"),
                "{error}"
            );
        }
    }

    #[test]
    fn a_missing_session_says_so_rather_than_reporting_a_transport_failure() {
        let error = run_session_control(
            "no-such-session-for-headless-control",
            ControlRequest {
                command: crate::control::ControlCommand::ListPanes,
                source_pane: None,
                source_session: None,
                extension: None,
                caller_context: None,
                credential: None,
            },
        )
        .expect_err("a session that does not exist cannot answer");
        assert!(
            matches!(&error, SessionControlError::NoSuchSession(name) if name
                == "no-such-session-for-headless-control"),
            "{error}"
        );
        assert!(error.to_string().contains("rozi sessions list"), "{error}");
    }

    #[test]
    fn shared_access_protocol_errors_render_plain_wording_without_codes() {
        let not_shared = SessionControlError::Refused {
            session: "alice/dev".to_string(),
            code: crate::session::protocol::NOT_SHARED_ERROR_CODE.to_string(),
            message: String::new(),
        };
        assert!(
            not_shared.to_string().contains("not shared"),
            "{not_shared}"
        );
        assert!(
            !not_shared
                .to_string()
                .contains(crate::session::protocol::NOT_SHARED_ERROR_CODE)
        );

        let denied = SessionControlError::Refused {
            session: "alice/dev".to_string(),
            code: crate::session::protocol::PERMISSION_DENIED_ERROR_CODE.to_string(),
            message: "share role is viewer".to_string(),
        };
        assert!(
            denied.to_string().contains("share role is viewer"),
            "{denied}"
        );
        assert!(
            !denied
                .to_string()
                .contains(crate::session::protocol::PERMISSION_DENIED_ERROR_CODE)
        );

        let err = run_session_control(
            "alice/dev",
            ControlRequest {
                command: crate::control::ControlCommand::ListPanes,
                source_pane: None,
                source_session: None,
                extension: None,
                caller_context: None,
                credential: None,
            },
        )
        .expect_err("shared dir stub is unsupported or unshared");
        assert_ne!(err.to_string(), "invalid session name");
    }
}
