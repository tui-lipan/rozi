//! Sessions coming back by themselves once their host answers again.

use std::sync::mpsc::Receiver;

use crate::layout::shared::SharedLayout;
use crate::msg::HostMsg;
use crate::session::client::{ClientOutbound, SessionClient};
use crate::session::discovery::{DiscoveredSession, DiscoveredSessionStatus};
use crate::session::protocol::{ClientMessage, PaneMeta, SessionInstanceId};
use crate::session::remote::RemoteTarget;
use crate::state::{AttachPrompting, Attachment, AttachmentId, ConnectionState, HostProbe};
use crate::view::vocabulary::session_presence_for;
use crate::{AppRoot, Msg};
use tui_lipan::TestBackend;

/// The id `dev` is parked under before anything reconnects it.
const PARKED: AttachmentId = 41;

struct Rig {
    backend: TestBackend<AppRoot>,
    target: RemoteTarget,
}

impl Rig {
    /// `local` on screen, and `dev` on a host in the background with its connection up.
    fn run(body: impl FnOnce(Rig) + Send + 'static) {
        crate::test_support::on_large_stack(move || {
            crate::test_support::isolate_user_dirs();
            let _persist = crate::test_support::lock_persisted_state();
            let _restore = crate::test_support::preserve_persisted_state();
            let mut backend = TestBackend::new(AppRoot::default());
            // `.invalid` never resolves, so a reconnect's real ssh cannot reach anything.
            let target = RemoteTarget::Alias("background-reconnect.invalid".into());
            let state = backend.state_mut();
            state.command_link = None;
            state.sidebar.hide_all();
            // Configured, so that opening Sessions keeps it.
            state.config.remote.hosts.insert(
                target.display_label(),
                crate::config::RemoteHostConfig::default(),
            );
            state.remote.hosts.seed(&state.config.remote, &[], &[], &[]);
            state.remote.hosts.get_mut(&target).unwrap().probe = HostProbe::Reached;
            state
                .remote
                .monitors
                .push(crate::session::remote::monitor::Monitor::dormant(
                    target.clone(),
                    7,
                ));
            // `dev` keeps the pane the client starts with.
            let dev = state.current_mut();
            dev.session_name = Some("dev".into());
            dev.remote_host = Some(target.display_label());
            dev.remote_target = Some(target.clone());
            dev.connection = ConnectionState::Connected;
            dev.session_attached = true;
            dev.pending_session_attach = None;
            let mut local = Attachment::new();
            local.session_name = Some("local".into());
            local.connection = ConnectionState::Connected;
            local.session_attached = true;
            local.session_client = Some(SessionClient::test_channel().0);
            state.park_current(PARKED, local);
            state.runtime_epoch = 1;
            state.current_mut().epoch = 1;
            body(Rig { backend, target });
        });
    }

    fn send(&mut self, message: Msg) {
        self.backend.update_level(message).unwrap();
    }

    fn drop_connection(&mut self) {
        let (epoch, _) = self.dev();
        self.send(Msg::SessionDisconnected {
            epoch,
            name: "dev".into(),
        });
    }

    fn host_reports(&mut self, rows: Result<Vec<DiscoveredSessionStatus>, String>) {
        let target = self.target.clone();
        self.send(Msg::HostMetadata {
            target: target.clone(),
            generation: 7,
            rows: rows.map(|statuses| {
                statuses
                    .into_iter()
                    .map(|status| DiscoveredSession {
                        name: "dev".into(),
                        origin: Default::default(),
                        host: Some(target.display_label()),
                        remote_target: Some(target.clone()),
                        ephemeral: false,
                        status,
                    })
                    .collect()
            }),
            agents: Vec::new(),
            projects: Vec::new(),
        });
    }

    fn host_lists_dev(&mut self) {
        self.host_reports(Ok(vec![running()]));
    }

    fn dev(&self) -> (AttachmentId, &Attachment) {
        let state = self.backend.state();
        let id = state
            .parked_attachment_id("dev", Some(&self.target))
            .expect("dev is held in the background");
        (id, &state.background[&id])
    }

    fn label(&self) -> &'static str {
        session_presence_for(self.backend.state(), "dev", Some(&self.target)).label()
    }

    /// The reconnect under way for `dev`. Its worker is stopped, so the test decides how it lands.
    fn attempt(&self) -> Option<u64> {
        let pending = self.dev().1.pending_session_attach.as_ref()?;
        crate::session::bootstrap::cancel_remote_attach(pending.epoch);
        Some(pending.epoch)
    }

    fn land(&mut self, epoch: u64, layout: Option<SharedLayout>) -> Receiver<ClientOutbound> {
        let (client, sent) = SessionClient::test_channel();
        self.send(Msg::SessionConnected {
            epoch,
            name: "dev".into(),
            client,
        });
        let panes = layout
            .iter()
            .flat_map(|layout| &layout.workspaces)
            .flat_map(|workspace| &workspace.panes)
            .map(|pane| {
                let mut meta = PaneMeta::for_test(pane.pane_id, pane.generation, 1000);
                meta.program_title = Some(format!("program {}", pane.pane_id));
                meta
            })
            .collect();
        self.send(Msg::SessionAttached {
            epoch,
            session_instance: SessionInstanceId::for_test("dev"),
            session: "dev".into(),
            client_id: 3,
            panes,
            layout_rev: 6,
            layout,
            // The server hands a free lease to whoever attaches.
            controller: Some(3),
            clients: Vec::new(),
            input_locked: false,
            allow_takeover: true,
            read_only: false,
            origin: Default::default(),
            handoff_claimed: None,
        });
        sent
    }

    /// `dev`'s layout with a pane another client added while the connection was down.
    fn layout_with_added_pane(&mut self) -> SharedLayout {
        let (id, _) = self.dev();
        let state = self.backend.state_mut();
        let dev = state.background.remove(&id).unwrap();
        let shown = std::mem::replace(&mut state.attachment, dev);
        let mut layout = crate::layout::shared::shared_layout_from_state(state, (100, 28));
        let dev = std::mem::replace(&mut state.attachment, shown);
        state.background.insert(id, dev);
        let mut added = layout.workspaces[0].panes[0].clone();
        added.pane_id = 2;
        added.generation = 7;
        layout.workspaces[0].panes.push(added);
        layout
    }
}

fn running() -> DiscoveredSessionStatus {
    DiscoveredSessionStatus::Running {
        terminal_engine: None,
        panes: 1,
        clients: 0,
        has_layout: true,
        effective_protocol: None,
        rozi_version: None,
    }
}

fn parked_requests(sent: &Receiver<ClientOutbound>) -> Vec<bool> {
    sent.try_iter()
        .filter_map(|message| match message {
            ClientOutbound::Control(ClientMessage::SetParked { parked }) => Some(parked),
            _ => None,
        })
        .collect()
}

/// The laptop slept: the session's connection is gone, and the host answers again.
#[test]
fn a_background_session_comes_back_in_place_once_its_host_answers() {
    Rig::run(|mut rig| {
        let layout = rig.layout_with_added_pane();
        rig.drop_connection();
        assert_eq!(rig.label(), "Offline");
        assert_eq!(rig.attempt(), None, "the host has not answered yet");

        rig.host_lists_dev();
        let epoch = rig.attempt().expect("a reconnect under way");
        assert_eq!(rig.label(), "Reconnecting");
        let (id, dev) = rig.dev();
        assert_ne!(
            id, PARKED,
            "frames of the dead connection must not reach it"
        );
        assert_eq!(id, epoch);
        let request = &dev.pending_session_attach.as_ref().unwrap().request;
        assert!(request.is_reconnect());
        assert_eq!(
            request.prompting,
            AttachPrompting::Forbidden,
            "nobody asked, so ssh must not raise a prompt"
        );

        let revision = rig.backend.state().session_view_revision;
        let focus = rig.backend.state().focused_pane();
        let sent = rig.land(epoch, Some(layout));
        assert_eq!(rig.label(), "Background");
        let state = rig.backend.state();
        assert_eq!(state.current().session_name.as_deref(), Some("local"));
        assert_eq!(state.runtime_epoch, 1);
        assert_eq!(state.focused_pane(), focus);
        assert_eq!(state.session_view_revision, revision);
        assert!(
            state
                .current()
                .workspaces
                .iter()
                .all(|workspace| workspace.panes.is_empty()),
            "the session on screen took panes of the one behind it"
        );
        let (_, dev) = rig.dev();
        let added = dev.workspaces[0]
            .panes
            .iter()
            .find(|pane| pane.id == 2)
            .expect("the pane added meanwhile");
        assert_eq!(added.terminal.title().as_deref(), Some("program 2"));
        assert_eq!(
            parked_requests(&sent),
            [true],
            "a session nobody is looking at must give layout control back"
        );
        assert!(!dev.is_controller());

        // Switching to it shows the live connection, without another reconnect.
        rig.send(Msg::RunAction(crate::input::Action::PreviousSession));
        let state = rig.backend.state();
        assert_eq!(state.current().session_name.as_deref(), Some("dev"));
        assert!(state.current().session_attached);
        assert!(state.current().pending_session_attach.is_none());
        assert_eq!(parked_requests(&sent), [false]);
    });
}

/// The connection can drop after the host was already heard from, and it reports only changes.
#[test]
fn a_drop_on_a_host_that_still_answers_reconnects_without_waiting_for_its_next_report() {
    Rig::run(|mut rig| {
        rig.host_lists_dev();
        assert_eq!(rig.attempt(), None, "the session is connected");
        rig.drop_connection();
        let first = rig.attempt().expect("a reconnect under way");
        let layout = rig.layout_with_added_pane();
        rig.land(first, Some(layout));

        // A session that drops whatever it accepts is not dialled in a loop.
        rig.drop_connection();
        assert_eq!(rig.attempt(), None);
        assert_eq!(rig.label(), "Offline");
    });
}

/// A login that needs an answer fails every time. Trying it on each change the host reports could
/// get this machine locked out.
#[test]
fn a_failed_reconnect_waits_for_the_host_to_go_away_and_come_back() {
    Rig::run(|mut rig| {
        rig.drop_connection();
        rig.host_lists_dev();
        let epoch = rig.attempt().expect("a reconnect under way");
        rig.send(Msg::SessionAttachFailed {
            epoch,
            message: "Permission denied (publickey,password)".into(),
        });
        assert_eq!(rig.label(), "Offline");
        assert_eq!(
            rig.backend.state().current().session_name.as_deref(),
            Some("local")
        );
        rig.host_lists_dev();
        assert_eq!(rig.attempt(), None);

        rig.host_reports(Err("Connection timed out".into()));
        assert_eq!(rig.attempt(), None, "the host is away");
        rig.host_lists_dev();
        assert!(rig.attempt().is_some());
    });
}

#[test]
fn a_session_that_is_gone_or_stopped_is_not_reconnected() {
    Rig::run(|mut rig| {
        rig.drop_connection();
        rig.host_reports(Ok(vec![DiscoveredSessionStatus::Restorable]));
        assert_eq!(rig.attempt(), None, "its server is not running");

        // The list can be behind: the attempt itself finds the session gone.
        rig.host_lists_dev();
        let epoch = rig.attempt().expect("a reconnect under way");
        rig.send(Msg::SessionLost {
            epoch,
            message: "the original remote session `dev` is gone".into(),
        });
        assert_eq!(rig.label(), "Session lost");
    });
}

/// A running server that holds no panes is seeded when the session is opened, not behind the
/// user's back.
#[test]
fn a_session_without_panes_is_left_for_the_user_to_open() {
    Rig::run(|mut rig| {
        rig.drop_connection();
        rig.host_lists_dev();
        let epoch = rig.attempt().expect("a reconnect under way");
        rig.land(epoch, None);
        assert_eq!(rig.label(), "Offline");
        assert!(!rig.dev().1.workspaces[0].panes.is_empty());
    });
}

/// Opening the session while it reconnects starts over, because the user is there to answer a
/// prompt, and letting go of its host ends the attempt.
#[test]
fn opening_or_disconnecting_a_reconnecting_session_stops_the_attempt() {
    use crate::session::bootstrap::remote_attach_cancelled;
    for open in [true, false] {
        Rig::run(move |mut rig| {
            rig.drop_connection();
            rig.host_lists_dev();
            rig.attempt().expect("a reconnect under way");
            // A worker clears its own cancellation once it sees it. No worker owns this attempt, so
            // the cancellation stays to be read.
            let epoch = u64::MAX - 100 - u64::from(open);
            let (id, _) = rig.dev();
            let dev = rig.backend.state_mut().background.get_mut(&id).unwrap();
            dev.pending_session_attach.as_mut().unwrap().epoch = epoch;
            if open {
                rig.send(Msg::RunAction(crate::input::Action::PreviousSession));
                let current = rig.backend.state().current();
                assert_eq!(current.session_name.as_deref(), Some("dev"));
                let pending = current.pending_session_attach.as_ref().unwrap();
                assert_ne!(pending.epoch, epoch);
                assert_eq!(pending.request.prompting, AttachPrompting::Allowed);
                crate::session::bootstrap::cancel_remote_attach(pending.epoch);
            } else {
                let mut picker = crate::state::SessionPickerState::new(Vec::new());
                picker.tab = crate::state::SessionPickerTab::Host(Some(rig.target.clone()));
                let state = rig.backend.state_mut();
                state.session_picker = Some(picker);
                state.show_session_picker = true;
                rig.send(Msg::Host(HostMsg::Disconnect));
                assert!(rig.backend.state().background.is_empty());
            }
            assert!(remote_attach_cancelled(epoch), "open: {open}");
        });
    }
}

/// Leaving a session while it reconnects on screen used to throw the finished connection away and
/// leave its row on `Reconnecting`.
#[test]
fn a_reconnect_left_for_another_session_still_lands() {
    Rig::run(|mut rig| {
        let layout = rig.layout_with_added_pane();
        rig.drop_connection();
        rig.send(Msg::RunAction(crate::input::Action::PreviousSession));
        let epoch = rig
            .backend
            .state()
            .current()
            .pending_session_attach
            .as_ref()
            .expect("a reconnect under way")
            .epoch;
        crate::session::bootstrap::cancel_remote_attach(epoch);
        rig.send(Msg::RunAction(crate::input::Action::PreviousSession));
        assert_eq!(rig.label(), "Reconnecting");
        rig.land(epoch, Some(layout));
        assert_eq!(rig.label(), "Background");
    });
}

const OFFLINE: &str = "ssh: connect to host workbox port 22: Connection timed out";

impl Rig {
    /// `dev` on screen, its connection dropped and the first reconnect under way.
    fn run_on_screen(body: impl FnOnce(Rig) + Send + 'static) {
        Rig::run(|mut rig| {
            rig.host_lists_dev();
            rig.send(Msg::RunAction(crate::input::Action::PreviousSession));
            let epoch = rig.backend.state().runtime_epoch;
            rig.send(Msg::SessionDisconnected {
                epoch,
                name: "dev".into(),
            });
            assert!(rig.attempt_on_screen().is_some());
            body(rig);
        });
    }

    /// The reconnect under way on screen, with its worker stopped.
    fn attempt_on_screen(&self) -> Option<u64> {
        let current = self.backend.state().current();
        assert_eq!(current.session_name.as_deref(), Some("dev"));
        let pending = current.pending_session_attach.as_ref()?;
        crate::session::bootstrap::cancel_remote_attach(pending.epoch);
        Some(pending.epoch)
    }

    fn fail_on_screen(&mut self, message: &str) {
        let epoch = self.attempt_on_screen().expect("a reconnect under way");
        self.send(Msg::SessionAttachFailed {
            epoch,
            message: message.into(),
        });
    }

    fn host_goes_away(&mut self) {
        self.host_reports(Err("Connection timed out".into()));
    }
}

/// The host was away for longer than the reconnect window.
#[test]
fn an_offline_session_on_screen_comes_back_once_its_host_answers() {
    Rig::run_on_screen(|mut rig| {
        rig.host_goes_away();
        rig.fail_on_screen(OFFLINE);
        assert_eq!(rig.attempt_on_screen(), None);
        assert_eq!(
            rig.backend.state().current().connection,
            ConnectionState::Unreachable
        );

        rig.host_lists_dev();
        let epoch = rig.attempt_on_screen().expect("a reconnect under way");
        let current = rig.backend.state().current();
        let request = &current.pending_session_attach.as_ref().unwrap().request;
        assert!(request.is_reconnect());
        assert_eq!(request.prompting, AttachPrompting::Forbidden);

        // One try each time the host comes back.
        rig.fail_on_screen("Permission denied (publickey,password)");
        rig.host_lists_dev();
        assert_eq!(rig.attempt_on_screen(), None);
        rig.host_goes_away();
        rig.host_lists_dev();
        assert!(rig.attempt_on_screen().is_some_and(|next| next != epoch));
    });
}

/// `Esc` means leave it. Only the user starts the next one.
#[test]
fn a_reconnect_the_user_stopped_is_not_started_again() {
    Rig::run_on_screen(|mut rig| {
        rig.host_goes_away();
        rig.send(Msg::AbandonSessionReconnect);
        rig.host_lists_dev();
        assert_eq!(rig.attempt_on_screen(), None);

        // `Esc` left them in Sessions, on this session's row.
        let picker = rig.backend.state().session_picker.as_ref().unwrap();
        assert_eq!(picker.entries[picker.selected].name, "dev");
        let selected = picker.selected;
        rig.send(Msg::SessionPickerActivate(selected));
        assert!(!rig.backend.state().show_session_picker);
        assert_eq!(
            rig.backend
                .state()
                .current()
                .pending_session_attach
                .as_ref()
                .map(|pending| pending.request.prompting),
            Some(AttachPrompting::Allowed)
        );
        rig.host_goes_away();
        rig.fail_on_screen(OFFLINE);
        rig.host_lists_dev();
        assert!(
            rig.attempt_on_screen().is_some(),
            "reconnecting takes the stop back"
        );
    });
}

/// The host's report arrives while the last try of the window is still waiting on the old
/// connection, and no other report follows.
#[test]
fn a_host_that_came_back_as_the_window_ran_out_gets_another_try() {
    Rig::run_on_screen(|mut rig| {
        rig.host_goes_away();
        rig.host_lists_dev();
        rig.fail_on_screen(OFFLINE);
        assert!(rig.attempt_on_screen().is_some());
        rig.fail_on_screen(OFFLINE);
        assert_eq!(rig.attempt_on_screen(), None, "once, not in a loop");
    });
}

/// A host that answers and refuses would be asked for another two minutes on each change.
#[test]
fn a_refused_reconnect_on_screen_waits_for_the_user() {
    Rig::run_on_screen(|mut rig| {
        rig.fail_on_screen("Permission denied (publickey,password)");
        rig.host_lists_dev();
        assert_eq!(rig.attempt_on_screen(), None);
        assert_eq!(
            rig.backend.state().current().connection,
            ConnectionState::Unreachable
        );
    });
}
