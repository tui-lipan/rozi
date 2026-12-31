use super::*;
use crate::session::headless::SessionControlConnection;
use std::sync::atomic::{AtomicU32, Ordering};

struct LiveServer {
    name: String,
    endpoint: IpcEndpoint,
    worker: Option<std::thread::JoinHandle<io::Result<()>>>,
}

impl LiveServer {
    fn start() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let name = format!(
            "wc-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let (listener, endpoint) = bind_session_socket(&name).unwrap();
        let thread_endpoint = endpoint.clone();
        let thread_name = name.clone();
        let worker = std::thread::spawn(move || {
            crate::test_support::isolate_user_dirs();
            let mut server = SessionServer::new_named_with_settings(
                thread_name,
                ServerSettings {
                    resurrect: false,
                    ..Default::default()
                },
            );
            server.endpoint = Some(thread_endpoint);
            server.run_listener(listener)
        });
        Self {
            name,
            endpoint,
            worker: Some(worker),
        }
    }

    fn connect(&self) -> IpcConnection {
        let stream = self.endpoint.connect().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream
    }
}

impl Drop for LiveServer {
    fn drop(&mut self) {
        shutdown_named_session(&self.name).unwrap();
        self.worker.take().unwrap().join().unwrap().unwrap();
    }
}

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

fn read_until(
    stream: &mut IpcConnection,
    accept: impl Fn(&ServerMessage) -> bool,
) -> ServerMessage {
    for _ in 0..32 {
        let message = protocol::read_frame::<_, ServerMessage>(stream).unwrap();
        if accept(&message) {
            return message;
        }
    }
    panic!("expected reply did not arrive");
}

#[test]
fn unknown_headless_command_gets_typed_error_and_server_keeps_serving() {
    let server = LiveServer::start();
    let mut stream = server.connect();
    let mut message = serde_json::to_value(ClientMessage::SessionControl {
        session: server.name.clone(),
        protocol_version: PROTOCOL_VERSION,
        min_protocol_version: protocol::MIN_SUPPORTED_PROTOCOL,
        capabilities: Some(Capabilities::current()),
        request: request(ControlCommand::ListPanes),
    })
    .unwrap();
    message["request"]["cmd"] = "future-command".into();
    message["request"]["future-data"] = serde_json::json!({"nested": [1,2]});
    protocol::write_frame(&mut stream, &message).unwrap();
    let ServerMessage::SessionControlResult { response, .. } =
        protocol::read_frame::<_, ServerMessage>(&mut stream).unwrap()
    else {
        panic!("expected typed result")
    };
    assert!(!response.ok);
    assert_eq!(response.code, Some(ControlErrorCode::Unsupported));
    assert_eq!(
        response.error.as_deref(),
        Some(control::unsupported_command_reason(true))
    );
    let response = crate::session::headless::run_session_control(
        &server.name,
        request(ControlCommand::ListPanes),
    )
    .unwrap();
    assert!(response.ok);
}

#[test]
fn unknown_attached_control_keeps_the_same_connection_open() {
    let server = LiveServer::start();
    let mut stream = server.connect();
    protocol::write_frame(
        &mut stream,
        &ClientMessage::Attach {
            session: server.name.clone(),
            protocol_version: PROTOCOL_VERSION,
            min_protocol_version: protocol::MIN_SUPPORTED_PROTOCOL,
            capabilities: Some(Capabilities::current()),
            label: "compat-test".into(),
            read_only: false,
            shares_filesystem: true,
            expected_server_nonce: None,
            handoff_token: None,
            window: None,
        },
    )
    .unwrap();
    read_until(&mut stream, |message| {
        matches!(message, ServerMessage::Attached { .. })
    });
    let mut message = serde_json::to_value(ClientMessage::AttachedControl {
        request_id: 42,
        request: request(ControlCommand::ActionsList),
    })
    .unwrap();
    message["request"]["cmd"] = "future-command".into();
    protocol::write_frame(&mut stream, &message).unwrap();
    let ServerMessage::AttachedControlResult { response, .. } =
        read_until(&mut stream, |message| {
            matches!(
                message,
                ServerMessage::AttachedControlResult { request_id: 42, .. }
            )
        })
    else {
        unreachable!()
    };
    assert_eq!(response.code, Some(ControlErrorCode::Unsupported));
    assert_eq!(
        response.error.as_deref(),
        Some(control::unsupported_command_reason(true))
    );
    protocol::write_frame(
        &mut stream,
        &ClientMessage::AttachedControl {
            request_id: 43,
            request: request(ControlCommand::ActionsList),
        },
    )
    .unwrap();
    let ServerMessage::AttachedControlResult { response, .. } =
        read_until(&mut stream, |message| {
            matches!(
                message,
                ServerMessage::AttachedControlResult { request_id: 43, .. }
            )
        })
    else {
        unreachable!()
    };
    assert!(response.ok);
    drop(stream);
}

#[test]
fn headless_capability_probe_refuses_a_missing_feature_before_sending() {
    let server = LiveServer::start();
    let mut connection =
        SessionControlConnection::with_capabilities(&server.name, Capabilities::default()).unwrap();
    let error = connection
        .require_capability(protocol::Capability::RuntimeMetrics)
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("needs this session on rozi ≥ 0.0.44")
    );
    assert!(
        error
            .to_string()
            .contains(concat!("session runs rozi ", env!("CARGO_PKG_VERSION")))
    );
    assert!(!connection.supports(protocol::Capability::RuntimeMetrics));
    let refused = connection
        .run(request(ControlCommand::AgentRequests { direction: None }))
        .unwrap_err();
    assert!(
        refused.to_string().contains("missing agent-requests"),
        "{refused}"
    );
    assert!(
        connection
            .run(request(ControlCommand::ListPanes))
            .unwrap()
            .ok
    );
    let mut connection = SessionControlConnection::new(&server.name).unwrap();
    connection
        .require_capability(protocol::Capability::RuntimeMetrics)
        .unwrap();
    assert!(connection.supports(protocol::Capability::RuntimeMetrics));
    // The byte-proxy preflight uses the same Query decoder and refusal helper.
    let mut stream = server.connect();
    crate::session::headless::require_session_capability_over(
        &server.name,
        &mut stream,
        protocol::Capability::RuntimeMetrics,
    )
    .unwrap();
}

#[test]
fn linked_sets_share_only_references_and_only_the_owner_can_overwrite_them() {
    let server = LiveServer::start();
    let link = control::LinkedPaneRef {
        session_instance: protocol::SessionInstanceId::for_test("another-session"),
        pane_id: 3,
        generation: 4,
        launch: 9,
    };
    let save = |links| {
        request(ControlCommand::Linked {
            operation: LinkedAction::Save {
                name: "work".into(),
                links: Some(links),
            },
        })
    };
    let headless = |req| crate::session::headless::run_session_control(&server.name, req).unwrap();
    let mut old =
        SessionControlConnection::with_capabilities(&server.name, Capabilities::default()).unwrap();
    assert!(
        old.run(save(vec![link.clone()]))
            .unwrap_err()
            .to_string()
            .contains("missing linked-workspaces")
    );
    assert!(headless(save(vec![link.clone()])).ok);
    // Duplicate references fail before changing the previously saved set.
    assert_eq!(
        headless(save(vec![link.clone(), link.clone()])).code,
        Some(ControlErrorCode::InvalidArgument)
    );
    let mut stream = server.connect();
    protocol::write_frame(
        &mut stream,
        &ClientMessage::Attach {
            session: server.name.clone(),
            protocol_version: PROTOCOL_VERSION,
            min_protocol_version: protocol::MIN_SUPPORTED_PROTOCOL,
            capabilities: Some(Capabilities::current()),
            label: "viewer".into(),
            read_only: true,
            shares_filesystem: true,
            expected_server_nonce: None,
            handoff_token: None,
            window: None,
        },
    )
    .unwrap();
    read_until(&mut stream, |m| matches!(m, ServerMessage::Attached { .. }));
    let mut viewer = |request_id, operation| {
        protocol::write_frame(
            &mut stream,
            &ClientMessage::AttachedControl {
                request_id,
                request: request(ControlCommand::Linked { operation }),
            },
        )
        .unwrap();
        let ServerMessage::AttachedControlResult { response, .. } = read_until(
            &mut stream,
            |m| matches!(m, ServerMessage::AttachedControlResult { request_id: n, .. } if *n == request_id),
        ) else {
            unreachable!()
        };
        response
    };
    let delete = LinkedAction::Delete {
        name: "work".into(),
    };
    assert!(matches!(
        viewer(1, delete.clone()).code,
        Some(ControlErrorCode::ReadOnly | ControlErrorCode::NotPermitted)
    ));
    let loaded = viewer(
        2,
        LinkedAction::Load {
            name: "work".into(),
        },
    );
    assert_eq!(loaded.data, Some(serde_json::json!({"links":[link]})));
    assert!(headless(request(ControlCommand::Linked { operation: delete })).ok);
    assert_eq!(
        viewer(3, LinkedAction::Saved).data,
        Some(serde_json::json!({"names":[],"links":[]}))
    );
}

#[test]
fn live_transfer_rolls_back_a_refusal_and_seeds_an_attached_destination() {
    use crate::control::{PaneWait, TransferResult};
    use crate::session::headless::run_session_control;

    // A concurrent test's fork can inherit the refusal's transfer lock until exec,
    // making the immediately following move spuriously conflict.
    if std::env::var_os("ROZI_TRANSFER_TEST_CHILD").is_none() {
        let name = std::any::type_name_of_val(
            &live_transfer_rolls_back_a_refusal_and_seeds_an_attached_destination,
        );
        let (_, test) = name.split_once("::").unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test, "--nocapture"])
            .env("ROZI_TRANSFER_TEST_CHILD", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success()
                && String::from_utf8_lossy(&output.stdout).contains("transfer complete"),
            "{output:?}"
        );
        return;
    }

    let source = LiveServer::start();
    let destination = LiveServer::start();
    let run =
        |server: &LiveServer, command| run_session_control(&server.name, request(command)).unwrap();
    let spawned = run(
        &source,
        ControlCommand::NewPane {
            command: None,
            argv: Some(vec![
                "/bin/sh".into(),
                "-c".into(),
                "printf 'before-move\\n'; read -r line; printf 'after-%s\\n' \"$line\"; read -r line".into(),
            ]),
            local_cwd: None,
            cwd: None,
            title: Some("worker".into()),
            keep_open: false,
            focus: false,
            workspace: None,
            size: None,
            target: None,
            split_ratio: None,
            direction: None,
        },
    );
    assert!(spawned.ok, "{spawned:?}");
    let target: NewPaneAccepted = serde_json::from_value(spawned.data.unwrap()).unwrap();
    let wait = |text: &str| {
        Some(PaneWait {
            text: Some(text.into()),
            timeout_ms: 5000,
            settle_ms: None,
        })
    };
    let screen = run(
        &source,
        ControlCommand::CapturePane {
            target: Some(target.id),
            wait: wait("before-move"),
            render: CaptureRender::Text,
            scrollback: None,
            image_pixels: false,
            scale: None,
        },
    );
    assert!(screen.ok, "{screen:?}");

    let mut stream = destination.connect();
    protocol::write_frame(
        &mut stream,
        &protocol::attach_message(&destination.name, "watcher", false, true),
    )
    .unwrap();
    read_until(&mut stream, |message| {
        matches!(message, ServerMessage::Attached { .. })
    });
    let lock = |stream: &mut IpcConnection, locked| {
        protocol::write_frame(stream, &ClientMessage::SetInputLock { locked }).unwrap();
        read_until(stream, |message| {
            matches!(
                message, ServerMessage::ClientsChanged { input_locked, .. } if *input_locked == locked
            )
        });
    };
    let transfer = |reference| ControlCommand::TransferPane {
        target: target.id,
        session: destination.name.clone(),
        workspace: 4,
        reference,
    };
    let mut stale: control::LinkedPaneRef = serde_json::from_value(
        run(&source, ControlCommand::ListPanes).data.unwrap()[0]["link"].clone(),
    )
    .unwrap();
    stale.launch += 1;
    assert_eq!(
        run(&source, transfer(Some(stale))).code,
        Some(ControlErrorCode::StaleReference),
    );
    lock(&mut stream, true);
    assert_eq!(
        run(&source, transfer(None)).code,
        Some(ControlErrorCode::InputLocked)
    );
    lock(&mut stream, false);
    let response = run(&source, transfer(None));
    assert!(response.ok, "{response:?}");
    let moved: TransferResult = serde_json::from_value(response.data.unwrap()).unwrap();
    assert_eq!(moved.workspace, 4);
    assert_eq!(
        run(&source, ControlCommand::ListPanes).data,
        Some(serde_json::json!([]))
    );
    drop(source);

    let mut metadata = false;
    let mut layout = false;
    let mut bytes = Vec::new();
    let mut decoder = protocol::FrameDecoder::default();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !String::from_utf8_lossy(&bytes).contains("before-move") {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for the transferred screen"
        );
        if let Some(frame) = decoder.next_frame::<ServerMessage>().unwrap() {
            match frame {
                Frame::Control(ServerMessage::PaneMetadata { meta, .. }) => {
                    assert_eq!(meta.pane_id, moved.pane.pane_id);
                    assert_eq!(meta.generation, moved.pane.generation);
                    assert_eq!(meta.title.as_deref(), Some("worker"));
                    metadata = true;
                }
                Frame::Control(ServerMessage::LayoutCommitted { layout: doc, .. }) => {
                    assert!(metadata);
                    assert!(doc.workspaces.iter().any(|ws| {
                        ws.index == 3
                            && ws
                                .panes
                                .iter()
                                .any(|pane| pane.pane_id == moved.pane.pane_id)
                    }));
                    layout = true;
                }
                Frame::PaneOutput { bytes: chunk, .. } => {
                    assert!(layout);
                    bytes.extend(chunk);
                }
                _ => {}
            }
        } else {
            assert!(matches!(
                decoder.read_from_status(&mut stream).unwrap(),
                protocol::FrameReadStatus::Read(_)
            ));
        }
    }
    let typed = run(
        &destination,
        ControlCommand::SendText {
            target: Some(moved.pane.pane_id),
            text: "move\n".into(),
            wait: wait("after-move"),
            capture: None,
            scale: None,
        },
    );
    assert!(typed.ok, "{typed:?}");
    println!("transfer complete");
}
