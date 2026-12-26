//! Exercise the protocol boundary and real PTY spawn, rather than mocking transaction steps.
use super::*;
use tui_lipan::{FloatRect, TerminalColorPalette};

fn spawn(server: &SessionServer, id: PaneId) -> ClientMessage {
    let mut message = colliding_spawn(id, false, 1, "cat");
    if let ClientMessage::SpawnPane { placement, .. } = &mut message {
        let mut panes: Vec<_> = server
            .panes
            .iter()
            .filter(|(_, pane)| pane.exited.is_none())
            .map(|(id, pane)| (*id, pane.generation))
            .collect();
        panes.push((id, 1));
        *placement = Some(protocol::SpawnPlacementCommit {
            base_rev: server.layout_rev,
            layout: shared_layout_for_panes(&panes),
        });
    }
    message
}

fn accepted(messages: &[(Target, ServerMessage)]) -> bool {
    messages
        .iter()
        .any(|(_, message)| matches!(message, ServerMessage::SpawnResult { ok: true, .. }))
}

fn assert_placed(server: &SessionServer) {
    let layout = server
        .layout
        .as_ref()
        .expect("successful spawn publishes its document");
    layout.validate().unwrap();
    assert!(server.validate_shared_layout_against_panes(layout));
    for id in server.panes.keys() {
        assert_eq!(
            layout
                .workspaces
                .iter()
                .flat_map(|ws| &ws.panes)
                .filter(|pane| pane.pane_id == *id)
                .count(),
            1
        );
    }
}

#[test]
fn atomic_spawn_validates_authority_revision_and_document_before_starting_a_pty() {
    let mut server = SessionServer::new_named("atomic");
    let (controller, _a) = attach_client(&mut server);
    let (follower, _b) = attach_client(&mut server);
    let original = spawn(&server, 1);
    assert!(!accepted(
        &server.handle_message(follower, original.clone())
    ));
    server.client_mut(controller).unwrap().access = protocol::ClientAccess::owner(true);
    assert!(!accepted(
        &server.handle_message(controller, original.clone())
    ));
    server.client_mut(controller).unwrap().access = protocol::ClientAccess::owner(false);

    let mut missing = original.clone();
    if let ClientMessage::SpawnPane { placement, .. } = &mut missing {
        *placement = None;
    }
    assert!(!accepted(&server.handle_message(controller, missing)));
    let mut stale = original.clone();
    if let ClientMessage::SpawnPane {
        placement: Some(placement),
        ..
    } = &mut stale
    {
        placement.base_rev = 1;
    }
    assert!(!accepted(&server.handle_message(controller, stale)));
    let mut invalid = original.clone();
    if let ClientMessage::SpawnPane {
        placement: Some(placement),
        ..
    } = &mut invalid
    {
        placement.layout.workspaces[0].panes.clear();
    }
    assert!(!accepted(&server.handle_message(controller, invalid)));
    let mut duplicate = original.clone();
    if let ClientMessage::SpawnPane {
        placement: Some(placement),
        ..
    } = &mut duplicate
    {
        let pane = placement.layout.workspaces[0].panes[0].clone();
        placement.layout.workspaces[0].panes.push(pane);
    }
    assert!(!accepted(&server.handle_message(controller, duplicate)));
    assert!(server.panes.is_empty());
    assert!(server.layout.is_none());
    assert_eq!(server.layout_rev, 0);
    assert_eq!(server.next_generation, 1);

    server.remove_client(controller);
    assert!(!accepted(&server.handle_message(controller, original)));
    assert!(
        server.panes.is_empty(),
        "disconnect before request cannot start a process"
    );
}

#[test]
fn failed_spawn_does_not_publish_a_revision() {
    let mut server = SessionServer::new_named("atomic");
    let (controller, _a) = attach_client(&mut server);
    let mut message = spawn(&server, 1);
    if let ClientMessage::SpawnPane { launch, .. } = &mut message {
        *launch = Some(crate::pane::launch::PaneLaunch::Direct {
            argv: vec!["/rozi-test-no-such-program/never-exists".into()],
        });
    }
    assert!(!accepted(&server.handle_message(controller, message)));
    assert!(server.panes.is_empty());
    assert!(server.layout.is_none());
    assert_eq!(server.layout_rev, 0);
}

#[test]
fn first_and_later_spawns_publish_one_revision_and_survive_immediate_disconnect() {
    let mut server = SessionServer::new_named("atomic");
    let (controller, _a) = attach_client(&mut server);
    let (follower, _b) = attach_client(&mut server);
    for id in [1, 2] {
        let message = spawn(&server, id);
        let replies = server.handle_message(controller, message);
        assert!(accepted(&replies));
        assert_eq!(server.layout_rev, u64::from(id));
        let commits: Vec<_> = replies
            .iter()
            .filter(|(_, message)| matches!(message, ServerMessage::LayoutCommitted { .. }))
            .collect();
        assert_eq!(commits.len(), 1);
        let metadata = replies
            .iter()
            .position(|(_, m)| matches!(m, ServerMessage::PaneMetadata { .. }))
            .unwrap();
        let commit = replies
            .iter()
            .position(|(_, m)| matches!(m, ServerMessage::LayoutCommitted { .. }))
            .unwrap();
        assert!(
            metadata < commit,
            "followers learn capacity before creating their parser"
        );
        assert_placed(&server);
    }
    let committed = server.layout.clone();
    server.remove_client(controller);
    assert_eq!(server.controller, Some(follower));
    assert_eq!(server.layout, committed);
    assert_placed(&server);
    server.remove_client(follower);
    assert_placed(&server);
}

#[test]
fn server_reload_changes_only_future_pane_capacities_and_snapshot_preserves_them() {
    let _config = crate::test_support::lock_config_file();
    let mut server = SessionServer::new_named("atomic");
    server.settings.scrollback = 7;
    let (controller, _a) = attach_client(&mut server);
    let first = spawn(&server, 1);
    assert!(accepted(&server.handle_message(controller, first)));
    // The server reload path reads its own config, never a capacity provided by a client.
    let config = crate::config::config_path();
    let previous = std::fs::read(&config).ok();
    if let Some(parent) = config.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(&config, "scrollback = 19\n").unwrap();
    server.handle_message(controller, ClientMessage::ReloadSpawnPolicy);
    let second = spawn(&server, 2);
    assert!(accepted(&server.handle_message(controller, second)));
    assert_eq!(server.panes[&1].scrollback, 7);
    assert_eq!(server.panes[&2].scrollback, 19);
    let capacities: std::collections::HashMap<_, _> = server
        .pane_meta()
        .iter()
        .map(|meta| (meta.pane_id, meta.scrollback))
        .collect();
    assert_eq!(capacities[&1], 7);
    assert_eq!(capacities[&2], 19);
    let root = std::env::temp_dir().join(format!(
        "rozi-atomic-history-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    server.settings.resurrect = true;
    server.settings.snapshot_dir = Some(root.clone());
    server.snapshot_before_shutdown().unwrap();
    let mut restored = SessionServer::new_named_with_settings(
        "atomic",
        ServerSettings {
            scrollback: 99,
            resurrect: true,
            snapshot_dir: Some(root.clone()),
            ..Default::default()
        },
    );
    assert_eq!(restored.restore().unwrap(), 2);
    assert_eq!(restored.panes[&1].scrollback, 7);
    assert_eq!(restored.panes[&2].scrollback, 19);
    assert_placed(&restored);
    drop(restored);
    std::fs::remove_dir_all(root).unwrap();
    match previous {
        Some(bytes) => std::fs::write(config, bytes).unwrap(),
        None => {
            let _ = std::fs::remove_file(config);
        }
    }
}

fn request(command: crate::control::ControlCommand) -> crate::control::ControlRequest {
    crate::control::ControlRequest {
        command,
        source_pane: None,
        source_session: None,
        extension: None,
        caller_context: None,
        credential: None,
    }
}

/// Drive both public control dispatchers through a sequence of edits from the same document.
#[test]
fn ui_and_headless_control_commit_identical_documents_for_shared_edits() {
    crate::test_support::on_deeper_stack(|| {
        use crate::control::{ControlCommand as C, ControlEnvelope, ControlLayoutKind as K};
        use crate::session::client::SessionClient;
        use tui_lipan::TestBackend;
        let mut ui = TestBackend::new(crate::AppRoot::default());
        let viewport = Rect {
            x: 0,
            y: 0,
            w: 100,
            h: 30,
        };
        ui.set_viewport(viewport);
        for ws in &mut ui.state_mut().current_mut().workspaces {
            ws.panes.clear();
            ws.tile_tree = None;
        }
        for id in [1, 2, 3] {
            let mut pane = crate::state::Pane::new(id, 7, FloatRect::default());
            pane.pty_generation = 1;
            // A saved place survives edits in another layout, and is used on re-entry.
            pane.place = Some(crate::layout::spatial::Place {
                x: (id as i32 - 1) * 90,
                y: 0,
                cols: 80,
                rows: 24,
            });
            ui.state_mut().current_mut().workspaces[0].panes.push(pane);
        }
        let bounds = ui.state().canvas_bounds_from_terminal_viewport(viewport);
        let canvas = (bounds.w.max(1.0) as u16, bounds.h.max(1.0) as u16);
        ui.state_mut().current_mut().workspaces[0]
            .split_ratios
            .clear();
        let layout = crate::layout::shared::shared_layout_from_state(ui.state(), canvas);
        let mut server = SessionServer::new_named("parity");
        server.layout = Some(layout.clone());
        for id in [1, 2, 3] {
            server.panes.insert(id, test_pane(1));
        }
        let (client, _outbound) = SessionClient::test_channel();
        let mut shared = crate::state::SharedSessionState::new(1);
        shared.controller = Some(1);
        shared.last_committed_layout = Some(layout);
        shared.canonical_canvas = Some(canvas);
        ui.state_mut().current_mut().shared = Some(shared);
        ui.state_mut().current_mut().session_client = Some(client);
        ui.state_mut().current_mut().session_attached = true;

        let pane_edit = |floating, fullscreen, split_ratio, width_ratio| C::PaneSet {
            target: 2,
            floating,
            fullscreen,
            minimized: None,
            rect: None,
            rect_fraction: None,
            split_ratio,
            width_ratio,
            place: None,
            if_revision: None,
        };
        let commands = [
            C::LayoutSet {
                workspace: 1,
                layout: Some(K::Master),
                master_ratio: None,
                tidy: false,
                if_revision: None,
            },
            C::LayoutSet {
                workspace: 1,
                layout: None,
                master_ratio: Some(f64::from(crate::layout::model::DEFAULT_RATIO)),
                tidy: false,
                if_revision: None,
            },
            C::LayoutSet {
                workspace: 1,
                layout: None,
                master_ratio: Some(f64::from(crate::layout::model::DEFAULT_RATIO)),
                tidy: false,
                if_revision: None,
            },
            C::LayoutSet {
                workspace: 1,
                layout: Some(K::Master),
                master_ratio: Some(0.65),
                tidy: false,
                if_revision: None,
            },
            C::LayoutSet {
                workspace: 1,
                layout: Some(K::Scrollable),
                master_ratio: None,
                tidy: false,
                if_revision: None,
            },
            pane_edit(None, None, None, Some(0.7)),
            C::LayoutSet {
                workspace: 1,
                layout: Some(K::Spatial),
                master_ratio: None,
                tidy: false,
                if_revision: None,
            },
            C::PaneSet {
                target: 2,
                floating: None,
                fullscreen: None,
                minimized: None,
                rect: None,
                rect_fraction: None,
                split_ratio: None,
                width_ratio: None,
                place: Some(crate::layout::spatial::Place {
                    x: -120,
                    y: -12,
                    cols: 100,
                    rows: 22,
                }),
                if_revision: None,
            },
            C::LayoutSet {
                workspace: 1,
                layout: None,
                master_ratio: None,
                tidy: true,
                if_revision: None,
            },
            C::LayoutSet {
                workspace: 1,
                layout: Some(K::Dwindle),
                master_ratio: None,
                tidy: false,
                if_revision: None,
            },
            pane_edit(None, None, Some(0.6), None),
            pane_edit(Some(true), Some(true), None, None),
            C::PaneSet {
                target: 2,
                floating: None,
                fullscreen: None,
                minimized: None,
                rect: None,
                rect_fraction: Some(crate::control::FractionRect {
                    x: -0.1,
                    y: 0.2,
                    width: 0.45,
                    height: 0.6,
                }),
                split_ratio: None,
                width_ratio: None,
                place: None,
                if_revision: None,
            },
            pane_edit(Some(false), Some(false), None, None),
            C::PaneSwap {
                target: 1,
                with: 2,
                if_revision: None,
            },
            C::PaneMove {
                target: 2,
                workspace: 3,
                if_revision: None,
            },
            C::PaneClose {
                target: 2,
                if_revision: None,
            },
        ];
        for command in commands {
            let (reply, response) = std::sync::mpsc::channel();
            ui.dispatch(crate::Msg::ControlRequest(ControlEnvelope {
                request: request(command.clone()),
                reply,
                worker: None,
                caller: None,
            }))
            .unwrap();
            let response = response.recv().unwrap();
            assert!(response.ok, "UI {command:?}: {response:?}");
            if let C::PaneSet {
                place: Some(place), ..
            } = &command
            {
                let workspace = &response.data.as_ref().unwrap()["workspace"];
                assert_eq!(workspace["layout"], "spatial");
                assert_eq!(workspace["panes"][1]["place"], serde_json::json!(place));
                assert_eq!(workspace["panes"][1]["rect"]["x"], -120);
            }
            let messages = server.handle_session_control(
                99,
                "parity".into(),
                PROTOCOL_VERSION,
                protocol::MIN_SUPPORTED_PROTOCOL,
                None,
                request(command.clone()),
            );
            assert!(messages.iter().any(|(_, message)| matches!(message, ServerMessage::SessionControlResult { response, .. } if response.ok)), "headless {command:?}: {messages:?}");
            let headless = messages
                .iter()
                .find_map(|(_, message)| match message {
                    ServerMessage::SessionControlResult { response, .. } => Some(response),
                    _ => None,
                })
                .unwrap();
            assert_eq!(
                response.data.as_ref().and_then(|data| data.get("changed")),
                headless.data.as_ref().and_then(|data| data.get("changed")),
                "{command:?}"
            );
            assert_eq!(
                ui.state().current().shared.as_ref().unwrap().assumed_rev,
                server.layout_rev,
                "{command:?}"
            );
            let actual = crate::layout::shared::shared_layout_from_state(ui.state(), canvas);
            assert_eq!(Some(&actual), server.layout.as_ref(), "{command:?}");
        }
    });
}

#[test]
fn atomic_spawn_and_ordinary_commit_can_retain_a_known_exited_pane() {
    let mut server = SessionServer::new_named("retained");
    let (controller, _stream) = attach_client(&mut server);
    let mut exited = test_pane(1);
    exited.exited = Some(7);
    server.panes.insert(1, exited);
    server.layout = Some(shared_layout_for_panes(&[(1, 1)]));
    server.layout_rev = 1;
    let mut message = spawn(&server, 2);
    if let ClientMessage::SpawnPane {
        placement: Some(placement),
        ..
    } = &mut message
    {
        placement.layout = shared_layout_for_panes(&[(1, 1), (2, 1)]);
    }
    assert!(accepted(&server.handle_message(controller, message)));
    assert_eq!(server.layout_rev, 2);
    assert_placed(&server);
    let layout = server.layout.clone().unwrap();
    assert!(
        server
            .handle_commit_layout(controller, 2, layout, false)
            .iter()
            .any(|(_, message)| matches!(message, ServerMessage::LayoutCommitted { rev: 3, .. }))
    );
    assert!(
        !server.validate_shared_layout_against_panes(&shared_layout_for_panes(&[(1, 9), (2, 1)]))
    );
}

struct StartupSpawns {
    ui: tui_lipan::TestBackend<crate::AppRoot>,
    outbound: std::sync::mpsc::Receiver<crate::session::client::ClientOutbound>,
    server: SessionServer,
    controller: ClientId,
    _stream: UnixStream,
    attempts: Vec<(PaneId, u64)>,
    results: Vec<(PaneId, bool)>,
}

impl StartupSpawns {
    fn new(fail_middle: bool) -> Self {
        use crate::session::client::SessionClient;
        let mut server = SessionServer::new_named("startup");
        let (controller, stream) = attach_client(&mut server);
        let mut ui = tui_lipan::TestBackend::new(crate::AppRoot::default());
        ui.set_viewport(Rect {
            x: 0,
            y: 0,
            w: 100,
            h: 30,
        });
        ui.state_mut().config.animations.enabled = false;
        for ws in &mut ui.state_mut().current_mut().workspaces {
            ws.panes.clear();
            ws.tile_tree = None;
        }
        for id in [1, 2, 3] {
            let mut pane = crate::state::Pane::new(id, 100, FloatRect::default());
            if fail_middle && id == 2 {
                pane.identity.launch = Some(crate::pane::launch::PaneLaunch::Direct {
                    argv: vec!["/rozi-test-no-such-program/never-exists".into()],
                });
            }
            ui.state_mut().current_mut().workspaces[0].panes.push(pane);
        }
        // Profile panes can already have deferred requests when the first attachment arrives.
        for id in [1, 2, 3] {
            let identity = ui.state().current().workspaces[0]
                .panes
                .iter()
                .find(|pane| pane.id == id)
                .unwrap()
                .identity
                .clone();
            crate::pane::lifecycle::request_pane_spawn(
                ui.state_mut(),
                crate::pane::lifecycle::PaneSpawnRequest {
                    pane_id: id,
                    local: false,
                    generation: 0,
                    identity,
                    cols: 80,
                    rows: 24,
                    env: Vec::new(),
                    palette: TerminalColorPalette::default(),
                },
            );
        }
        let (client, outbound) = SessionClient::test_channel();
        ui.state_mut().current_mut().pending_session_attach =
            Some(crate::state::PendingSessionAttach {
                epoch: 0,
                request: crate::state::AttachRequest::new(
                    "startup",
                    crate::state::AttachMode::Join,
                ),
                client: Some(client),
                left: None,
                parked_epoch: None,
            });
        ui.dispatch(crate::Msg::SessionAttached {
            epoch: 0,
            session_instance: server.instance_id.clone(),
            session: "startup".into(),
            client_id: controller,
            panes: Vec::new(),
            layout_rev: 0,
            layout: None,
            controller: Some(controller),
            clients: Vec::new(),
            input_locked: false,
            allow_takeover: true,
            read_only: false,
            origin: Default::default(),
            handoff_claimed: None,
        })
        .unwrap();
        Self {
            ui,
            outbound,
            server,
            controller,
            _stream: stream,
            attempts: Vec::new(),
            results: Vec::new(),
        }
    }

    fn step(&mut self) -> bool {
        let outbound: Vec<_> = self.outbound.try_iter().collect();
        if outbound.is_empty() {
            return false;
        }
        for frame in outbound {
            let crate::session::client::ClientOutbound::Control(message) = frame else {
                continue;
            };
            if let ClientMessage::SpawnPane {
                pane_id,
                placement: Some(placement),
                ..
            } = &message
            {
                self.attempts.push((*pane_id, placement.base_rev));
            }
            for (_, message) in self.server.handle_message(self.controller, message) {
                if let ServerMessage::SpawnResult { pane_id, ok, .. } = &message {
                    self.results.push((*pane_id, *ok));
                }
                let message =
                    crate::session::bootstrap::server_message_to_msg(0, Frame::Control(message));
                self.ui.dispatch(message).unwrap();
            }
        }
        true
    }

    fn finish(&mut self) {
        for _ in 0..30 {
            if !self.step() {
                break;
            }
        }
        assert_eq!(self.results, [(1, true), (2, false), (3, true)]);
        assert_eq!(self.server.panes.len(), 2);
        assert_placed(&self.server);
        assert!(self.ui.state().current().pending_spawns.is_empty());
        assert!(
            self.ui
                .state()
                .current()
                .shared
                .as_ref()
                .unwrap()
                .spawn_in_flight
                .is_none()
        );
    }
}

fn startup_test(body: impl FnOnce() + Send + 'static) {
    crate::test_support::on_deeper_stack(body);
}

#[test]
fn queued_startup_spawns_continue_after_the_middle_pty_fails() {
    startup_test(|| {
        let mut test = StartupSpawns::new(true);
        test.finish();
        assert_eq!(test.attempts, [(1, 0), (2, 1), (3, 1)]);
        assert_eq!(test.server.layout_rev, 2);
    });
}

#[test]
fn queued_startup_spawns_rebase_after_a_stale_middle_transaction() {
    startup_test(|| {
        let mut test = StartupSpawns::new(false);
        test.step();
        test.server.layout_rev = 4;
        test.finish();
        assert_eq!(test.attempts, [(1, 0), (2, 1), (3, 4)]);
    });
}

#[test]
fn queued_startup_spawns_wait_for_control_after_a_rejected_transaction() {
    startup_test(|| {
        let mut test = StartupSpawns::new(false);
        test.step();
        test.server.controller = None;
        test.ui
            .dispatch(crate::Msg::SessionControllerChanged {
                epoch: 0,
                controller: None,
                reason: protocol::ControllerChangeReason::Released,
            })
            .unwrap();
        test.step();
        assert_eq!(test.attempts, [(1, 0), (2, 1)]);
        test.server.controller = Some(test.controller);
        test.ui
            .dispatch(crate::Msg::SessionControllerChanged {
                epoch: 0,
                controller: Some(test.controller),
                reason: protocol::ControllerChangeReason::Granted,
            })
            .unwrap();
        test.finish();
        assert_eq!(test.attempts, [(1, 0), (2, 1), (3, 1)]);
    });
}

#[test]
fn queued_startup_spawns_do_not_inherit_a_rejected_read_only_base() {
    startup_test(|| {
        let mut test = StartupSpawns::new(false);
        test.step();
        test.server.client_mut(test.controller).unwrap().access =
            protocol::ClientAccess::owner(true);
        test.step();
        test.server.client_mut(test.controller).unwrap().access =
            protocol::ClientAccess::owner(false);
        test.finish();
        assert_eq!(test.attempts, [(1, 0), (2, 1), (3, 1)]);
    });
}

#[test]
fn attaching_to_a_layout_with_a_retained_exit_preserves_its_status() {
    startup_test(|| {
        let mut test = StartupSpawns::new(true);
        test.finish();
        let pane = test.server.panes.get_mut(&1).unwrap();
        pane.exited = Some(7);
        let mut ui = tui_lipan::TestBackend::new(crate::AppRoot::default());
        let (client, _outbound) = crate::session::client::SessionClient::test_channel();
        ui.state_mut().current_mut().pending_session_attach =
            Some(crate::state::PendingSessionAttach {
                epoch: 0,
                request: crate::state::AttachRequest::new(
                    "startup",
                    crate::state::AttachMode::Join,
                ),
                client: Some(client),
                left: None,
                parked_epoch: None,
            });
        ui.dispatch(crate::Msg::SessionAttached {
            epoch: 0,
            session_instance: test.server.instance_id.clone(),
            session: "startup".into(),
            client_id: 99,
            panes: test.server.pane_meta(),
            layout_rev: test.server.layout_rev,
            layout: test.server.layout.clone(),
            controller: Some(test.controller),
            clients: Vec::new(),
            input_locked: false,
            allow_takeover: true,
            read_only: false,
            origin: Default::default(),
            handoff_claimed: None,
        })
        .unwrap();
        let pane = crate::pane::lifecycle::find_pane(ui.state(), 1).unwrap();
        assert_eq!(pane.terminal.status, ManagedTerminalStatus::Exited(7));
        assert!(!pane.closing);
        assert_eq!(
            pane.terminal.scrollback_capacity(),
            test.server.panes[&1].scrollback
        );
    });
}

/// A shell that exits while the controller is parked elsewhere has nobody to close it. The follower
/// that takes the free lease closes it then, as `hold_on_exit = false` asks.
#[test]
fn a_follower_closes_an_exit_it_saw_while_nobody_held_control() {
    startup_test(|| {
        let mut test = StartupSpawns::new(false);
        while test.step() {}
        let ui_client = test.controller;
        test.ui.state_mut().config.pane.hold_on_exit = false;
        test.ui
            .dispatch(crate::Msg::SessionControllerChanged {
                epoch: 0,
                controller: None,
                reason: protocol::ControllerChangeReason::Released,
            })
            .unwrap();
        let generation = crate::pane::lifecycle::find_pane(test.ui.state(), 2)
            .unwrap()
            .pty_generation;
        test.ui
            .dispatch(crate::Msg::SessionExited {
                epoch: 0,
                pane_id: 2,
                local: false,
                generation,
                code: 0,
            })
            .unwrap();
        assert!(
            crate::pane::lifecycle::find_pane(test.ui.state(), 2).is_some(),
            "a follower does not change the layout"
        );

        test.ui
            .dispatch(crate::Msg::SessionControllerChanged {
                epoch: 0,
                controller: Some(ui_client),
                reason: protocol::ControllerChangeReason::Granted,
            })
            .unwrap();
        let state = test.ui.state();
        assert!(crate::pane::lifecycle::find_pane(state, 2).is_none());
        assert!(state.current().pending_background_closes.is_empty());
    });
}

/// Ids and generations are reused, so a close kept past the exited pane's removal would end the
/// live pane that took its place.
#[test]
fn a_deferred_close_spares_the_pane_that_replaced_the_exited_one() {
    startup_test(|| {
        for parked in [false, true] {
            let mut test = StartupSpawns::new(false);
            while test.step() {}
            let ui_client = test.controller;
            test.ui.state_mut().config.pane.hold_on_exit = false;
            let controller_changed = |controller| crate::Msg::SessionControllerChanged {
                epoch: 0,
                controller,
                reason: protocol::ControllerChangeReason::Granted,
            };
            test.ui.dispatch(controller_changed(None)).unwrap();
            let generation = crate::pane::lifecycle::find_pane(test.ui.state(), 2)
                .unwrap()
                .pty_generation;
            let before = test.server.layout.clone().unwrap();
            let rev = test.server.layout_rev;
            if parked {
                let mut other = crate::state::Attachment::new();
                other.epoch = 9;
                test.ui.state_mut().background.insert(9, other);
                assert_eq!(test.ui.state_mut().unpark(9, 0), Some(9));
                test.ui.state_mut().runtime_epoch = 9;
            }
            test.ui
                .dispatch(crate::Msg::SessionExited {
                    epoch: 0,
                    pane_id: 2,
                    local: false,
                    generation,
                    code: 0,
                })
                .unwrap();
            let deferred = |test: &StartupSpawns| {
                let state = test.ui.state();
                state
                    .attachment_for_epoch(0)
                    .unwrap()
                    .pending_background_closes
                    .len()
            };
            assert_eq!(deferred(&test), 1);

            // Another client takes the lease, closes the exited pane, and a later one opens a pane
            // that reuses its id and generation.
            test.ui.dispatch(controller_changed(Some(99))).unwrap();
            let mut without = before.clone();
            for workspace in &mut without.workspaces {
                workspace.panes.retain(|pane| pane.pane_id != 2);
                workspace.tree = None;
            }
            for (step, layout) in [without, before].into_iter().enumerate() {
                test.ui
                    .dispatch(crate::Msg::SessionLayoutCommitted {
                        epoch: 0,
                        rev: rev + 1 + step as u64,
                        author: 99,
                        layout,
                        live: false,
                    })
                    .unwrap();
            }
            assert_eq!(deferred(&test), 0, "parked: {parked}");
            if parked {
                continue;
            }

            test.outbound.try_iter().for_each(drop);
            test.ui
                .dispatch(controller_changed(Some(ui_client)))
                .unwrap();
            let pane = crate::pane::lifecycle::find_pane(test.ui.state(), 2).unwrap();
            assert!(!pane.closing);
            assert!(
                !test.outbound.try_iter().any(|frame| matches!(
                    frame,
                    crate::session::client::ClientOutbound::Control(ClientMessage::Kill { .. })
                )),
                "the replacement must not be killed"
            );
        }
    });
}

/// A pane that reuses an exited pane's id and generation is a new process: it must not show the old
/// one's screen or exit status, whether this client saw the old pane go or was parked.
#[test]
fn a_replacement_pane_starts_with_its_own_screen() {
    startup_test(|| {
        for parked in [false, true] {
            let mut test = StartupSpawns::new(false);
            while test.step() {}
            let before = test.server.layout.clone().unwrap();
            let rev = test.server.layout_rev;
            let generation = crate::pane::lifecycle::find_pane(test.ui.state(), 2)
                .unwrap()
                .pty_generation;
            let output = |text: &str| crate::Msg::SessionOutput {
                media: None,
                metadata: Default::default(),
                epoch: 0,
                pane_id: 2,
                local: false,
                generation,
                bytes: text.as_bytes().to_vec(),
            };
            test.ui.dispatch(output("old shell")).unwrap();
            test.ui
                .dispatch(crate::Msg::SessionControllerChanged {
                    epoch: 0,
                    controller: Some(99),
                    reason: protocol::ControllerChangeReason::Granted,
                })
                .unwrap();
            if parked {
                let mut other = crate::state::Attachment::new();
                other.epoch = 9;
                test.ui.state_mut().background.insert(9, other);
                assert_eq!(test.ui.state_mut().unpark(9, 0), Some(9));
                test.ui.state_mut().runtime_epoch = 9;
            }
            let committed = |rev, layout| crate::Msg::SessionLayoutCommitted {
                epoch: 0,
                rev,
                author: 99,
                layout,
                live: false,
            };
            let mut without = before.clone();
            for workspace in &mut without.workspaces {
                workspace.panes.retain(|pane| pane.pane_id != 2);
                workspace.tree = None;
            }
            for message in [
                crate::Msg::SessionExited {
                    epoch: 0,
                    pane_id: 2,
                    local: false,
                    generation,
                    code: 3,
                },
                committed(rev + 1, without),
                crate::Msg::SessionPaneMetadata {
                    epoch: 0,
                    local: false,
                    meta: protocol::PaneMeta::for_test(2, generation, 1000),
                    cell_width: 9,
                    cell_height: 18,
                },
                committed(rev + 2, before),
            ] {
                test.ui.dispatch(message).unwrap();
            }
            let pane = |test: &mut StartupSpawns| {
                let pane = test
                    .ui
                    .state_mut()
                    .attachment_for_epoch_mut(0)
                    .unwrap()
                    .find_pane_mut(2)
                    .unwrap();
                (pane.terminal.status.clone(), pane.terminal.capture_text())
            };
            let (status, screen) = pane(&mut test);
            assert_eq!(status, ManagedTerminalStatus::Ready, "parked: {parked}");
            assert_eq!(screen.trim(), "", "parked: {parked}");
            test.ui.dispatch(output("new shell")).unwrap();
            assert_eq!(pane(&mut test).1.trim(), "new shell", "parked: {parked}");
        }
    });
}

#[test]
fn a_parked_failed_spawn_is_removed_and_repairs_scrollable_focus_on_return() {
    startup_test(|| {
        use crate::session::discovery::{DiscoveredSession, DiscoveredSessionStatus};
        let activate = |ui: &mut tui_lipan::TestBackend<crate::AppRoot>, name: &str| {
            ui.dispatch(crate::Msg::SidebarSessionActivate(DiscoveredSession {
                name: name.into(),
                status: DiscoveredSessionStatus::Running {
                    terminal_engine: None,
                    panes: 1,
                    clients: 1,
                    has_layout: true,
                    effective_protocol: None,
                    rozi_version: None,
                },
                origin: Default::default(),
                ephemeral: false,
                host: None,
                remote_target: None,
            }))
            .unwrap();
        };
        for grant_before_return in [true, false] {
            let mut test = StartupSpawns::new(true);
            test.step(); // First pane starts; the failing second transaction is now in flight.
            test.ui.state_mut().current_mut().pending_spawns.clear();
            let generation = {
                let ws = &mut test.ui.state_mut().current_mut().workspaces[0];
                ws.panes.retain(|pane| pane.id != 3); // This case needs only a survivor and a failure.
                ws.tile_tree = crate::layout::effective_tile_tree(ws, None);
                ws.layout_kind = crate::layout::model::LayoutKind::Scrollable;
                ws.set_scrollable_viewport(
                    Some(2),
                    crate::layout::model::ScrollableRevealEdge::Right,
                );
                ws.panes
                    .iter()
                    .find(|pane| pane.id == 2)
                    .unwrap()
                    .pty_generation
            };
            crate::ops::focus::focus_pane(test.ui.state_mut(), 2);
            let request = test
                .outbound
                .try_iter()
                .find_map(|frame| match frame {
                    crate::session::client::ClientOutbound::Control(
                        message @ ClientMessage::SpawnPane { pane_id: 2, .. },
                    ) => Some(message),
                    _ => None,
                })
                .expect("the second spawn was submitted");
            let failure = test.server.handle_message(test.controller, request);
            assert!(!accepted(&failure));

            let mut other = crate::state::Attachment::new();
            other.epoch = 9;
            other.session_name = Some("other".into());
            other.session_attached = true;
            other.connection = crate::state::ConnectionState::Connected;
            let (client, _outbound) = crate::session::client::SessionClient::test_channel();
            other.session_client = Some(client);
            let mut shared = crate::state::SharedSessionState::new(99);
            shared.controller = Some(99);
            other.shared = Some(shared);
            test.ui.state_mut().background.insert(9, other);
            activate(&mut test.ui, "other");
            assert_eq!(test.ui.state().runtime_epoch, 9);
            assert!(
                test.ui.state().background[&0]
                    .shared
                    .as_ref()
                    .unwrap()
                    .spawn_in_flight
                    .is_some()
            );

            for (_, message) in failure {
                test.ui
                    .dispatch(crate::session::bootstrap::server_message_to_msg(
                        0,
                        Frame::Control(message),
                    ))
                    .unwrap();
            }
            let failed = crate::state::DeferredClose {
                pane_id: 2,
                generation,
                placed: false,
            };
            let parked = &test.ui.state().background[&0];
            assert!(parked.shared.as_ref().unwrap().spawn_in_flight.is_none());
            assert_eq!(parked.pending_background_closes, [failed]);
            assert!(
                !parked.workspaces[0]
                    .panes
                    .iter()
                    .find(|pane| pane.id == 2)
                    .unwrap()
                    .closing,
                "the foreground close lifecycle must still be able to run"
            );

            let grant = crate::Msg::SessionControllerChanged {
                epoch: 0,
                controller: Some(test.controller),
                reason: protocol::ControllerChangeReason::Granted,
            };
            if grant_before_return {
                test.ui.dispatch(grant.clone()).unwrap();
            }
            activate(&mut test.ui, "startup");
            if !grant_before_return {
                assert_eq!(
                    test.ui.state().current().pending_background_closes,
                    [failed]
                );
                test.ui.dispatch(grant).unwrap();
            }
            let state = test.ui.state();
            assert_eq!(state.runtime_epoch, 0);
            assert!(state.current().pending_background_closes.is_empty());
            assert!(
                crate::pane::lifecycle::find_pane(state, 2).is_none(),
                "failed pane must actually be pruned"
            );
            assert_eq!(state.current().focused_pane, Some(1));
            assert_eq!(state.current().workspaces[0].focused_pane, Some(1));
            assert_ne!(state.current().workspaces[0].scrollable_anchor, Some(2));
            test.ui.render();
            assert_eq!(
                test.ui.focused_key().map(|key| key.as_ref()),
                Some(crate::view::pane_terminal_key(1).as_str()),
                "the surviving pane must own keyboard focus without a click"
            );
        }
    });
}

/// A snapshot write that dies after moving the published snapshot aside, and before publishing its
/// replacement, leaves the session only in the backup. The next server for the session must bring
/// it back from there, with its layout and screens, and clear what the write left.
#[test]
fn restore_recovers_a_snapshot_interrupted_between_its_renames() {
    use super::resurrect::{STAGING_OLD, STAGING_TMP, staging_dir_name};
    let root = std::env::temp_dir().join(format!(
        "rozi-interrupted-snapshot-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    let settings = ServerSettings {
        resurrect: true,
        snapshot_dir: Some(root.clone()),
        ..Default::default()
    };
    let mut server = SessionServer::new_named_with_settings("survive", settings.clone());
    let (controller, _client) = attach_client(&mut server);
    for id in [1, 2] {
        let message = spawn(&server, id);
        assert!(accepted(&server.handle_message(controller, message)));
        server
            .panes
            .get_mut(&id)
            .unwrap()
            .screen_mut()
            .process_bytes(format!("survivor-{id}\r\n").as_bytes());
    }
    server.mark_dirty();
    server.snapshot_before_shutdown().unwrap();
    drop(server);

    // The state the writer leaves after its first rename: the published snapshot moved to the
    // backup name, a staging directory not yet in place, and a different session's backup beside
    // them whose name shares this one's prefix.
    let published = root.join("survive");
    let backup = root.join(staging_dir_name("survive", STAGING_OLD, "4242.200"));
    let staging = root.join(staging_dir_name("survive", STAGING_TMP, "4242.200"));
    let neighbour = root.join(staging_dir_name("survive-bar", STAGING_OLD, "4242.100"));
    std::fs::rename(&published, &backup).unwrap();
    std::fs::create_dir_all(staging.join("panes")).unwrap();
    std::fs::create_dir_all(&neighbour).unwrap();

    let mut restored = SessionServer::new_named_with_settings("survive", settings);
    assert_eq!(restored.restore().unwrap(), 2);
    assert_placed(&restored);
    for id in [1, 2] {
        let text = restored
            .panes
            .get_mut(&id)
            .unwrap()
            .screen_without_change()
            .render_snapshot()
            .text;
        assert!(
            text.contains(&format!("survivor-{id}")),
            "pane {id}:\n{text}"
        );
    }
    assert!(published.join("meta.json").is_file(), "backup moved back");
    assert!(!backup.exists(), "backup consumed");
    assert!(!staging.exists(), "partial staging swept, never promoted");
    assert!(
        neighbour.exists(),
        "another session's backup is not this one's"
    );
    drop(restored);
    std::fs::remove_dir_all(root).unwrap();
}
