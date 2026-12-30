//! Verified caller context, independent of the session a UI happens to display.
use std::io::{BufReader, Write};

use tui_lipan::Result;

use super::args::control_request;
use super::control::{discover_socket, read_socket_line};
use crate::control;
use crate::platform::ipc::{EndpointRegistry, IpcEndpoint};

/// Query identity without interpreting discovery hints as proof. Failure to find the hinted
/// server is a stale context report, while a live server verifies the pane and fences its instance.
pub(super) fn caller_context(request: &control::ControlRequest) -> Result<control::CallerContext> {
    let mut context = verified_caller_context(request)?;
    // UI availability is independent of caller identity. A dead inherited socket must not hide
    // a live detached caller session. Discovery is optional and never launches a UI.
    if let Some(metadata) = probe_ui_context() {
        context.ui = caller_ui(metadata, context.session.as_ref());
    }
    Ok(context)
}

fn caller_ui(
    metadata: control::UiContextMetadata,
    session: Option<&control::CallerSession>,
) -> control::CallerUi {
    control::CallerUi {
        available: true,
        displays_session: session
            .map(|session| metadata.displayed_session.as_ref() == Some(&session.instance)),
        holds_session: session.map(|session| metadata.held_sessions.contains(&session.instance)),
        terminal_engine: metadata.terminal_engine,
    }
}

pub(super) fn verified_caller_context(
    request: &control::ControlRequest,
) -> Result<control::CallerContext> {
    let context = control::CallerContext {
        inside_rozi: false,
        status: "outside".into(),
        session: None,
        pane: None,
        agent: None,
        ui: control::CallerUi::default(),
    };
    verify_session_context(request, context)
}

fn verify_session_context(
    request: &control::ControlRequest,
    mut context: control::CallerContext,
) -> Result<control::CallerContext> {
    use crate::session::discovery::InstanceLookup;
    let Some(instance) = &request.source_session else {
        if request.source_pane.is_some() || std::env::var_os("ROZI").is_some() {
            context.status = "incomplete".into();
        }
        return Ok(context);
    };
    context.status = "stale-session".into();
    let InstanceLookup::Found(session) =
        crate::session::discovery::session_with_instance(instance)?
    else {
        return Ok(context);
    };
    let mut probe = request.clone();
    probe.command = control::ControlCommand::Context;
    let response = match crate::session::headless::run_session_control(&session, probe) {
        Ok(response) => response,
        Err(crate::session::headless::SessionControlError::NoSuchSession(_)) => return Ok(context),
        Err(crate::session::headless::SessionControlError::Refused { code, .. })
            if code == "instance-mismatch" =>
        {
            return Ok(context);
        }
        Err(error) => return Err(std::io::Error::other(error).into()),
    };
    if !response.ok {
        return Err(std::io::Error::other(
            response
                .error
                .unwrap_or_else(|| "context verification failed".into()),
        )
        .into());
    }
    serde_json::from_value(response.data.unwrap_or_default())
        .map_err(|error| std::io::Error::other(error).into())
}

/// Why `--here` cannot go on, and what to do about it when that is known.
pub(super) fn here_refusal(request: &control::ControlRequest, status: &str) -> String {
    let refusal = format!("--here requires a verified caller pane (context: {status})");
    if status != "stale-session" {
        return refusal;
    }
    let other_versions = request.source_session.as_ref().and_then(|instance| {
        match crate::session::discovery::session_with_instance(instance) {
            Ok(crate::session::discovery::InstanceLookup::NotFound { other_versions, .. }) => {
                other_version_help(&other_versions)
            }
            _ => None,
        }
    });
    match other_versions {
        Some(help) => format!("{refusal}\n{help}"),
        None => refusal,
    }
}

/// What to say when a pane cannot reach its server and these sessions run another rozi version. An
/// update leaves running servers on the old build, and nothing from a pane reaches one on the new
/// build, including an agent's reports, so its state stops changing without any other sign.
pub(super) fn other_version_help(sessions: &[String]) -> Option<String> {
    match sessions {
        [] => None,
        [session] => Some(format!(
            "session `{session}` runs a different rozi version and may be this pane's. Nothing from \
             this pane reaches it, agent reports included, until it is restarted, which ends its \
             panes: rozi sessions restart {session}"
        )),
        sessions => Some(format!(
            "sessions `{}` run a different rozi version, and one may be this pane's. Nothing from \
             this pane reaches it, agent reports included, until it is restarted, which ends its \
             panes: rozi sessions restart <NAME>",
            sessions.join("`, `")
        )),
    }
}

fn probe_ui_context() -> Option<control::UiContextMetadata> {
    probe_ui_at(&discover_socket(None).ok()?)
}

/// Prefer the inherited UI when it still displays the caller's session. Otherwise the verified
/// instance disambiguates discovery, even after a UI replacement or with several UIs running.
pub(super) fn authority_ui(
    request: &control::ControlRequest,
    caller: &crate::session::protocol::PaneRef,
) -> Option<std::path::PathBuf> {
    if !request.command.uses_ui_authority() {
        return None;
    }
    let inherited = std::env::var_os("ROZI_SOCKET")
        .filter(|path| !path.is_empty())
        .map(std::path::PathBuf::from);
    let session = &caller.session_instance;
    let prefer_controller = matches!(request.command, control::ControlCommand::NewPane { .. });
    let inherited_ui = inherited.as_deref().and_then(probe_ui_at);
    let inherited_match = inherited_ui
        .as_ref()
        .filter(|ui| ui.displayed_session.as_ref() == Some(session));
    if inherited_match.is_some_and(|ui| !prefer_controller || ui.controls_layout) {
        return inherited;
    }
    let endpoints = other_ui_endpoints(inherited.as_deref());
    if !prefer_controller {
        return sole_ui_displaying(&endpoints, session);
    }
    split_authority_ui(
        &endpoints,
        session,
        inherited.filter(|_| inherited_match.is_some()),
    )
}

fn other_ui_endpoints(inherited: Option<&std::path::Path>) -> Vec<std::path::PathBuf> {
    control::runtime_dir()
        .and_then(|directory| EndpointRegistry::list_live_control_endpoints(&directory))
        .unwrap_or_default()
        .into_iter()
        .map(|endpoint| endpoint.path().to_path_buf())
        .filter(|path| Some(path.as_path()) != inherited)
        .collect()
}

/// A split needs the controller even if the caller inherited a follower's socket. For windows
/// that give no controller information, keep the same inherited or unique-window routing.
fn split_authority_ui(
    endpoints: &[std::path::PathBuf],
    session: &crate::session::protocol::SessionInstanceId,
    inherited: Option<std::path::PathBuf>,
) -> Option<std::path::PathBuf> {
    let matching = endpoints.iter().filter_map(|path| {
        let ui = probe_ui_at(path)?;
        (ui.displayed_session.as_ref() == Some(session)).then_some((path, ui.controls_layout))
    });
    let mut only_match = None;
    for (index, (path, controls_layout)) in matching.enumerate() {
        if controls_layout {
            return Some(path.clone());
        }
        only_match = (index == 0).then(|| path.clone());
    }
    inherited.or(only_match)
}

/// The one UI among `endpoints` that displays `session`. `None` when none does, or when several
/// do and nothing says which is meant.
pub(super) fn sole_ui_displaying(
    endpoints: &[std::path::PathBuf],
    session: &crate::session::protocol::SessionInstanceId,
) -> Option<std::path::PathBuf> {
    let mut matching = endpoints.iter().filter(|path| ui_displays(path, session));
    let endpoint = matching.next()?;
    matching.next().is_none().then(|| endpoint.clone())
}

/// A plain command's pane targets name panes of the session its rozi window shows. When the caller's
/// own session is not that one, say so on a missing target: the pane the caller means is in its own
/// session, which `--here` reaches. `path` is the window the command reached.
pub(super) fn explain_target_in_other_session(
    value: &mut serde_json::Value,
    path: &std::path::Path,
    request: &control::ControlRequest,
) {
    let missing = ["pane-not-found", "agent-gone"]
        .map(serde_json::Value::from)
        .contains(&value["code"]);
    // Only a target the window resolved in the session it shows can be in the wrong session.
    let on_screen = request.command.targets_displayed_session();
    let Some(caller) = request
        .source_session
        .as_ref()
        .filter(|_| missing && on_screen)
    else {
        return;
    };
    if !shows_another_session(probe_ui_at(path).as_ref(), caller) {
        return;
    }
    if let Some(error) = value["error"].as_str() {
        value["error"] = format!(
            "{error}; the rozi window this command reached shows another session than this pane's, and targets name its panes. Use `rozi --here` to target this pane's session"
        )
        .into();
    }
}

/// Whether a window's answer names a session on screen other than `caller`'s. A window that could
/// not be asked, or shows no session, says nothing either way.
fn shows_another_session(
    metadata: Option<&control::UiContextMetadata>,
    caller: &crate::session::protocol::SessionInstanceId,
) -> bool {
    metadata
        .and_then(|metadata| metadata.displayed_session.as_ref())
        .is_some_and(|shown| shown != caller)
}

fn ui_displays(
    path: &std::path::Path,
    session: &crate::session::protocol::SessionInstanceId,
) -> bool {
    probe_ui_at(path).is_some_and(|metadata| metadata.displayed_session.as_ref() == Some(session))
}

/// A verified caller cannot impersonate an attachment when no suitable UI is reachable locally.
/// The session server hands a layout write to a controller on another host itself, so a refusal
/// that still reaches here means it could not: the controller is a guest's, read-only, or on a
/// rozi too old to take it. Keep ordinary session refusals unchanged; only the `--here` direct
/// fallback uses this advice.
pub(super) fn explain_missing_ui_authority(
    mut response: control::ControlResponse,
) -> control::ControlResponse {
    let recovery = match response.code {
        Some(control::ControlErrorCode::NotController) => "detach the controlling UI",
        Some(control::ControlErrorCode::InputLocked) => "unlock input in the controlling UI",
        _ => return response,
    };
    let refusal = response.error.unwrap_or_default();
    response.code = Some(control::ControlErrorCode::Unsupported);
    response.error = Some(format!(
        "--here found no usable UI for this session on this host, and the session server could not hand the request to the UI that holds control. Run the command through the controlling UI on its host, or {recovery} and retry. Server refusal: {refusal}"
    ));
    response
}

fn probe_ui_at(path: &std::path::Path) -> Option<control::UiContextMetadata> {
    let mut stream = IpcEndpoint::at_path(path).connect().ok()?;
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(2)))
        .ok()?;
    stream
        .set_write_timeout(Some(std::time::Duration::from_secs(2)))
        .ok()?;
    let request = control_request(control::ControlCommand::Context);
    writeln!(stream, "{}", serde_json::to_string(&request).ok()?).ok()?;
    let line = read_socket_line(&mut BufReader::new(stream)).ok()?;
    let response: control::ControlResponse = serde_json::from_str(&line).ok()?;
    if !response.ok {
        return None;
    }
    serde_json::from_value(response.data?).ok()
}

/// A process running inside a moved PTY still has its original environment. Resolve
/// its address before looking for a UI or a session. The usual path reads one
/// private file without probing any additional session servers.
pub(super) fn moved_caller(
    request: &mut control::ControlRequest,
) -> std::io::Result<Option<crate::session::protocol::PaneRef>> {
    if request.source_session.is_none() || request.source_pane.is_none() {
        return Ok(None);
    }
    let Some(id) = std::env::var_os(crate::pane::LAUNCH_ID_ENV) else {
        return Ok(None);
    };
    let id = id
        .to_str()
        .ok_or_else(|| std::io::Error::other("invalid pane launch id"))?;
    let owner = crate::session::server::launch_id::lookup(id)?
        .ok_or_else(|| std::io::Error::other("this pane's launch is no longer registered"))?;
    if request.source_session.as_ref() == Some(&owner.session_instance)
        && request.source_pane == Some(owner.pane_id)
    {
        return Ok(None);
    }
    request.source_session = Some(owner.session_instance.clone());
    request.source_pane = Some(owner.pane_id);
    Ok(Some(owner))
}

/// Omitted pane targets on `--here` mean the verified caller, even in a many-pane session.
pub(super) fn pin_here_target(
    command: &mut control::ControlCommand,
    pane: crate::pane::id::PaneId,
) {
    if let Some(target) = optional_target(command) {
        target.get_or_insert(pane);
    }
}

/// `--target self` also applies to commands that require an explicit pane, e.g.
/// pane close. A follow-up command such as awaiting an agent reply has no such target.
pub(super) fn pin_self_target(
    command: &mut control::ControlCommand,
    pane: crate::pane::id::PaneId,
) {
    use control::ControlCommand::*;
    match command {
        PaneSet { target, .. }
        | PaneMove { target, .. }
        | TransferPane { target, .. }
        | PaneSwap { target, .. }
        | PaneReveal { target }
        | PaneClose { target, .. } => *target = pane,
        NewPane { target, .. } => *target = Some(pane),
        _ => {
            if let Some(target) = optional_target(command) {
                *target = Some(pane);
            } else if let Some(target) = command.agent_target_mut() {
                *target = control::AgentTarget::Pane(pane);
            }
        }
    }
}

/// Requests that would otherwise use the inherited pane number in whichever
/// session the old UI happens to display.
pub(super) fn uses_implicit_pane(command: &mut control::ControlCommand) -> bool {
    matches!(
        command,
        control::ControlCommand::NewPane { target: None, .. }
    ) || optional_target(command).is_some_and(|target| target.is_none())
}

fn optional_target(
    command: &mut control::ControlCommand,
) -> Option<&mut Option<crate::pane::id::PaneId>> {
    use control::ControlCommand::*;
    let target = match command {
        CapturePane { target, .. }
        | SendText { target, .. }
        | SendKeys { target, .. }
        | SendMouse { target, .. }
        | PaneLogging { target, .. }
        | SetStatus { target, .. }
        | RecordStart { target, .. }
        | AgentReport { target, .. }
        | AgentRelease { target, .. }
        | AgentSession { target, .. } => target,
        RecordStop { id: None, target }
        | RecordMark {
            id: None, target, ..
        } => target,
        _ => return None,
    };
    Some(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_on_another_version_is_named_with_the_way_to_restart_it() {
        assert_eq!(other_version_help(&[]), None);

        let one = other_version_help(&["dev".to_string()]).unwrap();
        assert!(one.contains("session `dev`"), "{one}");
        assert!(one.contains("agent reports"), "{one}");
        assert!(one.contains("rozi sessions restart dev"), "{one}");

        let two = other_version_help(&["a".to_string(), "b".to_string()]).unwrap();
        assert!(two.contains("sessions `a`, `b`"), "{two}");
        assert!(two.contains("rozi sessions restart <NAME>"), "{two}");
    }
    use crate::session::protocol::SessionInstanceId;

    #[test]
    fn only_a_window_known_to_show_another_session_earns_the_hint() {
        let caller = SessionInstanceId::for_test("caller");
        let showing = |session: &str| control::UiContextMetadata {
            displayed_session: Some(SessionInstanceId::for_test(session)),
            held_sessions: Vec::new(),
            controls_layout: false,
            terminal_engine: None,
        };
        assert!(shows_another_session(Some(&showing("other")), &caller));
        assert!(!shows_another_session(Some(&showing("caller")), &caller));
        assert!(!shows_another_session(None, &caller));
    }

    #[test]
    fn a_caller_can_belong_to_a_background_attachment() {
        let caller = SessionInstanceId::for_test("caller");
        let ui = caller_ui(
            control::UiContextMetadata {
                displayed_session: Some(SessionInstanceId::for_test("on-screen")),
                held_sessions: vec![caller.clone()],
                controls_layout: false,
                terminal_engine: None,
            },
            Some(&control::CallerSession {
                name: "dev".into(),
                instance: caller,
                terminal_engine: None,
            }),
        );
        assert!(ui.available);
        assert_eq!(ui.displays_session, Some(false));
        assert_eq!(ui.holds_session, Some(true));
    }
}
