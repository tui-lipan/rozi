//! End-to-end coverage for controlling a session that has no UI attached.
//!
//! Everything here goes through the production path a script uses:
//! [`rozi::session::headless::run_session_control`] over the real IPC endpoint, answered by the
//! real session server. The point being proven is the absence of a client — no
//! [`ClientMessage::Attach`](rozi::session::protocol::ClientMessage) is sent until the test
//! deliberately checks that a UI attaching later sees what the script did.

use std::time::{Duration, Instant};

use rozi::control::ExtensionProvenance;
use rozi::control::{
    CaptureRender, ControlCommand, ControlErrorCode, ControlRequest, ControlResponse, PaneWait,
    SplitDirection,
};
#[cfg(unix)]
use rozi::control::{MouseAction, MouseButton, MouseModifiers, MousePoint, MouseScrollDirection};
use rozi::platform::command::{ShellEnv, resolve_launch_argv};
use rozi::session::discovery::InstanceLookup;
use rozi::session::headless::run_session_control;
use rozi::session::protocol::ServerMessage;
use rozi::session::server::ServerSettings;

use crate::common::{attach_client, io_timeout, spawn_listener};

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

/// Run one headless command and insist the server answered at all.
///
/// A refused *command* is still an answer and comes back here as `ok: false`; only an unreachable
/// or mismatched session panics, because that is a broken test rather than a tested outcome.
#[track_caller]
fn control(session: &str, command: ControlCommand) -> ControlResponse {
    run_session_control(session, request(command)).expect("session answered the headless request")
}

#[track_caller]
fn expect_ok(session: &str, command: ControlCommand) -> serde_json::Value {
    let response = control(session, command);
    assert!(response.ok, "command failed: {:?}", response.error);
    response.data.unwrap_or(serde_json::Value::Null)
}

/// A session server that resolves launches the way a real one started from config does.
fn headless_settings() -> ServerSettings {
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

/// Poll a pane's visible text until `predicate` holds, so the test waits on the PTY rather than
/// on a sleep long enough to be flaky on a loaded runner.
#[track_caller]
fn capture_until(session: &str, pane: u32, predicate: impl Fn(&str) -> bool) -> String {
    let deadline = Instant::now() + io_timeout();
    loop {
        let data = expect_ok(
            session,
            ControlCommand::CapturePane {
                target: Some(pane),
                scrollback: None,
                render: CaptureRender::Text,
                scale: None,
                wait: None,
                image_pixels: false,
            },
        );
        let text = data["text"].as_str().unwrap_or_default().to_string();
        if predicate(&text) {
            return text;
        }
        assert!(
            Instant::now() < deadline,
            "pane {pane} never showed the expected text; last capture was:\n{text}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn a_headless_split_uses_the_cli_directory_instead_of_the_server_directory() {
    let server = spawn_listener(headless_settings());
    let directory = tempfile::tempdir().unwrap();
    let cwd = directory
        .path()
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let spawned = expect_ok(
        server.session(),
        ControlCommand::NewPane {
            command: None,
            argv: None,
            local_cwd: Some(cwd.clone()),
            cwd: Some("/unused/server/path".into()),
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
    assert_eq!(spawned["pty_ready"], true);
    let panes = expect_ok(server.session(), ControlCommand::ListPanes);
    assert_eq!(panes[0]["cwd"], cwd);
}

#[test]
fn a_detached_session_can_be_grown_typed_into_and_read_without_any_client() {
    let settings = headless_settings();
    // Use `\r` on Windows so PSReadLine submits the line instead of inserting a `>> ` newline.
    let marker_command = if settings
        .shell
        .first()
        .is_some_and(|program| program.to_ascii_lowercase().ends_with("cmd.exe"))
    {
        "set m=headless-&echo %m%marker\r"
    } else if cfg!(windows) {
        "Write-Output ('headless-' + 'marker')\r"
    } else {
        "printf 'headless-%s\\n' 'marker'\n"
    };
    let server = spawn_listener(settings);
    let session = server.session().to_string();

    // Nothing has attached, so there is nothing to list yet.
    let empty = expect_ok(&session, ControlCommand::ListPanes);
    assert_eq!(empty.as_array().map(Vec::len), Some(0));

    let spawned = expect_ok(
        &session,
        ControlCommand::NewPane {
            command: None,
            argv: None,
            local_cwd: None,
            cwd: None,
            title: Some("headless".to_string()),
            keep_open: false,
            focus: false,
            workspace: Some(2),
            size: None,
            target: None,
            split_ratio: None,
            direction: None,
        },
    );
    assert_eq!(spawned["accepted"], serde_json::json!(true));
    assert_eq!(spawned["pty_ready"], serde_json::json!(true));
    let pane = spawned["id"].as_u64().expect("spawn reported a pane id") as u32;

    let listed = expect_ok(&session, ControlCommand::ListPanes);
    let row = listed
        .as_array()
        .and_then(|rows| rows.first())
        .expect("the spawned pane is listed");
    assert_eq!(row["id"], serde_json::json!(pane));
    assert_eq!(row["session"], serde_json::json!(session));
    // The workspace comes from the layout the server committed for the spawn, one-based like the
    // tabs a client draws.
    assert_eq!(row["workspace"], serde_json::json!(2));
    assert_eq!(row["status"], serde_json::json!("ready"));

    // Typing into a session nobody is watching, and reading back what the program drew. The typed
    // command omits the literal `headless-marker` string so `capture_until` only matches once the
    // shell actually evaluates it (avoiding races with PSReadLine/ConPTY redraws on Windows).
    expect_ok(
        &session,
        ControlCommand::SendText {
            target: Some(pane),
            text: marker_command.to_string(),
            wait: None,
            capture: None,
            scale: None,
        },
    );
    let text = capture_until(&session, pane, |text| text.contains("headless-marker"));
    assert!(text.contains("headless-marker"), "{text}");

    // Scrollback export reads the same screen through the retained history path.
    let full = expect_ok(
        &session,
        ControlCommand::CapturePane {
            target: Some(pane),
            scrollback: Some(rozi::control::CaptureScrollback::Named(
                rozi::control::CaptureScrollbackNamed::Full,
            )),
            render: CaptureRender::Text,
            scale: None,
            wait: None,
            image_pixels: false,
        },
    );
    assert!(
        full["text"]
            .as_str()
            .is_some_and(|text| text.contains("headless-marker")),
        "scrollback export lost the pane's output: {full}"
    );

    // A status a script reports headlessly is the same server-owned status a client would see.
    expect_ok(
        &session,
        ControlCommand::SetStatus {
            target: Some(pane),
            status: Some("working".to_string()),
            reason: Some("headless".to_string()),
        },
    );

    // Only now does a UI appear: it must find the pane the script created, placed where the
    // script put it, with the status the script set.
    let (_client, attached) = attach_client(server.endpoint(), &session, "late client");
    let ServerMessage::Attached {
        panes,
        layout,
        layout_rev,
        ..
    } = attached
    else {
        panic!("expected an attach response");
    };
    let meta = panes
        .iter()
        .find(|meta| meta.pane_id == pane)
        .expect("the attaching client is told about the headless pane");
    assert_eq!(
        meta.runtime
            .status
            .as_ref()
            .map(|status| status.value.as_str()),
        Some("working")
    );
    assert!(
        layout_rev > 0,
        "a headless spawn must commit a layout revision"
    );
    let layout = layout.expect("the server committed a layout for the headless pane");
    let workspace = layout
        .workspaces
        .iter()
        .find(|workspace| workspace.index == 1)
        .expect("the pane was placed in workspace 2 (index 1)");
    assert!(
        workspace.panes.iter().any(|entry| entry.pane_id == pane
            && entry.generation == meta.generation
            && !entry.floating),
        "the committed layout does not carry the headless pane"
    );
    layout
        .validate()
        .expect("a server-committed layout must satisfy the same rules a client's does");
}

/// Styled captures come from the server's own screen, so a script sees colors and gets an image
/// without any UI attached.
#[test]
fn a_detached_session_captures_its_screen_as_ansi_png_and_spans() {
    use base64::Engine as _;

    // Hold the program at a read while capturing its visible screen. A
    // replacement ConPTY can clear the viewport as soon as the program exits.
    #[cfg(windows)]
    let argv = [
        "powershell",
        "-NoProfile",
        "-Command",
        r#"Write-Host "$([char]27)[31mstyled-marker$([char]27)[0m"; [void][Console]::ReadLine()"#,
    ];
    #[cfg(not(windows))]
    let argv = [
        "sh",
        "-c",
        r"printf '\033[31mstyled-marker\033[0m\n'; read -r line",
    ];
    let server = spawn_listener(headless_settings());
    let session = server.session().to_string();
    let spawned = expect_ok(
        &session,
        ControlCommand::NewPane {
            command: None,
            argv: Some(argv.map(str::to_string).to_vec()),
            local_cwd: None,
            cwd: None,
            title: None,
            // The screen must outlive the program that drew it.
            keep_open: true,
            focus: false,
            workspace: None,
            size: None,
            target: None,
            split_ratio: None,
            direction: None,
        },
    );
    let pane = spawned["id"].as_u64().expect("spawn reported a pane id") as u32;
    // Let the server wait for the marker and use the harness's I/O budget for the
    // whole reply. The first PNG can include system font discovery on a busy runner.
    let timeout_ms = u64::try_from(io_timeout().as_millis()).unwrap();
    let capture = |render| {
        expect_ok(
            &session,
            ControlCommand::CapturePane {
                target: Some(pane),
                scrollback: None,
                render,
                scale: None,
                wait: pane_wait(Some("styled-marker"), None, timeout_ms),
                image_pixels: false,
            },
        )
    };
    let plain = capture(CaptureRender::Text);
    let text = plain["text"].as_str().expect("plain capture carries text");
    assert!(
        text.lines().any(|line| line.trim() == "styled-marker"),
        "{text:?}"
    );

    let ansi = capture(CaptureRender::Ansi);
    assert_eq!(ansi["render"], serde_json::json!("ansi"));
    let text = ansi["text"].as_str().expect("ansi capture carries text");
    assert!(text.contains("\u{1b}[31mstyled-marker"), "{text:?}");

    let png = capture(CaptureRender::Png);
    assert_eq!(png["render"], serde_json::json!("png"));
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(
            png["png_base64"]
                .as_str()
                .expect("png capture carries data"),
        )
        .expect("png capture is base64");
    assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));

    let spans = capture(CaptureRender::Spans);
    assert_eq!(spans["render"], serde_json::json!("spans"));
    let frame = &spans["frame"];
    assert_eq!(frame["format"], serde_json::json!("rozi-spans"));
    assert_eq!(frame["version"], serde_json::json!(2));
    let red = frame["rows"]
        .as_array()
        .expect("rows")
        .iter()
        .flat_map(|row| row.as_array().expect("a row of runs"))
        .find(|run| run["text"] == "styled-marker")
        .unwrap_or_else(|| panic!("missing marker run in {} after {text:?}", frame["rows"]));
    assert_eq!(red["fg"], serde_json::json!("red"));
    assert!(frame["cursor"]["visible"].is_boolean());

    // The replacement shell can clear the viewport. Wait for the exit
    // banner in full history, then prove a live shell can append to it.
    let send = |text: &str| {
        expect_ok(
            &session,
            ControlCommand::SendText {
                target: Some(pane),
                text: text.into(),
                wait: None,
                capture: None,
                scale: None,
            },
        );
    };
    let history = || {
        let data = expect_ok(
            &session,
            ControlCommand::CapturePane {
                target: Some(pane),
                scrollback: Some(rozi::control::CaptureScrollback::Named(
                    rozi::control::CaptureScrollbackNamed::Full,
                )),
                render: CaptureRender::Text,
                scale: None,
                wait: None,
                image_pixels: false,
            },
        );
        data["text"].as_str().expect("full pane history").to_owned()
    };
    send("\r");
    let status = "command exited with status 0";
    let deadline = Instant::now() + io_timeout();
    while !history().contains(status) {
        assert!(
            Instant::now() < deadline,
            "missing exit status in {:?}",
            history()
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    send("echo replacement-ready\r");
    capture_until(&session, pane, |text| {
        text.lines().any(|line| line.trim() == "replacement-ready")
    });
    let text = history();
    let (before, after) = text.split_once(status).expect("retained status");
    assert!(
        before.contains("styled-marker") && after.contains("replacement-ready"),
        "{text:?}"
    );

    let refused = control(
        &session,
        ControlCommand::CapturePane {
            target: Some(pane),
            scrollback: Some(rozi::control::CaptureScrollback::Named(
                rozi::control::CaptureScrollbackNamed::Full,
            )),
            render: CaptureRender::Png,
            scale: None,
            wait: None,
            image_pixels: false,
        },
    );
    assert!(!refused.ok);
    assert_eq!(
        refused.code,
        Some(rozi::control::ControlErrorCode::InvalidArgument)
    );
}

/// `layout get` answers from the document the server owns, so a script can see how a session it
/// grew is arranged before anyone attaches to draw it.
#[test]
fn a_detached_session_reports_its_arrangement_without_any_client() {
    let server = spawn_listener(headless_settings());
    let session = server.session().to_string();

    let before = expect_ok(&session, ControlCommand::LayoutGet { workspace: None });
    assert_eq!(before["revision"], serde_json::Value::Null);
    assert_eq!(before["workspaces"], serde_json::json!([]));

    let mut spawned = Vec::new();
    for title in ["left", "right"] {
        let data = expect_ok(
            &session,
            ControlCommand::NewPane {
                command: None,
                argv: None,
                local_cwd: None,
                cwd: None,
                title: Some(title.to_string()),
                keep_open: false,
                focus: false,
                workspace: Some(3),
                size: None,
                target: None,
                split_ratio: None,
                direction: None,
            },
        );
        spawned.push(data["id"].as_u64().expect("spawn reported a pane id"));
    }

    let report = expect_ok(&session, ControlCommand::LayoutGet { workspace: Some(3) });
    assert!(report["revision"].as_u64().is_some_and(|rev| rev > 0));
    assert!(report.get("client").is_none(), "no UI answered");
    let cols = report["canvas"]["cols"].as_u64().expect("canvas cols");
    let rows = report["canvas"]["rows"].as_u64().expect("canvas rows");
    let workspaces = report["workspaces"].as_array().expect("workspaces");
    assert_eq!(workspaces.len(), 1, "--workspace narrows the report");
    assert_eq!(workspaces[0]["index"], serde_json::json!(3));
    let panes = workspaces[0]["panes"].as_array().expect("panes");
    let ids: Vec<u64> = panes
        .iter()
        .filter_map(|pane| pane["id"].as_u64())
        .collect();
    assert_eq!(ids, spawned, "tiled panes come back in tiling order");
    // Two tiled panes share the canvas between them without overlapping or leaving a gap.
    assert!(panes.iter().all(|pane| pane["floating"] == false));
    let spans: Vec<(u64, u64)> = panes
        .iter()
        .map(|pane| {
            let rect = &pane["rect"];
            assert_eq!(rect["height"].as_u64(), Some(rows));
            (
                rect["x"].as_u64().expect("x"),
                rect["width"].as_u64().expect("width"),
            )
        })
        .collect();
    assert_eq!(spans[0].0, 0);
    assert_eq!(spans[0].0 + spans[0].1, spans[1].0);
    assert_eq!(spans[1].0 + spans[1].1, cols);
}

/// A script can rearrange a session nobody is attached to, and what it wrote is what the next
/// `layout get` - and the next client to attach - sees.
#[test]
fn a_detached_session_can_be_rearranged_without_any_client() {
    let server = spawn_listener(headless_settings());
    let session = server.session().to_string();
    let mut panes = Vec::new();
    for _ in 0..2 {
        let data = expect_ok(
            &session,
            ControlCommand::NewPane {
                command: None,
                argv: None,
                local_cwd: None,
                cwd: None,
                title: None,
                keep_open: false,
                focus: false,
                workspace: Some(1),
                size: None,
                target: None,
                split_ratio: None,
                direction: None,
            },
        );
        panes.push(data["id"].as_u64().expect("spawn reported a pane id") as u32);
    }
    let revision =
        expect_ok(&session, ControlCommand::LayoutGet { workspace: Some(1) })["revision"]
            .as_u64()
            .expect("a revision");

    let floated = expect_ok(
        &session,
        ControlCommand::PaneSet {
            target: panes[1],
            floating: Some(true),
            fullscreen: None,
            minimized: None,
            rect: Some(rozi::control::CellRect {
                x: 4,
                y: 2,
                width: 30,
                height: 10,
            }),
            rect_fraction: None,
            split_ratio: None,
            width_ratio: None,
            place: None,
            if_revision: Some(revision),
        },
    );
    assert_eq!(floated["changed"], serde_json::json!(true));
    assert_eq!(floated["revision"].as_u64(), Some(revision + 1));

    // A script holding the old revision is told the layout moved on, and changes nothing.
    let stale = control(
        &session,
        ControlCommand::LayoutSet {
            workspace: 1,
            layout: Some(rozi::control::ControlLayoutKind::Grid),
            master_ratio: None,
            tidy: false,
            if_revision: Some(revision),
        },
    );
    assert!(!stale.ok);
    assert_eq!(stale.code, Some(rozi::control::ControlErrorCode::Conflict));

    let report = expect_ok(&session, ControlCommand::LayoutGet { workspace: Some(1) });
    assert_eq!(report["revision"].as_u64(), Some(revision + 1));
    let workspace = &report["workspaces"][0];
    assert_eq!(workspace["layout"], serde_json::json!("dwindle"));
    let float = workspace["panes"]
        .as_array()
        .and_then(|panes| panes.iter().find(|pane| pane["floating"] == true))
        .expect("the floated pane");
    assert_eq!(float["id"].as_u64(), Some(u64::from(panes[1])));
    assert_eq!(
        float["rect"],
        serde_json::json!({"x": 4, "y": 2, "width": 30, "height": 10})
    );

    let (_client, attached) = attach_client(server.endpoint(), &session, "late client");
    let ServerMessage::Attached { layout, .. } = attached else {
        panic!("expected an attach response");
    };
    let layout = layout.expect("a layout");
    assert!(
        layout.workspaces[0]
            .panes
            .iter()
            .any(|pane| pane.pane_id == panes[1] && pane.floating),
        "a client attaching later finds the pane floating"
    );
}

fn split(
    workspace: Option<usize>,
    target: Option<u32>,
    split_ratio: Option<f64>,
) -> ControlCommand {
    ControlCommand::NewPane {
        command: None,
        argv: None,
        local_cwd: None,
        cwd: None,
        title: None,
        keep_open: false,
        focus: false,
        workspace,
        size: None,
        target,
        split_ratio,
        direction: None,
    }
}

/// Each pane of one workspace in `layout get`, by id: its rect as `(x, y, width, height)` and the
/// split share the report gives it.
fn arrangement(session: &str, workspace: usize) -> Vec<(u64, [u64; 4], Option<f64>)> {
    let report = expect_ok(
        session,
        ControlCommand::LayoutGet {
            workspace: Some(workspace),
        },
    );
    report["workspaces"][0]["panes"]
        .as_array()
        .expect("panes")
        .iter()
        .map(|pane| {
            let rect = &pane["rect"];
            let cell = |key: &str| rect[key].as_u64().expect("a cell count");
            (
                pane["id"].as_u64().expect("an id"),
                [cell("x"), cell("y"), cell("width"), cell("height")],
                pane["split_ratio"].as_f64(),
            )
        })
        .collect()
}

/// `split --target` divides the named pane's tile, not the last one's, and `--split-ratio` gives
/// the new pane its share in the same revision. What a placement cannot honor is refused before
/// anything is spawned.
#[test]
fn a_detached_split_divides_the_named_pane_at_the_requested_share() {
    let server = spawn_listener(headless_settings());
    let session = server.session().to_string();
    let mut panes = Vec::new();
    for _ in 0..2 {
        let data = expect_ok(&session, split(Some(2), None, None));
        panes.push(data["id"].as_u64().expect("spawn reported a pane id") as u32);
    }
    let before = arrangement(&session, 2);
    let rect_of = |arrangement: &[(u64, [u64; 4], Option<f64>)], id: u32| {
        arrangement
            .iter()
            .find(|(pane, ..)| *pane == u64::from(id))
            .map(|(_, rect, _)| *rect)
            .expect("the pane is placed")
    };
    let first_before = rect_of(&before, panes[0]);
    let revision =
        expect_ok(&session, ControlCommand::LayoutGet { workspace: Some(2) })["revision"]
            .as_u64()
            .expect("a revision");

    let new = expect_ok(&session, split(None, Some(panes[0]), Some(0.25)))["id"]
        .as_u64()
        .expect("spawn reported a pane id") as u32;

    let report = expect_ok(&session, ControlCommand::LayoutGet { workspace: Some(2) });
    assert_eq!(
        report["revision"].as_u64(),
        Some(revision + 1),
        "the spawn and its share are one layout change"
    );
    let after = arrangement(&session, 2);
    assert_eq!(
        rect_of(&after, panes[1]),
        rect_of(&before, panes[1]),
        "the pane nobody named keeps its tile"
    );
    let [x, y, w, h] = rect_of(&after, panes[0]);
    let [nx, ny, nw, nh] = rect_of(&after, new);
    let side_by_side = y == ny && h == nh && x + w == nx;
    let stacked = x == nx && w == nw && y + h == ny;
    assert!(
        side_by_side || stacked,
        "the new pane shares the named pane's tile: {after:?}"
    );
    let [bx, by, bw, bh] = first_before;
    let (whole, part) = if side_by_side {
        assert_eq!((x, y, w + nw, h), (bx, by, bw, bh));
        (bw, nw)
    } else {
        assert_eq!((x, y, w, h + nh), (bx, by, bw, bh));
        (bh, nh)
    };
    assert!(
        part.abs_diff(whole / 4) <= 1,
        "the new pane takes a quarter of the tile: {part} of {whole}"
    );
    let share = after
        .iter()
        .find(|(id, ..)| *id == u64::from(new))
        .and_then(|(.., share)| *share)
        .expect("the report gives the new pane its share");
    assert!((share - 0.25).abs() < 1e-6, "share {share}");

    expect_ok(
        &session,
        ControlCommand::LayoutSet {
            workspace: 4,
            layout: Some(rozi::control::ControlLayoutKind::Grid),
            master_ratio: None,
            tidy: false,
            if_revision: None,
        },
    );
    expect_ok(&session, split(Some(4), None, None));
    let count = || {
        expect_ok(&session, ControlCommand::ListPanes)
            .as_array()
            .expect("panes")
            .len()
    };
    let panes_before = count();
    for (case, command, code) in [
        (
            "a target with a workspace",
            split(Some(2), Some(panes[0]), None),
            ControlErrorCode::InvalidArgument,
        ),
        (
            "a missing target",
            split(None, Some(999), None),
            ControlErrorCode::PaneNotFound,
        ),
        (
            "a ratio where the pane would be alone",
            split(Some(6), None, Some(0.4)),
            ControlErrorCode::Unsupported,
        ),
        (
            "a ratio outside Dwindle",
            split(Some(4), None, Some(0.4)),
            ControlErrorCode::Unsupported,
        ),
    ] {
        let response = control(&session, command);
        assert!(!response.ok, "{case} was accepted");
        assert_eq!(response.code, Some(code), "{case}: {:?}", response.error);
    }
    let directed = |workspace, target, way| {
        let mut command = split(workspace, target, None);
        let ControlCommand::NewPane { direction, .. } = &mut command else {
            unreachable!();
        };
        *direction = Some(way);
        command
    };
    for (case, workspace) in [("alone", 6), ("outside Dwindle", 4)] {
        let response = control(
            &session,
            directed(Some(workspace), None, SplitDirection::Down),
        );
        assert_eq!(
            response.code,
            Some(ControlErrorCode::Unsupported),
            "a direction {case}: {:?}",
            response.error
        );
    }
    assert_eq!(count(), panes_before, "a refused split opened nothing");

    // Both ways on the same tile, so its own shape cannot be what decided; and with no target, on
    // the tile a detached split is appended after.
    for target in [Some(panes[1]), None] {
        for way in [SplitDirection::Right, SplitDirection::Down] {
            let before = arrangement(&session, 2);
            let workspace = target.is_none().then_some(2);
            let opened = expect_ok(&session, directed(workspace, target, way))["id"]
                .as_u64()
                .expect("spawn reported a pane id") as u32;
            let after = arrangement(&session, 2);
            let [nx, ny, nw, nh] = rect_of(&after, opened);
            let divided = before
                .iter()
                .find(|(id, rect, _)| rect_of(&after, *id as u32) != *rect)
                .unwrap_or_else(|| panic!("{way:?} of {target:?} divided a tile"));
            if let Some(target) = target {
                assert_eq!(divided.0, u64::from(target));
            }
            let [x, y, w, h] = rect_of(&after, divided.0 as u32);
            match way {
                SplitDirection::Right => assert_eq!((nx, ny, nh), (x + w, y, h)),
                SplitDirection::Down => assert_eq!((nx, ny, nw), (x, y + h, w)),
            }
        }
    }
}

/// `pane close` ends the pane's process and removes it from the layout in one step, with nobody
/// attached to do the layout half.
#[test]
fn a_detached_session_can_close_a_pane_without_any_client() {
    let server = spawn_listener(headless_settings());
    let session = server.session().to_string();
    let mut panes = Vec::new();
    for _ in 0..2 {
        let data = expect_ok(
            &session,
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
        panes.push(data["id"].as_u64().expect("spawn reported a pane id") as u32);
    }

    let closed = expect_ok(
        &session,
        ControlCommand::PaneClose {
            target: panes[0],
            if_revision: None,
        },
    );
    assert_eq!(closed["id"].as_u64(), Some(u64::from(panes[0])));

    let listed = expect_ok(&session, ControlCommand::ListPanes);
    let ids: Vec<u64> = listed
        .as_array()
        .expect("panes")
        .iter()
        .filter_map(|pane| pane["id"].as_u64())
        .collect();
    assert_eq!(
        ids,
        vec![u64::from(panes[1])],
        "the closed pane is gone, not exited"
    );

    let (_client, attached) = attach_client(server.endpoint(), &session, "late client");
    let ServerMessage::Attached {
        layout,
        panes: metas,
        ..
    } = attached
    else {
        panic!("expected an attach response");
    };
    assert!(metas.iter().all(|meta| meta.pane_id != panes[0]));
    let layout = layout.expect("a layout");
    assert!(
        layout
            .workspaces
            .iter()
            .all(|workspace| workspace.panes.iter().all(|pane| pane.pane_id != panes[0]))
    );
    layout.validate().expect("valid");
}

/// The whole feature is for sessions nobody is driving. When somebody *is* driving one, opening a
/// pane means committing a layout revision over their arrangement, and that is the controller's
/// call - the same rule the protocol already applies to a non-controller's `SpawnPane`.
#[test]
fn a_client_holding_layout_control_keeps_a_script_from_reshaping_the_session() {
    let server = spawn_listener(headless_settings());
    let session = server.session().to_string();

    let (controller, attached) = attach_client(server.endpoint(), &session, "controller");
    let ServerMessage::Attached {
        client_id,
        controller: holder,
        ..
    } = attached
    else {
        panic!("expected an attach response");
    };
    assert_eq!(
        holder,
        Some(client_id),
        "the first attacher takes the lease; this test needs it to"
    );

    let refused = control(
        &session,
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
    assert!(!refused.ok, "a controller is driving this session");
    assert_eq!(
        refused.code,
        Some(rozi::control::ControlErrorCode::NotController)
    );
    let error = refused.error.unwrap_or_default();
    assert!(error.contains("layout control"), "{error}");
    assert_eq!(
        expect_ok(&session, ControlCommand::ListPanes)
            .as_array()
            .map(Vec::len),
        Some(0),
        "the refused spawn left no pane behind"
    );

    // Reading and typing never needed the lease; a follower client may already do both.
    expect_ok(&session, ControlCommand::ListPanes);

    // Once the client lets go, the same request is simply allowed.
    drop(controller);
    let deadline = Instant::now() + io_timeout();
    let allowed = loop {
        let response = control(
            &session,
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
        if response.ok || Instant::now() >= deadline {
            break response;
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    assert!(
        allowed.ok,
        "the lease released with the client: {:?}",
        allowed.error
    );
}

/// Requests a session server refuses on purpose reach a script as a refusal that says why, over the
/// real endpoint. Which requests are refused, and the full reasons, are pinned by the server's own
/// unit tests (`every_ui_only_command_is_refused_with_a_reason_rather_than_silently_accepted`,
/// `a_request_carrying_extension_provenance_is_refused_rather_than_trusted`,
/// `an_inherited_pane_id_never_addresses_a_pane_in_the_session_being_targeted`); this proves the
/// refusal survives the trip and that nothing behind it ran.
#[test]
fn refusals_reach_a_script_with_their_reason_and_nothing_runs() {
    let server = spawn_listener(headless_settings());
    let session = server.session().to_string();
    let first = expect_ok(
        &session,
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
    )["id"]
        .as_u64()
        .expect("spawn reported a pane id") as u32;

    // A second pane, so a targetless send is ambiguous and only the inherited id could resolve it.
    expect_ok(
        &session,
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

    let untyped = "this must not be typed anywhere";
    let ui_only =
        |command: ControlCommand| (request(command), &["session server", "client-local"][..]);
    let cases: Vec<(ControlRequest, &[&str])> = vec![
        ui_only(ControlCommand::Focus { target: 1 }),
        ui_only(ControlCommand::SwitchWorkspace { index: 2 }),
        ui_only(ControlCommand::RunAction {
            action: "toggle-float".to_string(),
        }),
        // The CLI attaches extension provenance from the environment. A session server cannot check
        // the fencing token, so it declines to act on the extension's behalf at all.
        (
            ControlRequest {
                extension: Some(ExtensionProvenance {
                    id: "git-tools".to_string(),
                    generation: "a-token-only-a-client-could-mint".to_string(),
                }),
                ..request(ControlCommand::ListPanes)
            },
            &["git-tools"][..],
        ),
        // A script inside pane `first` of another session addressing this one: its inherited
        // `ROZI_PANE` says nothing about this session, which happens to have a pane with that id.
        (
            ControlRequest {
                source_pane: Some(first),
                ..request(ControlCommand::SendText {
                    target: None,
                    text: format!("{untyped}\n"),
                    wait: None,
                    capture: None,
                    scale: None,
                })
            },
            &["--target"][..],
        ),
    ];
    for (request, reasons) in cases {
        let command = request.command.clone();
        let response = run_session_control(&session, request).expect("the session answered");
        assert!(!response.ok, "{command:?} must be refused");
        let error = response.error.unwrap_or_default();
        assert!(
            reasons.iter().any(|reason| error.contains(reason)),
            "{command:?} was refused without saying why ({reasons:?}): {error}"
        );
    }

    // The same command without provenance is ordinary and works.
    expect_ok(&session, ControlCommand::ListPanes);
    // And the refused send typed nothing.
    let text = expect_ok(
        &session,
        ControlCommand::CapturePane {
            target: Some(first),
            scrollback: Some(rozi::control::CaptureScrollback::Named(
                rozi::control::CaptureScrollbackNamed::Full,
            )),
            render: CaptureRender::Text,
            scale: None,
            wait: None,
            image_pixels: false,
        },
    )["text"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert!(
        !text.contains(untyped),
        "the refused command still reached a pane:\n{text}"
    );
}

#[test]
fn a_command_with_no_target_names_the_panes_it_could_have_meant() {
    let server = spawn_listener(headless_settings());
    let session = server.session().to_string();

    // No panes at all: the caller is told the session is empty, not that a pane is missing.
    let empty = control(
        &session,
        ControlCommand::SendText {
            target: None,
            text: "x".to_string(),
            wait: None,
            capture: None,
            scale: None,
        },
    );
    assert!(!empty.ok);
    assert!(
        empty.error.unwrap_or_default().contains("has no panes"),
        "an empty session must say it is empty"
    );

    // One pane is unambiguous, so no target is needed.
    let first = expect_ok(
        &session,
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
    )["id"]
        .as_u64()
        .expect("first spawn reported a pane id") as u32;
    expect_ok(
        &session,
        ControlCommand::CapturePane {
            target: None,
            scrollback: None,
            render: CaptureRender::Text,
            scale: None,
            wait: None,
            image_pixels: false,
        },
    );

    // A second pane makes it ambiguous, and there is no focus to break the tie.
    let second = expect_ok(
        &session,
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
    )["id"]
        .as_u64()
        .expect("second spawn reported a pane id") as u32;
    assert_ne!(first, second, "a headless spawn must mint a fresh pane id");

    let ambiguous = control(
        &session,
        ControlCommand::CapturePane {
            target: None,
            scrollback: None,
            render: CaptureRender::Text,
            scale: None,
            wait: None,
            image_pixels: false,
        },
    );
    assert!(!ambiguous.ok);
    let error = ambiguous.error.unwrap_or_default();
    assert!(error.contains("--target"), "{error}");
    assert!(
        error.contains(&first.to_string()) && error.contains(&second.to_string()),
        "the error must list the ids to choose from: {error}"
    );
}

fn pane_wait(text: Option<&str>, settle_ms: Option<u64>, timeout_ms: u64) -> Option<PaneWait> {
    Some(PaneWait {
        text: text.map(str::to_string),
        settle_ms,
        timeout_ms,
    })
}

fn send_keys_waiting(pane: u32, keys: &[&str], wait: Option<PaneWait>) -> ControlCommand {
    ControlCommand::SendKeys {
        target: Some(pane),
        keys: keys.iter().map(|key| key.to_string()).collect(),
        literal: false,
        wait,
        capture: Some(CaptureRender::Text),
        scale: None,
    }
}

fn captured_text(response: &ControlResponse) -> String {
    response
        .data
        .as_ref()
        .and_then(|data| data["text"].as_str())
        .unwrap_or_default()
        .to_string()
}

/// The pattern the waits replace is send, sleep, capture - which reads the screen before a slow
/// program has answered. A send that waits answers with the program's output instead, in one
/// request, and only with output that came after its input. The wait semantics themselves are
/// unit-tested in `capture_waits`; this proves they hold over the real endpoint and PTY.
#[test]
fn a_send_that_waits_answers_with_output_that_came_after_its_input() {
    let server = spawn_listener(headless_settings());
    let session = server.session().to_string();
    let spawned = expect_ok(
        &session,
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
    let pane = spawned["id"].as_u64().expect("spawn reported a pane id") as u32;
    let timeout_ms = u64::try_from(io_timeout().as_millis()).unwrap();

    // The marker only exists once the shell has evaluated it: the echoed command line reads
    // `$((40+2))`, never `42`, so only output produced after the delay can satisfy the wait.
    let waited = control(
        &session,
        send_keys_waiting(
            pane,
            &["sleep 0.15; echo waited-$((40+2))", "Enter"],
            pane_wait(Some("waited-42"), None, timeout_ms),
        ),
    );
    assert!(waited.ok, "{waited:?}");
    assert!(captured_text(&waited).contains("waited-42"), "{waited:?}");

    // What was already on screen does not satisfy a send's wait, so this one runs out its clock
    // and says so, carrying the screen it gave up on. The command is a builtin in every shell, so
    // PowerShell never hands its console to a native `true.exe` and back just before the `exit`
    // below; once, on Windows CI, that `exit` then arrived as `exitm` with no Enter.
    let stale = control(
        &session,
        send_keys_waiting(
            pane,
            &["cd .", "Enter"],
            pane_wait(Some("waited-42"), None, 150),
        ),
    );
    assert_eq!(stale.code, Some(ControlErrorCode::Timeout), "{stale:?}");
    assert!(captured_text(&stale).contains("waited-42"), "{stale:?}");

    // A capture's wait takes the screen as it is, so the same text answers it at once.
    let started = Instant::now();
    let present = control(
        &session,
        ControlCommand::CapturePane {
            target: Some(pane),
            scrollback: None,
            render: CaptureRender::Text,
            scale: None,
            image_pixels: false,
            wait: pane_wait(Some("waited-42"), None, timeout_ms),
        },
    );
    assert!(present.ok, "{present:?}");
    assert!(started.elapsed() < Duration::from_secs(1));

    let settled = control(
        &session,
        ControlCommand::CapturePane {
            target: Some(pane),
            scrollback: None,
            render: CaptureRender::Text,
            scale: None,
            image_pixels: false,
            wait: pane_wait(None, Some(100), timeout_ms),
        },
    );
    assert!(settled.ok, "{settled:?}");

    // A program that exits ends the wait rather than leaving it to its deadline.
    let started = Instant::now();
    let exited = control(
        &session,
        send_keys_waiting(
            pane,
            &["exit", "Enter"],
            pane_wait(Some("never-printed"), None, timeout_ms),
        ),
    );
    assert_eq!(
        exited.code,
        Some(ControlErrorCode::PaneNotRunning),
        "{exited:?}"
    );
    assert!(started.elapsed() < io_timeout());
}

/// Open a pane in `session` and read back the pane id and server instance it was told, exactly as
/// a hook running inside it would see them.
///
/// Unix-only: the pane prints its environment with a POSIX shell line, which the cmd or PowerShell
/// launch shell on Windows does not run. Which instance a pane is told is covered on every platform
/// by the server's unit tests.
#[cfg(unix)]
fn pane_identity(session: &str) -> (u32, rozi::session::protocol::SessionInstanceId) {
    let pane = expect_ok(
        session,
        ControlCommand::NewPane {
            command: Some(
                "printf 'env:%s:%s:%s:\\n' \"$ROZI\" \"$ROZI_PANE\" \"$ROZI_SESSION_INSTANCE\""
                    .to_string(),
            ),
            argv: None,
            local_cwd: None,
            cwd: None,
            title: None,
            keep_open: true,
            focus: false,
            workspace: None,
            size: None,
            target: None,
            split_ratio: None,
            direction: None,
        },
    )["id"]
        .as_u64()
        .expect("spawn reported a pane id") as u32;
    let text = capture_until(session, pane, |text| {
        text.lines().any(|line| line.starts_with("env:1:"))
    });
    let line = text
        .lines()
        .find(|line| line.starts_with("env:1:"))
        .expect("the pane printed its environment");
    let fields: Vec<&str> = line.split(':').collect();
    assert_eq!(fields[2], pane.to_string(), "{line}");
    let instance = rozi::session::protocol::SessionInstanceId::from_env_value(fields[3])
        .expect("a shared pane is told its server instance");
    (pane, instance)
}

/// A pane with no UI to name - remote, restored, or spawned headlessly - reports its agent to the
/// server it runs in. It knows that server only by the `ROZI_SESSION_INSTANCE` it was given, so
/// this proves the whole chain: the pane is told its instance and id, discovery finds the server
/// that answers to that instance, and the server judges the report only for its own pane.
#[cfg(unix)]
#[test]
fn a_pane_with_no_ui_finds_its_own_server_and_reports_its_agent_there() {
    let server = spawn_listener(headless_settings());
    let session = server.session().to_string();
    let (pane, instance) = pane_identity(&session);

    assert_instance_session(&instance, &session);

    let report = |source| ControlRequest {
        source_session: Some(source),
        ..request(ControlCommand::AgentReport {
            response: None,
            target: Some(pane),
            agent: "claude".into(),
            integration: "hook-e2e".into(),
            state: rozi::session::protocol::AgentState::Blocked,
            reason: Some("Permission required".into()),
            native_session: Some("native-e2e".into()),
            unless_quiet: None,
            ended: false,
            seq: 1,
        })
    };
    let stranger = rozi::session::protocol::SessionInstanceId::from_env_value("not-this-server")
        .expect("non-empty instance");
    let refused = run_session_control(&session, report(stranger))
        .expect_err("a report from another server's pane is refused");
    assert!(
        refused.to_string().starts_with("instance-mismatch"),
        "{refused}"
    );

    // The pane runs `printf`, not Claude, so its own server judges the report against that pane
    // and declines it: an integration may only speak for an agent detection has seen there. That
    // answer can only come from the right server looking at the right pane.
    let judged = run_session_control(&session, report(instance)).expect("server answered");
    assert!(!judged.ok);
    let reason = judged.error.unwrap_or_default();
    assert!(
        reason.contains(&format!("not the currently detected agent in pane {pane}")),
        "{reason}"
    );
}

/// The instance a server names in its discovery reply: what a pane of it is told.
fn server_instance(
    server: &crate::common::ListenerGuard,
) -> rozi::session::protocol::SessionInstanceId {
    let mut stream =
        rozi::platform::ipc::IpcConnection::connect(server.endpoint()).expect("connect");
    stream
        .set_read_timeout(Some(io_timeout()))
        .expect("read timeout");
    rozi::session::protocol::write_frame(
        &mut stream,
        &rozi::session::protocol::ClientMessage::Query {
            capabilities: None,
            session: server.session().to_string(),
            protocol_version: rozi::session::protocol::PROTOCOL_VERSION,
            min_protocol_version: rozi::session::protocol::MIN_SUPPORTED_PROTOCOL,
        },
    )
    .expect("send query");
    match rozi::session::protocol::read_frame::<_, ServerMessage>(&mut stream).expect("answer") {
        ServerMessage::SessionInfo {
            instance: Some(instance),
            ..
        } => instance,
        other => panic!("expected a session info naming its instance, got {other:?}"),
    }
}

/// Discovery has a short production deadline. A loaded runner may miss one probe, so wait
/// for the expected semantic result within the harness deadline, without accepting a wrong server.
fn assert_instance_session(instance: &rozi::session::protocol::SessionInstanceId, session: &str) {
    let deadline = Instant::now() + io_timeout();
    loop {
        let lookup =
            rozi::session::discovery::session_with_instance(instance).expect("discovery ran");
        match lookup {
            InstanceLookup::Found(found) => {
                assert_eq!(found, session);
                return;
            }
            missing => assert!(
                Instant::now() < deadline,
                "instance not discovered: {missing:?}"
            ),
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Several sessions run at once. Each instance must lead to its own server, never to whichever
/// answered first - a pane id alone is the same in every one of them.
#[test]
fn each_instance_finds_its_own_server_among_several() {
    let servers: Vec<_> = (0..3)
        .map(|_| spawn_listener(headless_settings()))
        .collect();
    for server in &servers {
        assert_instance_session(&server_instance(server), server.session());
    }
}

/// A server from before instances were reported answers discovery without one. It may be the
/// pane's own server, so it is named rather than silently skipped - and never picked.
#[test]
fn a_server_that_does_not_name_its_instance_is_reported_and_never_chosen() {
    rozi::test_support::isolate_user_dirs();
    let session = crate::common::unique_session_name();
    let (listener, endpoint) =
        rozi::session::server::bind_session_socket(&session).expect("bind stand-in server");
    listener.set_nonblocking(true).expect("non-blocking accept");
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let answering = {
        let session = session.clone();
        let stop = stop.clone();
        std::thread::spawn(move || {
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let Ok(mut stream) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
                if rozi::session::protocol::read_frame::<_, rozi::session::protocol::ClientMessage>(
                    &mut stream,
                )
                .is_ok()
                {
                    let _ = rozi::session::protocol::write_frame(
                        &mut stream,
                        &ServerMessage::SessionInfo {
                            person_idle_ms: None,
                            looked_at: Vec::new(),
                            terminal_engine: None,
                            projects: Vec::new(),
                            capabilities: None,
                            agents: Vec::new(),
                            session: session.clone(),
                            panes: 1,
                            clients: 0,
                            has_layout: false,
                            effective_protocol: rozi::session::protocol::PROTOCOL_VERSION,
                            origin: Default::default(),
                            instance: None,
                            rozi_version: None,
                        },
                    );
                }
            }
        })
    };

    let wanted =
        rozi::session::protocol::SessionInstanceId::from_env_value("pane-of-an-old-server")
            .expect("non-empty instance");
    let lookup = rozi::session::discovery::session_with_instance(&wanted).expect("discovery ran");
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    answering.join().expect("stand-in server thread");
    endpoint.remove_stale();

    let InstanceLookup::NotFound { unidentified, .. } = lookup else {
        panic!("an unidentified server must never be chosen: {lookup:?}");
    };
    assert!(unidentified.contains(&session), "{unidentified:?}");
}

/// A server left running across an update refuses to talk at all. It may be the pane's own, so it
/// is named as such rather than the pane being told its server is gone, and never picked.
#[test]
fn a_server_on_another_version_is_reported_and_never_chosen() {
    rozi::test_support::isolate_user_dirs();
    let session = crate::common::unique_session_name();
    let (listener, endpoint) =
        rozi::session::server::bind_session_socket(&session).expect("bind stand-in server");
    listener.set_nonblocking(true).expect("non-blocking accept");
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let answering = {
        let stop = stop.clone();
        std::thread::spawn(move || {
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let Ok(mut stream) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
                if rozi::session::protocol::read_frame::<_, rozi::session::protocol::ClientMessage>(
                    &mut stream,
                )
                .is_ok()
                {
                    let _ = rozi::session::protocol::write_frame(
                        &mut stream,
                        &ServerMessage::Error {
                            code: "protocol-mismatch".to_string(),
                            message: "speaks another version".to_string(),
                            peer: None,
                        },
                    );
                }
            }
        })
    };

    let wanted = rozi::session::protocol::SessionInstanceId::from_env_value("pane-of-an-old-build")
        .expect("non-empty instance");
    let lookup = rozi::session::discovery::session_with_instance(&wanted).expect("discovery ran");
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    answering.join().expect("stand-in server thread");
    endpoint.remove_stale();

    let InstanceLookup::NotFound {
        unidentified,
        other_versions,
    } = lookup
    else {
        panic!("a server on another version must never be chosen: {lookup:?}");
    };
    assert!(other_versions.contains(&session), "{other_versions:?}");
    assert!(!unidentified.contains(&session), "{unidentified:?}");
}

/// Real PTY mouse-reporting e2e: click, drag path, and scroll count arrive in order with the
/// right SGR bytes; a drag under DEC 1000 is refused and writes nothing; attached
/// `ClientMessage::SendMouse` round-trips through the real server to the same PTY.
#[test]
#[cfg(unix)]
fn send_mouse_encodes_gestures_on_the_server_and_refuses_unsupported_modes() {
    let server = spawn_listener(headless_settings());
    let session = server.session().to_string();
    let script = concat!(
        "import os, sys, tty, termios\n",
        "fd = sys.stdin.fileno()\n",
        "old = termios.tcgetattr(fd)\n",
        "tty.setraw(fd)\n",
        "try:\n",
        "    sys.stdout.write('\\x1b[?1002h\\x1b[?1006hREADY-1002\\r\\n')\n",
        "    sys.stdout.flush()\n",
        "    buf = ''\n",
        "    while True:\n",
        "        chunk = os.read(fd, 64).decode('latin1')\n",
        "        if not chunk:\n",
        "            break\n",
        "        if '!' in chunk:\n",
        "            sys.stdout.write('\\x1b[?1002l\\x1b[?1000hREADY-1000\\r\\n')\n",
        "            sys.stdout.flush()\n",
        "            chunk = chunk.replace('!', '')\n",
        "        buf += chunk\n",
        "        while '\\x1b[<' in buf:\n",
        "            idx = buf.find('\\x1b[<')\n",
        "            rest = buf[idx + 3:]\n",
        "            end = next((i for i, c in enumerate(rest) if c in 'Mm'), None)\n",
        "            if end is None:\n",
        "                break\n",
        "            seq = rest[:end + 1]\n",
        "            buf = rest[end + 1:]\n",
        "            sys.stdout.write(f'EV:{seq}\\r\\n')\n",
        "            sys.stdout.flush()\n",
        "finally:\n",
        "    termios.tcsetattr(fd, termios.TCSADRAIN, old)\n",
    );
    let spawned = expect_ok(
        &session,
        ControlCommand::NewPane {
            command: None,
            argv: Some(vec![
                "python3".into(),
                "-u".into(),
                "-c".into(),
                script.into(),
            ]),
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
    let pane = spawned["id"].as_u64().expect("spawn reported a pane id") as u32;
    let timeout_ms = u64::try_from(io_timeout().as_millis()).unwrap();
    capture_until(&session, pane, |text| text.contains("READY-1002"));

    // Click at (4, 2) -> 1-based SGR (5, 3) Down then Up.
    let click = control(
        &session,
        ControlCommand::SendMouse {
            target: Some(pane),
            action: MouseAction::Click {
                position: MousePoint { x: 4, y: 2 },
                button: MouseButton::Left,
                count: 1,
                modifiers: MouseModifiers::default(),
            },
            wait: pane_wait(Some("EV:0;5;3m"), None, timeout_ms),
            capture: Some(CaptureRender::Text),
            scale: None,
        },
    );
    assert!(click.ok, "{click:?}");
    let click_text = captured_text(&click);
    let press_pos = click_text.find("EV:0;5;3M").expect("click press");
    let release_pos = click_text.find("EV:0;5;3m").expect("click release");
    assert!(press_pos < release_pos, "{click_text}");

    // Drag (1, 1) -> (3, 2) -> Down(2,2), Drag(3,3), Drag(4,3), Up(4,3).
    let drag = control(
        &session,
        ControlCommand::SendMouse {
            target: Some(pane),
            action: MouseAction::Drag {
                from: MousePoint { x: 1, y: 1 },
                to: MousePoint { x: 3, y: 2 },
                button: MouseButton::Left,
                modifiers: MouseModifiers::default(),
            },
            wait: pane_wait(Some("EV:0;4;3m"), None, timeout_ms),
            capture: Some(CaptureRender::Text),
            scale: None,
        },
    );
    assert!(drag.ok, "{drag:?}");
    let drag_text = captured_text(&drag);
    let seq = ["EV:0;2;2M", "EV:32;3;3M", "EV:32;4;3M", "EV:0;4;3m"];
    let mut cursor = 0;
    for expected in seq {
        let offset = drag_text[cursor..]
            .find(expected)
            .unwrap_or_else(|| panic!("missing `{expected}` in order:\n{drag_text}"));
        cursor += offset + expected.len();
    }

    // Scroll up 3 ticks at (5, 3) -> three EV:64;6;4M reports.
    let scroll = control(
        &session,
        ControlCommand::SendMouse {
            target: Some(pane),
            action: MouseAction::Scroll {
                position: MousePoint { x: 5, y: 3 },
                direction: MouseScrollDirection::Up,
                count: 3,
                modifiers: MouseModifiers::default(),
            },
            wait: pane_wait(Some("EV:64;6;4M"), None, timeout_ms),
            capture: Some(CaptureRender::Text),
            scale: None,
        },
    );
    assert!(scroll.ok, "{scroll:?}");
    let scroll_text = capture_until(&session, pane, |text| {
        text.matches("EV:64;6;4M").count() == 3
    });
    assert_eq!(
        scroll_text.matches("EV:64;6;4M").count(),
        3,
        "{scroll_text}"
    );

    // Switch PTY app to DEC 1000 (Normal tracking: presses/releases/wheel, no drags).
    let switched = control(
        &session,
        ControlCommand::SendText {
            target: Some(pane),
            text: "!".into(),
            wait: pane_wait(Some("READY-1000"), None, timeout_ms),
            capture: None,
            scale: None,
        },
    );
    assert!(switched.ok, "{switched:?}");

    // Drag under DEC 1000 must be refused and write zero bytes.
    let refused = control(
        &session,
        ControlCommand::SendMouse {
            target: Some(pane),
            action: MouseAction::Drag {
                from: MousePoint { x: 1, y: 1 },
                to: MousePoint { x: 3, y: 2 },
                button: MouseButton::Left,
                modifiers: MouseModifiers::default(),
            },
            wait: None,
            capture: None,
            scale: None,
        },
    );
    assert!(!refused.ok, "drag under DEC 1000 must be refused");
    assert_eq!(refused.code, Some(ControlErrorCode::Unsupported));
    assert!(
        refused.error.as_deref().unwrap_or("").contains("DEC 1000"),
        "{refused:?}"
    );

    // Attached client path: round-trip `ClientMessage::SendMouse` -> `ServerMessage::SendMouseResult`
    // against the live server (negotiating current capabilities) and verify no stray bytes from the
    // refused drag preceded the click.
    let mut client = crate::common::TestConnection::connect(server.endpoint());
    let mut attach = crate::common::attach_message(&session, "mouse-client");
    if let rozi::session::protocol::ClientMessage::Attach { capabilities, .. } = &mut attach {
        *capabilities = Some(rozi::session::protocol::Capabilities::current());
    }
    client.write_control(&attach);
    let mut attached = None;
    crate::common::read_until(&mut client, |frame| {
        if let rozi::session::protocol::Frame::Control(message @ ServerMessage::Attached { .. }) =
            frame
        {
            attached = Some(message.clone());
            true
        } else {
            false
        }
    });
    let ServerMessage::Attached { panes, .. } = attached.expect("attached response") else {
        unreachable!();
    };
    let generation = panes
        .iter()
        .find(|meta| meta.pane_id == pane)
        .expect("pane metadata")
        .generation;
    client.write_control(&rozi::session::protocol::ClientMessage::SendMouse {
        request_id: 99,
        pane_id: pane,
        local: false,
        generation,
        action: MouseAction::Click {
            position: MousePoint { x: 7, y: 4 },
            button: MouseButton::Left,
            count: 1,
            modifiers: MouseModifiers::default(),
        },
        mark: true,
    });
    let mut got_result = None;
    crate::common::read_until(&mut client, |frame| {
        if let rozi::session::protocol::Frame::Control(ServerMessage::SendMouseResult {
            request_id: 99,
            response,
        }) = frame
        {
            got_result = Some(response.clone());
            true
        } else {
            false
        }
    });
    let result = got_result.expect("server answered ClientMessage::SendMouse");
    assert!(result.ok, "{result:?}");

    let after = capture_until(&session, pane, |text| text.contains("EV:0;8;5m"));
    let ready_idx = after.find("READY-1000").expect("READY-1000 marker");
    let click_idx = after[ready_idx..]
        .find("EV:0;8;5M")
        .expect("attached click press");
    let between = after[ready_idx + "READY-1000".len()..ready_idx + click_idx].trim();
    assert!(
        between.is_empty(),
        "refused drag must write nothing; saw `{between}` in:\n{after}"
    );
}
