//! Coming back to a session this client left in control: a client that took control meanwhile is
//! named, so becoming a follower does not look like a fault.

use rozi::session::discovery::{DiscoveredSession, DiscoveredSessionStatus};
use rozi::state::{SessionPickerState, SharedSessionState};
use rozi::{AppRoot, Msg};
use tui_lipan::TestBackend;
use tui_lipan::prelude::*;

const VIEWPORT: Rect = Rect {
    x: 0,
    y: 0,
    w: 100,
    h: 30,
};

fn session_row(name: &str) -> DiscoveredSession {
    DiscoveredSession {
        name: name.to_string(),
        origin: Default::default(),
        ephemeral: false,
        host: None,
        remote_target: None,
        status: DiscoveredSessionStatus::Running {
            terminal_engine: None,
            panes: 1,
            has_layout: true,
            clients: 2,
            effective_protocol: None,
            rozi_version: None,
        },
    }
}

/// Switch from `work` back to `dev`, parked with `controller` holding its lease.
fn return_to_dev(controller: Option<u64>, left_in_control: bool) -> TestBackend<AppRoot> {
    let mut backend = TestBackend::new(AppRoot::default());
    backend.set_viewport(VIEWPORT);
    {
        let state = backend.state_mut();
        state.current_mut().session_name = Some("work".into());
        state.current_mut().session_attached = true;
        state.current_mut().pending_session_attach = None;
        let mut parked = rozi::state::Attachment::new();
        parked.session_name = Some("dev".into());
        parked.session_attached = true;
        let mut shared = SharedSessionState::new(1);
        shared.controller = controller;
        shared.left_in_control = left_in_control;
        parked.shared = Some(shared);
        state.background.insert(7, parked);
        state.show_session_picker = true;
        state.session_picker = Some(SessionPickerState::new(vec![session_row("dev")]));
    }
    backend.dispatch(Msg::SessionPickerActivate(0)).unwrap();
    assert_eq!(
        backend.state().current().session_name.as_deref(),
        Some("dev")
    );
    backend
}

fn screen(backend: &mut TestBackend<AppRoot>) -> String {
    backend.render();
    backend.advance(std::time::Duration::from_millis(200));
    backend.capture_frame().plain_text()
}

#[test]
fn returning_names_the_client_that_took_control_meanwhile() {
    rozi::test_support::on_deeper_stack(|| {
        rozi::test_support::isolate_user_dirs();
        let mut backend = return_to_dev(Some(2), true);
        let rendered = screen(&mut backend);
        assert!(
            rendered.contains("Layout controlled by client 2"),
            "{rendered}"
        );
        let shared = backend.state().current().shared.as_ref().unwrap();
        assert!(!shared.left_in_control, "the notice is shown once");
    });
}

#[test]
fn returning_to_a_free_lease_says_nothing() {
    rozi::test_support::on_deeper_stack(|| {
        rozi::test_support::isolate_user_dirs();
        let mut backend = return_to_dev(None, true);
        let rendered = screen(&mut backend);
        assert!(!rendered.contains("Layout controlled"), "{rendered}");
        assert!(!rendered.contains("Nobody controls"), "{rendered}");
    });
}

/// The server's answer to coming back can name another client that took control in the meantime.
#[test]
fn a_takeover_that_beats_the_return_is_named_too() {
    rozi::test_support::on_deeper_stack(|| {
        rozi::test_support::isolate_user_dirs();
        let mut backend = return_to_dev(None, true);
        let epoch = backend.state().runtime_epoch;
        backend
            .dispatch(Msg::SessionControllerChanged {
                epoch,
                controller: Some(3),
                reason: rozi::session::protocol::ControllerChangeReason::Granted,
            })
            .unwrap();
        let rendered = screen(&mut backend);
        assert!(
            rendered.contains("Layout controlled by client 3"),
            "{rendered}"
        );
    });
}

/// A client that was following when it left is not told again who controls the session.
#[test]
fn a_follower_coming_back_is_not_told_again() {
    rozi::test_support::on_deeper_stack(|| {
        rozi::test_support::isolate_user_dirs();
        let mut backend = return_to_dev(Some(2), false);
        let rendered = screen(&mut backend);
        assert!(!rendered.contains("Layout controlled"), "{rendered}");
    });
}

/// A follower that parks leaves the controller in place, and the server says nothing about it, so
/// the cached controller must survive: otherwise the lease would look free on return.
#[test]
fn a_parked_follower_still_knows_who_controls() {
    rozi::test_support::on_deeper_stack(|| {
        rozi::test_support::isolate_user_dirs();
        let mut backend = TestBackend::new(AppRoot::default());
        backend.set_viewport(VIEWPORT);
        {
            let state = backend.state_mut();
            state.current_mut().session_name = Some("dev".into());
            state.current_mut().session_attached = true;
            state.current_mut().pending_session_attach = None;
            let mut shared = SharedSessionState::new(1);
            shared.controller = Some(2);
            state.current_mut().shared = Some(shared);
            let mut parked = rozi::state::Attachment::new();
            parked.session_name = Some("work".into());
            parked.session_attached = true;
            state.background.insert(7, parked);
            state.show_session_picker = true;
            state.session_picker = Some(SessionPickerState::new(vec![session_row("work")]));
        }
        backend.dispatch(Msg::SessionPickerActivate(0)).unwrap();
        let state = backend.state();
        assert_eq!(state.current().session_name.as_deref(), Some("work"));
        let dev = state
            .background
            .values()
            .find(|attachment| attachment.session_name.as_deref() == Some("dev"))
            .unwrap();
        let shared = dev.shared.as_ref().unwrap();
        assert_eq!(shared.controller, Some(2));
        assert!(!shared.takes_control_outright());
    });
}
