//! End-to-end coverage for recording a pane of a session nobody is attached to.
//!
//! Every request goes through [`run_session_control`] over the real endpoint, answered by the real
//! session server, and the recording is read back and exported with the same code `rozi record
//! export` runs.

use std::path::Path;
use std::time::{Duration, Instant};

use rozi::control::{
    CaptureRender, ControlCommand, ControlRequest, ControlResponse, RecordingInfo,
    RecordingStopList, RecordingStopped,
};
use rozi::platform::command::{ShellEnv, resolve_launch_argv};
use rozi::recording::export;
use rozi::recording::{EndReason, RecordingMeta, ReplayStep};
use rozi::session::headless::run_session_control;
use rozi::session::protocol::{
    Capabilities, ClientMessage, Frame, MIN_SUPPORTED_PROTOCOL, PROTOCOL_VERSION, ServerMessage,
};
use rozi::session::server::ServerSettings;

use crate::common::{TestConnection, attach_client, io_timeout, read_until, spawn_listener};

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

#[track_caller]
fn expect_ok(session: &str, command: ControlCommand) -> serde_json::Value {
    let response: ControlResponse =
        run_session_control(session, request(command)).expect("the session answered");
    assert!(response.ok, "command failed: {:?}", response.error);
    response.data.unwrap_or(serde_json::Value::Null)
}

fn settings() -> ServerSettings {
    let (shell, command_shell) = resolve_launch_argv(
        None,
        None,
        &ShellEnv::from_process(),
        rozi::platform::command::LoginShell::Never,
    );
    ServerSettings {
        shell,
        command_shell,
        ..ServerSettings::default()
    }
}

fn spawn(session: &str, script: &str) -> u32 {
    let spawned = expect_ok(
        session,
        ControlCommand::NewPane {
            command: None,
            argv: Some(vec!["sh".into(), "-c".into(), script.into()]),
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
    spawned["id"].as_u64().expect("a pane id") as u32
}

fn start(pane: u32, path: &Path) -> ControlCommand {
    ControlCommand::RecordStart {
        target: Some(pane),
        output: Some(path.display().to_string()),
        max_fps: None,
        duration_ms: None,
        max_bytes: None,
        force: false,
        follow: false,
    }
}

/// The one recording a `record-stop` answer says it stopped.
#[track_caller]
fn only_stopped(data: serde_json::Value) -> RecordingStopped {
    let list: RecordingStopList = serde_json::from_value(data).unwrap();
    let [stopped] = list.stopped.try_into().unwrap();
    stopped
}

fn recordings(session: &str) -> Vec<RecordingInfo> {
    serde_json::from_value(expect_ok(session, ControlCommand::RecordList)).unwrap()
}

fn pane_recording(session: &str, pane: u32) -> bool {
    expect_ok(session, ControlCommand::ListPanes)
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == pane)
        .is_some_and(|row| row["recording"] == true)
}

#[track_caller]
fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + io_timeout();
    while !condition() {
        assert!(Instant::now() < deadline, "never saw: {what}");
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Each frame's time and visible text, the marks, the meta events, and how it ended.
struct Played {
    frames: Vec<(u64, String)>,
    marks: Vec<String>,
    meta: Vec<RecordingMeta>,
    end: EndReason,
}

fn play(path: &Path) -> Played {
    let mut replay = export::open(path).unwrap();
    let mut played = Played {
        frames: Vec::new(),
        marks: Vec::new(),
        meta: Vec::new(),
        end: EndReason::Unknown,
    };
    while let Some(step) = replay.step().unwrap() {
        match step {
            ReplayStep::Frame { t } => {
                let text = replay
                    .frame()
                    .unwrap()
                    .rows
                    .iter()
                    .map(|row| row.iter().map(|run| run.text.as_str()).collect::<String>())
                    .collect::<Vec<_>>()
                    .join("\n");
                played.frames.push((t, text));
            }
            ReplayStep::Mark { label, .. } => played.marks.push(label),
            ReplayStep::Meta { meta, .. } => played.meta.push(meta),
            ReplayStep::End(end) => played.end = end.reason,
        }
    }
    assert!(!replay.truncated());
    played
}

/// When the recording first shows `text`.
fn first_seen(played: &Played, text: &str) -> u64 {
    played
        .frames
        .iter()
        .find(|(_, frame)| frame.contains(text))
        .unwrap_or_else(|| panic!("no frame shows {text:?}"))
        .0
}

#[test]
fn a_detached_pane_is_recorded_after_its_caller_exits_and_exports_with_real_timing() {
    let server = spawn_listener(settings());
    let session = server.session().to_string();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ticks.rozirec");
    let pane = spawn(
        &session,
        r#"stty -echo && printf 'ready\n' && while read -r i; do printf 'tick %s\n' "$i"; done"#,
    );

    wait_until("the pane to be ready", || {
        expect_ok(
            &session,
            ControlCommand::CapturePane {
                target: Some(pane),
                scrollback: None,
                render: CaptureRender::Text,
                scale: None,
                wait: None,
                image_pixels: false,
            },
        )["text"]
            .as_str()
            .is_some_and(|text| text.contains("ready"))
    });

    // The request's connection closes once it is answered, as the CLI's would: the recording
    // carries on in the server.
    let started: RecordingInfo =
        serde_json::from_value(expect_ok(&session, start(pane, &path))).unwrap();
    assert_eq!(started.pane, pane);
    assert!(pane_recording(&session, pane));
    for i in 1..=3 {
        // Leave a measurable gap after the previous frame. A loaded runner can make it longer.
        std::thread::sleep(Duration::from_millis(120));
        expect_ok(
            &session,
            ControlCommand::SendText {
                target: Some(pane),
                text: format!("{i}\n"),
                wait: None,
                capture: None,
                scale: None,
            },
        );
        // The initial frame plus one per tick. The file itself is buffered until record-stop.
        wait_until(&format!("tick {i} to be recorded"), || {
            recordings(&session)[0].totals.frames > i
        });
    }
    expect_ok(
        &session,
        ControlCommand::RecordMark {
            label: "ticked".into(),
            id: None,
            target: None,
        },
    );
    let stopped = only_stopped(expect_ok(
        &session,
        ControlCommand::RecordStop {
            id: None,
            target: None,
        },
    ));
    assert_eq!(stopped.reason, EndReason::Stopped);
    assert_eq!(stopped.totals.dropped, 0);
    assert!(recordings(&session).is_empty());
    assert!(!pane_recording(&session, pane));

    let played = play(&path);
    assert_eq!(played.end, EndReason::Stopped);
    assert_eq!(played.marks, ["ticked"]);
    // Each tick has its own frame, with the deliberate pause represented in playback.
    let seen: Vec<u64> = (1..=3)
        .map(|i| first_seen(&played, &format!("tick {i}")))
        .collect();
    for pair in seen.windows(2) {
        let gap = pair[1] - pair[0];
        assert!(gap >= 120, "ticks {gap}ms apart: {seen:?}");
    }
    // Only changes are written: nothing between one tick and the next.
    assert!(
        (4..=8).contains(&played.frames.len()),
        "{} frames for three ticks",
        played.frames.len()
    );

    let frames_dir = dir.path().join("frames");
    let summary = export::png_frames(export::open(&path).unwrap(), &frames_dir, 1, false).unwrap();
    assert_eq!(summary.frames, played.frames.len() as u64);
    let listing = std::fs::read_to_string(frames_dir.join(export::CONCAT_LISTING)).unwrap();
    let durations: Vec<f64> = listing
        .lines()
        .filter_map(|line| line.strip_prefix("duration "))
        .map(|value| value.parse().unwrap())
        .collect();
    assert_eq!(durations.len(), played.frames.len());
    let total: f64 = durations.iter().sum();
    assert!(
        (total * 1000.0 - summary.duration_ms as f64).abs() < 5.0,
        "listing covers {total}s of {}ms",
        summary.duration_ms
    );
    assert!(
        frames_dir
            .join(format!("frame-{:06}.png", summary.frames))
            .is_file()
    );
}

#[test]
fn a_pane_exiting_mid_recording_ends_it_on_the_last_screen() {
    let server = spawn_listener(settings());
    let session = server.session().to_string();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("exit.rozirec");
    let pane = spawn(&session, "sleep 0.15; echo last words; exit 3");
    expect_ok(&session, start(pane, &path));
    wait_until("the recording to end with the pane", || {
        recordings(&session).is_empty()
    });

    let played = play(&path);
    assert_eq!(played.end, EndReason::PaneExited);
    assert!(played.meta.contains(&RecordingMeta::Exited { status: 3 }));
    assert!(played.frames.last().unwrap().1.contains("last words"));
}

#[test]
fn a_foreground_recording_stops_when_its_caller_goes_away() {
    let server = spawn_listener(settings());
    let session = server.session().to_string();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("follow.rozirec");
    let pane = spawn(&session, "while :; do date +%N; sleep 0.1; done");

    let mut caller = TestConnection::connect(server.endpoint());
    let ControlCommand::RecordStart { target, output, .. } = start(pane, &path) else {
        unreachable!()
    };
    caller.write_control(&ClientMessage::SessionControl {
        capabilities: Some(Capabilities::current()),
        session: session.clone(),
        protocol_version: PROTOCOL_VERSION,
        min_protocol_version: MIN_SUPPORTED_PROTOCOL,
        request: request(ControlCommand::RecordStart {
            target,
            output,
            max_fps: None,
            duration_ms: None,
            max_bytes: None,
            force: false,
            follow: true,
        }),
    });
    wait_until("the followed recording to write frames", || {
        recordings(&session)
            .first()
            .is_some_and(|recording| recording.follow && recording.totals.frames >= 3)
    });
    // Ctrl-C on `rozi record pane` closes this connection.
    drop(caller);
    wait_until("the recording to stop with its caller", || {
        recordings(&session).is_empty()
    });
    assert_eq!(play(&path).end, EndReason::Stopped);
}

/// Send `command` over an attached client's own connection and read the answer to it.
fn tunnel(
    client: &mut TestConnection,
    request_id: u64,
    command: ControlCommand,
) -> ControlResponse {
    client.write_control(&ClientMessage::AttachedControl {
        request_id,
        request: request(command),
    });
    let mut answer = None;
    read_until(client, |frame| match frame {
        Frame::Control(ServerMessage::AttachedControlResult {
            request_id: id,
            response,
        }) if *id == request_id => {
            answer = Some(response.clone());
            true
        }
        _ => false,
    });
    answer.expect("read_until matched without an answer")
}

#[test]
fn an_attached_client_records_through_its_own_connection_and_keeps_it() {
    let server = spawn_listener(settings());
    let session = server.session().to_string();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("attached.rozirec");
    let pane = spawn(&session, "echo ready; sleep 60");
    let (mut client, _) = attach_client(server.endpoint(), &session, "ui");

    let started = tunnel(&mut client, 7, start(pane, &path));
    assert!(started.ok, "{:?}", started.error);
    assert!(pane_recording(&session, pane));
    wait_until("the first frame written", || {
        recordings(&session)[0].totals.frames >= 1
    });
    let marked = tunnel(
        &mut client,
        8,
        ControlCommand::RecordMark {
            label: "from the ui".into(),
            id: None,
            target: None,
        },
    );
    assert!(marked.ok, "{:?}", marked.error);
    let refused = tunnel(&mut client, 9, ControlCommand::ListPanes);
    assert!(!refused.ok, "the tunnel carries recording commands only");

    let stopped = tunnel(
        &mut client,
        10,
        ControlCommand::RecordStop {
            id: None,
            target: None,
        },
    );
    let stopped = only_stopped(stopped.data.unwrap());
    assert_eq!(stopped.reason, EndReason::Stopped);
    assert_eq!(play(&path).marks, ["from the ui"]);

    // Still attached: the same connection takes another request.
    let listed = tunnel(&mut client, 11, ControlCommand::RecordList);
    assert_eq!(listed.data, Some(serde_json::json!([])));
    client.write_control(&ClientMessage::Detach);
}
