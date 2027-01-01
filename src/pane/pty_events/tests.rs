use super::input::*;
use super::notifications::*;
use crate::AppRoot;
use crate::state::{Pane, State};
use tui_lipan::core::event::{MouseButton, MouseKind};
use tui_lipan::prelude::*;
use tui_lipan::{
    ChordMismatchPolicy, ClipboardContent, FloatRect, KeyDispatchPolicy, MouseEncoding,
    PasteOrigin, TerminalCopyMode, TerminalInputKind, TerminalKeyPolicy, TerminalPasteEvent,
    UpdateLevel, focus_sequences,
};

fn rect() -> FloatRect {
    FloatRect {
        x: 0.0,
        y: 0.0,
        w: 80.0,
        h: 24.0,
    }
}

fn key(code: KeyCode, mods: KeyMods) -> KeyEvent {
    KeyEvent::new(code, mods)
}

#[test]
fn server_key_forwarding_enqueues_session_input_bytes() {
    use crate::session::client::{ClientOutbound, SessionClient};
    use tui_lipan::TestBackend;

    crate::test_support::on_large_stack(|| {
        crate::test_support::isolate_user_dirs();
        let mut backend = TestBackend::new(AppRoot::default());
        let (client, rx) = SessionClient::test_channel();
        let state = backend.state_mut();
        state.current_mut().session_client = Some(client);
        let pane = &mut state.current_mut().workspaces[0].panes[0];
        let id = pane.id;
        let generation = pane.pty_generation;
        pane.opening = false;
        pane.terminal_active = true;
        backend.render();
        backend.focus_next();
        while rx.try_recv().is_ok() {}

        let legacy = [
            (key(KeyCode::F(5), KeyMods::ALT), b"\x1b[15;3~".as_slice()),
            (key(KeyCode::Up, KeyMods::ALT), b"\x1b[1;3A".as_slice()),
            (key(KeyCode::Down, KeyMods::ALT), b"\x1b[1;3B".as_slice()),
            (key(KeyCode::Right, KeyMods::ALT), b"\x1b[1;3C".as_slice()),
            (key(KeyCode::Left, KeyMods::ALT), b"\x1b[1;3D".as_slice()),
            (key(KeyCode::F(1), KeyMods::NONE), b"\x1bOP".as_slice()),
            (key(KeyCode::F(2), KeyMods::NONE), b"\x1bOQ".as_slice()),
            (key(KeyCode::F(3), KeyMods::NONE), b"\x1bOR".as_slice()),
            (key(KeyCode::F(4), KeyMods::NONE), b"\x1bOS".as_slice()),
            (
                key(KeyCode::Char('5'), KeyMods::NONE)
                    .with_physical(Some(tui_lipan::PhysicalKey::Numpad5)),
                b"5".as_slice(),
            ),
            (key(KeyCode::Char('c'), KeyMods::CTRL), b"\x03".as_slice()),
        ];
        for (event, _) in legacy {
            backend.send_key(event).unwrap();
        }

        let inputs = || {
            rx.try_iter()
                .filter_map(|message| match message {
                    ClientOutbound::PaneInput {
                        bytes,
                        pane_id,
                        generation: target,
                        ..
                    } => {
                        assert_eq!((pane_id, target), (id, generation));
                        Some(bytes)
                    }
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(inputs(), legacy.map(|(_, bytes)| bytes));

        let forwarded = key(KeyCode::Char('b'), KeyMods::NONE);
        let release = |key: KeyEvent| key.with_kind(tui_lipan::KeyEventKind::Release);
        backend.send_key(forwarded).unwrap();
        assert_eq!(inputs(), [b"b".to_vec()]);
        backend.state_mut().current_mut().workspaces[0].panes[0]
            .terminal
            .process_server_output(b"\x1b[>11u");
        backend.send_key(release(forwarded)).unwrap();
        assert!(
            inputs().is_empty(),
            "a press sent before event reporting was enabled cannot release"
        );
        backend.send_key(forwarded).unwrap();
        backend.send_key(release(forwarded)).unwrap();
        assert_eq!(inputs(), [b"[98u".to_vec(), b"[98;1:3u".to_vec()]);
    });
}

#[test]
fn synchronized_panes_deliver_key_release_after_sync_disabled_and_validate_generation() {
    use crate::input::Action;
    use crate::layout::tiling::append_tiled_window;
    use crate::session::client::{ClientOutbound, SessionClient};
    use tui_lipan::TestBackend;

    crate::test_support::on_large_stack(|| {
        crate::test_support::isolate_user_dirs();
        let mut backend = TestBackend::new(AppRoot::default());
        let (client, rx) = SessionClient::test_channel();
        let (pane_a, pane_b, pane_c) = {
            let state = backend.state_mut();
            state.config.animations.enabled = false;
            state.current_mut().session_client = Some(client);
            let pane_a = state.current().workspaces[0].panes[0].id;
            let pane_b = pane_a + 1;
            let pane_c = pane_a + 2;

            let first = &mut state.current_mut().workspaces[0];
            first.panes.push(Pane::new(pane_b, 1000, rect()));
            append_tiled_window(first, pane_b);
            first.synchronized = true;

            let second = &mut state.current_mut().workspaces[1];
            second.panes.push(Pane::new(pane_c, 1000, rect()));
            append_tiled_window(second, pane_c);
            second.focused_pane = Some(pane_c);

            for ws in &mut state.current_mut().workspaces {
                for pane in &mut ws.panes {
                    pane.opening = false;
                    pane.terminal_active = true;
                    pane.terminal.process_server_output(b"\x1b[>11u");
                }
            }
            (pane_a, pane_b, pane_c)
        };
        backend.render();
        assert!(backend.focus_key(&crate::view::pane_terminal_key(pane_a).into()));
        while rx.try_recv().is_ok() {}

        let drain_inputs = || {
            rx.try_iter()
                .filter_map(|message| match message {
                    ClientOutbound::PaneInput {
                        pane_id,
                        generation,
                        bytes,
                        ..
                    } => Some((pane_id, generation, bytes)),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };

        let press_b = key(KeyCode::Char('b'), KeyMods::NONE)
            .with_physical(Some(tui_lipan::PhysicalKey::KeyB));
        let release_b = press_b.with_kind(tui_lipan::KeyEventKind::Release);

        backend.send_key(press_b).unwrap();
        let presses = drain_inputs();
        assert_eq!(
            presses
                .iter()
                .map(|(id, _, bytes)| (*id, bytes.as_slice()))
                .collect::<Vec<_>>(),
            vec![
                (pane_a, b"\x1b[98u".as_slice()),
                (pane_b, b"\x1b[98u".as_slice()),
            ]
        );

        // Disable synchronization and switch away to another workspace before releasing.
        backend.state_mut().current_mut().workspaces[0].synchronized = false;
        backend
            .dispatch(crate::Msg::RunAction(Action::SwitchWorkspace(1)))
            .unwrap();
        assert!(backend.focus_key(&crate::view::pane_terminal_key(pane_c).into()));
        while rx.try_recv().is_ok() {}

        backend.send_key(release_b).unwrap();
        let releases = drain_inputs();
        assert_eq!(
            releases
                .iter()
                .map(|(id, _, bytes)| (*id, bytes.as_slice()))
                .collect::<Vec<_>>(),
            vec![
                (pane_a, b"\x1b[98;1:3u".as_slice()),
                (pane_b, b"\x1b[98;1:3u".as_slice()),
            ],
            "release must reach every pane that received the press, never the newly focused pane {pane_c}"
        );

        // Switch back, re-enable sync, press `c`, then bump pane_b's generation before release.
        backend.state_mut().current_mut().workspaces[0].synchronized = true;
        backend
            .dispatch(crate::Msg::RunAction(Action::SwitchWorkspace(0)))
            .unwrap();
        assert!(backend.focus_key(&crate::view::pane_terminal_key(pane_a).into()));
        while rx.try_recv().is_ok() {}

        let press_c = key(KeyCode::Char('c'), KeyMods::NONE)
            .with_physical(Some(tui_lipan::PhysicalKey::KeyC));
        let release_c = press_c.with_kind(tui_lipan::KeyEventKind::Release);

        backend.send_key(press_c).unwrap();
        assert_eq!(drain_inputs().len(), 2);

        {
            let state = backend.state_mut();
            state.current_mut().workspaces[0].synchronized = false;
            state.current_mut().workspaces[0].panes[1].pty_generation += 1;
        }
        backend.send_key(release_c).unwrap();
        let releases = drain_inputs();
        assert_eq!(
            releases
                .iter()
                .map(|(id, _, bytes)| (*id, bytes.as_slice()))
                .collect::<Vec<_>>(),
            vec![(pane_a, b"\x1b[99;1:3u".as_slice())],
            "stale generation must not receive a release from the replaced process"
        );
    });
}

/// The prefix is an explicit entry into rozi's command state, so an unbound key there resolves
/// to nothing rather than being replayed into the shell. Without this, a mistyped chord types a
/// stray character into whatever is running in the pane.
#[test]
fn an_unbound_key_after_the_prefix_reaches_no_pane() {
    use crate::session::client::{ClientOutbound, SessionClient};
    use tui_lipan::TestBackend;

    crate::test_support::on_large_stack(|| {
        let app = App::new()
            .key_dispatch_policy(KeyDispatchPolicy::AppCommandsFirst)
            .terminal_key_policy(TerminalKeyPolicy::AppCommandsThenTerminal)
            .chord_mismatch_policy(ChordMismatchPolicy::CancelOnly);
        let mut backend = TestBackend::new_with_app(app, AppRoot::default(), ());
        let (client, rx) = SessionClient::test_channel();
        {
            let state = backend.state_mut();
            state.current_mut().session_client = Some(client);
            let pane = &mut state.current_mut().workspaces[0].panes[0];
            pane.opening = false;
            pane.terminal_active = true;
        }
        backend.render();
        backend.focus_next();
        while rx.try_recv().is_ok() {}

        let prefix = key(KeyCode::Char('b'), KeyMods::CTRL);
        backend.send_key(prefix).expect("prefix enters chord");
        // `y` is deliberately unbound as a prefix chord: nothing should reach the pane.
        backend
            .send_key(key(KeyCode::Char('y'), KeyMods::NONE))
            .expect("unbound key resolves");

        let inputs: Vec<_> = rx
            .try_iter()
            .filter_map(|message| match message {
                ClientOutbound::PaneInput { bytes, .. } => Some(bytes),
                _ => None,
            })
            .collect();
        assert!(
            inputs.is_empty(),
            "the prefix and the unbound key must both stay in rozi: {inputs:?}"
        );

        // The chord is over, so the next key is ordinary input again.
        backend
            .send_key(key(KeyCode::Char('y'), KeyMods::NONE))
            .expect("plain key forwards");
        let inputs: Vec<_> = rx
            .try_iter()
            .filter_map(|message| match message {
                ClientOutbound::PaneInput { bytes, .. } => Some(bytes),
                _ => None,
            })
            .collect();
        assert_eq!(inputs, vec![b"y".to_vec()]);

        backend.send_key(prefix).expect("prefix enters chord again");
        backend
            .send_text("日本")
            .expect("text cancels pending prefix");
        assert!(
            !rx.try_iter()
                .any(|message| matches!(message, ClientOutbound::PaneInput { .. })),
            "text after a pending prefix must stay in rozi"
        );
        backend.send_text("日本").expect("text reaches the pane");
        assert!(rx.try_iter().any(|message| matches!(
            message,
            ClientOutbound::PaneInput { bytes, .. } if bytes == "日本".as_bytes()
        )));
    });
}

#[test]
fn ctrl_a_reaches_the_pane_and_double_prefix_forwards_one_ctrl_b() {
    use crate::session::client::{ClientOutbound, SessionClient};
    use tui_lipan::TestBackend;

    crate::test_support::on_large_stack(|| {
        let app = App::new()
            .key_dispatch_policy(KeyDispatchPolicy::AppCommandsFirst)
            .terminal_key_policy(TerminalKeyPolicy::AppCommandsThenTerminal)
            .chord_mismatch_policy(ChordMismatchPolicy::CancelOnly);
        let mut backend = TestBackend::new_with_app(app, AppRoot::default(), ());
        let (client, rx) = SessionClient::test_channel();
        {
            let state = backend.state_mut();
            state.current_mut().session_client = Some(client);
            let pane = &mut state.current_mut().workspaces[0].panes[0];
            pane.opening = false;
            pane.terminal_active = true;
        }
        backend.render();
        backend.focus_next();
        while rx.try_recv().is_ok() {}

        let prefix = key(KeyCode::Char('b'), KeyMods::CTRL);
        backend
            .send_key(key(KeyCode::Char('a'), KeyMods::CTRL))
            .expect("Ctrl+A goes directly to the pane");
        backend.send_key(prefix).expect("first prefix enters chord");
        backend
            .send_key(prefix)
            .expect("second prefix forwards the first");

        let inputs: Vec<_> = rx
            .try_iter()
            .filter_map(|message| match message {
                ClientOutbound::PaneInput { .. } => Some(message),
                _ => None,
            })
            .collect();
        let pane_input = |byte| ClientOutbound::PaneInput {
            latency_sensitive: true,
            pane_id: 1,
            local: false,
            generation: 0,
            bytes: vec![byte],
        };
        assert_eq!(inputs, [pane_input(0x01), pane_input(0x02)]);
    });
}

// Framework events are non-exhaustive. Obtain a widget-emitted event before varying its
// public fields to exercise the focus-report branches that headless window focus does not emit.
fn focus_report(kind: TerminalInputKind) -> TerminalInputEvent {
    struct InputProbe;
    impl Component for InputProbe {
        type Message = TerminalInputEvent;
        type Properties = ();
        type State = Option<TerminalInputEvent>;

        fn create_state(&self, _: &()) -> Self::State {
            None
        }

        fn update(&mut self, event: Self::Message, ctx: &mut Context<Self>) -> Update {
            ctx.state = Some(event);
            Update::none()
        }

        fn view(&self, ctx: &Context<Self>) -> Element {
            Terminal::new()
                .on_input(ctx.link().callback(|event| event))
                .into()
        }
    }

    let mut probe = tui_lipan::TestBackend::new(InputProbe);
    probe.render();
    probe.focus_next();
    assert!(probe.send_paste("probe").expect("emit terminal input"));
    let mut event = probe.state().clone().expect("widget emitted input");
    event.kind = kind;
    event.bytes = match kind {
        TerminalInputKind::FocusIn => focus_sequences().0,
        TerminalInputKind::FocusOut => focus_sequences().1,
        _ => panic!("expected a focus report"),
    }
    .into();
    event
}

/// Engagement is what keeps a startup temporary session alive across a switch, so it has to
/// mean the user put something into the session. A focus report is the terminal talking about
/// itself — a session that was merely looked at is still untouched.
#[test]
fn focus_reports_do_not_mark_a_session_as_worked_in() {
    use crate::Msg;
    use crate::session::client::SessionClient;
    use tui_lipan::TestBackend;

    crate::test_support::on_large_stack(|| {
        let mut backend = TestBackend::new(AppRoot::default());
        let (client, _rx) = SessionClient::test_channel();
        backend.state_mut().current_mut().session_client = Some(client);
        backend.state_mut().current_mut().engaged = false;
        {
            let pane = &mut backend.state_mut().current_mut().workspaces[0].panes[0];
            pane.opening = false;
            pane.terminal_active = true;
        }
        backend.render();
        backend.focus_next();

        for kind in [TerminalInputKind::FocusIn, TerminalInputKind::FocusOut] {
            backend
                .dispatch(Msg::PaneInput(1, focus_report(kind)))
                .expect("dispatch focus report");
            assert!(
                !backend.state().current().engaged,
                "{kind:?} must not count as working in the session"
            );
        }

        backend.send_paste("work").expect("dispatch paste");
        assert!(
            backend.state().current().engaged,
            "a paste puts the user's own content into the session"
        );
    });
}

/// A child running mouse tracking keeps the press on an already-focused pane for itself, so the
/// click never reaches `Msg::FocusPane`. The forwarded press has to answer the mark instead; the
/// pointer merely passing over, or the release, must not.
#[test]
fn a_press_forwarded_to_a_mouse_tracking_child_answers_the_mark() {
    use crate::Msg;
    use crate::session::client::SessionClient;
    use tui_lipan::TestBackend;

    crate::test_support::on_large_stack(|| {
        let mut backend = TestBackend::new(AppRoot::default());
        let (client, _rx) = SessionClient::test_channel();
        backend.state_mut().current_mut().session_client = Some(client);
        let id = backend.state().focused_pane().expect("fresh pane focus");
        let marked = |backend: &TestBackend<AppRoot>| {
            let pane = &backend.state().current().workspaces[0].panes[0];
            pane.activity.bell || pane.terminal.finished_unseen
        };
        {
            let pane = &mut backend.state_mut().current_mut().workspaces[0].panes[0];
            pane.activity.bell = true;
            pane.terminal.finished_unseen = true;
        }
        backend.render();

        for kind in [
            MouseKind::Moved,
            MouseKind::Up(MouseButton::Left),
            MouseKind::Drag(MouseButton::Left),
        ] {
            backend
                .dispatch(Msg::PaneMouse(
                    id,
                    crate::test_support::forwarded_mouse(
                        kind,
                        b"opaque motion or release".to_vec(),
                    ),
                ))
                .expect("dispatch pointer report");
            assert!(marked(&backend), "{kind:?} is not a click");
        }

        backend
            .dispatch(Msg::PaneMouse(
                id,
                crate::test_support::forwarded_mouse(
                    MouseKind::Down(MouseButton::Left),
                    b"opaque press".to_vec(),
                ),
            ))
            .expect("dispatch press");
        assert!(!marked(&backend), "a click on the pane answers its mark");
    });
}

#[cfg(all(unix, feature = "native-pane"))]
#[test]
fn native_pane_activity_answers_marks_only_for_the_presented_pty() {
    use crate::ops::native_panes::Activity;
    use crate::session::protocol::{PaneRef, SessionInstanceId};
    use tui_lipan::TestBackend;

    crate::test_support::on_large_stack(|| {
        let mut backend = TestBackend::new(AppRoot::default());
        let session_instance = SessionInstanceId::for_test("native");
        backend.state_mut().config.input.frontend = crate::config::InputFrontend::Desktop;
        let attachment = backend.state_mut().current_mut();
        attachment.session_attached = true;
        attachment.session_instance = Some(session_instance.clone());
        attachment.engaged = false;
        let pane = &mut attachment.workspaces[0].panes[0];
        pane.activity.bell = true;
        let key = PaneRef {
            session_instance,
            pane_id: pane.id,
            generation: pane.pty_generation,
        };
        let stale = PaneRef {
            generation: key.generation.wrapping_add(1),
            ..key.clone()
        };
        backend
            .dispatch(crate::Msg::NativePaneActivity(stale, Activity::Drop))
            .unwrap();
        assert!(
            backend.state().current().workspaces[0].panes[0]
                .activity
                .bell
        );
        backend
            .dispatch(crate::Msg::NativePaneActivity(
                key.clone(),
                Activity::Pointer(KeyMods::NONE),
            ))
            .unwrap();
        assert!(
            !backend.state().current().workspaces[0].panes[0]
                .activity
                .bell
        );
        assert!(!backend.state().current().engaged);
        backend
            .dispatch(crate::Msg::NativePaneActivity(key, Activity::Commit))
            .unwrap();
        assert!(backend.state().current().engaged);
    });
}

#[test]
fn scrolling_answers_only_the_target_panes_marks() {
    use crate::Msg;
    use crate::session::client::SessionClient;
    use tui_lipan::TestBackend;

    crate::test_support::on_large_stack(|| {
        let mut backend = TestBackend::new(AppRoot::default());
        let (client, _rx) = SessionClient::test_channel();
        backend.state_mut().current_mut().session_client = Some(client);
        let id = backend.state().focused_pane().expect("fresh pane focus");
        let other_id = id + 1;
        backend.state_mut().current_mut().workspaces[0]
            .panes
            .push(Pane::new(other_id, 100, rect()));

        backend.set_viewport(Rect {
            x: 0,
            y: 0,
            w: 80,
            h: 24,
        });
        {
            let pane = &mut backend.state_mut().current_mut().workspaces[0].panes[0];
            pane.opening = false;
            pane.terminal_active = true;
        }
        backend.render();
        backend.focus_key(&crate::view::pane_terminal_key(id).into());
        backend.state_mut().current_mut().workspaces[0].panes[0]
            .terminal
            .process_server_output("history\r\n".repeat(80).as_bytes());

        // Native scrollback, including a callback at the live-view limit, and mouse-tracking
        // semantic reports acknowledge the actual target of the gesture.
        for scroll in [
            Msg::PaneScroll(id, 0),
            Msg::PaneScroll(id, 1),
            Msg::PaneMouse(
                id,
                crate::test_support::forwarded_mouse(
                    MouseKind::ScrollUp,
                    b"opaque wheel up".to_vec(),
                ),
            ),
            Msg::PaneMouse(
                id,
                crate::test_support::forwarded_mouse(
                    MouseKind::ScrollDown,
                    b"opaque wheel down".to_vec(),
                ),
            ),
        ] {
            for pane in &mut backend.state_mut().current_mut().workspaces[0].panes {
                pane.activity.has_unseen_output = true;
                pane.activity.bell = true;
                pane.terminal.finished_unseen = true;
            }
            backend.dispatch(scroll).expect("scroll pane");
            for pane in &backend.state().current().workspaces[0].panes {
                let marked = pane.id == other_id;
                assert_eq!(pane.activity.has_unseen_output, marked);
                assert_eq!(pane.activity.bell, marked);
                assert_eq!(pane.terminal.finished_unseen, marked);
            }
        }
        backend
            .dispatch(Msg::RunAction(crate::input::Action::EnterCopyMode))
            .expect("enter copy mode");
        assert_eq!(backend.state().mode, crate::state::Mode::Copy);
        for pane in &mut backend.state_mut().current_mut().workspaces[0].panes {
            pane.activity.has_unseen_output = true;
            pane.activity.bell = true;
            pane.terminal.finished_unseen = true;
        }
        backend
            .send_key(key(KeyCode::PageUp, KeyMods::NONE))
            .expect("scroll with copy-mode keyboard navigation");
        let panes = &backend.state().current().workspaces[0].panes;
        assert!(panes[0].terminal.scrollback_offset() > 0);
        assert!(!panes[0].activity.has_unseen_output);
        assert!(!panes[0].activity.bell);
        assert!(!panes[0].terminal.finished_unseen);
        assert!(panes[1].terminal.finished_unseen);
    });
}

#[test]
fn terminal_keyboard_and_paste_input_return_scrolled_pane_to_live_view() {
    use crate::Msg;
    use crate::session::client::SessionClient;
    use tui_lipan::TestBackend;

    crate::test_support::on_large_stack(|| {
        let mut backend = TestBackend::new(AppRoot::default());
        let (client, _rx) = SessionClient::test_channel();
        {
            let state = backend.state_mut();
            state.current_mut().session_client = Some(client);
            let pane = &mut state.current_mut().workspaces[0].panes[0];
            pane.opening = false;
            pane.terminal_active = true;
            pane.terminal
                .process_server_output("history\n".repeat(80).as_bytes());
            assert!(pane.terminal.set_scrollback(10));
        }
        backend.render();
        backend.focus_next();

        backend
            .dispatch(Msg::PaneKey(1, key(KeyCode::Char('x'), KeyMods::NONE)))
            .expect("dispatch terminal key");
        assert_eq!(
            backend.state().current().workspaces[0].panes[0]
                .terminal
                .scrollback_offset(),
            0
        );

        assert!(
            backend.state_mut().current_mut().workspaces[0].panes[0]
                .terminal
                .set_scrollback(10)
        );
        backend
            .send_paste("pasted")
            .expect("dispatch terminal paste");
        assert_eq!(
            backend.state().current().workspaces[0].panes[0]
                .terminal
                .scrollback_offset(),
            0
        );
    });
}

#[test]
fn copy_mode_drops_pastes_into_its_pane() {
    use crate::Msg;
    use crate::session::client::{ClientOutbound, SessionClient};
    use crate::session::protocol::ClientMessage;
    use crate::state::{CopyModeState, Mode};
    use tui_lipan::{ImageContent, ImageFormat, TestBackend};

    crate::test_support::on_large_stack(|| {
        let mut backend = TestBackend::new(AppRoot::default());
        let (client, rx) = SessionClient::test_channel();
        {
            let state = backend.state_mut();
            state.current_mut().session_client = Some(client);
            let pane = &mut state.current_mut().workspaces[0].panes[0];
            pane.opening = false;
            pane.terminal_active = true;
            pane.terminal
                .process_server_output("history\n".repeat(80).as_bytes());
            assert!(pane.terminal.set_scrollback(10));
            state.mode = Mode::Copy;
            state.copy_mode = Some(CopyModeState {
                target: 1,
                navigation: TerminalCopyMode::new(2, 3, 10),
                search_matches: Vec::new(),
                search_current: 0,
                search_truncated: false,
            });
        }
        backend.render();
        backend.focus_next();
        let copy_before = backend.state().copy_mode.clone();

        // The widget's own paste (middle or right click) and the clipboard paste message, for text
        // and for content that would upload.
        backend
            .send_paste("pasted")
            .expect("dispatch terminal paste");
        for content in [
            ClipboardContent::Text("pasted".into()),
            ClipboardContent::Image(ImageContent::from_bytes(b"png bytes", ImageFormat::Png)),
        ] {
            backend
                .dispatch(Msg::PanePaste(
                    1,
                    TerminalPasteEvent {
                        content,
                        origin: PasteOrigin::Clipboard,
                    },
                ))
                .expect("dispatch clipboard paste");
        }
        // Pane input, or an attachment upload for rich content.
        let input = |rx: &std::sync::mpsc::Receiver<ClientOutbound>| {
            rx.try_iter()
                .filter(|message| {
                    matches!(
                        message,
                        ClientOutbound::PaneInput { .. }
                            | ClientOutbound::Control(ClientMessage::Attachment { .. })
                    )
                })
                .count()
        };
        assert_eq!(input(&rx), 0, "a paste reached the session");
        assert_eq!(
            backend.state().current().workspaces[0].panes[0]
                .terminal
                .scrollback_offset(),
            10
        );
        assert_eq!(backend.state().copy_mode, copy_before);

        // Out of copy mode the same paste goes through.
        backend.state_mut().copy_mode = None;
        backend.state_mut().mode = Mode::Normal;
        backend
            .send_paste("pasted")
            .expect("dispatch terminal paste");
        assert_eq!(input(&rx), 1, "a paste outside copy mode is sent");
    });
}

#[test]
fn pane_status_notification_policy_is_controller_only_and_configurable() {
    let mut config = crate::config::Config::default();
    config.notifications.enabled = true;

    assert!(should_notify_pane_status(&config, true, false, true, false));
    assert!(!should_notify_pane_status(
        &config, false, false, true, false
    ));
    assert!(!should_notify_pane_status(&config, true, true, true, false));
    assert!(!should_notify_pane_status(
        &config, true, false, false, true
    ));
    config.notifications.pane_done = true;
    assert!(should_notify_pane_status(&config, true, false, false, true));
    config.notifications.enabled = false;
    assert!(!should_notify_pane_status(
        &config, true, false, true, false
    ));
}

/// A host monitor's alert answers the same question the pane one does — "an agent wants me, and I
/// am not looking at it" — so it obeys the same switches. What it drops is the controller and
/// attendance gating: neither has a counterpart on a machine this client holds no attachment to,
/// and applying them would silence the alert exactly when it is the only signal there is.
#[test]
fn host_agent_alert_follows_the_pane_switches_without_the_attendance_gate() {
    let edges = |became_blocked, finished, failed| crate::update::session::status::AgentEdges {
        became_blocked,
        finished,
        failed,
    };
    let mut config = crate::config::Config::default();
    assert_eq!(host_agent_alert(&config, &edges(true, false, false)), None);

    config.notifications.enabled = true;
    assert_eq!(
        host_agent_alert(&config, &edges(true, false, false)),
        Some("is blocked")
    );
    assert_eq!(host_agent_alert(&config, &edges(false, true, false)), None);
    assert_eq!(
        host_agent_alert(&config, &edges(false, false, true)),
        Some("failed")
    );

    config.notifications.pane_done = true;
    assert_eq!(
        host_agent_alert(&config, &edges(false, true, false)),
        Some("is done")
    );
    // Several edges in one poll: a prompt waiting for an answer is the most urgent news, then a
    // failure, then a finish.
    assert_eq!(
        host_agent_alert(&config, &edges(true, true, true)),
        Some("is blocked")
    );
    assert_eq!(
        host_agent_alert(&config, &edges(false, true, true)),
        Some("failed")
    );

    config.notifications.pane_blocked = false;
    assert_eq!(host_agent_alert(&config, &edges(true, false, false)), None);
    config.notifications.pane_error = false;
    assert_eq!(host_agent_alert(&config, &edges(false, false, true)), None);
}

/// A failure is news like a prompt waiting for an answer: on by default, under its own switch, for
/// the controller only, and not while the user is looking at the pane.
#[test]
fn pane_failure_notification_has_its_own_switch() {
    let mut config = crate::config::Config::default();
    assert!(!should_notify_pane_failure(&config, true, false));
    config.notifications.enabled = true;
    assert!(should_notify_pane_failure(&config, true, false));
    assert!(!should_notify_pane_failure(&config, false, false));
    assert!(!should_notify_pane_failure(&config, true, true));
    // Finishes are off by default; failures do not depend on them.
    assert!(!config.notifications.pane_done);
    config.notifications.pane_error = false;
    assert!(!should_notify_pane_failure(&config, true, false));
}

/// A conversation that failed behind the one on screen is named by its own title, as a finished
/// one is; the conversation on screen is not, since its pane already says so.
#[test]
fn a_failed_background_row_is_named_by_its_title() {
    use crate::session::protocol::RowKey;
    let mut pane = Pane::new(23, 100, rect());
    let row = |id: &str, title: &str, active: bool| {
        serde_json::from_value::<crate::session::protocol::PublishedRow>(serde_json::json!({
            "id": id, "title": title, "status": "error", "kind": "agent", "active": active
        }))
        .unwrap()
    };
    pane.terminal.published_rows = vec![
        row("shown", "on screen", true),
        row("login", "fix login redirect", false),
        row("docs", "write docs", false),
    ];
    let key = |id: &str| -> RowKey {
        let rows = &pane.terminal.published_rows;
        rows.iter().find(|row| row.id == id).unwrap().key()
    };
    assert_eq!(
        failed_rows_notice(&pane, &[key("login")]).as_deref(),
        Some("fix login redirect in pane 23 failed")
    );
    assert_eq!(
        failed_rows_notice(&pane, &[key("login"), key("docs")]).as_deref(),
        Some("fix login redirect, write docs in pane 23 failed")
    );
    assert_eq!(failed_rows_notice(&pane, &[key("shown")]), None);
}

#[test]
fn status_notification_treats_a_focused_background_window_as_unattended() {
    let mut config = crate::config::Config::default();
    config.notifications.enabled = true;
    let mut state = State::new(config.clone(), Theme::default());
    let pane_id = state.current().focused_pane.expect("fresh pane focus");
    state.window_focused = false;

    assert!(!state.is_pane_attended(pane_id));
    assert!(should_notify_pane_status(
        &config,
        true,
        state.is_pane_attended(pane_id),
        true,
        false
    ));
}

#[test]
fn pane_exit_notification_splits_clean_and_error_codes() {
    let mut config = crate::config::Config::default();
    config.notifications.enabled = true;
    // Enabling notifications is not on its own a reason to announce a clean exit.
    assert!(!should_notify_pane_exit(&config, 0));
    assert!(should_notify_pane_exit(&config, 1));
    config.notifications.pane_exit = true;
    assert!(should_notify_pane_exit(&config, 0));
    assert!(should_notify_pane_exit(&config, 1));
    config.notifications.pane_exit_error = false;
    assert!(should_notify_pane_exit(&config, 0));
    assert!(!should_notify_pane_exit(&config, 1));
}

#[test]
fn follower_resize_is_suppressed_and_controller_resize_debounces() {
    use crate::AppRoot;
    use crate::Msg;
    use crate::session::client::{ClientOutbound, SessionClient};
    use crate::session::protocol::ClientMessage;
    use crate::state::SharedSessionState;
    use tui_lipan::TestBackend;

    fn resizes(rx: &std::sync::mpsc::Receiver<ClientOutbound>) -> Vec<(u16, u16)> {
        rx.try_iter()
            .filter_map(|msg| match msg {
                ClientOutbound::Control(ClientMessage::Resize { cols, rows, .. }) => {
                    Some((cols, rows))
                }
                _ => None,
            })
            .collect()
    }

    crate::test_support::on_large_stack(|| {
        let viewport = Rect {
            x: 0,
            y: 0,
            w: 100,
            h: 30,
        };

        // Follower: a resize forwards nothing (it letterboxes to the canonical size).
        let mut backend = TestBackend::new(AppRoot::default());
        backend.set_viewport(viewport);
        let (client, follower_rx) = SessionClient::test_channel();
        {
            let state = backend.state_mut();
            state.current_mut().session_attached = true;
            state.current_mut().session_client = Some(client);
            let mut shared = SharedSessionState::new(1);
            shared.controller = Some(2);
            state.current_mut().shared = Some(shared);
        }
        backend.render();
        backend
            .dispatch(Msg::PaneResize(1, 40, 12))
            .expect("dispatch follower resize");
        assert!(
            resizes(&follower_rx).is_empty(),
            "a follower must not forward pane resizes"
        );
        // The size waits for control, unless the client in control sizes the pane meanwhile.
        let held = |backend: &TestBackend<AppRoot>| {
            let current = backend.state().current();
            current.pending_resizes.get(&(false, 1)).copied()
        };
        assert_eq!(held(&backend), Some((40, 12)));
        let generation = crate::pane::lifecycle::find_pane(backend.state(), 1)
            .expect("pane")
            .pty_generation;
        backend
            .dispatch(Msg::SessionResized {
                epoch: 0,
                pane_id: 1,
                local: false,
                generation,
                cols: 52,
                rows: 14,
                cell: None,
            })
            .expect("dispatch the controller's resize");
        assert_eq!(held(&backend), None);

        // Controller: rapid resizes coalesce; the flush sends only the latest size.
        let mut backend = TestBackend::new(AppRoot::default());
        backend.set_viewport(viewport);
        let (client, controller_rx) = SessionClient::test_channel();
        {
            let state = backend.state_mut();
            state.current_mut().session_attached = true;
            state.current_mut().session_client = Some(client);
            let mut shared = SharedSessionState::new(1);
            shared.controller = Some(1);
            state.current_mut().shared = Some(shared);
        }
        backend.render();
        // Pretend a flush is already armed. A real one is a wall-clock timer, and
        // everything asserted below is state that firing it drains - so left to run, how
        // loaded the machine is decides the outcome. Arming it by hand keeps the flush in
        // this test's hands instead of the clock's.
        backend.state_mut().current_mut().resize_flush_scheduled = true;
        backend
            .dispatch(Msg::PaneResize(1, 40, 12))
            .expect("dispatch first resize");
        backend
            .dispatch(Msg::PaneResize(1, 50, 20))
            .expect("dispatch second resize");
        assert!(
            resizes(&controller_rx).is_empty(),
            "debounced resizes are not sent until the flush"
        );
        assert_eq!(
            backend.state().current().pending_resizes.get(&(false, 1)),
            Some(&(50, 20)),
            "both resizes coalesce into the latest pending size"
        );
        backend
            .dispatch(Msg::FlushPaneResizes {
                epoch: 0,
                generation: 0,
            })
            .expect("dispatch flush");
        assert_eq!(
            resizes(&controller_rx),
            vec![(50, 20)],
            "flush sends only the latest size per pane"
        );

        // A live sidebar drag follows the same debounce path as every other geometry
        // change. Preview state must not hold PTY resizes until pointer release.
        backend.state_mut().sidebar.width_preview = Some(40);
        backend
            .dispatch(Msg::PaneResize(1, 60, 22))
            .expect("dispatch preview resize");
        backend
            .dispatch(Msg::FlushPaneResizes {
                epoch: 0,
                generation: 1,
            })
            .expect("dispatch flush during preview");
        assert_eq!(resizes(&controller_rx), vec![(60, 22)]);
        backend.state_mut().sidebar.width_preview = None;

        backend.state_mut().config.pane.resize_debounce_ms = 0;
        backend
            .dispatch(Msg::PaneResize(1, 61, 23))
            .expect("dispatch immediate resize");
        assert!(
            resizes(&controller_rx).contains(&(61, 23)),
            "zero debounce forwards the geometry report immediately"
        );

        // A flush with no client must hold the size rather than discard it: nothing
        // re-derives one, so dropping it leaves the PTY wrong until the pane's geometry
        // happens to change again.
        let mut backend = TestBackend::new(AppRoot::default());
        backend.set_viewport(viewport);
        let (client, reconnect_rx) = SessionClient::test_channel();
        {
            let state = backend.state_mut();
            state.current_mut().session_attached = true;
            state.current_mut().session_client = Some(client.clone());
            let mut shared = SharedSessionState::new(1);
            shared.controller = Some(1);
            state.current_mut().shared = Some(shared);
        }
        backend.render();
        backend
            .dispatch(Msg::PaneResize(1, 50, 20))
            .expect("dispatch resize");
        // The link drops between the report and the batched flush it armed. Transport
        // state is discarded, but attachment-owned geometry survives and can still move while
        // reconnecting.
        backend.state_mut().current_mut().mark_disconnected();
        {
            let state = backend.state_mut();
            state.runtime_epoch = 1;
            state.current_mut().epoch = 1;
            state.current_mut().resize_flush_scheduled = false;
            state.current_mut().connection = crate::state::ConnectionState::Reconnecting;
            state.current_mut().pending_session_attach = Some(crate::state::PendingSessionAttach {
                epoch: 1,
                request: crate::state::AttachRequest::new(
                    "dev",
                    crate::state::AttachMode::Reconnect,
                ),
                client: None,
                left: None,
                parked_epoch: None,
            });
        }
        backend
            .dispatch(Msg::FlushPaneResizes {
                epoch: 0,
                generation: 1,
            })
            .expect("dispatch stale pre-reconnect timer");
        backend
            .dispatch(Msg::PaneResize(1, 55, 21))
            .expect("dispatch resize while reconnecting");
        backend
            .dispatch(Msg::FlushPaneResizes {
                epoch: 1,
                generation: 2,
            })
            .expect("dispatch flush while disconnected");
        let reconnect_size = *backend
            .state()
            .current()
            .pending_resizes
            .get(&(false, 1))
            .expect("a flush with no client keeps the latest size");

        // The client arriving is what delivers it.
        {
            let state = backend.state_mut();
            state.current_mut().session_client = Some(client);
            state.current_mut().pending_session_attach = None;
            let mut shared = SharedSessionState::new(1);
            shared.controller = Some(1);
            state.current_mut().shared = Some(shared);
        }
        backend
            .dispatch(Msg::FlushPaneResizes {
                epoch: 1,
                generation: 2,
            })
            .expect("dispatch flush after reconnect");
        assert_eq!(
            resizes(&reconnect_rx),
            vec![reconnect_size],
            "the held size reaches the PTY once a client is back"
        );

        // A session switch can race the debounce timer. The attachment and its live client
        // move into the background together, so the stale-epoch timer must finish there.
        let mut backend = TestBackend::new(AppRoot::default());
        backend.set_viewport(viewport);
        let (client, parked_rx) = SessionClient::test_channel();
        {
            let state = backend.state_mut();
            state.runtime_epoch = 7;
            state.current_mut().session_client = Some(client);
            let mut shared = SharedSessionState::new(1);
            shared.controller = Some(1);
            state.current_mut().shared = Some(shared);
            state.current_mut().resize_flush_scheduled = true;
        }
        backend
            .dispatch(Msg::PaneResize(1, 70, 24))
            .expect("dispatch resize before parking");
        let parked_size = *backend
            .state()
            .current()
            .pending_resizes
            .get(&(false, 1))
            .expect("geometry queued before parking");
        {
            let state = backend.state_mut();
            state.park_current(7, crate::state::Attachment::new());
            state.runtime_epoch = 8;
        }
        backend
            .dispatch(Msg::FlushPaneResizes {
                epoch: 7,
                generation: 0,
            })
            .expect("dispatch parked resize flush");
        assert!(resizes(&parked_rx).is_empty());
        {
            let state = backend.state_mut();
            let parked = state.background.get_mut(&7).expect("parked attachment");
            assert_eq!(parked.pending_resizes.get(&(false, 1)), Some(&parked_size));
            parked
                .shared
                .as_mut()
                .expect("parked shared state")
                .controller = None;
            let restored = state.unpark(7, 8).expect("restore parked attachment");
            state.runtime_epoch = restored;
        }
        backend
            .dispatch(Msg::FlushPaneResizes {
                epoch: 7,
                generation: 0,
            })
            .expect("dispatch flush before control returns");
        assert!(resizes(&parked_rx).is_empty());
        assert_eq!(
            backend.state().current().pending_resizes.get(&(false, 1)),
            Some(&parked_size),
            "foreground follower retains geometry until control returns"
        );
        // The restored view reports the size it draws, which replaces the one from before parking.
        backend
            .settle(std::time::Duration::from_millis(50))
            .expect("restored view reports its size");
        let drawn_size = *backend
            .state()
            .current()
            .pending_resizes
            .get(&(false, 1))
            .expect("the drawn size waits for control");
        assert_ne!(drawn_size, parked_size);
        assert!(resizes(&parked_rx).is_empty());
        backend
            .dispatch(Msg::SessionControllerChanged {
                epoch: 7,
                controller: Some(1),
                reason: crate::session::protocol::ControllerChangeReason::Granted,
            })
            .expect("dispatch control reacquisition");
        assert_eq!(
            resizes(&parked_rx),
            vec![drawn_size],
            "held geometry reaches the PTY after foreground control returns"
        );
    });
}

/// Taking control of panes whose grid already matches still has to tell the server this client's
/// cell size: the PTYs otherwise keep reporting the previous controller's pixel geometry.
#[test]
fn gaining_control_publishes_this_clients_cells_for_an_unchanged_grid() {
    use crate::Msg;
    use crate::session::client::{ClientOutbound, SessionClient};
    use crate::session::protocol::ClientMessage;
    use crate::state::SharedSessionState;
    use tui_lipan::TestBackend;

    crate::test_support::on_large_stack(|| {
        let mut backend = TestBackend::new(AppRoot::default());
        let (client, rx) = SessionClient::test_channel();
        let pane_id = {
            let state = backend.state_mut();
            state.runtime_epoch = 7;
            state.current_mut().session_client = Some(client);
            let mut shared = SharedSessionState::new(1);
            shared.controller = Some(2);
            state.current_mut().shared = Some(shared);
            state.current().focused_pane.expect("focused pane")
        };
        // The controller's grid for the pane is the one this client draws.
        backend.render();
        backend
            .settle(std::time::Duration::from_millis(50))
            .expect("first frame");
        let size = *backend
            .state()
            .current()
            .pending_resizes
            .get(&(false, pane_id))
            .expect("drawn size");
        let generation = crate::pane::lifecycle::find_pane(backend.state(), pane_id)
            .expect("pane")
            .pty_generation;
        backend
            .dispatch(Msg::SessionResized {
                epoch: 7,
                pane_id,
                local: false,
                generation,
                cols: size.0,
                rows: size.1,
                cell: None,
            })
            .expect("dispatch the controller's resize");
        assert!(backend.state().current().pending_resizes.is_empty());

        backend
            .dispatch(Msg::SessionControllerChanged {
                epoch: 7,
                controller: Some(1),
                reason: crate::session::protocol::ControllerChangeReason::Granted,
            })
            .expect("dispatch control grant");

        let cell = tui_lipan::host_cell_size();
        let sent: Vec<_> = rx
            .try_iter()
            .filter_map(|message| match message {
                ClientOutbound::Control(ClientMessage::Resize {
                    pane_id,
                    local: false,
                    cols,
                    rows,
                    cell_width,
                    cell_height,
                    ..
                }) => Some((pane_id, (cols, rows), (cell_width, cell_height))),
                _ => None,
            })
            .collect();
        assert_eq!(sent, vec![(pane_id, size, (cell.width, cell.height))]);
    });
}

/// Renders the whole app through every pane style, a view tree deeper than the default test stack
/// holds.
#[test]
fn pane_animation_styles_keep_the_pty_grid_stable_during_open_and_close() {
    crate::test_support::on_large_stack(pane_animation_styles_keep_the_pty_grid_stable);
}

fn pane_animation_styles_keep_the_pty_grid_stable() {
    use crate::layout::anim::{PaneAnimationSnapshot, PaneAnimationStyle, builtin_animation};
    use crate::session::client::{ClientOutbound, SessionClient};
    use crate::state::SharedSessionState;
    use tui_lipan::TestBackend;

    for style in [
        PaneAnimationStyle::Scale,
        PaneAnimationStyle::Portal,
        PaneAnimationStyle::Scan,
        PaneAnimationStyle::Slide,
    ] {
        let mut backend = TestBackend::new(AppRoot::default());
        backend.set_viewport(Rect {
            x: 0,
            y: 0,
            w: 100,
            h: 30,
        });
        let (client, rx) = SessionClient::test_channel();
        {
            let state = backend.state_mut();
            state.current_mut().session_attached = true;
            state.current_mut().session_client = Some(client);
            state.config.pane.resize_debounce_ms = 0;
            let mut shared = SharedSessionState::new(1);
            shared.controller = Some(1);
            state.current_mut().shared = Some(shared);
            state.config.animations.pane_open_style = style;
            state.config.animations.pane_close_style = style;
            let pane = &mut state.current_mut().workspaces[0].panes[0];
            pane.opening = false;
            pane.opening_animation = None;
        }
        backend.render();
        let terminal_key = backend.state().current().workspaces[0].panes[0]
            .keys
            .terminal
            .clone();
        let reported_grid = backend
            .capture_ui_snapshot()
            .widgets
            .iter()
            .find(|widget| widget.key.as_ref() == Some(&terminal_key))
            .expect("settled terminal widget before resize report")
            .rect;
        backend
            .dispatch(crate::Msg::PaneResize(1, reported_grid.w, reported_grid.h))
            .expect("report the settled PTY grid");
        let initial_resizes: Vec<_> = rx
            .try_iter()
            .filter_map(|message| match message {
                ClientOutbound::Control(crate::session::protocol::ClientMessage::Resize {
                    cols,
                    rows,
                    ..
                }) => Some((cols, rows)),
                _ => None,
            })
            .collect();
        assert!(
            !initial_resizes.is_empty(),
            "{style:?} must report its settled PTY grid: {initial_resizes:?}"
        );
        let settled_snapshot = backend.capture_ui_snapshot();
        let settled_terminal_rect = settled_snapshot
            .widgets
            .iter()
            .find(|widget| widget.key.as_ref() == Some(&terminal_key))
            .expect("settled terminal widget")
            .rect;
        {
            let state = backend.state_mut();
            state.animation = crate::layout::anim::GeometryAnimation::Spawn;
            let pane = &mut state.current_mut().workspaces[0].panes[0];
            pane.opening = true;
            let mut spec = builtin_animation(style);
            if style == PaneAnimationStyle::Scale {
                spec.scale_from = 0.6;
                spec.open_duration = std::time::Duration::from_millis(360);
            }
            pane.opening_animation = Some(PaneAnimationSnapshot {
                spec,
                active: true,
                open_delay: std::time::Duration::ZERO,
            });
        }
        backend.render();
        if style == PaneAnimationStyle::Scale {
            let opening_snapshot = backend.capture_ui_snapshot();
            let opening_terminal_rect = opening_snapshot
                .widgets
                .iter()
                .find(|widget| widget.key.as_ref() == Some(&terminal_key))
                .expect("opening terminal widget")
                .rect;
            let opening_clip_rect = opening_snapshot
                .widgets
                .iter()
                .find(|widget| {
                    widget
                        .key
                        .as_ref()
                        .is_some_and(|key| key.as_ref() == "rozi-pane-clip-1")
                })
                .expect("opening Scale clip wrapper")
                .rect;
            assert_eq!(opening_terminal_rect, settled_terminal_rect);
            assert!(opening_clip_rect.w < settled_terminal_rect.w);
            assert!(opening_clip_rect.h < settled_terminal_rect.h);
        }
        backend.advance(std::time::Duration::from_millis(100));
        backend.render();
        if style == PaneAnimationStyle::Scale {
            let mid_snapshot = backend.capture_ui_snapshot();
            let mid_terminal_rect = mid_snapshot
                .widgets
                .iter()
                .find(|widget| widget.key.as_ref() == Some(&terminal_key))
                .expect("mid-animation terminal widget")
                .rect;
            assert_eq!(mid_terminal_rect, settled_terminal_rect);
        }
        backend.advance(std::time::Duration::from_millis(100));
        backend.render();
        let resize_count = rx
            .try_iter()
            .filter(|message| {
                matches!(
                    message,
                    ClientOutbound::Control(crate::session::protocol::ClientMessage::Resize { .. })
                )
            })
            .count();
        assert_eq!(resize_count, 0, "{style:?} emitted a transient PTY resize");
    }

    let mut backend = TestBackend::new(AppRoot::default());
    backend.set_viewport(Rect {
        x: 0,
        y: 0,
        w: 100,
        h: 30,
    });
    let (client, rx) = SessionClient::test_channel();
    {
        let state = backend.state_mut();
        state.current_mut().session_attached = true;
        state.current_mut().session_client = Some(client);
        state.config.pane.resize_debounce_ms = 0;
        let mut shared = SharedSessionState::new(1);
        shared.controller = Some(1);
        state.current_mut().shared = Some(shared);
        state.config.animations.pane_open_style = PaneAnimationStyle::Scale;
        state.config.animations.pane_close_style = PaneAnimationStyle::Scale;
        let pane = &mut state.current_mut().workspaces[0].panes[0];
        pane.opening = false;
        pane.opening_animation = None;
    }
    backend.render();
    let _ = rx.try_iter().collect::<Vec<ClientOutbound>>();
    let terminal_key = backend.state().current().workspaces[0].panes[0]
        .keys
        .terminal
        .clone();
    let reported_grid = backend
        .capture_ui_snapshot()
        .widgets
        .iter()
        .find(|widget| widget.key.as_ref() == Some(&terminal_key))
        .expect("settled terminal widget before close resize report")
        .rect;
    backend
        .dispatch(crate::Msg::PaneResize(1, reported_grid.w, reported_grid.h))
        .expect("report the attached settled PTY grid before close");
    let attached_resizes: Vec<_> = rx
        .try_iter()
        .filter(|message| {
            matches!(
                message,
                ClientOutbound::Control(crate::session::protocol::ClientMessage::Resize { .. })
            )
        })
        .collect();
    assert!(
        !attached_resizes.is_empty(),
        "Scale close must begin from an attached resize report"
    );
    let settled_snapshot = backend.capture_ui_snapshot();
    let settled_terminal_rect = settled_snapshot
        .widgets
        .iter()
        .find(|widget| widget.key.as_ref() == Some(&terminal_key))
        .expect("settled terminal widget before close")
        .rect;
    {
        let state = backend.state_mut();
        state.animation = crate::layout::anim::GeometryAnimation::Close;
        let pane = &mut state.current_mut().workspaces[0].panes[0];
        pane.closing = true;
        pane.floating_rect = FloatRect {
            x: 0.0,
            y: 1.0,
            w: 100.0,
            h: 28.0,
        };
        let mut spec = builtin_animation(PaneAnimationStyle::Scale);
        spec.scale_from = 0.6;
        spec.close_duration = std::time::Duration::from_millis(360);
        pane.closing_animation = Some(PaneAnimationSnapshot {
            spec,
            active: true,
            open_delay: std::time::Duration::ZERO,
        });
    }
    backend.render();
    let closing_snapshot = backend.capture_ui_snapshot();
    assert_eq!(
        closing_snapshot
            .widgets
            .iter()
            .find(|widget| widget.key.as_ref() == Some(&terminal_key))
            .expect("closing terminal widget")
            .rect,
        settled_terminal_rect
    );
    let closing_clip_rect = closing_snapshot
        .widgets
        .iter()
        .find(|widget| {
            widget
                .key
                .as_ref()
                .is_some_and(|key| key.as_ref() == "rozi-pane-clip-1")
        })
        .expect("closing Scale clip wrapper")
        .rect;
    assert!(closing_clip_rect.w < settled_terminal_rect.w);
    assert!(closing_clip_rect.h < settled_terminal_rect.h);
    backend.advance(std::time::Duration::from_millis(180));
    backend.render();
    let mid_closing_snapshot = backend.capture_ui_snapshot();
    assert_eq!(
        mid_closing_snapshot
            .widgets
            .iter()
            .find(|widget| widget.key.as_ref() == Some(&terminal_key))
            .expect("mid-close terminal widget")
            .rect,
        settled_terminal_rect
    );
    backend.advance(std::time::Duration::from_millis(180));
    backend.render();
    let close_resizes: Vec<_> = rx
        .try_iter()
        .filter_map(|message| match message {
            ClientOutbound::Control(crate::session::protocol::ClientMessage::Resize {
                cols,
                rows,
                ..
            }) => Some((cols, rows)),
            _ => None,
        })
        .collect();
    assert!(
        close_resizes.is_empty(),
        "custom Scale close emitted transient PTY grids: {close_resizes:?}"
    );
}

#[test]
fn linked_input_uses_source_modes_permissions_and_launch_even_with_sync_enabled() {
    use crate::Msg;
    use crate::session::client::{ClientOutbound, SessionClient};
    use crate::session::protocol::{ClientMessage, SessionInstanceId};
    use crate::state::{Attachment, ConnectionState, SharedSessionState};
    use tui_lipan::TestBackend;

    crate::test_support::on_deeper_stack(|| {
        crate::test_support::isolate_user_dirs();
        let mut ui = TestBackend::new(AppRoot::default());
        let state = ui.state_mut();
        let (host, here) = SessionClient::test_channel();
        state.current_mut().session_client = Some(host);
        let (client, there) = SessionClient::test_channel();
        let mut source = Attachment::new();
        source.epoch = 42;
        source.connection = ConnectionState::Connected;
        source.session_attached = true;
        source.session_client = Some(client);
        source.shared = Some(SharedSessionState::new(1));
        let instance = SessionInstanceId::for_test("source");
        source.session_instance = Some(instance.clone());
        let mut original = Pane::new(1, 100, rect());
        original.opening = false;
        original.terminal_active = true;
        original.pty_generation = 3;
        original.link_launch = Some(17);
        original.terminal.bind_session(1, 3);
        original
            .terminal
            .process_server_output(b"\x1b[>11u\x1b[?2004h");
        source.workspaces[0].panes.push(original);
        state.background.insert(42, source);
        let id = u32::MAX - 1;
        let mut tile = Pane::new(id, 100, rect());
        tile.linked = Some(crate::control::LinkedPaneRef {
            session_instance: instance,
            pane_id: 1,
            generation: 3,
            launch: 17,
        });
        tile.opening = false;
        tile.terminal_active = true;
        let workspace = &mut state.current_mut().workspaces[0];
        let native = workspace.panes[0].id;
        workspace.panes.push(tile);
        crate::layout::tiling::append_tiled_window(workspace, id);
        workspace.synchronized = true;
        assert_eq!(synchronized_key_targets(state, native), vec![native]);
        assert_eq!(synchronized_key_targets(state, id), vec![id]);

        let press = key(KeyCode::Char('b'), KeyMods::NONE)
            .with_physical(Some(tui_lipan::PhysicalKey::KeyB));
        ui.dispatch(Msg::PaneKey(id, press)).unwrap();
        ui.dispatch(Msg::PaneKey(
            native,
            press.with_kind(tui_lipan::KeyEventKind::Release),
        ))
        .unwrap();
        let paste = || {
            Msg::PanePaste(
                id,
                TerminalPasteEvent {
                    content: ClipboardContent::Text("text".into()),
                    origin: PasteOrigin::Clipboard,
                },
            )
        };
        ui.dispatch(paste()).unwrap();

        ui.state_mut()
            .background
            .get_mut(&42)
            .unwrap()
            .shared
            .as_mut()
            .unwrap()
            .read_only = true;
        ui.dispatch(Msg::PaneKey(id, press)).unwrap();
        ui.dispatch(paste()).unwrap();
        let source = ui.state_mut().background.get_mut(&42).unwrap();
        source.shared.as_mut().unwrap().read_only = false;
        source.find_pane_mut(1).unwrap().link_launch = Some(18);
        ui.dispatch(Msg::PaneKey(id, press)).unwrap();
        ui.dispatch(paste()).unwrap();

        let inputs = there
            .try_iter()
            .filter_map(|msg| match msg {
                ClientOutbound::Control(ClientMessage::LinkedInput {
                    pane_id,
                    generation,
                    launch,
                    bytes,
                    ..
                }) => {
                    assert_eq!((pane_id, generation, launch), (1, 3, 17));
                    Some(bytes)
                }
                ClientOutbound::PaneInput { .. } => panic!("missing launch guard"),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(
            inputs,
            [
                b"\x1b[98u".as_slice(),
                b"\x1b[98;1:3u",
                b"\x1b[200~text\x1b[201~"
            ]
        );
        assert!(!here.try_iter().any(|msg| matches!(
            msg,
            ClientOutbound::PaneInput { .. }
                | ClientOutbound::Control(ClientMessage::LinkedInput { .. })
        )));
    });
}

#[test]
fn synchronized_targets_exclude_floating_and_scratch() {
    let mut state = State::new(crate::config::Config::default(), Theme::default());
    state.current_mut().workspaces[0]
        .panes
        .push(Pane::new(2, 100, rect()));
    let mut floating = Pane::new(3, 100, rect());
    floating.floating = true;
    state.current_mut().workspaces[0].panes.push(floating);
    state.current_mut().workspaces[0]
        .panes
        .push(Pane::new(4, 100, rect()));
    state.scratch.panes.push(Pane::new(5, 100, rect()));

    // Without synchronization a key reaches only its own pane.
    assert_eq!(synchronized_key_targets(&state, 1), vec![1]);

    state.current_mut().workspaces[0].synchronized = true;
    assert_eq!(synchronized_key_targets(&state, 1), vec![1, 2, 4]);
    assert_eq!(synchronized_key_targets(&state, 3), vec![3]);
    assert_eq!(synchronized_key_targets(&state, 5), vec![5]);
}

/// Moving a pane's scrollback is a repaint: the terminal reads its screen when it paints. A fast
/// wheel or scrollbar drag sends one of these per pointer report, so a rebuild here is paid for
/// every pane, the workbar, and the sidebar each time. What the view itself derives from the rows
/// on screen - search highlights and hint labels - and acknowledged attention marks still rebuild.
#[test]
fn pane_scroll_repaints_unless_the_view_reads_the_offset() {
    use crate::Msg;
    use crate::state::{HintModeState, ScrollbackMatch, ScrollbackSearchState};
    use tui_lipan::TestBackend;

    crate::test_support::on_large_stack(|| {
        let mut backend = TestBackend::new(AppRoot::default());
        let id = backend.state().focused_pane().expect("fresh pane focus");
        backend.set_viewport(Rect {
            x: 0,
            y: 0,
            w: 80,
            h: 24,
        });
        {
            let pane = &mut backend.state_mut().current_mut().workspaces[0].panes[0];
            pane.opening = false;
            pane.terminal_active = true;
            pane.terminal
                .process_server_output("history\r\n".repeat(80).as_bytes());
            pane.activity.has_unseen_output = false;
        }
        backend.render();

        let level = |backend: &mut TestBackend<AppRoot>, offset| {
            backend
                .update_level(Msg::PaneScroll(id, offset))
                .expect("scroll pane")
        };
        assert_eq!(level(&mut backend, 3), UpdateLevel::Paint);
        assert_eq!(
            level(&mut backend, 3),
            UpdateLevel::None,
            "an unmoved offset"
        );

        backend.state_mut().current_mut().workspaces[0].panes[0]
            .activity
            .has_unseen_output = true;
        assert_eq!(
            level(&mut backend, 4),
            UpdateLevel::Full,
            "acknowledging the pane changes its chrome"
        );

        let mut search = ScrollbackSearchState::new(id);
        search.replace_results(
            vec![ScrollbackMatch {
                offset: 0,
                line: 0,
                end_line: 0,
                start_col: 0,
                end_col: 7,
                start_byte: 0,
                end_byte: 7,
                text: "history".into(),
                pane: id,
            }],
            false,
        );
        backend.state_mut().search = Some(search);
        assert_eq!(
            level(&mut backend, 5),
            UpdateLevel::Full,
            "search highlights are found in the rows on screen"
        );
        backend.state_mut().search = None;

        backend.state_mut().hint_mode = Some(HintModeState {
            target: id,
            matches: Vec::new(),
            labels: Vec::new(),
            input: String::new(),
            offset: 5,
        });
        assert_eq!(
            level(&mut backend, 6),
            UpdateLevel::Full,
            "hint labels are pinned to the rows on screen"
        );
    });
}

mod finished_rows_notice {
    use crate::session::protocol::{
        AgentIdentity, AgentRef, DetectedAgent, DetectedAgentState, PaneRef, PublishedRow,
        SessionInstanceId,
    };

    fn row(id: &str, title: &str, active: bool) -> PublishedRow {
        PublishedRow {
            publisher: "sessions".into(),
            kind: crate::session::protocol::PublisherKind::Agent,
            live_session: None,
            reported: false,
            id: id.to_string(),
            title: title.to_string(),
            status: "done".to_string(),
            reason: None,
            active,
            work_started_at: None,
            cwd: None,
            project: None,
            native_session: None,
        }
    }

    /// A Claude client in pane 23 publishing `rows`, as a sessions extension does.
    fn publisher(rows: Vec<PublishedRow>) -> crate::state::Pane {
        let mut pane = crate::state::Pane::new(
            23,
            100,
            tui_lipan::FloatRect {
                x: 0.0,
                y: 0.0,
                w: 20.0,
                h: 10.0,
            },
        );
        pane.terminal.detected_agent = Some(DetectedAgent {
            blocker: None,
            agent: AgentIdentity::new("claude", "Claude Code").into(),
            state: DetectedAgentState::Idle,
        });
        pane.agents = rows
            .iter()
            .enumerate()
            .map(|(index, row)| {
                AgentRef {
                    pane: PaneRef {
                        session_instance: SessionInstanceId::for_test("server"),
                        pane_id: pane.id,
                        generation: pane.pty_generation,
                    },
                    slot: Some(row.key()),
                    incarnation: index as u64 + 2,
                }
                .into()
            })
            .collect();
        pane.terminal.published_rows = rows;
        pane
    }

    fn finished(ids: &[&str]) -> Vec<crate::session::protocol::RowKey> {
        ids.iter()
            .map(|id| crate::session::protocol::RowKey::new("sessions", *id))
            .collect()
    }

    #[test]
    fn a_background_row_is_named_by_its_own_title_not_the_panes() {
        let pane = publisher(vec![
            row("shown", "stale code after extension update", true),
            row("bg", "fix login redirect", false),
        ]);
        assert_eq!(
            super::super::finished_rows_notice(&pane, &finished(&["bg"])).as_deref(),
            Some("fix login redirect in pane 23 is done")
        );
    }

    #[test]
    fn an_untitled_row_is_named_as_the_sidebar_numbers_it() {
        let pane = publisher(vec![row("shown", "", true), row("bg", "  ", false)]);
        assert_eq!(
            super::super::finished_rows_notice(&pane, &finished(&["bg"])).as_deref(),
            Some("Claude Code #2 in pane 23 is done")
        );
    }

    #[test]
    fn several_rows_finishing_together_are_named_together() {
        let pane = publisher(vec![
            row("a", "docs", false),
            row("shown", "on screen", true),
            row("c", "tests", false),
        ]);
        assert_eq!(
            super::super::finished_rows_notice(&pane, &finished(&["a", "shown", "c"])).as_deref(),
            Some("docs, tests in pane 23 are done"),
            "the row on screen is the pane's own news, not this notice's"
        );
    }

    #[test]
    fn an_untitled_row_without_a_detected_agent_never_shows_its_opaque_id() {
        // A generic publisher: no detected agent, and a row that has not titled itself yet.
        let mut pane = publisher(vec![
            row("shown", "on screen", true),
            row("ses_9f2c", "", false),
        ]);
        pane.terminal.detected_agent = None;
        pane.title = "build watcher".to_string();
        let notice = super::super::finished_rows_notice(&pane, &finished(&["ses_9f2c"]))
            .expect("a background row finished");
        assert!(!notice.contains("ses_9f2c"), "{notice}");
        assert_eq!(notice, "build watcher in pane 23 is done");
    }

    /// An activity row behind a detected agent is not that agent's session: untitled, it is named
    /// after the pane, never `Claude Code #n`.
    #[test]
    fn an_untitled_activity_row_never_borrows_the_detected_agents_name() {
        let mut activity = row("ci", "", false);
        activity.kind = crate::session::protocol::PublisherKind::Activity;
        let mut pane = publisher(vec![row("shown", "on screen", true), activity]);
        pane.title = "build watcher".to_string();
        assert_eq!(
            super::super::finished_rows_notice(&pane, &finished(&["ci"])).as_deref(),
            Some("build watcher in pane 23 is done")
        );
    }

    #[test]
    fn rows_on_screen_or_unknown_raise_nothing() {
        let pane = publisher(vec![
            row("shown", "on screen", true),
            row("bg", "work", false),
        ]);
        assert_eq!(
            super::super::finished_rows_notice(&pane, &finished(&["shown"])),
            None
        );
        assert_eq!(
            super::super::finished_rows_notice(&pane, &finished(&["gone"])),
            None
        );
    }
}

#[test]
fn only_button_transitions_request_an_immediate_pointer_response() {
    use crate::session::client::{ClientOutbound, SessionClient};
    crate::test_support::on_large_stack(|| {
        crate::test_support::isolate_user_dirs();
        let mut backend = tui_lipan::TestBackend::new(AppRoot::default());
        let (client, outbound) = SessionClient::test_channel();
        backend.state_mut().current_mut().session_client = Some(client);
        let id = backend.state().focused_pane().unwrap();
        backend.render();
        for (kind, immediate) in [
            (MouseKind::Moved, false),
            (MouseKind::Down(MouseButton::Left), true),
            (MouseKind::Drag(MouseButton::Left), false),
            (MouseKind::Up(MouseButton::Left), true),
            (MouseKind::ScrollDown, false),
        ] {
            let event = crate::test_support::forwarded_mouse(kind, vec![1]);
            backend.dispatch(crate::Msg::PaneMouse(id, event)).unwrap();
            assert!(
                outbound.try_iter().any(|message| matches!(
                    message, ClientOutbound::PaneInput { pane_id, latency_sensitive, .. }
                        if pane_id == id && latency_sensitive == immediate
                )),
                "{kind:?}"
            );
        }
    });
}

#[test]
fn structured_forwarding_delivers_authoritative_payloads_without_reencoding() {
    use crate::session::client::{ClientOutbound, SessionClient};
    crate::test_support::on_large_stack(|| {
        let mut backend = tui_lipan::TestBackend::new(AppRoot::default());
        let (client, outbound) = SessionClient::test_channel();
        backend.state_mut().current_mut().session_client = Some(client);
        let id = backend.state().focused_pane().unwrap();
        backend.render();
        let bytes = b"opaque authoritative reports, including repetitions".to_vec();
        let mut event = crate::test_support::forwarded_mouse(MouseKind::ScrollUp, bytes.clone());
        event.mods = KeyMods::CTRL;
        event.cell = (19, 9);
        event.pixel = Some((157, 151));
        event.repeat_count = 3;
        event.mouse_mode.encoding = MouseEncoding::SgrPixels;
        backend.dispatch(crate::Msg::PaneMouse(id, event)).unwrap();
        let sent = outbound
            .try_iter()
            .find_map(|message| match message {
                ClientOutbound::PaneInput {
                    pane_id,
                    bytes,
                    latency_sensitive,
                    ..
                } => {
                    assert_eq!(pane_id, id);
                    assert!(!latency_sensitive);
                    Some(bytes)
                }
                _ => None,
            })
            .expect("forwarded input");
        assert_eq!(sent, bytes);
    });
}

#[test]
fn desktop_copy_toast_renews_and_disabling_it_keeps_errors_visible() {
    use crate::Msg::MouseCopyFinished;
    use tui_lipan::TestBackend;
    use tui_lipan::host::{ClipboardSelection, ServiceError};

    crate::test_support::on_large_stack(|| {
        crate::test_support::isolate_user_dirs();
        let mut backend = TestBackend::new(AppRoot::default());
        let copied = MouseCopyFinished(Ok(ClipboardSelection::Clipboard));
        backend.dispatch(copied.clone()).unwrap();
        let first = backend.state().newest_toast.expect("copy confirmation");
        backend.dispatch(copied).unwrap();
        assert_eq!(backend.state().newest_toast, Some(first));

        backend.state_mut().config.clipboard.copy_toast = false;
        backend
            .dispatch(MouseCopyFinished(Ok(ClipboardSelection::Primary)))
            .unwrap();
        assert_eq!(backend.state().newest_toast, Some(first));
        backend
            .dispatch(MouseCopyFinished(Err(ServiceError::Unsupported)))
            .unwrap();
        assert!(
            backend
                .state()
                .replaceable_toasts
                .values()
                .any(|toast| toast.content().starts_with("Copy failed"))
        );
    });
}

#[test]
fn predictive_echo_only_decorates_the_remote_view_until_the_host_replies() {
    use crate::config::PredictiveEcho;
    use crate::session::client::SessionClient;
    use crate::session::remote::RemoteTarget;
    use crate::state::ConnectionState;
    use tui_lipan::TestBackend;

    crate::test_support::on_large_stack(|| {
        crate::test_support::isolate_user_dirs();
        let mut backend = TestBackend::new(AppRoot::default());
        let (client, _rx) = SessionClient::test_channel();
        let state = backend.state_mut();
        state.config.animations.enabled = false;
        state.config.remote.predictive_echo = PredictiveEcho::Always;
        let epoch = state.runtime_epoch;
        let attachment = state.current_mut();
        attachment.session_client = Some(client);
        attachment.session_name = Some("dev".into());
        attachment.session_attached = true;
        attachment.connection = ConnectionState::Connected;
        let pane = &mut attachment.workspaces[0].panes[0];
        pane.opening = false;
        pane.terminal_active = true;
        let (pane_id, generation) = (pane.id, pane.pty_generation);
        let out = |bytes: &[u8]| crate::Msg::SessionOutput {
            media: None,
            metadata: Default::default(),
            epoch,
            pane_id,
            local: false,
            generation,
            bytes: bytes.to_vec(),
        };
        let type_keys = |backend: &mut TestBackend<AppRoot>, text: &str| {
            for ch in text.chars() {
                backend
                    .send_key(key(KeyCode::Char(ch), KeyMods::NONE))
                    .unwrap();
            }
        };
        backend.render();
        backend.focus_next();
        backend.dispatch(out(b"$ ")).unwrap();
        type_keys(&mut backend, "gi");
        backend.dispatch(out(b"gi")).unwrap();
        type_keys(&mut backend, "t");
        assert!(
            !backend
                .capture_frame()
                .to_fixed_grid_lines()
                .join("")
                .contains("$ git")
        );
        backend.dispatch(out(b"t\r\n$ ")).unwrap();

        backend.state_mut().current_mut().remote_target = Some(RemoteTarget::Alias("box".into()));
        type_keys(&mut backend, "gi");
        // A light editor may set both colors on its input line in a dark rozi window.
        backend
            .dispatch(out(b"\x1b[38;2;12;20;36;48;2;250;250;250mgi    \x1b[4D"))
            .unwrap();
        let before = backend.capture_frame().cursor.unwrap();
        type_keys(&mut backend, "tx");
        let frame = backend.capture_frame();
        let (x, y) = (before.x, before.y);
        assert_eq!(frame.cell(x, y).symbol, "t");
        assert_eq!(frame.cell(x, y).bg, Color::rgb(250, 250, 250));
        assert_eq!(frame.cell(x, y).fg, Color::rgb(12, 20, 36));
        assert!(frame.cell(x, y).modifiers.underline.is_some());
        assert_eq!(frame.cursor.unwrap().x, x + 2);
        let pane = &backend.state().current().workspaces[0].panes[0];
        assert!(!pane.terminal.capture_text().contains("gitx"));
        assert!(!pane.terminal.capture_scrollback_text(None).contains("gitx"));

        // A status line shouldn't disturb predictions or rebuild the window.
        assert_eq!(
            backend
                .update_level(out(b"\x1b7\x1b[4;1Hstatus\x1b8"))
                .unwrap(),
            UpdateLevel::TerminalPaint
        );
        backend.refresh_live_terminals();
        assert_eq!(backend.capture_frame().cell(x, y).symbol, "t");
        backend.dispatch(out(b"t")).unwrap();
        let frame = backend.capture_frame();
        assert!(frame.cell(x, y).modifiers.underline.is_none());
        assert!(frame.cell(x + 1, y).modifiers.underline.is_some());
        backend.dispatch(out(b"X")).unwrap();
        assert_eq!(backend.capture_frame().cell(x + 1, y).symbol, "X");

        type_keys(&mut backend, "ab");
        backend.dispatch(out(b"ab")).unwrap();
        type_keys(&mut backend, "c");
        assert!(
            backend
                .capture_frame()
                .cell(x + 4, y)
                .modifiers
                .underline
                .is_some()
        );
        backend.send_paste("xyz").unwrap();
        assert!(
            backend
                .capture_frame()
                .cell(x + 4, y)
                .modifiers
                .underline
                .is_none()
        );
        backend.dispatch(out(b"cxyz")).unwrap();
        type_keys(&mut backend, "ab");
        backend.dispatch(out(b"ab")).unwrap();
        backend
            .send_key(key(KeyCode::Enter, KeyMods::NONE))
            .unwrap();
        type_keys(&mut backend, "secret");
        assert!(
            !backend
                .capture_frame()
                .to_fixed_grid_lines()
                .join("")
                .contains("secret")
        );
    });
}
