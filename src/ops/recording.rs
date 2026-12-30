//! The Start/Stop pane recording and Mark pane recording commands, and the mark prompt Mark UI
//! recording shares.
//!
//! A recording lives in the session server, so these send `record-*` down this UI's own attachment
//! ([`crate::ops::attached_control`]). The server picks the name and directory from its own
//! `[recording]` settings on its own host.

use std::time::Duration;

use tui_lipan::prelude::*;

use crate::AppRoot;
use crate::control::{
    ControlCommand, ControlRequest, ControlResponse, RecordingInfo, RecordingStopList,
    RecordingStopped,
};
use crate::ops::focus::{request_current_pane_focus, request_recording_mark_focus};
use crate::pane::id::PaneId;
use crate::pane::lifecycle::{find_pane, pane_is_local};
use crate::pane::pty_events::{notify_error, notify_info, notify_path_error, notify_path_info};
use crate::recording::EndReason;
use crate::state::{
    AttachedReply, Mode, RecordingAction, RecordingMarkPrompt, RecordingMarkTarget, State,
};

/// How long a mark's blink holds the dot highlighted.
const MARK_BLINK: Duration = Duration::from_millis(300);

/// The pane the recording commands act on: the focused one, when it runs in the attached session
/// and this client may change it. A scratch or popup pane runs outside the session, and a read-only
/// client may watch a recording but not start or stop one.
pub(crate) fn recording_command_target(state: &State) -> Option<PaneId> {
    let attachment = state.current();
    attachment.session_client.as_ref()?;
    if attachment
        .shared
        .as_ref()
        .is_some_and(|shared| shared.read_only)
    {
        return None;
    }
    let pane = state.focused_pane()?;
    (!pane_is_local(state, pane)).then_some(pane)
}

/// Whether the recording commands' pane is being recorded.
pub(crate) fn target_is_recording(state: &State) -> bool {
    recording_command_target(state)
        .and_then(|pane| find_pane(state, pane))
        .is_some_and(|pane| pane.terminal.recording)
}

pub(crate) fn target_toggle_pending(state: &State) -> bool {
    recording_command_target(state).is_some_and(|pane| {
        state
            .pending_recording_toggles
            .contains_key(&(state.runtime_epoch, pane))
    })
}

/// Release a toggle when the server's recording flag reaches the requested state.
pub(crate) fn runtime_recording_changed(
    state: &mut State,
    epoch: u64,
    pane: PaneId,
    recording: bool,
) {
    clear_pending_toggle(state, epoch, pane, recording);
}

fn clear_pending_toggle(state: &mut State, epoch: u64, pane: PaneId, expected: bool) {
    let key = (epoch, pane);
    if state.pending_recording_toggles.get(&key) == Some(&expected) {
        state.pending_recording_toggles.remove(&key);
        state.commands_dirty = true;
    }
}

pub(crate) fn toggle_pane_recording(ctx: &mut Context<AppRoot>) -> Update {
    let Some(pane) = recording_command_target(&ctx.state) else {
        return Update::none();
    };
    if target_toggle_pending(&ctx.state) {
        return Update::none();
    }
    let (command, action) = if target_is_recording(&ctx.state) {
        (
            ControlCommand::RecordStop {
                id: None,
                target: Some(pane),
            },
            RecordingAction::Stop(pane),
        )
    } else {
        (
            ControlCommand::RecordStart {
                target: Some(pane),
                output: None,
                max_fps: None,
                duration_ms: None,
                max_bytes: None,
                force: false,
                follow: false,
            },
            RecordingAction::Start(pane),
        )
    };
    ctx.state.pending_recording_toggles.insert(
        (ctx.state.runtime_epoch, pane),
        matches!(action, RecordingAction::Start(_)),
    );
    ctx.state.commands_dirty = true;
    send(ctx, command, action);
    Update::none()
}

pub(crate) fn open_mark_prompt(ctx: &mut Context<AppRoot>) -> Update {
    if !target_is_recording(&ctx.state) {
        return Update::none();
    }
    let Some(target) = recording_command_target(&ctx.state) else {
        return Update::none();
    };
    open_prompt(ctx, RecordingMarkTarget::Pane(target))
}

/// The Mark UI recording command. The UI recording is this client's own, so the mark needs no
/// session.
pub(crate) fn open_ui_mark_prompt(ctx: &mut Context<AppRoot>) -> Update {
    if !crate::ops::ui_recording::is_recording(&ctx.state) {
        return Update::none();
    }
    open_prompt(ctx, RecordingMarkTarget::Ui)
}

fn open_prompt(ctx: &mut Context<AppRoot>, target: RecordingMarkTarget) -> Update {
    ctx.state.recording_mark = Some(RecordingMarkPrompt {
        target,
        input: TextInput::new(""),
    });
    ctx.state.show_palette = false;
    ctx.state.keybindings = None;
    ctx.state.search = None;
    ctx.state.mode = Mode::Normal;
    request_recording_mark_focus(ctx);
    Update::full()
}

pub(crate) fn mark_prompt_changed(ctx: &mut Context<AppRoot>, event: InputEvent) -> Update {
    if let Some(prompt) = ctx.state.recording_mark.as_mut() {
        event.apply_to(&mut prompt.input);
    }
    request_recording_mark_focus(ctx);
    Update::full()
}

pub(crate) fn close_mark_prompt(ctx: &mut Context<AppRoot>) -> Update {
    ctx.state.recording_mark = None;
    ctx.state.commands_dirty = true;
    request_current_pane_focus(ctx);
    Update::full()
}

/// Send the prompt's label. An empty one keeps the prompt open: a mark needs a label.
pub(crate) fn submit_mark_prompt(ctx: &mut Context<AppRoot>) -> Update {
    let Some(prompt) = ctx.state.recording_mark.as_ref() else {
        return Update::none();
    };
    let label = prompt.input.text().trim().to_string();
    if label.is_empty() {
        return Update::none();
    }
    let target = prompt.target;
    let update = close_mark_prompt(ctx);
    let target = match target {
        RecordingMarkTarget::Pane(pane) => pane,
        RecordingMarkTarget::Ui => {
            let response = crate::ops::ui_recording::mark_command(ctx, &label);
            if response.ok {
                notify_info(ctx, "UI recording marked");
            } else {
                notify_error(ctx, "Mark failed", response.error.unwrap_or_default());
            }
            return Update::full();
        }
    };
    send(
        ctx,
        ControlCommand::RecordMark {
            label,
            id: None,
            target: Some(target),
        },
        RecordingAction::Mark(target),
    );
    update
}

fn send(ctx: &mut Context<AppRoot>, command: ControlCommand, action: RecordingAction) {
    crate::ops::attached_control::send(
        ctx,
        ControlRequest {
            command,
            source_pane: None,
            source_session: None,
            extension: None,
            caller_context: None,
            credential: None,
        },
        AttachedReply::Action(action),
    );
}

/// Show the session server's answer to one of these commands, sent on attachment `epoch`.
pub(crate) fn answered(
    ctx: &mut Context<AppRoot>,
    epoch: u64,
    action: RecordingAction,
    response: ControlResponse,
) -> Update {
    match action {
        RecordingAction::Start(pane) if !response.ok => {
            clear_pending_toggle(&mut ctx.state, epoch, pane, true);
        }
        // Stop's reply is held until its selected recordings finish. Another recording can keep
        // the pane's aggregate flag true, so completion also releases this toggle.
        RecordingAction::Stop(pane) => {
            clear_pending_toggle(&mut ctx.state, epoch, pane, false);
        }
        _ => {}
    }
    if !response.ok {
        let title = match action {
            RecordingAction::Start(_) => "Recording did not start",
            RecordingAction::Stop(_) => "Recording did not stop",
            RecordingAction::Mark(_) => "Mark failed",
        };
        notify_error(ctx, title, response.error.unwrap_or_default());
        return Update::full();
    }
    let (shown, on_host) = where_shown(&ctx.state, epoch);
    match action {
        RecordingAction::Start(_) => {
            let path = response
                .data
                .and_then(|data| serde_json::from_value::<RecordingInfo>(data).ok())
                .map(|info| info.path)
                .unwrap_or_default();
            if path.is_empty() {
                notify_info(ctx, format!("Recording started{on_host}"));
            } else {
                notify_path_info(
                    ctx,
                    format!("Recording started{on_host}"),
                    shown(&path),
                    path,
                );
            }
        }
        RecordingAction::Stop(_) => {
            let stopped = response
                .data
                .and_then(|data| serde_json::from_value::<RecordingStopList>(data).ok())
                .map(|list| list.stopped)
                .unwrap_or_default();
            // Finishing a stopped file can still fail, and that must not read as a clean stop.
            let (failed, stopped): (Vec<_>, Vec<_>) = stopped
                .into_iter()
                .partition(|stopped| stopped.reason == EndReason::WriteFailed);
            if !failed.is_empty() {
                let message = failed
                    .iter()
                    .map(|failed| {
                        let error = failed.error.as_deref().unwrap_or_default();
                        format!("{error}\n{}", shown(&failed.path))
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                let paths = failed
                    .iter()
                    .map(|failed| failed.path.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                notify_path_error(ctx, format!("Recording failed{on_host}"), message, paths);
                if stopped.is_empty() {
                    return Update::full();
                }
            }
            let paths: Vec<String> = stopped.into_iter().map(|stopped| stopped.path).collect();
            if paths.is_empty() {
                notify_info(ctx, format!("Recording stopped{on_host}"));
            } else {
                let shown_paths = paths
                    .iter()
                    .map(|path| shown(path))
                    .collect::<Vec<_>>()
                    .join("\n");
                notify_path_info(
                    ctx,
                    format!("Recording stopped{on_host}"),
                    shown_paths,
                    paths.join("\n"),
                );
            }
        }
        RecordingAction::Mark(pane) => {
            if let Some(end) = blink(ctx, epoch, pane) {
                return Update::full_with_command(end);
            }
            notify_info(ctx, "Recording marked");
        }
    }
    Update::full()
}

/// A pane recording of attachment `epoch` ended on its own. Its `REC` would otherwise just
/// disappear, so say how it ended and where the file is.
pub(crate) fn ended(ctx: &mut Context<AppRoot>, epoch: u64, stopped: RecordingStopped) -> Update {
    if ctx.state.attachment_for_epoch(epoch).is_none() {
        return Update::none();
    }
    let (shown, on_host) = where_shown(&ctx.state, epoch);
    let what = match stopped.reason {
        EndReason::Stopped => return Update::none(),
        EndReason::WriteFailed => {
            let error = stopped.error.unwrap_or_default();
            notify_path_error(
                ctx,
                format!("Recording failed{on_host}"),
                format!("{error}\n{}", shown(&stopped.path)),
                stopped.path,
            );
            return Update::full();
        }
        EndReason::Duration => "reached its duration",
        EndReason::MaxBytes => "reached its size limit",
        EndReason::PaneExited => "ended as its pane exited",
        EndReason::PaneClosed => "ended as its pane closed",
        _ => "ended",
    };
    notify_path_info(
        ctx,
        format!("Recording {what}{on_host}"),
        shown(&stopped.path),
        stopped.path,
    );
    Update::full()
}

/// How to show a path of attachment `epoch`'s session, and the ` on <host>` naming where it is. A
/// path on another host is shown as that host spells it; `~` would name this user's home.
fn where_shown(state: &State, epoch: u64) -> (impl Fn(&str) -> String + use<>, String) {
    let host = state
        .attachment_for_epoch(epoch)
        .and_then(|attachment| attachment.remote_host.clone());
    let on_host = host
        .as_deref()
        .map(|host| format!(" on {host}"))
        .unwrap_or_default();
    let remote = host.is_some();
    let shown = move |path: &str| {
        if remote {
            path.to_string()
        } else {
            crate::platform::paths::compress_home(path)
        }
    };
    (shown, on_host)
}

/// Only flash a dot the user can see. A delayed reply may belong to another
/// session, even when the focused pane has the same ID.
fn blink(ctx: &mut Context<AppRoot>, epoch: u64, pane: PaneId) -> Option<Command> {
    let state = &ctx.state;
    if epoch != state.runtime_epoch
        || !state.is_pane_attended(pane)
        || state.has_modal_overlay()
        || !target_is_recording(state)
        || !crate::view::pane_chrome_shows_recording(&state.pane_config_for(pane))
        || !crate::layout::anim::screenshot_flash_enabled(state.config.animations)
    {
        return None;
    }
    let blink = &mut ctx.state.recording_mark_blink;
    blink.revision = blink.revision.wrapping_add(1);
    blink.pane = Some(pane);
    let revision = blink.revision;
    Some(ctx.link().command(move |link: CommandLink<crate::Msg>| {
        link.send_after(MARK_BLINK, crate::Msg::RecordingMarkBlinkEnded { revision });
    }))
}

pub(crate) fn blink_ended(ctx: &mut Context<AppRoot>, revision: u64) -> Update {
    let blink = &mut ctx.state.recording_mark_blink;
    if blink.revision != revision || blink.pane.is_none() {
        return Update::none();
    }
    blink.pane = None;
    Update::full()
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use tui_lipan::TestBackend;

    use crate::Msg;
    use crate::input::Action;
    use crate::session::client::{ClientOutbound, SessionClient};
    use crate::session::protocol::ClientMessage;
    use crate::session::protocol::PaneRuntimeState;

    use super::*;

    /// A UI attached to a session on `host`, and what it sends that session.
    fn attached(host: Option<&str>) -> (TestBackend<AppRoot>, mpsc::Receiver<ClientOutbound>) {
        let mut backend = TestBackend::new(AppRoot::default());
        let (client, outbound) = SessionClient::test_channel();
        let state = backend.state_mut();
        state.current_mut().session_attached = true;
        state.current_mut().session_client = Some(client);
        state.current_mut().remote_host = host.map(str::to_string);
        (backend, outbound)
    }

    fn sent(outbound: &mpsc::Receiver<ClientOutbound>) -> Vec<(u64, ControlCommand)> {
        outbound
            .try_iter()
            .filter_map(|message| match message {
                ClientOutbound::Control(ClientMessage::AttachedControl {
                    request_id,
                    request,
                }) => Some((request_id, request.command)),
                _ => None,
            })
            .collect()
    }

    fn answer(backend: &mut TestBackend<AppRoot>, request_id: u64, data: impl serde::Serialize) {
        let epoch = backend.state().runtime_epoch;
        backend
            .dispatch(Msg::SessionAttachedControlResult {
                epoch,
                request_id,
                response: ControlResponse::ok(data),
            })
            .unwrap();
    }

    fn toasts(backend: &TestBackend<AppRoot>) -> Vec<String> {
        backend
            .state()
            .replaceable_toasts
            .values()
            .map(|tracked| tracked.content().replace(['\u{0}', '\n'], " "))
            .collect()
    }

    fn set_recording(backend: &mut TestBackend<AppRoot>, recording: bool) -> PaneId {
        let state = backend.state_mut();
        let focused = state.focused_pane().unwrap();
        crate::pane::lifecycle::find_pane_mut(state, focused)
            .unwrap()
            .terminal
            .recording = recording;
        focused
    }

    fn runtime_recording(backend: &mut TestBackend<AppRoot>, recording: bool) {
        let state = backend.state();
        let pane_id = state.focused_pane().unwrap();
        let pane = find_pane(state, pane_id).unwrap();
        let generation = pane.pty_generation;
        let sequence = pane.terminal.runtime_sequence + 1;
        let epoch = state.runtime_epoch;
        backend
            .dispatch(Msg::SessionPaneRuntimeChanged {
                epoch,
                pane_id,
                local: false,
                generation,
                agents: Vec::new(),
                state: PaneRuntimeState {
                    sequence,
                    recording,
                    ..PaneRuntimeState::default()
                },
            })
            .unwrap();
    }

    #[test]
    fn start_and_stop_name_no_file_and_say_which_host_the_file_is_on() {
        crate::test_support::on_large_stack(|| {
            let (mut backend, outbound) = attached(Some("devbox"));
            let focused = set_recording(&mut backend, false);

            backend
                .dispatch(Msg::RunAction(Action::TogglePaneRecording))
                .unwrap();
            let [(request_id, command)] = sent(&outbound).try_into().unwrap();
            let ControlCommand::RecordStart { target, output, .. } = command else {
                panic!("expected a start, got {command:?}");
            };
            assert_eq!((target, output), (Some(focused), None));
            let path = "/home/dev/.local/state/rozi/recordings/work-pane-1.rozirec";
            answer(
                &mut backend,
                request_id,
                RecordingInfo {
                    id: 1,
                    session: "work".into(),
                    pane: focused,
                    path: path.into(),
                    started_at_unix_ms: 0,
                    elapsed_ms: 0,
                    max_fps: 30,
                    duration_ms: 1,
                    max_bytes: 1,
                    follow: false,
                    totals: Default::default(),
                },
            );
            let expected = format!("Recording started on devbox {path}");
            assert!(
                toasts(&backend).contains(&expected),
                "{:?}",
                toasts(&backend)
            );
            assert!(backend.state().replaceable_toasts.values().any(|toast| {
                toast.content() == format!("Recording started on devbox\u{0}{path}")
            }));

            runtime_recording(&mut backend, true);
            backend
                .dispatch(Msg::RunAction(Action::TogglePaneRecording))
                .unwrap();
            let [(request_id, command)] = sent(&outbound).try_into().unwrap();
            assert_eq!(
                command,
                ControlCommand::RecordStop {
                    id: None,
                    target: Some(focused)
                }
            );
            answer(
                &mut backend,
                request_id,
                RecordingStopList {
                    stopped: vec![crate::control::RecordingStopped {
                        id: 1,
                        pane: focused,
                        path: path.into(),
                        reason: crate::recording::EndReason::Stopped,
                        elapsed_ms: 5,
                        error: None,
                        totals: Default::default(),
                    }],
                },
            );
            let expected = format!("Recording stopped on devbox {path}");
            assert!(
                toasts(&backend).contains(&expected),
                "{:?}",
                toasts(&backend)
            );
            assert!(backend.state().replaceable_toasts.values().any(|toast| {
                toast.content() == format!("Recording stopped on devbox\u{0}{path}")
            }));
        });
    }

    #[test]
    fn toggle_waits_for_start_runtime_and_stop_completion() {
        crate::test_support::on_large_stack(|| {
            let (mut backend, outbound) = attached(Some("devbox"));
            let pane = backend.state().focused_pane().unwrap();
            backend
                .dispatch(Msg::RunAction(Action::TogglePaneRecording))
                .unwrap();
            let [(start_id, command)] = sent(&outbound).try_into().unwrap();
            assert!(matches!(command, ControlCommand::RecordStart { .. }));
            backend
                .dispatch(Msg::RunAction(Action::TogglePaneRecording))
                .unwrap();
            assert!(sent(&outbound).is_empty());

            answer(
                &mut backend,
                start_id,
                RecordingInfo {
                    id: 1,
                    session: "work".into(),
                    pane,
                    path: "/tmp/a.rozirec".into(),
                    started_at_unix_ms: 0,
                    elapsed_ms: 0,
                    max_fps: 30,
                    duration_ms: 1,
                    max_bytes: 1,
                    follow: false,
                    totals: Default::default(),
                },
            );
            backend
                .dispatch(Msg::RunAction(Action::TogglePaneRecording))
                .unwrap();
            assert!(
                sent(&outbound).is_empty(),
                "the reply precedes runtime state"
            );

            runtime_recording(&mut backend, true);
            backend
                .dispatch(Msg::RunAction(Action::TogglePaneRecording))
                .unwrap();
            let [(stop_id, command)] = sent(&outbound).try_into().unwrap();
            let ControlCommand::RecordStop { target, .. } = command else {
                panic!("expected one stop request");
            };
            assert_eq!(target, Some(pane));
            backend
                .dispatch(Msg::RunAction(Action::TogglePaneRecording))
                .unwrap();
            assert!(sent(&outbound).is_empty());
            // A newer recording B keeps the pane's aggregate flag true while Stop A completes.
            answer(
                &mut backend,
                stop_id,
                RecordingStopList {
                    stopped: vec![crate::control::RecordingStopped {
                        id: 1,
                        pane,
                        path: "/tmp/a.rozirec".into(),
                        reason: crate::recording::EndReason::Stopped,
                        elapsed_ms: 5,
                        error: None,
                        totals: Default::default(),
                    }],
                },
            );
            assert!(find_pane(backend.state(), pane).unwrap().terminal.recording);
            backend
                .dispatch(Msg::RunAction(Action::TogglePaneRecording))
                .unwrap();
            let [(_, command)] = sent(&outbound).try_into().unwrap();
            let ControlCommand::RecordStop { target, .. } = command else {
                panic!("expected a stop for recording B after A completed");
            };
            assert_eq!(target, Some(pane));
        });
    }

    fn self_ended(
        backend: &mut TestBackend<AppRoot>,
        reason: crate::recording::EndReason,
        error: Option<&str>,
    ) {
        let epoch = backend.state().runtime_epoch;
        let pane = backend.state().focused_pane().unwrap();
        backend
            .dispatch(Msg::SessionRecordingEnded {
                epoch,
                stopped: RecordingStopped {
                    id: 1,
                    pane,
                    path: "/srv/rec/work-pane-1.rozirec".into(),
                    reason,
                    elapsed_ms: 5,
                    error: error.map(str::to_string),
                    totals: Default::default(),
                },
            })
            .unwrap();
    }

    #[test]
    fn a_recording_ending_by_itself_says_how_and_where() {
        crate::test_support::on_large_stack(|| {
            let (mut backend, _outbound) = attached(Some("devbox"));
            self_ended(&mut backend, crate::recording::EndReason::MaxBytes, None);
            self_ended(
                &mut backend,
                crate::recording::EndReason::WriteFailed,
                Some("No space left on device"),
            );
            self_ended(&mut backend, crate::recording::EndReason::Stopped, None);
            let mut shown = toasts(&backend);
            shown.sort();
            assert_eq!(
                shown,
                [
                    "Recording failed on devbox No space left on device /srv/rec/work-pane-1.rozirec",
                    "Recording reached its size limit on devbox /srv/rec/work-pane-1.rozirec",
                ],
                "a stop already answered whoever asked for it"
            );
        });
    }

    #[test]
    fn a_stop_whose_file_failed_says_so_instead_of_stopped() {
        crate::test_support::on_large_stack(|| {
            let (mut backend, outbound) = attached(None);
            let pane = set_recording(&mut backend, true);
            backend
                .dispatch(Msg::RunAction(Action::TogglePaneRecording))
                .unwrap();
            let [(request_id, _)] = sent(&outbound).try_into().unwrap();
            answer(
                &mut backend,
                request_id,
                RecordingStopList {
                    stopped: vec![RecordingStopped {
                        id: 1,
                        pane,
                        path: "/srv/rec/a.rozirec".into(),
                        reason: EndReason::WriteFailed,
                        elapsed_ms: 5,
                        error: Some("No space left on device".into()),
                        totals: Default::default(),
                    }],
                },
            );
            assert_eq!(
                toasts(&backend),
                ["Recording failed No space left on device /srv/rec/a.rozirec"]
            );
        });
    }

    #[test]
    fn a_refused_start_says_why() {
        crate::test_support::on_large_stack(|| {
            let (mut backend, outbound) = attached(None);
            backend
                .dispatch(Msg::RunAction(Action::TogglePaneRecording))
                .unwrap();
            let [(request_id, _)] = sent(&outbound).try_into().unwrap();
            let epoch = backend.state().runtime_epoch;
            backend
                .dispatch(Msg::SessionAttachedControlResult {
                    epoch,
                    request_id,
                    response: ControlResponse::error("cannot create /nope: denied"),
                })
                .unwrap();
            assert!(
                toasts(&backend)
                    .contains(&"Recording did not start cannot create /nope: denied".to_string()),
                "{:?}",
                toasts(&backend)
            );
            backend
                .dispatch(Msg::RunAction(Action::TogglePaneRecording))
                .unwrap();
            assert!(matches!(
                sent(&outbound).as_slice(),
                [(_, ControlCommand::RecordStart { .. })]
            ));
        });
    }

    #[test]
    fn the_mark_prompt_sends_its_label_to_the_pane_and_blinks_the_dot() {
        crate::test_support::on_large_stack(|| {
            let (mut backend, outbound) = attached(None);
            let focused = set_recording(&mut backend, true);
            {
                let animations = &mut backend.state_mut().config.animations;
                animations.enabled = true;
                animations.focus_chrome = true;
            }

            backend
                .dispatch(Msg::RunAction(Action::MarkPaneRecording))
                .unwrap();
            assert_eq!(
                backend
                    .state()
                    .recording_mark
                    .as_ref()
                    .map(|prompt| prompt.target),
                Some(RecordingMarkTarget::Pane(focused))
            );
            backend.dispatch(Msg::SubmitRecordingMark).unwrap();
            assert!(sent(&outbound).is_empty(), "a mark needs a label");
            assert!(backend.state().recording_mark.is_some());

            backend.state_mut().recording_mark.as_mut().unwrap().input =
                TextInput::new("  tests pass ");
            backend.dispatch(Msg::SubmitRecordingMark).unwrap();
            assert!(backend.state().recording_mark.is_none());
            let [(request_id, command)] = sent(&outbound).try_into().unwrap();
            assert_eq!(
                command,
                ControlCommand::RecordMark {
                    label: "tests pass".into(),
                    id: None,
                    target: Some(focused)
                }
            );

            answer(&mut backend, request_id, serde_json::json!({ "ids": [1] }));
            assert!(toasts(&backend).is_empty());
            let blink = &backend.state().recording_mark_blink;
            assert_eq!(blink.pane, Some(focused));
            let revision = blink.revision;
            backend
                .dispatch(Msg::RecordingMarkBlinkEnded {
                    revision: revision.wrapping_sub(1),
                })
                .unwrap();
            assert_eq!(backend.state().recording_mark_blink.pane, Some(focused));
            backend
                .dispatch(Msg::RecordingMarkBlinkEnded { revision })
                .unwrap();
            assert_eq!(backend.state().recording_mark_blink.pane, None);

            backend.state_mut().config.animations.enabled = false;
            backend
                .dispatch(Msg::RunAction(Action::MarkPaneRecording))
                .unwrap();
            backend.state_mut().recording_mark.as_mut().unwrap().input = TextInput::new("again");
            backend.dispatch(Msg::SubmitRecordingMark).unwrap();
            let [(request_id, _)] = sent(&outbound).try_into().unwrap();
            answer(&mut backend, request_id, serde_json::json!({ "ids": [1] }));
            assert!(toasts(&backend).contains(&"Recording marked".to_string()));
            assert_eq!(
                backend.state().recording_mark_blink.pane,
                None,
                "motion off lands a mark without the blink"
            );
        });
    }
}
