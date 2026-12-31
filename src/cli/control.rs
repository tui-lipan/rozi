//! Control-socket subcommands: `publish`, `subscribe`, `pick`, and the one-shot `rozi <control
//! command>` forms.
//!
//! Each opens the endpoint discovered by [`discover_socket`] and speaks the line-delimited wire
//! protocol, so a caller needs no IPC code of its own.

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;

use tui_lipan::Result;

use super::args::{
    ControlCli, ControlEndpoint, ListFormat, PickCli, PromptCli, PublishCli, SubscribeCli,
    control_request,
};
use super::output::{OutputStyles, format_control_text};
use crate::control;
use crate::platform::ipc::{EndpointRegistry, IpcConnection, IpcEndpoint};

/// The UI a control command goes to when none is named with `--socket`.
///
/// Outside a pane that is `ROZI_SOCKET`, or else the only live UI. Inside a pane, `ROZI_SOCKET`
/// names the UI that opened it, which is not always there: a pane a session server restored or
/// restarted with no UI attached has none, and the UI that opened a pane may since have quit while
/// another one took the session over. When the inherited UI is missing or gone, the UI showing the
/// pane's own session is the one meant, however many UIs are running.
pub(super) fn discover_socket(explicit: Option<PathBuf>) -> std::result::Result<PathBuf, String> {
    if let Some(path) = explicit {
        return Ok(path);
    }
    let inherited = std::env::var_os("ROZI_SOCKET")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    let caller_session = std::env::var(crate::session::protocol::SESSION_INSTANCE_ENV)
        .ok()
        .and_then(|value| crate::session::protocol::SessionInstanceId::from_env_value(&value));
    if let Some(path) = &inherited
        && (caller_session.is_none() || IpcEndpoint::at_path(path).is_live())
    {
        return Ok(path.clone());
    }
    let dir =
        control::runtime_dir().map_err(|err| format!("could not inspect runtime dir: {err}"))?;
    let live: Vec<PathBuf> = EndpointRegistry::list_live_control_endpoints(&dir)
        .map_err(|err| format!("could not read {}: {err}", dir.display()))?
        .into_iter()
        .map(|endpoint| endpoint.path().to_path_buf())
        .collect();
    if let Some(session) = &caller_session
        && (inherited.is_some() || live.len() > 1)
        && let Some(path) = super::context::sole_ui_displaying(&live, session)
    {
        return Ok(path);
    }
    // The UI that opened this pane is gone and none shows its session: connecting reports which
    // UI it was, rather than sending the command to a UI showing some other session.
    if let Some(path) = inherited {
        return Ok(path);
    }
    match live.as_slice() {
        [path] => Ok(path.clone()),
        [] => {
            Err("no live rozi control socket found (set ROZI_SOCKET or pass --socket)".to_string())
        }
        _ => Err("multiple live rozi sockets found; pass --socket PATH".to_string()),
    }
}

/// Ask the running UI for its extension runtime report, if one answers promptly. Never fails the
/// caller: `extensions list` works without a UI, and only adds this when there is one to ask.
pub(crate) fn live_extension_runtime() -> Option<control::ExtensionRuntimeReport> {
    let path = discover_socket(None).ok()?;
    let mut stream = IpcEndpoint::at_path(&path).connect().ok()?;
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
    let request = control_request(control::ControlCommand::ExtensionRuntimeStatus);
    writeln!(stream, "{}", serde_json::to_string(&request).ok()?).ok()?;
    let line = read_socket_line(&mut BufReader::new(stream)).ok()?;
    let response: control::ControlResponse = serde_json::from_str(&line).ok()?;
    serde_json::from_value(response.data?).ok()
}

/// Bridge stdin/stdout to a `publish` control stream for the calling pane.
///
/// Runs until either side closes: rozi withdraws the pane's rows on EOF, so a publisher that
/// exits or crashes cleans up by construction and never has to say so.
pub(crate) fn run_publish_cli(command: PublishCli) -> Result<()> {
    let PublishCli { socket, command } = command;
    let mut request = control_request(command);
    if let Some(owner) = super::context::moved_caller(&mut request)? {
        let instance = owner.session_instance.clone();
        request.caller_context = Some(Box::new(owner));
        if socket.is_none() {
            return run_session_publish(&instance, request);
        }
    }
    // An explicit `--socket` is the endpoint: never a fallback for one that does not answer.
    if let Some(path) = socket {
        return match open_ui_publish(&path, &request) {
            Ok(stream) => bridge_ui_publish(stream),
            Err(refusal) => refusal.exit(),
        };
    }
    // The UI that opened the pane, or the one showing its session, holds the stream when there is
    // one. A pane no UI on this machine serves - a guest's, a restored or headless one, one on a
    // remote session - publishes to its own session server instead.
    let instance = request.source_session.clone();
    let refusal = match discover_socket(None) {
        Ok(path) => match open_ui_publish(&path, &request) {
            Ok(stream) => return bridge_ui_publish(stream),
            Err(refusal) => refusal,
        },
        Err(error) => UiPublishRefusal::Unreachable(error),
    };
    match (instance, refusal) {
        (
            Some(instance),
            UiPublishRefusal::Unreachable(_) | UiPublishRefusal::SessionNotAttached(_),
        ) => run_session_publish(&instance, request),
        (_, refusal) => refusal.exit(),
    }
}

/// Why a UI did not take a `publish` stream.
enum UiPublishRefusal {
    /// No UI answered.
    Unreachable(String),
    /// The UI answered, but does not have the calling pane's session attached.
    SessionNotAttached(String),
    /// The UI refused the stream itself.
    Refused(String),
}

impl UiPublishRefusal {
    fn exit(self) -> ! {
        match self {
            Self::Unreachable(message) => {
                eprintln!("{message}");
                std::process::exit(2);
            }
            Self::SessionNotAttached(message) | Self::Refused(message) => {
                eprintln!("{message}");
                std::process::exit(1);
            }
        }
    }
}

/// Open a `publish` stream on the UI at `path`, returning the connection once the UI accepted it.
fn open_ui_publish(
    path: &std::path::Path,
    request: &control::ControlRequest,
) -> std::result::Result<(IpcConnection, BufReader<IpcConnection>), UiPublishRefusal> {
    let mut stream = IpcEndpoint::at_path(path).connect().map_err(|err| {
        UiPublishRefusal::Unreachable(format!("could not connect to {}: {err}", path.display()))
    })?;
    let unreachable = |err: std::io::Error| UiPublishRefusal::Unreachable(err.to_string());
    writeln!(stream, "{}", serde_json::to_string(request).unwrap()).map_err(unreachable)?;
    let mut reader = BufReader::new(stream.try_clone().map_err(unreachable)?);
    let reply = read_socket_line(&mut reader).map_err(unreachable)?;
    let response: control::ControlResponse = serde_json::from_str(&reply).map_err(|err| {
        UiPublishRefusal::Unreachable(format!("unexpected answer from {}: {err}", path.display()))
    })?;
    if response.ok {
        return Ok((stream, reader));
    }
    let message = response.error.unwrap_or_default();
    Err(
        if response.code == Some(control::ControlErrorCode::SessionNotAttached) {
            UiPublishRefusal::SessionNotAttached(message)
        } else {
            UiPublishRefusal::Refused(message)
        },
    )
}

/// Carry a UI `publish` stream: the publisher's lines to the UI, activations back to stdout.
fn bridge_ui_publish(
    (mut stream, mut reader): (IpcConnection, BufReader<IpcConnection>),
) -> Result<()> {
    // Activations arrive whenever the user clicks; forward them as they come rather than pairing
    // them with anything this process writes.
    std::thread::spawn(move || {
        while let Ok(Some(line)) = crate::control::read_control_reply_line(&mut reader) {
            let mut stdout = std::io::stdout().lock();
            // A publisher that stopped reading its activations has gone away; end the thread
            // rather than spinning on a broken pipe.
            if writeln!(stdout, "{line}")
                .and_then(|()| stdout.flush())
                .is_err()
            {
                return;
            }
        }
    });

    let mut stdin = BufReader::new(std::io::stdin().lock());
    while let Some(line) = crate::control::read_control_line(&mut stdin)? {
        writeln!(stream, "{line}")?;
    }
    Ok(())
}

/// One line a publisher writes: its rows, and the responses that go with them.
#[derive(serde::Deserialize)]
struct PublishLine {
    #[serde(default)]
    responses: Vec<control::PublishedAgentResponse>,
    #[serde(default)]
    rows: Vec<crate::session::protocol::PublishedRow>,
}

/// Carry a `publish` stream on the calling pane's own session server, which holds it when no UI
/// can: each line the publisher writes becomes a row update, and each activation a line back.
fn run_session_publish(
    instance: &crate::session::protocol::SessionInstanceId,
    request: control::ControlRequest,
) -> Result<()> {
    use crate::session::protocol::{self, ClientMessage, ServerMessage};
    let session = match crate::session::discovery::session_with_instance(instance) {
        Ok(crate::session::discovery::InstanceLookup::Found(session)) => session,
        _ => {
            eprintln!("could not find the session this pane runs in, and no rozi UI serves it");
            std::process::exit(2);
        }
    };
    let (stream, response) = match crate::session::headless::open_session_stream(&session, request)
    {
        Ok(opened) => opened,
        Err(err) => {
            eprintln!("{err}");
            std::process::exit(2);
        }
    };
    if !response.ok {
        eprintln!("{}", response.error.unwrap_or_default());
        std::process::exit(1);
    }
    let mut reader = stream.try_clone()?;
    std::thread::spawn(move || {
        loop {
            match protocol::read_frame::<_, ServerMessage>(&mut reader) {
                Ok(ServerMessage::PublishActivation { row }) => {
                    let line = serde_json::json!({ "activate": row }).to_string();
                    let mut stdout = std::io::stdout().lock();
                    if writeln!(stdout, "{line}")
                        .and_then(|()| stdout.flush())
                        .is_err()
                    {
                        return;
                    }
                }
                // A refused update is the publisher's bug or a limit it hit; say so and keep the
                // stream, so its next good list still lands.
                Ok(ServerMessage::Error { message, .. }) => eprintln!("{message}"),
                Ok(_) => {}
                // The session closed the stream: it stopped, or the pane went away.
                Err(_) => std::process::exit(0),
            }
        }
    });
    let mut writer = stream;
    let mut stdin = BufReader::new(std::io::stdin().lock());
    while let Some(line) = crate::control::read_control_line(&mut stdin)? {
        if line.trim().is_empty() {
            continue;
        }
        // A malformed line is skipped rather than ending the stream, as the UI does.
        let Ok(PublishLine { responses, rows }) = serde_json::from_str(&line) else {
            continue;
        };
        let update = ClientMessage::PublishRows { responses, rows };
        if protocol::control_frame_wire_bytes(&update) > protocol::MAX_FRAME_SIZE {
            eprintln!("publish update is too large for a session frame; skipped");
            continue;
        }
        protocol::write_frame(&mut writer, &update)?;
    }
    Ok(())
}

/// Print matching application events as newline-delimited JSON until the connection closes.
pub(crate) fn run_subscribe_cli(command: SubscribeCli) -> Result<()> {
    let SubscribeCli {
        endpoint,
        events,
        snapshot,
        after,
    } = command;
    match endpoint {
        ControlEndpoint::Ui(socket) => run_ui_subscribe_cli(socket, events),
        ControlEndpoint::Session(session) => {
            run_session_subscribe_cli(&session, subscribe_request(events, snapshot, after))
        }
        ControlEndpoint::Remote { target, session } => run_remote_subscribe_cli(
            &target,
            &session,
            subscribe_request(events, snapshot, after),
        ),
        ControlEndpoint::Peer { peer, session } => {
            let config = crate::config::load_config().config.remote;
            let Some(peer_cfg) = config.peers.get(&peer) else {
                eprintln!(
                    "subscribe with --peer `{peer}` requires `[remote.peers.{peer}]` in config.toml"
                );
                std::process::exit(2);
            };
            run_remote_subscribe_cli(
                &peer_cfg.remote,
                &session,
                subscribe_request(events, snapshot, after),
            )
        }
        ControlEndpoint::Here | ControlEndpoint::HereSelf => {
            run_here_subscribe_cli(events, snapshot, after)
        }
        // A session process, which names its session by instance because it may have been renamed.
        ControlEndpoint::OwnSession(instance) => {
            match crate::session::discovery::session_with_instance(&instance) {
                Ok(crate::session::discovery::InstanceLookup::Found(session)) => {
                    run_session_subscribe_cli(&session, subscribe_request(events, snapshot, after))
                }
                _ => {
                    eprintln!("could not find session with instance {instance}");
                    std::process::exit(2);
                }
            }
        }
        ControlEndpoint::CallerContext => {
            unreachable!("`control_endpoint` chooses subscribe's endpoint, and never this one")
        }
    }
}

fn subscribe_request(
    events: Vec<String>,
    snapshot: bool,
    after: Option<String>,
) -> control::ControlRequest {
    control_request(control::ControlCommand::Subscribe {
        events,
        snapshot,
        after,
    })
}

/// `--here`: the UI that owns the calling pane if there is one, or else that pane's session.
fn run_here_subscribe_cli(
    events: Vec<String>,
    snapshot: bool,
    after: Option<String>,
) -> Result<()> {
    let mut request = subscribe_request(events.clone(), snapshot, after.clone());
    request.caller_context = super::context::moved_caller(&mut request)?.map(Box::new);
    let context = super::context::verified_caller_context(&request)?;
    if !context.inside_rozi {
        eprintln!(
            "{}",
            super::context::here_refusal(&request, &context.status)
        );
        std::process::exit(2);
    }
    let caller = context.pane.expect("verified pane");
    if let Some(socket) = super::context::authority_ui(&request, &caller) {
        if snapshot || after.is_some() {
            eprintln!(
                "--snapshot and --after need a session endpoint; this pane answers to a UI, so name it with --session"
            );
            std::process::exit(1);
        }
        return run_ui_subscribe_cli(Some(socket), events);
    }
    match crate::session::discovery::session_with_instance(&caller.session_instance) {
        Ok(crate::session::discovery::InstanceLookup::Found(session)) => {
            run_session_subscribe_cli(&session, request)
        }
        _ => {
            eprintln!("could not find caller session");
            std::process::exit(2);
        }
    }
}

fn run_ui_subscribe_cli(socket: Option<PathBuf>, events: Vec<String>) -> Result<()> {
    let path = match discover_socket(socket) {
        Ok(path) => path,
        Err(err) => {
            eprintln!("{err}");
            std::process::exit(2);
        }
    };
    let mut stream = match IpcEndpoint::at_path(&path).connect() {
        Ok(stream) => stream,
        Err(err) => {
            eprintln!("could not connect to {}: {err}", path.display());
            std::process::exit(2);
        }
    };
    let request = control_request(control::ControlCommand::Subscribe {
        events,
        snapshot: false,
        after: None,
    });
    writeln!(stream, "{}", serde_json::to_string(&request).unwrap())?;

    let mut reader = BufReader::new(stream);
    let response = read_socket_line(&mut reader)?;
    let value: serde_json::Value = serde_json::from_str(&response).unwrap_or_default();
    if value.get("ok").and_then(|value| value.as_bool()) != Some(true) {
        if let Some(error) = value.get("error").and_then(|value| value.as_str()) {
            eprintln!("{error}");
        }
        std::process::exit(1);
    }

    let mut stdout = std::io::stdout().lock();
    while let Some(line) = crate::control::read_control_reply_line(&mut reader)? {
        writeln!(stdout, "{line}")?;
        stdout.flush()?;
    }
    Ok(())
}

fn run_session_subscribe_cli(session: &str, request: control::ControlRequest) -> Result<()> {
    let (mut stream, response) =
        match crate::session::headless::open_session_stream(session, request) {
            Ok(res) => res,
            Err(err) => {
                eprintln!("{err}");
                std::process::exit(2);
            }
        };
    if !response.ok {
        exit_subscription_refused(&response);
    }
    let mut stdout = std::io::stdout().lock();
    match crate::session::headless::pump_session_records(&mut stream, &mut stdout) {
        Ok(end) => {
            drop(stdout);
            exit_for_stream_end(end)
        }
        Err(err) => {
            eprintln!("{err}");
            std::process::exit(2);
        }
    }
}

fn run_remote_subscribe_cli(
    target: &str,
    session: &str,
    request: control::ControlRequest,
) -> Result<()> {
    let parsed = match crate::session::remote::parse_remote_target(target) {
        Ok(parsed) => parsed,
        Err(err) => {
            eprintln!("{err}");
            std::process::exit(2);
        }
    };
    let config = crate::config::load_config().config.remote;
    if let Err(error) = require_remote_command_capability(&parsed, session, &request, &config) {
        eprintln!("{error}");
        std::process::exit(2);
    }
    use crate::session::remote::control::{RemoteStream, forward_control_stream};
    let mut stdout = std::io::stdout().lock();
    let outcome = forward_control_stream(&parsed, session, &request, &config, &mut stdout);
    drop(stdout);
    match outcome {
        Ok(RemoteStream::Stopped(end)) => exit_for_stream_end(end),
        Ok(RemoteStream::Refused(response)) => exit_subscription_refused(&response),
        Err(err) => {
            eprintln!("{err}");
            std::process::exit(2);
        }
    }
}

/// A supervisor reads a stream's exit status, not its records, so the status has to say whether
/// the stream did what it promised. A subscriber that lagged or was cut off has missed events and
/// wants restarting; one whose session stopped, or whose reader left, has not.
fn exit_for_stream_end(end: crate::session::headless::StreamEnd) -> Result<()> {
    use crate::session::headless::StreamEnd;
    match end {
        StreamEnd::Ended | StreamEnd::ReaderGone => Ok(()),
        StreamEnd::Lagged => {
            eprintln!("subscriber fell behind; resume with --after from the last seq read");
            std::process::exit(1);
        }
        StreamEnd::Cut => {
            eprintln!("the stream was cut off: the session crashed or the connection was lost");
            std::process::exit(2);
        }
    }
}

/// Report a session's refusal the way every other control command reports a failure, so a script
/// resuming from a cursor can read `code` and the retained range instead of parsing prose.
fn exit_subscription_refused(response: &control::ControlResponse) -> ! {
    use std::io::IsTerminal;

    if let Some(error) = &response.error {
        eprintln!("{error}");
    }
    if !std::io::stdout().is_terminal()
        && let Ok(document) = serde_json::to_string(response)
    {
        println!("{document}");
    }
    std::process::exit(1);
}

pub(crate) fn run_pick_cli(command: PickCli) -> Result<()> {
    let path = match discover_socket(command.socket) {
        Ok(path) => path,
        Err(err) => {
            eprintln!("{err}");
            std::process::exit(2);
        }
    };
    let mut stream = match IpcEndpoint::at_path(&path).connect() {
        Ok(stream) => stream,
        Err(err) => {
            eprintln!("could not connect to {}: {err}", path.display());
            std::process::exit(2);
        }
    };
    // In `--json` mode the first stdin line *is* the picker request, which is the only way to
    // declare `width`, `actions`, and `tabs` - they have no flag spelling, and a mini-language
    // inside one would be worse than the object the caller is already writing. Its `rows`, if
    // present, become the initial set of the tab the picker opens on. Plain mode is a dumb list
    // and needs none of it.
    //
    // One reader serves the whole session: a buffer dropped after the opening line would take any
    // snapshot the producer wrote straight after it along with it.
    let mut stdin = BufReader::new(std::io::stdin().lock());
    let mut opening_rows = None;
    let mut multi = false;
    let mut preview = false;
    let (title, placeholder, empty, width, actions, tabs, tab, report_query) = if command.json {
        let first_line = read_socket_line(&mut stdin)?;
        let spec: serde_json::Value =
            serde_json::from_str(first_line.trim()).unwrap_or(serde_json::Value::Null);
        preview = spec["preview"].as_bool() == Some(true);
        multi = spec["multi"].as_bool() == Some(true);
        let tabs: Vec<crate::control::pick::PickTab> = spec
            .get("tabs")
            .cloned()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        let tab = spec.get("tab").and_then(|v| v.as_str()).map(str::to_string);
        if spec.get("rows").is_some() {
            let mut rows = serde_json::json!({ "rows": spec["rows"].clone() });
            if let Some(opening) = opening_tab(&tabs, tab.as_deref()) {
                rows["tab"] = serde_json::Value::String(opening.to_string());
            }
            opening_rows = Some(rows);
        }
        (
            spec.get("title")
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .or(command.title),
            spec.get("placeholder")
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .or(command.placeholder),
            spec.get("empty")
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .filter(|text| !text.is_empty()),
            spec.get("width").and_then(|v| v.as_u64()).map(|v| v as u16),
            spec.get("actions")
                .cloned()
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default(),
            tabs,
            tab,
            spec.get("report_query").and_then(|v| v.as_bool()) == Some(true),
        )
    } else {
        (
            command.title,
            command.placeholder,
            None,
            None,
            Vec::new(),
            Vec::new(),
            None,
            false,
        )
    };

    let request = control_request(control::ControlCommand::Pick {
        title,
        placeholder,
        empty,
        width,
        actions,
        tabs,
        tab,
        report_query,
        preview,
        multi,
    });
    writeln!(stream, "{}", serde_json::to_string(&request).unwrap())?;

    let reader_stream = stream.try_clone()?;
    let mut reader = BufReader::new(reader_stream);
    let reply = read_socket_line(&mut reader)?;
    let value: serde_json::Value = serde_json::from_str(&reply).unwrap_or_default();
    if value.get("ok").and_then(|v| v.as_bool()) != Some(true) {
        if let Some(error) = value.get("error").and_then(|v| v.as_str()) {
            eprintln!("{error}");
        }
        std::process::exit(1);
    }

    let json = command.json;
    let reader_thread = std::thread::spawn(move || {
        while let Ok(Some(line)) = crate::control::read_control_reply_line(&mut reader) {
            if line.trim().is_empty() {
                continue;
            }
            let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) else {
                continue;
            };
            match classify_pick_stream_event(&value) {
                PickStreamEvent::Action
                | PickStreamEvent::Tab
                | PickStreamEvent::Query
                | PickStreamEvent::Highlight => {
                    if json {
                        println!("{line}");
                        let _ = std::io::stdout().flush();
                    }
                }
                PickStreamEvent::Selected(selected) => {
                    // Plain mode prints the id alone, so `rozi pick | xargs $EDITOR` needs no `jq`.
                    println!(
                        "{}",
                        if json {
                            &line
                        } else {
                            selected.unwrap_or_default()
                        }
                    );
                    let _ = std::io::stdout().flush();
                    std::process::exit(0);
                }
                PickStreamEvent::Cancelled => {
                    if json {
                        println!("{line}");
                        let _ = std::io::stdout().flush();
                    }
                    std::process::exit(1);
                }
                PickStreamEvent::Ignore => {}
            }
        }
        std::process::exit(2);
    });

    if command.json {
        if let Some(rows) = opening_rows {
            let _ = writeln!(stream, "{rows}");
        }
        while let Ok(Some(line)) = crate::control::read_control_line(&mut stdin) {
            if writeln!(stream, "{line}").is_err() {
                break;
            }
        }
    } else {
        // Plain mode batches at EOF rather than streaming: it exists for `ls | rozi pick`, where
        // stdin closes immediately, and one send beats a redraw per line on a long pipeline. A
        // caller that wants to grow the list while the palette is open uses `--json` and controls
        // its own batching.
        let mut rows = Vec::new();
        while let Ok(Some(line)) = crate::control::read_control_line(&mut stdin) {
            if line.trim().is_empty() {
                continue;
            }
            rows.push(serde_json::json!({ "id": line, "label": line }));
            if rows.len() >= crate::control::MAX_PICK_ROWS {
                break;
            }
        }
        let _ = writeln!(stream, "{}", serde_json::json!({ "rows": rows }));
    }

    let _ = reader_thread.join();
    Ok(())
}

/// Ask for one line of text. Submitting prints it and exits `0`, cancelling exits `1`, and a lost
/// connection exits `2`, the same codes `pick` uses.
pub(crate) fn run_prompt_cli(command: PromptCli) -> Result<()> {
    let path = match discover_socket(command.socket) {
        Ok(path) => path,
        Err(err) => {
            eprintln!("{err}");
            std::process::exit(2);
        }
    };
    let mut stream = match IpcEndpoint::at_path(&path).connect() {
        Ok(stream) => stream,
        Err(err) => {
            eprintln!("could not connect to {}: {err}", path.display());
            std::process::exit(2);
        }
    };
    let request = control_request(control::ControlCommand::Prompt {
        title: command.title,
        placeholder: command.placeholder,
        value: command.value,
        masked: command.masked,
    });
    writeln!(stream, "{}", serde_json::to_string(&request).unwrap())?;

    let mut reader = BufReader::new(stream.try_clone()?);
    let reply = read_socket_line(&mut reader)?;
    let value: serde_json::Value = serde_json::from_str(&reply).unwrap_or_default();
    if value.get("ok").and_then(|v| v.as_bool()) != Some(true) {
        if let Some(error) = value.get("error").and_then(|v| v.as_str()) {
            eprintln!("{error}");
        }
        std::process::exit(1);
    }

    while let Ok(Some(line)) = crate::control::read_control_reply_line(&mut reader) {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        if let Some(input) = value.get("input").and_then(|v| v.as_str()) {
            println!("{}", if command.json { line.trim_end() } else { input });
            let _ = std::io::stdout().flush();
            std::process::exit(0);
        }
        if value.get("cancelled").is_some() {
            if command.json {
                println!("{}", line.trim_end());
                let _ = std::io::stdout().flush();
            }
            std::process::exit(1);
        }
    }
    std::process::exit(2);
}

/// The tab the picker opens on, mirroring the UI: the requested one when it names a usable tab,
/// otherwise the first usable one.
fn opening_tab<'a>(
    tabs: &'a [crate::control::pick::PickTab],
    requested: Option<&str>,
) -> Option<&'a str> {
    let usable = crate::state::usable_pick_tabs(tabs);
    requested
        .and_then(|requested| usable.iter().find(|tab| tab.id == requested))
        .or(usable.first())
        .map(|tab| tab.id.as_str())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PickStreamEvent<'a> {
    Action,
    /// The user switched tabs; the producer may fill the new one lazily.
    Tab,
    /// The search text changed in a picker that reports it; the producer sends matching rows.
    Query,
    Highlight,
    Selected(Option<&'a str>),
    Cancelled,
    Ignore,
}

fn classify_pick_stream_event(value: &serde_json::Value) -> PickStreamEvent<'_> {
    if value
        .get("action")
        .and_then(serde_json::Value::as_str)
        .is_some()
    {
        PickStreamEvent::Action
    } else if value.get("query").is_some() {
        PickStreamEvent::Query
    } else if value["highlighted"].is_string() {
        PickStreamEvent::Highlight
    } else if value["marked"].is_array() && value["selected"].is_null() {
        PickStreamEvent::Selected(None)
    } else if value.get("selected").is_none() && value.get("tab").is_some() {
        PickStreamEvent::Tab
    } else if let Some(selected) = value.get("selected").and_then(serde_json::Value::as_str) {
        PickStreamEvent::Selected(Some(selected))
    } else if value.get("cancelled").is_some() {
        PickStreamEvent::Cancelled
    } else {
        PickStreamEvent::Ignore
    }
}

/// Why a control request got no answer.
enum SendFailure {
    /// The endpoint could not be reached, or did not answer: printed, then exit 2.
    Unreachable(String),
    /// Anything else, reported like any runtime error.
    Failed(tui_lipan::Error),
}

impl From<tui_lipan::Error> for SendFailure {
    fn from(error: tui_lipan::Error) -> Self {
        Self::Failed(error)
    }
}

impl From<std::io::Error> for SendFailure {
    fn from(error: std::io::Error) -> Self {
        Self::Failed(error.into())
    }
}

impl SendFailure {
    /// End the process the way a control command that got no answer always has.
    fn report(self) -> Result<serde_json::Value> {
        match self {
            Self::Unreachable(message) => {
                eprintln!("{message}");
                std::process::exit(2);
            }
            Self::Failed(error) => Err(error),
        }
    }
}

/// Ask the UI endpoint, returning its raw reply line.
fn ask_ui_endpoint(
    socket: Option<PathBuf>,
    request: &control::ControlRequest,
) -> std::result::Result<serde_json::Value, SendFailure> {
    let path = match discover_socket(socket) {
        Ok(path) => path,
        Err(err) => {
            return Err(SendFailure::Unreachable(err.to_string()));
        }
    };
    let mut stream = match IpcEndpoint::at_path(&path).connect() {
        Ok(stream) => stream,
        Err(err) => {
            return Err(SendFailure::Unreachable(format!(
                "could not connect to {}: {err}",
                path.display()
            )));
        }
    };
    let unanswered =
        |err: std::io::Error| SendFailure::Unreachable(format!("{}: {err}", path.display()));
    writeln!(stream, "{}", serde_json::to_string(request).unwrap()).map_err(unanswered)?;
    let line = read_socket_line(&mut BufReader::new(stream)).map_err(unanswered)?;
    if line.trim().is_empty() {
        return Err(SendFailure::Unreachable("empty response from rozi".into()));
    }
    serde_json::from_str(&line)
        .map_err(|err| SendFailure::Unreachable(format!("invalid JSON response: {err}")))
}

/// Drop the calling pane's source from a request aimed at a named session or another machine.
///
/// `ROZI_PANE` is a bare pane id with no session attached to it, and `--session` names a different
/// namespace than the one the caller is sitting in. Sending it would let a script in pane 3 of one
/// session address pane 3 of another, and a `source_session` that names the caller's server makes
/// the addressed server refuse the request outright. A pane addressing its own session passes
/// `--target "$ROZI_PANE"` instead.
pub(super) fn drop_caller_pane(request: &mut control::ControlRequest) {
    request.source_pane = None;
    request.source_session = None;
}

/// An ask sent to a session the caller is not addressed in reaches it with no asker, so it says
/// who is asking: the caller's agent, pane, and session when it runs in one, and this host when
/// the ask goes to another. An agent asking a session of its own account on this machine also
/// says where it can be reached, so the agent it asks can write back. The receiving session shows
/// both as coming from outside it, and never acts on them.
fn label_outside_asker(
    request: &mut control::ControlRequest,
    place: AskerPlace<'_>,
    context: Option<&control::CallerContext>,
) {
    if !matches!(
        request.command,
        control::ControlCommand::AgentAsk {
            asker_label: None,
            asker_address: None,
            ..
        }
    ) {
        return;
    }
    let address = match place {
        AskerPlace::SameAccount => outside_asker_address(context, None),
        AskerPlace::OtherAccount => None,
        AskerPlace::OtherHost { address_peer } => {
            address_peer.and_then(|peer| outside_asker_address(context, Some(peer.into())))
        }
    };
    if let control::ControlCommand::AgentAsk { asker_address, .. } = &mut request.command {
        *asker_address = address.map(Box::new);
    }
    let host = matches!(place, AskerPlace::OtherHost { .. })
        .then(crate::platform::user::hostname)
        .flatten();
    let Some(label) = outside_asker_label(
        context
            .and_then(|context| context.agent.as_ref())
            .map(|agent| agent.label.as_str()),
        context
            .and_then(|context| context.pane.as_ref())
            .map(|pane| pane.pane_id),
        context
            .and_then(|context| context.session.as_ref())
            .map(|session| session.name.as_str()),
        host.as_deref(),
    ) else {
        return;
    };
    if let control::ControlCommand::AgentAsk { asker_label, .. } = &mut request.command {
        *asker_label = Some(label);
    }
}

/// Where an ask goes, seen from the caller, which decides what it can say about itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AskerPlace<'a> {
    /// A session of the caller's own account on this machine, which can reach the caller's.
    SameAccount,
    /// Another account's shared session on this machine, which cannot.
    OtherAccount,
    /// A session on another host. `address_peer` is attached as `asker_address.peer` only when
    /// this machine has an identity (or sends over a reverse bridge that stamps the peer) and the
    /// receiving server supports `RemoteAskerAddress`.
    OtherHost { address_peer: Option<&'a str> },
}

/// Where the calling agent can be reached from another session: its own session's name, its handle
/// there, the exact agent, and an optional peer identity when crossing hosts. `None` for a caller
/// that is not an agent, or not in a session.
fn outside_asker_address(
    context: Option<&control::CallerContext>,
    peer: Option<String>,
) -> Option<control::AskerAddress> {
    let context = context?;
    let agent = context.agent.as_ref()?;
    Some(control::AskerAddress {
        peer,
        session: context.session.as_ref()?.name.clone(),
        handle: agent.handle.clone()?,
        agent: crate::session::protocol::AgentRef {
            slot: None,
            ..agent.reference.clone()
        },
    })
}

/// How an outside asker names itself, the way a pane's agent is named here: its agent and pane,
/// then its session when it has a name worth reading and the host when it is another one, such
/// as `Claude Code (30 · dev@workbox)`. `None` when there is nothing to say.
fn outside_asker_label(
    agent: Option<&str>,
    pane: Option<crate::pane::id::PaneId>,
    session: Option<&str>,
    host: Option<&str>,
) -> Option<String> {
    let session = session.filter(|name| !crate::session::naming::is_ephemeral_session_name(name));
    let place = match (session, host) {
        (Some(session), host) => Some(crate::view::vocabulary::session_at(session, host)),
        (None, host) => host.map(str::to_string),
    };
    let name = match (agent, pane) {
        (Some(agent), _) => agent,
        (None, Some(_)) => "Pane",
        (None, None) => crate::view::agent_requests::OUTSIDE,
    };
    let detail: Vec<String> = pane
        .map(|pane| pane.to_string())
        .into_iter()
        .chain(place)
        .collect();
    (!detail.is_empty()).then(|| format!("{name} ({})", detail.join(" · ")))
}

/// Ask a named session server directly, with no UI in the picture.
///
/// A failure to *reach* the session exits 2 like an unreachable UI endpoint; a command the server
/// answered with `ok: false` flows on and exits 1 through the shared path below, so a script sees
/// the same two outcomes whichever endpoint served it.
fn ask_session_endpoint(
    session: &str,
    mut request: control::ControlRequest,
    context: Option<&control::CallerContext>,
) -> std::result::Result<serde_json::Value, SendFailure> {
    let shared = crate::session::naming::SessionAddress::parse(session)
        .is_some_and(|address| address.is_shared());
    let place = if shared {
        AskerPlace::OtherAccount
    } else {
        AskerPlace::SameAccount
    };
    label_outside_asker(&mut request, place, context);
    drop_caller_pane(&mut request);
    crate::session::headless::run_session_control(session, request)
        .map(|response| serde_json::to_value(response).unwrap_or_default())
        .map_err(|err| SendFailure::Unreachable(err.to_string()))
}

/// Ask the session server the calling pane runs in, found by its instance rather than a name.
///
/// Unlike [`ask_session_endpoint`] the request keeps `source_session`: the server refuses it unless
/// it is that instance, which closes the gap between finding the server and asking it. The pane id
/// travels as an explicit target for commands that accept one. `context` keeps it for verification.
fn ask_own_session_endpoint(
    instance: &crate::session::protocol::SessionInstanceId,
    request: control::ControlRequest,
) -> std::result::Result<serde_json::Value, SendFailure> {
    use crate::session::discovery::InstanceLookup;

    let session = match crate::session::discovery::session_with_instance(instance) {
        Ok(InstanceLookup::Found(session)) => session,
        Ok(InstanceLookup::NotFound { other_versions, .. }) if !other_versions.is_empty() => {
            return Err(SendFailure::Unreachable(
                super::context::other_version_help(&other_versions).unwrap_or_default(),
            ));
        }
        Ok(InstanceLookup::NotFound { unidentified, .. }) if !unidentified.is_empty() => {
            return Err(SendFailure::Unreachable(format!(
                "this pane's session server did not identify itself; it may be one running an older rozi (`{}`), which must be restarted to take reports from a pane with no UI",
                unidentified.join("`, `")
            )));
        }
        Ok(InstanceLookup::NotFound { .. }) => {
            return Err(SendFailure::Unreachable(
                "this pane's session server is not running on this machine; set ROZI_SOCKET or pass --session".into(),
            ));
        }
        Err(err) => {
            return Err(SendFailure::Unreachable(format!(
                "could not look for this pane's session server: {err}"
            )));
        }
    };
    let explain_authority = request.caller_context.is_some() && request.command.uses_ui_authority();
    match crate::session::headless::run_session_control(&session, request) {
        Ok(response) => {
            let response = if explain_authority {
                super::context::explain_missing_ui_authority(response)
            } else {
                response
            };
            Ok(serde_json::to_value(response).unwrap_or_default())
        }
        Err(err) => Err(SendFailure::Unreachable(err.to_string())),
    }
}

/// Run one control command against a session on another host, over the SSH transport `--remote`
/// attach already uses.
///
/// The response is rendered here rather than on the far side, so `rozi --remote box --session dev
/// list-panes` prints what `rozi --session dev list-panes` prints, and exits the same way.
fn ask_remote_endpoint(
    target: &str,
    session: &str,
    mut request: control::ControlRequest,
    context: Option<&control::CallerContext>,
) -> std::result::Result<serde_json::Value, SendFailure> {
    let parsed = match crate::session::remote::parse_remote_target(target) {
        Ok(parsed) => parsed,
        Err(err) => {
            return Err(SendFailure::Unreachable(err.to_string()));
        }
    };
    let config = crate::config::load_config().config.remote;
    let shared = crate::session::naming::SessionAddress::parse(session)
        .is_some_and(|address| address.is_shared());
    let wants_remote_address = !shared
        && config.identity.is_some()
        && matches!(
            request.command,
            control::ControlCommand::AgentAsk {
                asker_address: None,
                ..
            }
        );
    let baseline_capability = request.command.required_session_capability();
    let supports_remote_address = if baseline_capability.is_some() || wants_remote_address {
        let (capabilities, version) = match query_remote_capabilities(&parsed, session, &config) {
            Ok(probed) => probed,
            Err(error) => return Err(SendFailure::Unreachable(error)),
        };
        if let Some(capability) = baseline_capability
            && let Err(error) = crate::session::headless::check_session_capability(
                session,
                &capabilities,
                version.as_deref(),
                capability,
            )
        {
            return Err(SendFailure::Unreachable(error.to_string()));
        }
        capabilities.supports(crate::session::protocol::Capability::RemoteAskerAddress)
    } else {
        false
    };
    let address_peer = (wants_remote_address && supports_remote_address)
        .then_some(config.identity.as_deref())
        .flatten();
    // Same reason as the local session endpoint: `ROZI_PANE` names a pane in the namespace the
    // caller is sitting in, which is not the one being addressed - and here it is not even the
    // same machine.
    label_outside_asker(
        &mut request,
        AskerPlace::OtherHost { address_peer },
        context,
    );
    drop_caller_pane(&mut request);
    crate::session::remote::control::forward_control(&parsed, session, &request, &config)
        .map(|response| serde_json::to_value(response).unwrap_or_default())
        .map_err(|err| SendFailure::Unreachable(err.to_string()))
}

/// Run one control command against a session on a trusted peer: prefer a live reverse peer bridge
/// (opened by that peer's connected Rozi UI over outbound SSH), and fall back to the direct SSH
/// target configured under `[remote.peers.<peer>]`.
fn ask_peer_endpoint(
    peer: &str,
    session: &str,
    request: control::ControlRequest,
    context: Option<&control::CallerContext>,
) -> std::result::Result<serde_json::Value, SendFailure> {
    if !crate::session::remote::valid_peer_identity(peer) {
        return Err(SendFailure::Unreachable(format!(
            "invalid peer identity `{peer}`"
        )));
    }
    let Some(address) = crate::session::naming::SessionAddress::parse(session) else {
        return Err(SendFailure::Unreachable("invalid session name".into()));
    };
    let config = crate::config::load_config().config.remote;
    if !address.is_shared() && crate::session::remote::peer_bridge::has_live_bridge(peer) {
        let mut bridged = request.clone();
        // When sending over a live reverse bridge, the receiving client overwrites `peer` with the
        // authenticated peer identity of the SSH connection itself, so even a host without a local
        // `[remote] identity` can still provide a write-back address over the bridge.
        let address_peer = config.identity.as_deref().or(Some("_bridge"));
        label_outside_asker(
            &mut bridged,
            AskerPlace::OtherHost { address_peer },
            context,
        );
        drop_caller_pane(&mut bridged);
        if let Some(outcome) =
            crate::session::remote::peer_bridge::call_bridge(peer, session, &bridged)
        {
            return outcome
                .map(|response| serde_json::to_value(response).unwrap_or_default())
                .map_err(SendFailure::Unreachable);
        }
    }
    let Some(peer_cfg) = config.peers.get(peer) else {
        return Err(SendFailure::Unreachable(format!(
            "unknown peer `{peer}`: no live peer bridge and no `[remote.peers.{peer}]` entry in config.toml"
        )));
    };
    ask_remote_endpoint(&peer_cfg.remote, session, request, context)
}

/// Probe a remote session's negotiated capabilities and release version once over the existing-
/// session SSH proxy.
fn query_remote_capabilities(
    target: &crate::session::remote::RemoteTarget,
    session: &str,
    config: &crate::config::RemoteConfig,
) -> std::result::Result<(crate::session::protocol::Capabilities, Option<String>), String> {
    let (mut stream, _) = crate::session::remote::connect_remote_within(
        target,
        session,
        config,
        Some(std::time::Duration::from_secs(5)),
        None,
        true,
        false,
    )
    .map_err(|error| error.to_string())?;
    crate::session::headless::session_capabilities_over(session, &mut stream)
        .map_err(|error| error.to_string())
}

/// Only optional commands pay for a Query through the existing-session SSH proxy.
fn require_remote_command_capability(
    target: &crate::session::remote::RemoteTarget,
    session: &str,
    request: &control::ControlRequest,
    config: &crate::config::RemoteConfig,
) -> std::result::Result<(), String> {
    let Some(capability) = request.command.required_session_capability() else {
        return Ok(());
    };
    let (capabilities, version) = query_remote_capabilities(target, session, config)?;
    crate::session::headless::check_session_capability(
        session,
        &capabilities,
        version.as_deref(),
        capability,
    )
    .map_err(|error| error.to_string())
}

/// Where `capture-pane` or `capture-ui` writes the capture itself, rather than a report about it.
#[derive(Debug, PartialEq)]
enum RawCapture {
    Stdout,
    File(PathBuf),
}

/// `--output` always writes the capture itself. Without it, only a PNG does, since there is no
/// text report of an image; `--format json` still asks for the JSON envelope.
fn raw_capture(command: &ControlCli) -> Option<RawCapture> {
    let render = match command.request.command {
        control::ControlCommand::CapturePane { render, .. }
        | control::ControlCommand::CaptureUi { render, .. }
        | control::ControlCommand::SendText {
            capture: Some(render),
            ..
        }
        | control::ControlCommand::SendKeys {
            capture: Some(render),
            ..
        }
        | control::ControlCommand::SendMouse {
            capture: Some(render),
            ..
        } => render,
        _ => return None,
    };
    if let Some(path) = &command.output {
        return Some(RawCapture::File(path.clone()));
    }
    (render == control::CaptureRender::Png && command.output_format != Some(ListFormat::Json))
        .then_some(RawCapture::Stdout)
}

/// The bytes a capture reply carries: its text, its decoded PNG, or its spans frame as one line of
/// JSON.
fn capture_bytes(response: &serde_json::Value) -> std::result::Result<Vec<u8>, String> {
    use base64::Engine as _;

    // Pane and UI replies wrap the same tagged content in different fields.
    let data = response.get("data").cloned().unwrap_or_default();
    if let Some(frame) = super::output::span_frame(&data) {
        return Ok(frame.into_bytes());
    }
    let content: control::CaptureContent =
        serde_json::from_value(data).map_err(|err| format!("unexpected capture reply: {err}"))?;
    match content {
        control::CaptureContent::Text { mut text } | control::CaptureContent::Ansi { mut text } => {
            if !text.ends_with('\n') {
                text.push('\n');
            }
            Ok(text.into_bytes())
        }
        control::CaptureContent::Png { png_base64 } => base64::engine::general_purpose::STANDARD
            .decode(png_base64)
            .map_err(|err| format!("capture reply carried invalid base64: {err}")),
        control::CaptureContent::Spans { frame } => serde_json::to_vec(&frame)
            .map_err(|err| format!("cannot encode the spans frame: {err}")),
    }
}

fn write_raw_capture(destination: RawCapture, response: &serde_json::Value) {
    let written = capture_bytes(response).and_then(|bytes| match &destination {
        RawCapture::Stdout => {
            let mut stdout = std::io::stdout().lock();
            match stdout.write_all(&bytes).and_then(|()| stdout.flush()) {
                // A reader that stopped early, such as `head`, already has what it wanted.
                Err(err) if err.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
                result => result.map_err(|err| format!("cannot write the capture: {err}")),
            }
        }
        RawCapture::File(path) => std::fs::write(path, &bytes)
            .map_err(|err| format!("cannot write {}: {err}", path.display())),
    });
    if let Err(err) = written {
        eprintln!("{err}");
        std::process::exit(1);
    }
}

/// Report a failed reply's error and exit 1.
fn exit_on_failure(response: &serde_json::Value) {
    if response.get("ok").and_then(|v| v.as_bool()) == Some(false) {
        if let Some(error) = response.get("error").and_then(|v| v.as_str()) {
            eprintln!("{error}");
        }
        std::process::exit(1);
    }
}

/// Resolve CLI spawn paths before IPC loses the caller's working directory.
fn resolve_split_cwd(command: &mut control::ControlCommand) -> std::io::Result<()> {
    let control::ControlCommand::NewPane { cwd, local_cwd, .. } = command else {
        return Ok(());
    };
    let loaded = crate::config::load_config();
    crate::config::log_config_warnings(&loaded.warnings);
    let caller = std::env::current_dir()?;
    *local_cwd = Some(split_cwd(
        cwd.as_deref(),
        loaded.config.cwd.as_deref(),
        &caller,
    ));
    Ok(())
}

fn split_cwd(explicit: Option<&str>, configured: Option<&str>, caller: &std::path::Path) -> String {
    let path = explicit.or(configured).map(crate::config::expand_path);
    caller
        .join(path.as_deref().unwrap_or(caller))
        .to_string_lossy()
        .into_owned()
}

pub(crate) fn run_control_cli(command: ControlCli) -> Result<()> {
    use std::io::IsTerminal;

    let raw_capture = raw_capture(&command);
    if raw_capture == Some(RawCapture::Stdout) && std::io::stdout().is_terminal() {
        eprintln!("PNG output is binary; pass --output FILE or redirect stdout");
        std::process::exit(2);
    }
    let value = send_control(&command).or_else(SendFailure::report)?;
    report_control(&command, raw_capture, value)
}

/// The `agents list` that resolves a handle in `command`'s agent target, sent to `endpoint`, the
/// one `command` itself is routed to: an ask goes to the caller's own session server even while
/// the UI shows another session, or with no UI at all, and its handle must be read there.
fn handle_lookup(
    command: &ControlCli,
    endpoint: &ControlEndpoint,
    request: &control::ControlRequest,
) -> Option<ControlCli> {
    let mut routed = request.clone();
    matches!(
        routed.command.agent_target_mut(),
        Some(control::AgentTarget::Handle(_))
    )
    .then(|| {
        routed.command = control::ControlCommand::AgentsList;
        ControlCli {
            config_path: command.config_path.clone(),
            endpoint: endpoint.clone(),
            request: routed,
            output_format: None,
            output: None,
        }
    })
}

/// The agent `handle` names, looked up by `lookup`, so the command reaches that exact agent by its
/// reference. A handle no agent there has is refused as `agent-gone`, with that response in place
/// of the command's.
fn resolve_agent_handle(
    lookup: &ControlCli,
    handle: &str,
) -> std::result::Result<
    std::result::Result<crate::session::protocol::AgentRef, serde_json::Value>,
    SendFailure,
> {
    let listed = send_control(lookup)?;
    if listed["ok"].as_bool() != Some(true) {
        return Ok(Err(listed));
    }
    let agents: Vec<control::AgentInfo> =
        serde_json::from_value(listed["data"].clone()).unwrap_or_default();
    Ok(agents
        .into_iter()
        .find(|agent| agent.handle.as_deref() == Some(handle))
        .map(|agent| agent.reference)
        .ok_or_else(|| {
            serde_json::to_value(control::ControlResponse::error_with(
                control::ControlErrorCode::AgentGone,
                format!("no agent called {handle} in this session"),
            ))
            .expect("refusal serializes")
        }))
}

/// How `agents ask` sends its files, and how `ask --wait` and `await --require-reply` treat the
/// answer they collect.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct AnswerOptions {
    /// `ask --wait`: ask first, then await the new request for this many milliseconds.
    pub(crate) ask_then_await_ms: Option<u64>,
    /// An answer the agent did not give with `agents reply` exits [`NOT_A_REPLY_EXIT`].
    pub(crate) require_reply: bool,
    /// `ask --attach`: files to give the asked agent.
    pub(crate) attachments: Vec<PathBuf>,
}

/// `--require-reply` saw an answer read off the agent's terminal rather than its reply.
const NOT_A_REPLY_EXIT: i32 = 3;
/// A request from the agent being awaited needs an answer first.
const INCOMING_REQUEST_EXIT: i32 = 4;

fn incoming_request(response: &serde_json::Value) -> Option<&serde_json::Value> {
    if response["ok"].as_bool() != Some(false) || response["code"].as_str() != Some("conflict") {
        return None;
    }
    let incoming = response.get("data")?.get("incoming")?;
    incoming["id"].as_str()?;
    incoming["prompt"].as_str()?;
    Some(incoming)
}

pub(crate) fn run_agent_answer(mut command: ControlCli, options: AnswerOptions) -> Result<()> {
    let uploads = match attach_files(&mut command, &options.attachments) {
        Ok(uploads) => uploads,
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    };
    let sent = send_control(&command);
    // Uploads belong to the request; with no request, they go.
    if sent.as_ref().map_or(true, |value| {
        value.get("ok").and_then(serde_json::Value::as_bool) != Some(true)
    }) {
        cancel_uploads(&command, &uploads);
    }
    let sent = sent.or_else(SendFailure::report)?;
    let value = match options.ask_then_await_ms {
        Some(timeout_ms) => await_asked(&mut command, sent, timeout_ms)?,
        None => sent,
    };
    let not_a_reply = crate::cli::output::answered_without_reply(value.get("data"));
    report_control(&command, None, value)?;
    if options.require_reply && not_a_reply {
        std::process::exit(NOT_A_REPLY_EXIT);
    }
    Ok(())
}

/// `agents launch`: ask what the endpoint can start, then open that in the pane `command` places.
pub(crate) fn run_agent_launch(mut command: ControlCli, agent: &str) -> Result<()> {
    let listed = send_control(&ControlCli {
        request: control::ControlRequest {
            command: control::ControlCommand::AgentsAvailable,
            ..command.request.clone()
        },
        ..command.clone()
    })
    .or_else(SendFailure::report)?;
    if listed.get("ok").and_then(serde_json::Value::as_bool) != Some(true) {
        return report_control(&command, None, listed);
    }
    let available: control::LaunchableAgentList =
        serde_json::from_value(listed.get("data").cloned().unwrap_or_default())
            .map_err(|error| std::io::Error::other(format!("unreadable agent list: {error}")))?;
    let refusal = match choose_agent(available.agents, agent) {
        Ok(chosen) => {
            let control::ControlCommand::NewPane {
                command: line,
                argv,
                ..
            } = &mut command.request.command
            else {
                unreachable!("agents launch opens a pane");
            };
            *line = chosen.command;
            *argv = chosen.argv;
            return run_control_cli(command);
        }
        Err(refusal) => control::ControlResponse::error_with(
            control::ControlErrorCode::InvalidArgument,
            refusal,
        ),
    };
    let refusal = serde_json::to_value(refusal).expect("a control response serializes");
    report_control(&command, None, refusal)
}

fn choose_agent(
    available: Vec<control::LaunchableAgent>,
    id: &str,
) -> std::result::Result<control::LaunchableAgent, String> {
    let ids: Vec<_> = available
        .iter()
        .map(|agent| format!("`{}`", agent.id))
        .collect();
    available
        .into_iter()
        .find(|agent| agent.id == id)
        .ok_or_else(|| {
            if ids.is_empty() {
                format!("cannot start `{id}`: no agents are installed on the session's host")
            } else {
                format!(
                    "`{id}` is not among the agents this session can start: {}",
                    ids.join(", ")
                )
            }
        })
}

/// Make `files` reachable by the asked agent. On this host their own paths go after the
/// request's text. A session on another host gets a copy of each first, and the ask names the
/// copies, so the session lists them and keeps them only if the request is created. Every file
/// is opened and checked before anything is sent. Returns the uploads, which belong to the ask.
fn attach_files(
    command: &mut ControlCli,
    files: &[PathBuf],
) -> std::result::Result<Vec<u64>, String> {
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let opened = files
        .iter()
        .map(|file| open_attachment(file))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let upload_dest = match &command.endpoint {
        ControlEndpoint::Remote { target, session } => {
            Some(UploadDestination::Remote(target.clone(), session.clone()))
        }
        ControlEndpoint::Peer { peer, session } => {
            Some(UploadDestination::Peer(peer.clone(), session.clone()))
        }
        _ => None,
    };
    let Some(upload_dest) = upload_dest else {
        let mut list = String::from("\n\nAttached files:");
        for attachment in &opened {
            list.push_str("\n- ");
            list.push_str(listed_path(&attachment.path)?);
        }
        if let control::ControlCommand::AgentAsk { prompt, .. } = &mut command.request.command {
            prompt.push_str(&list);
        }
        return Ok(Vec::new());
    };
    let mut uploads = Vec::with_capacity(opened.len());
    for attachment in opened {
        let mut transfer = [0u8; 8];
        getrandom::fill(&mut transfer).map_err(|error| error.to_string())?;
        let transfer = u64::from_le_bytes(transfer);
        uploads.push(transfer);
        if let Err(error) = upload_attachment(&upload_dest, transfer, attachment) {
            cancel_uploads(command, &uploads);
            return Err(error);
        }
    }
    if let control::ControlCommand::AgentAsk { attachments, .. } = &mut command.request.command {
        attachments.clone_from(&uploads);
    }
    Ok(uploads)
}

/// A file to attach, opened once: what is checked is what is sent.
struct Attachment {
    path: PathBuf,
    name: String,
    size: u64,
    file: std::fs::File,
}

/// A local attachment's path as one line of the request's text. A path that is not UTF-8 or
/// holds a control character would name a different file there, or none.
fn listed_path(path: &std::path::Path) -> std::result::Result<&str, String> {
    let refuse = |reason: &str| format!("cannot attach {}: {reason}", path.display());
    let text = path
        .to_str()
        .ok_or_else(|| refuse("its path is not UTF-8"))?;
    if text.chars().any(char::is_control) {
        return Err(refuse("its path holds a control character"));
    }
    Ok(text)
}

/// Open a file to attach: a regular file, not a link, device, or pipe, within the size a paste
/// may carry. The path is opened as given, since resolving it first would follow a link.
fn open_attachment(file: &std::path::Path) -> std::result::Result<Attachment, String> {
    let refuse =
        |reason: &dyn std::fmt::Display| format!("cannot attach {}: {reason}", file.display());
    let opened = crate::platform::attachments::open_source(file).map_err(|error| refuse(&error))?;
    let path = std::path::absolute(file).map_err(|error| refuse(&error))?;
    let size = opened.metadata().map_err(|error| refuse(&error))?.len();
    if size > crate::session::protocol::MAX_ATTACHMENT_BYTES {
        return Err(refuse(&"files may be up to 16 MiB"));
    }
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "attachment".into());
    Ok(Attachment {
        path,
        name,
        size,
        file: opened,
    })
}

enum UploadDestination {
    Remote(String, String),
    Peer(String, String),
}

impl UploadDestination {
    fn send(
        &self,
        request: control::ControlRequest,
    ) -> std::result::Result<serde_json::Value, SendFailure> {
        match self {
            Self::Remote(target, session) => ask_remote_endpoint(target, session, request, None),
            Self::Peer(peer, session) => ask_peer_endpoint(peer, session, request, None),
        }
    }
}

/// Drop uploads no request will claim, so they free the session's space at once. Best effort:
/// the session deletes unclaimed uploads on its own after a while.
fn cancel_uploads(command: &ControlCli, uploads: &[u64]) {
    let dest = match &command.endpoint {
        ControlEndpoint::Remote { target, session } => {
            UploadDestination::Remote(target.clone(), session.clone())
        }
        ControlEndpoint::Peer { peer, session } => {
            UploadDestination::Peer(peer.clone(), session.clone())
        }
        _ => return,
    };
    if uploads.is_empty() {
        return;
    }
    let request = super::args::control_request(control::ControlCommand::AgentAttachCancel {
        transfers: uploads.to_vec(),
    });
    let _ = dest.send(request);
}

/// Copy one opened file into a session on another host as upload `transfer`.
fn upload_attachment(
    destination: &UploadDestination,
    transfer: u64,
    attachment: Attachment,
) -> std::result::Result<(), String> {
    use base64::Engine as _;
    use std::io::Read as _;

    let local = attachment.path.as_path();
    let mut bytes = Vec::new();
    // Read at most one byte past the limit, so a file that grows cannot grow this process.
    attachment
        .file
        .take(crate::session::protocol::MAX_ATTACHMENT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("cannot attach {}: {error}", local.display()))?;
    if bytes.len() as u64 != attachment.size {
        return Err(format!(
            "cannot attach {}: the file changed while it was read",
            local.display()
        ));
    }
    let name = attachment.name;
    let chunks: Vec<&[u8]> = if bytes.is_empty() {
        vec![&[]]
    } else {
        bytes.chunks(control::AGENT_ATTACH_CHUNK_BYTES).collect()
    };
    let mut offset = 0u64;
    let last_index = chunks.len() - 1;
    for (index, chunk) in chunks.into_iter().enumerate() {
        let request = super::args::control_request(control::ControlCommand::AgentAttach {
            transfer,
            name: name.clone(),
            size: bytes.len() as u64,
            offset,
            data: base64::engine::general_purpose::STANDARD.encode(chunk),
            last: index == last_index,
        });
        let answer = destination.send(request).map_err(|failure| {
            let reason = match failure {
                SendFailure::Unreachable(message) => message,
                SendFailure::Failed(error) => error.to_string(),
            };
            format!("cannot attach {}: {reason}", local.display())
        })?;
        if answer.get("ok").and_then(serde_json::Value::as_bool) != Some(true) {
            let error = answer["error"].as_str().unwrap_or("refused");
            return Err(format!("cannot attach {}: {error}", local.display()));
        }
        offset += chunk.len() as u64;
    }
    Ok(())
}

/// `agents ask --wait`, once asked: wait for the answer exactly as `agents await` does. A refused
/// ask is reported as itself. The request's id goes to stderr as soon as it exists, so a command
/// that is killed or put in the background can always be collected with `agents await`.
fn await_asked(
    command: &mut ControlCli,
    asked: serde_json::Value,
    timeout_ms: u64,
) -> Result<serde_json::Value> {
    let Some(request) = asked
        .get("ok")
        .and_then(serde_json::Value::as_bool)
        .filter(|ok| *ok)
        .and_then(|_| asked.get("data"))
        .filter(|data| data.get("id").and_then(serde_json::Value::as_str).is_some())
        .cloned()
    else {
        return Ok(asked);
    };
    let id = request["id"].as_str().expect("checked id").to_string();
    eprintln!("asked {id}");
    await_in_own_session(command, &request, timeout_ms);
    command.request.command = control::ControlCommand::AgentAwait {
        id,
        timeout_ms: Some(timeout_ms),
    };
    let (awaited, unreachable) = match send_control(command) {
        Ok(value) => (Ok(value), false),
        Err(SendFailure::Unreachable(error)) => (Err(error), true),
        Err(SendFailure::Failed(error)) => (Err(error.to_string()), false),
    };
    let value = keep_asked_request(request, awaited);
    if !unreachable {
        return Ok(value);
    }
    // Reported like any unanswered request, exiting 2, but with the request it leaves behind.
    if !human_output(command) {
        println!("{value}");
    }
    eprintln!("{}", value["error"].as_str().unwrap_or_default());
    std::process::exit(2);
}

/// Await the caller's own copy of a request another session accepted, beside the real await. The
/// caller's session then knows that its agent waits for a reply, and holds back the finish of the
/// turn that asked. Only a hint: the answer comes from the session that was asked, and the
/// connection ends with this process.
fn await_in_own_session(command: &ControlCli, request: &serde_json::Value, timeout_ms: u64) {
    use serde::Deserialize;
    let Some(own) = command.request.source_session.clone() else {
        return;
    };
    let Ok(info) = control::AgentRequestInfo::deserialize(request) else {
        return;
    };
    let asked = &info.to.pane.session_instance;
    if sent_destination(&command.endpoint, &own, asked).is_none() {
        return;
    }
    let mut own_await = command.request.clone();
    own_await.command = control::ControlCommand::AgentAwait {
        id: control::sent_request_id(asked, &info.id),
        timeout_ms: Some(timeout_ms),
    };
    let _ = std::thread::Builder::new()
        .name("own-await".into())
        .spawn(move || ask_own_session_endpoint(&own, own_await));
}

/// Keep the accepted request as `data` and explain how to recover from a failed await.
fn keep_asked_request(
    request: serde_json::Value,
    awaited: std::result::Result<serde_json::Value, String>,
) -> serde_json::Value {
    let mut value = match awaited {
        Ok(value) => value,
        Err(error) => serde_json::to_value(control::ControlResponse::error_with(
            control::ControlErrorCode::Unavailable,
            error,
        ))
        .expect("response serializes"),
    };
    if value.get("ok").and_then(serde_json::Value::as_bool) != Some(false) {
        return value;
    }
    let id = request["id"].as_str().unwrap_or_default();
    let await_command = format!("`rozi agents await {id} --timeout <DUR>`");
    let hint = match value["code"].as_str() {
        Some("stale-reference") => format!("request `{id}` is gone. Ask again for a new answer."),
        Some("unavailable") => format!(
            "Use {await_command} if the same session server is still running. If the session restarted, ask again."
        ),
        _ => format!("Collect the answer to request `{id}` with {await_command}."),
    };
    let error = match value.get("error").and_then(serde_json::Value::as_str) {
        Some(error) => format!("{error}\n{hint}"),
        None => hint,
    };
    value["error"] = error.into();
    if let Some(incoming) = incoming_request(&value).cloned() {
        value["data"] = request;
        value["data"]["incoming"] = incoming;
    } else if value.get("data").is_none_or(serde_json::Value::is_null) {
        value["data"] = request;
    }
    value
}

fn send_control(command: &ControlCli) -> std::result::Result<serde_json::Value, SendFailure> {
    // Decided here rather than while parsing, like the discovery of a UI with no socket named: it
    // reads the pane's environment, and a parse must mean the same thing wherever it runs.
    let mut request = command.request.clone();
    let mut endpoint = command.endpoint.clone();
    let moved = match endpoint {
        ControlEndpoint::Session(_)
        | ControlEndpoint::Remote { .. }
        | ControlEndpoint::Peer { .. }
            if !matches!(request.command, control::ControlCommand::AgentAsk { .. }) =>
        {
            None
        }
        _ => super::context::moved_caller(&mut request)?,
    };
    // Never send an inherited target to the window left behind by a transfer.
    // Keep explicit targets in their own namespace, including named sessions.
    let implicit = moved.is_some() && super::context::uses_implicit_pane(&mut request.command);
    if implicit && endpoint == ControlEndpoint::Ui(None) {
        endpoint = ControlEndpoint::Here;
    }
    let endpoint = super::args::own_session_endpoint(
        endpoint,
        &mut request,
        std::env::var_os("ROZI_SOCKET").is_some_and(|value| !value.is_empty()),
    );
    if let Some(owner) = moved
        && (matches!(
            endpoint,
            ControlEndpoint::Here
                | ControlEndpoint::HereSelf
                | ControlEndpoint::CallerContext
                | ControlEndpoint::OwnSession(_)
        ) || implicit && matches!(endpoint, ControlEndpoint::Ui(_)))
    {
        request.caller_context = Some(Box::new(owner));
    }
    let lookup = handle_lookup(command, &endpoint, &request);
    if let Some(target) = request.command.agent_target_mut()
        && let control::AgentTarget::Handle(handle) = target
    {
        let lookup = lookup.expect("a handle target has a lookup");
        match resolve_agent_handle(&lookup, handle)? {
            Ok(reference) => *target = control::AgentTarget::Ref(reference),
            Err(refusal) => return Ok(refusal),
        }
    }
    if !matches!(
        endpoint,
        ControlEndpoint::Remote { .. } | ControlEndpoint::Peer { .. }
    ) {
        resolve_split_cwd(&mut request.command)?;
    }
    let context = if matches!(request.command, control::ControlCommand::AgentAsk { .. })
        && matches!(
            endpoint,
            ControlEndpoint::Session(_)
                | ControlEndpoint::Remote { .. }
                | ControlEndpoint::Peer { .. }
        ) {
        super::context::verified_caller_context(&request).ok()
    } else {
        None
    };
    let answer = match endpoint {
        ControlEndpoint::CallerContext => serde_json::to_value(control::ControlResponse::ok(
            super::context::caller_context(&request)?,
        ))
        .expect("context serializes"),
        ControlEndpoint::Here | ControlEndpoint::HereSelf => {
            let context = super::context::verified_caller_context(&request)?;
            if !context.inside_rozi {
                return Err(SendFailure::Unreachable(super::context::here_refusal(
                    &request,
                    &context.status,
                )));
            }
            let caller = context.pane.expect("verified pane");
            if endpoint == ControlEndpoint::HereSelf {
                super::context::pin_self_target(&mut request.command, caller.pane_id);
            } else {
                super::context::pin_here_target(&mut request.command, caller.pane_id);
            }
            request.caller_context = Some(Box::new(caller.clone()));
            if let Some(socket) = super::context::authority_ui(&request, &caller) {
                ask_ui_endpoint(Some(socket), &request)?
            } else if let Some(reason) =
                crate::session::server::session_control_unsupported(&request.command)
            {
                serde_json::to_value(control::ControlResponse::error_with(
                    control::ControlErrorCode::Unsupported,
                    format!(
                        "{reason}; --here found no unique rozi window on this host showing this pane's session"
                    ),
                ))
                .expect("a control response serializes")
            } else {
                ask_own_session_endpoint(&caller.session_instance, request)?
            }
        }
        ControlEndpoint::Ui(socket) => {
            let path = discover_socket(socket).map_err(SendFailure::Unreachable)?;
            let mut value = ask_ui_endpoint(Some(path.clone()), &request)?;
            super::context::explain_target_in_other_session(&mut value, &path, &request);
            value
        }
        ControlEndpoint::Session(session) => {
            ask_session_endpoint(&session, request, context.as_ref())?
        }
        ControlEndpoint::Remote { target, session } => {
            ask_remote_endpoint(&target, &session, request, context.as_ref())?
        }
        ControlEndpoint::Peer { peer, session } => {
            ask_peer_endpoint(&peer, &session, request, context.as_ref())?
        }
        ControlEndpoint::OwnSession(instance) => ask_own_session_endpoint(&instance, request)?,
    };
    remember_sent(command, context, &answer);
    Ok(answer)
}

/// Record an accepted ask before --wait starts, and refresh it when the CLI collects an answer.
/// This is best effort. A missing or older sender must never turn a successful ask into a retry.
fn remember_sent(
    command: &ControlCli,
    context: Option<control::CallerContext>,
    answer: &serde_json::Value,
) {
    use control::ControlCommand;
    use serde::Deserialize;
    let original = &command.request;
    let Some(instance) = original.source_session.as_ref() else {
        return;
    };
    let sender = match original.command {
        ControlCommand::AgentAsk { .. } => {
            let Some(agent) = context.as_ref().and_then(|ctx| ctx.agent.as_ref()) else {
                return;
            };
            Some(Box::new(agent.reference.clone()))
        }
        ControlCommand::AgentAwait { .. }
        | ControlCommand::AgentRequest { .. }
        | ControlCommand::AgentCancel { .. } => None,
        _ => return,
    };
    if answer["ok"] != true
        || matches!(
            command.endpoint,
            ControlEndpoint::Ui(_) | ControlEndpoint::OwnSession(_)
        )
    {
        return;
    }
    let Ok(info) = control::AgentRequestInfo::deserialize(&answer["data"]) else {
        return;
    };
    let Some((session, host)) =
        sent_destination(&command.endpoint, instance, &info.to.pane.session_instance)
    else {
        return;
    };
    let report = control::ControlRequest {
        command: ControlCommand::AgentSent {
            session: session.to_owned(),
            host,
            sender,
            request: Box::new(info),
        },
        ..original.clone()
    };
    if let Some(session) = context.and_then(|ctx| ctx.session) {
        let _ = crate::session::headless::run_session_control(&session.name, report);
    } else {
        let _ = ask_own_session_endpoint(instance, report);
    }
}

/// Only copies for another session of our own account belong in the sender's history.
fn sent_destination<'a>(
    endpoint: &'a ControlEndpoint,
    source: &crate::session::protocol::SessionInstanceId,
    target_instance: &crate::session::protocol::SessionInstanceId,
) -> Option<(&'a str, Option<String>)> {
    if source == target_instance {
        return None;
    }
    let (session, host) = match endpoint {
        ControlEndpoint::Session(session) => (session, None),
        ControlEndpoint::Remote { target, session } => {
            let target = crate::session::remote::parse_remote_target(target).ok()?;
            (session, Some(target.display_label()))
        }
        ControlEndpoint::Peer { peer, session } => (session, Some(peer.clone())),
        _ => return None,
    };
    (!crate::session::naming::is_shared_target(session)).then_some((session, host))
}

fn human_output(command: &ControlCli) -> bool {
    use std::io::IsTerminal;

    match command.output_format {
        Some(ListFormat::Text) => true,
        Some(ListFormat::Json) => false,
        None => std::io::stdout().is_terminal(),
    }
}

fn report_control(
    command: &ControlCli,
    raw_capture: Option<RawCapture>,
    mut value: serde_json::Value,
) -> Result<()> {
    if matches!(
        command.request.command,
        control::ControlCommand::ExtensionsStatus
    ) {
        super::extension::compare_deployments_with_local(&mut value);
    }
    // A wait that failed still answers with what the pane showed at the end, which is the first
    // thing anyone debugging it wants; it is delivered where a capture would go, then the failure.
    let failed_wait_capture = command.request.command.pane_wait().is_some()
        && value.get("ok").and_then(|ok| ok.as_bool()) == Some(false)
        && value.get("data").is_some_and(|data| !data.is_null());
    if let Some(destination) = raw_capture {
        if !failed_wait_capture {
            exit_on_failure(&value);
        }
        write_raw_capture(destination, &value);
        exit_on_failure(&value);
        return Ok(());
    }
    let line = serde_json::to_string(&value).unwrap_or_default();
    let human_output = human_output(command);
    if !human_output {
        println!("{line}");
    } else if failed_wait_capture {
        print!(
            "{}",
            crate::cli::output::format_capture_text(value.get("data"))
        );
    }
    if matches!(
        command.request.command,
        control::ControlCommand::AgentAwait { .. }
    ) && let Some(incoming) = incoming_request(&value)
    {
        if human_output {
            let id = incoming["id"].as_str().unwrap_or_default();
            let from = incoming["from_label"].as_str().unwrap_or("Agent");
            let prompt = incoming["prompt"].as_str().unwrap_or_default();
            println!("Incoming request {id} from {from}\n\n{prompt}");
        }
        eprintln!("{}", value["error"].as_str().unwrap_or_default());
        std::process::exit(INCOMING_REQUEST_EXIT);
    }
    exit_on_failure(&value);
    if human_output {
        let text = crate::cli::output::format_share_control_text(
            &command.request.command,
            Some(&command.endpoint),
            &value,
            OutputStyles::detect(),
        )
        .unwrap_or_else(|| {
            format_control_text(&command.request.command, &value, OutputStyles::detect())
        });
        print!("{text}");
        if matches!(
            command.request.command,
            control::ControlCommand::AgentAwait { .. }
                | control::ControlCommand::AgentRequest { .. }
        ) && let Some(note) = crate::cli::output::answer_provenance_note(value.get("data"))
        {
            eprintln!("{note}");
        }
    }
    Ok(())
}

pub(super) fn read_socket_line(reader: &mut impl BufRead) -> std::io::Result<String> {
    match crate::control::read_control_reply_line(reader)? {
        Some(line) => Ok(line),
        None => Err(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "control connection closed",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sent_destinations_exclude_shared_and_own_sessions_and_use_the_ssh_label() {
        use crate::session::protocol::SessionInstanceId;
        let here = SessionInstanceId::for_test("here");
        let other = SessionInstanceId::for_test("other");
        let session = ControlEndpoint::Session("review".into());
        assert_eq!(sent_destination(&session, &here, &here), None);
        assert_eq!(
            sent_destination(&session, &here, &other),
            Some(("review", None))
        );
        let shared = ControlEndpoint::Session("other/review".into());
        assert_eq!(sent_destination(&shared, &here, &other), None);
        let remote = ControlEndpoint::Remote {
            session: "review".into(),
            target: "ssh://alice@workbox:2222".into(),
        };
        assert_eq!(
            sent_destination(&remote, &here, &other),
            Some(("review", Some("alice@workbox:2222".into())))
        );
    }

    #[test]
    fn an_outside_asker_names_its_pane_and_only_a_session_or_host_worth_reading() {
        let ephemeral = "eph-2de7b16aa9a97145b168a3f1";
        assert!(crate::session::naming::is_ephemeral_session_name(ephemeral));
        let label = |agent, pane, session, host| outside_asker_label(agent, pane, session, host);
        assert_eq!(
            label(Some("Claude Code"), Some(30), Some(ephemeral), None).as_deref(),
            Some("Claude Code (30)")
        );
        assert_eq!(
            label(Some("Claude Code"), Some(30), Some("dev"), Some("workbox")).as_deref(),
            Some("Claude Code (30 · dev@workbox)")
        );
        assert_eq!(
            label(None, Some(4), Some(ephemeral), Some("workbox")).as_deref(),
            Some("Pane (4 · workbox)")
        );
        assert_eq!(
            label(None, None, None, Some("workbox")).as_deref(),
            Some("rozi CLI (workbox)")
        );
        assert_eq!(label(None, None, None, None), None);
    }

    /// An agent writes back to an asker from another session by that session's name and the
    /// asker's handle there, so a caller that lacks either gives no address.
    #[test]
    fn an_outside_asker_is_addressed_by_its_session_and_handle() {
        use crate::session::protocol::{AgentAuthority, AgentIdentity, AgentRuntime, AgentState};
        let reference = serde_json::from_value(serde_json::json!({
            "incarnation": 1,
            "pane": {"generation": 2, "pane_id": 7, "session_instance": "t3-instance"},
            "slot": {"publisher": "939/codex-rozi-sessions", "id": "019b'; rm -rf ~"},
        }))
        .unwrap();
        let mut context = control::CallerContext {
            inside_rozi: true,
            status: "verified".into(),
            session: Some(control::CallerSession {
                name: "t3".into(),
                instance: crate::session::protocol::SessionInstanceId::for_test("t3-instance"),
                terminal_engine: None,
            }),
            pane: None,
            agent: Some(AgentRuntime {
                reference,
                identity: AgentIdentity::new("codex", "Codex"),
                label: "Codex".into(),
                state: AgentState::Working,
                reason: None,
                blocker: None,
                task: None,
                task_updated_at_unix_ms: None,
                completions: 0,
                answered: 0,
                held: 0,
                awaiting: 0,
                helper: false,
                follow_ups: None,
                seen: None,
                source: AgentAuthority::Published,
                handle: Some("codex-1".into()),
            }),
            ui: control::CallerUi::default(),
        };
        let address = outside_asker_address(Some(&context), None).expect("an addressable agent");
        assert_eq!(
            (
                address.peer.as_deref(),
                address.session.as_str(),
                address.handle.as_str()
            ),
            (None, "t3", "codex-1")
        );
        // The exact agent, without the row it is listed in.
        assert_eq!(
            serde_json::to_value(&address.agent).unwrap(),
            serde_json::json!({
                "incarnation": 1,
                "pane": {"generation": 2, "pane_id": 7, "session_instance": "t3-instance"},
            })
        );
        let remote = outside_asker_address(Some(&context), Some("laptop".into()))
            .expect("a remote addressable agent");
        assert_eq!(remote.peer.as_deref(), Some("laptop"));
        context.agent.as_mut().unwrap().handle = None;
        assert_eq!(outside_asker_address(Some(&context), None), None);
        context.agent = None;
        assert_eq!(outside_asker_address(Some(&context), None), None);
    }

    /// An ask goes to the asking pane's own session server, even with no UI or one showing another
    /// session, so the handle it names is looked up there too, and the lookup stays there.
    #[test]
    fn a_handle_is_looked_up_on_the_session_the_ask_goes_to() {
        let instance = crate::session::protocol::SessionInstanceId::for_test("own-instance");
        let command = ControlCli {
            config_path: None,
            endpoint: ControlEndpoint::Ui(None),
            request: control::ControlRequest {
                command: control::ControlCommand::AgentAsk {
                    target: control::AgentTarget::Handle("codex-2".into()),
                    prompt: "Review it".into(),
                    parent: None,
                    follows: None,
                    asker_label: None,
                    asker_address: None,
                    attachments: Vec::new(),
                    now: false,
                    no_reply: false,
                },
                source_pane: Some(7),
                source_session: Some(instance.clone()),
                extension: None,
                caller_context: None,
                credential: None,
            },
            output_format: None,
            output: None,
        };
        let own = ControlEndpoint::OwnSession(instance);
        for ui_socket_in_env in [false, true] {
            let mut request = command.request.clone();
            let endpoint = crate::cli::args::own_session_endpoint(
                command.endpoint.clone(),
                &mut request,
                ui_socket_in_env,
            );
            let mut lookup = handle_lookup(&command, &endpoint, &request).unwrap();
            assert_eq!(lookup.endpoint, own);
            assert_eq!(lookup.request.command, control::ControlCommand::AgentsList);
            let routed = crate::cli::args::own_session_endpoint(
                lookup.endpoint.clone(),
                &mut lookup.request,
                ui_socket_in_env,
            );
            assert_eq!(routed, own);
        }
    }

    #[test]
    fn an_await_that_times_out_after_an_ask_keeps_the_request() {
        let request = serde_json::json!({ "id": "r7", "state": "queued" });
        let timed_out = keep_asked_request(
            request.clone(),
            Ok(serde_json::to_value(control::ControlResponse::error_with(
                control::ControlErrorCode::Timeout,
                "timed out waiting for request `r7`; it is active",
            ))
            .unwrap()),
        );
        assert_eq!(timed_out["code"], "timeout");
        assert_eq!(timed_out["data"]["id"], "r7");
        assert!(
            timed_out["error"]
                .as_str()
                .unwrap()
                .contains("rozi agents await r7"),
            "{timed_out}"
        );
        let interrupted = keep_asked_request(request.clone(), Err("connection closed".into()));
        let hint = interrupted["error"].as_str().unwrap();
        assert_eq!(interrupted["data"]["id"], "r7");
        assert!(
            hint.contains("If the session restarted, ask again"),
            "{hint}"
        );
        assert!(!hint.contains("stays asked"), "{hint}");

        let lost = keep_asked_request(
            request.clone(),
            Ok(serde_json::json!({
                "ok": false,
                "code": "stale-reference",
                "error": "no request `r7` in this session",
            })),
        );
        let hint = lost["error"].as_str().unwrap();
        assert!(
            hint.contains("Ask again") && !hint.contains("agents await"),
            "{hint}"
        );

        let answered =
            serde_json::json!({ "ok": true, "data": { "id": "r7", "state": "answered" } });
        assert_eq!(keep_asked_request(request, Ok(answered.clone())), answered);
    }

    #[test]
    fn an_incoming_request_preserves_the_awaited_request_id() {
        let request = serde_json::json!({ "id": "r7", "state": "queued" });
        let incoming = serde_json::json!({ "id": "r8", "from_label": "Claude Code", "prompt": "Which version?" });
        let response = keep_asked_request(
            request,
            Ok(serde_json::json!({
                "ok": false,
                "code": "conflict",
                "error": "answer r8 first",
                "data": { "incoming": incoming },
            })),
        );
        assert_eq!(response["data"]["id"], "r7");
        assert_eq!(incoming_request(&response), Some(&incoming));
    }

    #[cfg(unix)]
    #[test]
    fn an_attachment_is_neither_a_link_nor_a_path_that_breaks_the_list() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real.txt");
        std::fs::write(&real, b"abc").unwrap();
        let link = dir.path().join("link.txt");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(open_attachment(&link).is_err());

        let opened = open_attachment(&real).unwrap();
        assert_eq!(listed_path(&opened.path), Ok(real.to_str().unwrap()));
        let split = dir.path().join("notes\nsecond-line.txt");
        std::fs::write(&split, b"abc").unwrap();
        let opened = open_attachment(&split).unwrap();
        assert!(listed_path(&opened.path).is_err());
    }

    fn capture_cli(
        render: control::CaptureRender,
        output_format: Option<ListFormat>,
        output: Option<&str>,
    ) -> ControlCli {
        ControlCli {
            config_path: None,
            endpoint: ControlEndpoint::Ui(None),
            request: control_request(control::ControlCommand::CapturePane {
                target: None,
                scrollback: None,
                render,
                scale: None,
                wait: None,
                image_pixels: false,
            }),
            output_format,
            output: output.map(PathBuf::from),
        }
    }

    #[test]
    fn only_a_png_or_an_output_file_writes_the_capture_itself() {
        use control::CaptureRender::{Ansi, Png, Text};

        // A PNG has no text report, so it is written raw unless the JSON envelope is asked for.
        assert_eq!(
            raw_capture(&capture_cli(Png, None, None)),
            Some(RawCapture::Stdout)
        );
        assert_eq!(
            raw_capture(&capture_cli(Png, Some(ListFormat::Text), None)),
            Some(RawCapture::Stdout)
        );
        assert_eq!(
            raw_capture(&capture_cli(Png, Some(ListFormat::Json), None)),
            None
        );
        // Text and ANSI keep the usual report: human text on a terminal, JSON in a pipe.
        assert_eq!(raw_capture(&capture_cli(Text, None, None)), None);
        assert_eq!(raw_capture(&capture_cli(Ansi, None, None)), None);
        for render in [Text, Ansi, Png] {
            assert_eq!(
                raw_capture(&capture_cli(render, None, Some("out"))),
                Some(RawCapture::File(PathBuf::from("out")))
            );
        }

        // `capture-ui` follows the same rules.
        let mut ui = capture_cli(Png, None, None);
        ui.request.command = control::ControlCommand::CaptureUi {
            render: Png,
            scale: None,
            image_pixels: false,
        };
        assert_eq!(raw_capture(&ui), Some(RawCapture::Stdout));
        ui.request.command = control::ControlCommand::CaptureUi {
            render: Text,
            scale: None,
            image_pixels: false,
        };
        assert_eq!(raw_capture(&ui), None);
    }

    #[test]
    fn capture_bytes_decode_what_the_reply_carries() {
        use base64::Engine as _;

        let reply = |content: serde_json::Value| {
            let mut data = serde_json::json!({"id": 1, "title": null});
            data.as_object_mut()
                .unwrap()
                .extend(content.as_object().unwrap().clone());
            serde_json::json!({"ok": true, "data": data})
        };
        assert_eq!(
            capture_bytes(&reply(serde_json::json!({"render": "text", "text": "a"}))),
            Ok(b"a\n".to_vec())
        );
        assert_eq!(
            capture_bytes(&reply(
                serde_json::json!({"render": "ansi", "text": "\u{1b}[31ma\n"})
            )),
            Ok(b"\x1b[31ma\n".to_vec())
        );
        let png = b"\x89PNG\r\n\x1a\nbytes";
        let encoded = base64::engine::general_purpose::STANDARD.encode(png);
        assert_eq!(
            capture_bytes(&reply(
                serde_json::json!({"render": "png", "png_base64": encoded})
            )),
            Ok(png.to_vec())
        );
        assert!(
            capture_bytes(&reply(
                serde_json::json!({"render": "png", "png_base64": "%%"})
            ))
            .is_err()
        );

        // The frame itself, as it arrived: a field this binary does not know survives.
        let frame = serde_json::json!({
            "format": "rozi-spans", "version": 1, "width": 2, "height": 1,
            "palette": {"foreground": "#ffffff", "background": "#000000", "ansi": []},
            "rows": [[{"x": 0, "width": 2, "text": "hi"}]],
            "from_a_newer_rozi": true
        });
        let written = capture_bytes(&reply(
            serde_json::json!({"render": "spans", "frame": frame}),
        ))
        .unwrap();
        assert!(written.ends_with(b"}\n"));
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&written).unwrap(),
            frame
        );
        assert_eq!(
            super::super::output::format_capture_text(Some(
                &reply(serde_json::json!({"render": "spans", "frame": frame}))["data"]
            )),
            String::from_utf8(written).unwrap(),
            "--format text prints the same frame"
        );
    }

    #[test]
    fn picker_actions_are_non_terminal_even_when_they_carry_a_selection() {
        assert_eq!(
            classify_pick_stream_event(&serde_json::json!({
                "action": "delete",
                "selected": "feature"
            })),
            PickStreamEvent::Action
        );
        assert_eq!(
            classify_pick_stream_event(&serde_json::json!({
                "action": "refresh",
                "selected": null
            })),
            PickStreamEvent::Action
        );
        assert_eq!(
            classify_pick_stream_event(&serde_json::json!({ "selected": "feature" })),
            PickStreamEvent::Selected(Some("feature"))
        );

        assert_eq!(
            classify_pick_stream_event(&serde_json::json!({ "tab": "tags" })),
            PickStreamEvent::Tab
        );
        assert_eq!(
            classify_pick_stream_event(&serde_json::json!({ "selected": "v1", "tab": "tags" })),
            PickStreamEvent::Selected(Some("v1"))
        );
        // Search text is passed on with or without a tab; an untabbed one names nothing else.
        assert_eq!(
            classify_pick_stream_event(&serde_json::json!({ "query": "api", "query_seq": 1 })),
            PickStreamEvent::Query
        );
        assert_eq!(
            classify_pick_stream_event(&serde_json::json!({
                "action": "delete",
                "selected": "v1",
                "tab": "tags"
            })),
            PickStreamEvent::Action
        );
    }

    /// Opening rows go to the tab the UI will actually show, which is the requested one only when
    /// it was declared.
    #[test]
    fn opening_rows_fill_the_tab_the_picker_opens_on() {
        let tabs = [
            crate::control::pick::PickTab {
                id: String::new(),
                label: None,
            },
            crate::control::pick::PickTab {
                id: "branches".into(),
                label: None,
            },
            crate::control::pick::PickTab {
                id: "tags".into(),
                label: None,
            },
        ];
        assert_eq!(opening_tab(&tabs, Some("tags")), Some("tags"));
        assert_eq!(opening_tab(&tabs, Some("missing")), Some("branches"));
        assert_eq!(opening_tab(&tabs, None), Some("branches"));
        assert_eq!(opening_tab(&[], Some("tags")), None);

        // A tab past the cap does not exist to the UI, so its opening rows go to the first tab.
        let many: Vec<_> = (0..=crate::state::MAX_PICK_TABS)
            .map(|index| crate::control::pick::PickTab {
                id: format!("t{index}"),
                label: None,
            })
            .collect();
        let last = format!("t{}", crate::state::MAX_PICK_TABS);
        assert_eq!(opening_tab(&many, Some(&last)), Some("t0"));
    }
}

#[cfg(test)]
mod split_cwd_tests {
    use super::split_cwd;

    #[test]
    fn split_directory_uses_explicit_then_configured_then_caller() {
        let caller = std::env::temp_dir().join("rozi-caller");
        let configured = std::env::temp_dir().join("rozi-configured");
        let configured = configured.to_str().unwrap();
        assert_eq!(split_cwd(None, Some(configured), &caller), configured);
        assert_eq!(split_cwd(None, None, &caller), caller.to_string_lossy());
        assert_eq!(
            split_cwd(Some("."), Some(configured), &caller),
            caller.join(".").to_string_lossy()
        );
        assert_eq!(
            split_cwd(Some("child"), Some(configured), &caller),
            caller.join("child").to_string_lossy()
        );
        assert_eq!(split_cwd(Some(configured), None, &caller), configured);
    }
}
