use super::discovery::{merge_current_session_row, push_cached_known_remote_rows};
use super::*;
use crate::config::Config;
use crate::session::discovery::DiscoveredSession;
use crate::session::protocol::ClientInfo;
use crate::state::{NamingMode, SessionPickerState, SharedSessionState, State, ThemePreset};
use tui_lipan::prelude::*;

fn session_row(name: &str, host: Option<&str>) -> DiscoveredSession {
    DiscoveredSession {
        name: name.to_string(),
        origin: Default::default(),
        ephemeral: false,
        host: host.map(str::to_string),
        remote_target: host
            .map(|host| crate::session::remote::RemoteTarget::Alias(host.to_string())),
        status: crate::session::discovery::DiscoveredSessionStatus::Running {
            terminal_engine: None,
            panes: 1,
            has_layout: true,
            clients: 1,
            effective_protocol: None,
            rozi_version: None,
        },
    }
}

#[test]
fn a_pending_remote_shutdown_blocks_direct_restart() {
    crate::test_support::on_large_stack(|| {
        let mut backend = tui_lipan::TestBackend::new(crate::AppRoot::default());
        let entry = session_row("dev", Some("workbox"));
        let state = backend.state_mut();
        // Mark the row as the foreground session so an accidental restart takes the local
        // current-session path rather than opening an SSH connection.
        state.current_mut().session_attached = true;
        state.current_mut().pending_session_attach = None;
        state.current_mut().session_name = Some(entry.name.clone());
        state.current_mut().remote_target = entry.remote_target.clone();
        state
            .remote
            .killing_sessions
            .push((entry.name.clone(), entry.remote_target.clone().unwrap()));
        state.session_picker = Some(SessionPickerState::new(vec![entry]));
        use crate::ops::context_menu::ContextMenuMsg;
        backend
            .update_level(crate::Msg::ContextMenu(ContextMenuMsg::SessionRow {
                index: 0,
                anchor: (0, 0),
            }))
            .expect("open session menu");
        assert!(backend.state().context_menu.is_some());
        backend
            .update_level(crate::Msg::ContextMenu(ContextMenuMsg::Activate(
                "restart".into(),
            )))
            .expect("activate a stale restart action");
        assert!(backend.state().current().session_attached);
        assert!(backend.state().current().pending_session_attach.is_none());
    });
}

#[test]
fn session_host_tabs_require_a_current_destination_not_cached_rows() {
    use crate::session::remote::RemoteTarget;
    use crate::state::{Attachment, HostProbe, SessionPickerTab};
    let mut state = State::new(Config::default(), Theme::default());
    *state.current_mut() = Attachment::new();
    let target = RemoteTarget::Alias("workbox".into());
    let mut row = session_row("dev", Some("workbox"));
    row.status = crate::session::discovery::DiscoveredSessionStatus::LastSeen { panes: 1 };
    state.session_picker = Some(SessionPickerState::new(vec![row]));
    assert_eq!(session_picker_tabs(&state), [SessionPickerTab::Host(None)]);

    // Known/configured hosts alone are not active destinations either: they are listed together.
    state.remote.hosts.seed(
        &state.config.remote,
        std::slice::from_ref(&target),
        &[],
        &[],
    );
    assert_eq!(
        session_picker_tabs(&state),
        [SessionPickerTab::Host(None), SessionPickerTab::Hosts]
    );
    let host_tabs = vec![
        SessionPickerTab::Host(None),
        SessionPickerTab::Host(Some(target.clone())),
        SessionPickerTab::All,
        SessionPickerTab::Hosts,
    ];
    state.remote.hosts.get_mut(&target).unwrap().probe = HostProbe::Reached;
    assert_eq!(session_picker_tabs(&state), host_tabs);
    state.remote.hosts.get_mut(&target).unwrap().probe = HostProbe::Idle;

    state.launcher_scope = Some(target.clone());
    assert_eq!(session_picker_tabs(&state), host_tabs);
    state.launcher_scope = None;
    state.current_mut().session_name = Some("dev".into());
    state.current_mut().remote_target = Some(target.clone());
    assert_eq!(session_picker_tabs(&state), host_tabs);
    state.current_mut().remote_target = None;
    let mut parked = Attachment::new();
    parked.remote_target = Some(target.clone());
    state.background.insert(1, parked);
    assert_eq!(session_picker_tabs(&state), host_tabs);
    state.background.clear();

    state.session_picker = Some(SessionPickerState::new(Vec::new()).on_tab(Some(target)));
    state.session_picker.as_mut().unwrap().tab = SessionPickerTab::Host(None);
    assert_eq!(
        session_picker_tabs(&state),
        host_tabs,
        "an explicitly opened destination survives browsing other tabs"
    );
}

#[test]
fn remembered_rows_of_hosts_without_a_tab_are_dropped_from_the_picker() {
    use crate::session::remote::RemoteTarget;
    let mut state = State::new(Config::default(), Theme::default());
    *state.current_mut() = crate::state::Attachment::new();
    let target = RemoteTarget::Alias("workbox".into());
    let mut remembered = session_row("dev", Some("workbox"));
    remembered.status = crate::session::discovery::DiscoveredSessionStatus::LastSeen { panes: 1 };
    let rows = vec![
        session_row("local", None),
        session_row("live", Some("other")),
        remembered,
    ];
    let names =
        |rows: &[DiscoveredSession]| rows.iter().map(|row| row.name.clone()).collect::<Vec<_>>();
    let mut kept = rows.clone();
    discovery::retain_tabbed_rows(&state, &mut kept);
    assert_eq!(names(&kept), ["local", "live"]);

    state.launcher_scope = Some(target);
    let mut kept = rows;
    discovery::retain_tabbed_rows(&state, &mut kept);
    assert_eq!(names(&kept), ["local", "live", "dev"]);
}

#[test]
fn opening_the_picker_leaves_a_cached_only_host_out_but_keeps_its_cache() {
    crate::test_support::on_large_stack(|| {
        crate::test_support::isolate_user_dirs();
        let _persist = crate::test_support::lock_persisted_state();
        let mut backend = tui_lipan::TestBackend::new(crate::AppRoot::default());
        backend.state_mut().command_link = None;
        let target = crate::session::remote::RemoteTarget::Alias("workbox".into());
        let state = backend.state_mut();
        state
            .config
            .remote
            .hosts
            .insert("workbox".into(), crate::config::RemoteHostConfig::default());
        state.remote.hosts.seed(&state.config.remote, &[], &[], &[]);
        crate::session::set_cached_host_sessions(
            &mut state.remote.session_cache,
            &target,
            vec![crate::session::CachedHostSession {
                name: "dev".into(),
                origin: Default::default(),
                ephemeral: false,
                panes: 1,
            }],
        );
        backend
            .update_level(crate::Msg::RunAction(
                crate::input::Action::OpenSessionPicker,
            ))
            .unwrap();
        let state = backend.state();
        let picker = state.session_picker.as_ref().unwrap();
        assert!(
            picker.entries.iter().all(|row| row.remote_target.is_none()),
            "a cached-only host is not listed in All"
        );
        assert_eq!(
            session_picker_tabs(state),
            [
                crate::state::SessionPickerTab::Host(None),
                crate::state::SessionPickerTab::Hosts
            ],
            "its only way in is the list of hosts"
        );
        assert!(
            crate::session::host_sessions_for(&state.remote.session_cache, &target)
                .is_some_and(|sessions| sessions.iter().any(|s| s.name == "dev")),
            "the remembered session is still cached for its own tab"
        );
    });
}

#[test]
fn session_picker_opening_preference_uses_context_or_all_without_changing_creation() {
    crate::test_support::on_large_stack(|| {
        crate::test_support::isolate_user_dirs();
        let _persist = crate::test_support::lock_persisted_state();
        let mut backend = tui_lipan::TestBackend::new(crate::AppRoot::default());
        backend.state_mut().command_link = None;
        let workbox = crate::session::remote::RemoteTarget::Alias("workbox".into());
        let other = crate::session::remote::RemoteTarget::Alias("other".into());
        for (attached, current_host, launcher_host, contextual_host) in [
            (false, None, None, None),
            (false, None, Some(workbox.clone()), Some(workbox.clone())),
            (true, None, Some(other.clone()), None),
            (true, Some(workbox.clone()), Some(other), Some(workbox)),
        ] {
            for preference in crate::config::SessionPickerOpenOn::all() {
                let state = backend.state_mut();
                *state.current_mut() = crate::state::Attachment::new();
                if attached {
                    state.current_mut().session_name = Some("dev".into());
                    state.current_mut().remote_target = current_host.clone();
                }
                state.launcher_scope = launcher_host.clone();
                state.config.session.picker_open_on = *preference;
                backend
                    .update_level(crate::Msg::RunAction(
                        crate::input::Action::OpenSessionPicker,
                    ))
                    .unwrap();
                let state = backend.state();
                let picker = state.session_picker.as_ref().unwrap();
                let expected = match preference {
                    crate::config::SessionPickerOpenOn::CurrentHost => {
                        crate::state::SessionPickerTab::Host(contextual_host.clone())
                    }
                    crate::config::SessionPickerOpenOn::All => crate::state::SessionPickerTab::All,
                };
                assert_eq!(picker.tab, expected);
                assert_eq!(session_picker_creation_target(state), contextual_host);
                assert_eq!(state.launcher_scope, launcher_host);
                backend
                    .update_level(crate::Msg::CloseSessionPicker)
                    .unwrap();
            }
        }
    });
}

/// Under `--remote` the discovery scan already returns the attached session, so merging the
/// current-session row must not add a second copy — otherwise the picker shows two
/// `name@host • current` entries. A same-name row on a *different* host is a real distinct
/// session and must stay.
#[test]
fn merge_current_session_row_dedupes_by_name_and_host() {
    let mut rows = vec![session_row("dev", Some("winvm"))];
    merge_current_session_row(&mut rows, session_row("dev", Some("winvm")));
    assert_eq!(
        rows.len(),
        1,
        "the attached session must not be listed twice"
    );

    // Same name, different host: a genuinely different session, kept.
    merge_current_session_row(&mut rows, session_row("dev", Some("other")));
    assert_eq!(rows.len(), 2);

    // Not present yet: added.
    let mut empty = Vec::new();
    merge_current_session_row(&mut empty, session_row("dev", Some("winvm")));
    assert_eq!(empty.len(), 1);
}

/// Live sessions come before memories, whatever their hosts are called: an offline host sorting
/// first by name must not bury a running session on another one.
#[test]
fn the_picker_lists_rows_by_standing_then_host_then_name() {
    use crate::AppRoot;
    use crate::session::discovery::DiscoveredSessionStatus;
    use tui_lipan::TestBackend;

    crate::test_support::on_large_stack(|| {
        crate::test_support::isolate_user_dirs();
        let mut backend = TestBackend::new(AppRoot::default());
        backend.state_mut().current_mut().session_name = Some("here".to_string());
        backend.state_mut().current_mut().remote_target = None;
        // A remembered row is only listed while its host has a tab.
        let alpha = crate::session::remote::RemoteTarget::Alias("alpha".into());
        backend.state_mut().session_picker =
            Some(SessionPickerState::new(Vec::new()).on_tab(Some(alpha)));
        backend.state_mut().show_session_picker = true;
        let epoch = backend.state().session_picker_epoch;

        let with_status = |name: &str, host: Option<&str>, status: DiscoveredSessionStatus| {
            let mut row = session_row(name, host);
            row.status = status;
            row
        };
        backend
            .update_level(crate::Msg::SessionsDiscovered {
                epoch,
                rows: vec![
                    with_status(
                        "a-memory",
                        Some("alpha"),
                        DiscoveredSessionStatus::LastSeen { panes: 1 },
                    ),
                    with_status("saved", None, DiscoveredSessionStatus::Restorable),
                    session_row("b-running", Some("zeta")),
                    session_row("a-running", None),
                    session_row("here", None),
                ],
                host_status: Vec::new(),
            })
            .expect("apply picker refresh");

        let picker = backend.state().session_picker.as_ref().unwrap();
        let names: Vec<_> = picker.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(
            names,
            ["here", "a-running", "b-running", "saved", "a-memory"]
        );
    });
}

/// Tabs do not share a selection: All lists every row, so one carried over would land mid-list.
#[test]
fn each_tab_keeps_its_own_selection() {
    use crate::AppRoot;
    use crate::session::remote::RemoteTarget;
    use crate::state::SessionPickerTab;
    use tui_lipan::TestBackend;

    crate::test_support::on_large_stack(|| {
        crate::test_support::isolate_user_dirs();
        let mut backend = TestBackend::new(AppRoot::default());
        let workbox = RemoteTarget::Alias("workbox".into());
        let mut picker = SessionPickerState::new(vec![
            session_row("alpha", None),
            session_row("beta", None),
            session_row("dev", Some("workbox")),
            session_row("ops", Some("workbox")),
        ])
        .on_tab(Some(workbox.clone()));
        picker.selected = 3;
        backend.state_mut().session_picker = Some(picker);
        backend.state_mut().show_session_picker = true;
        let tabs = session_picker_tabs(backend.state());
        let index = |tab: &SessionPickerTab| tabs.iter().position(|t| t == tab).unwrap();
        let all = index(&SessionPickerTab::All);
        let host = index(&SessionPickerTab::Host(Some(workbox)));
        let local = index(&SessionPickerTab::Host(None));
        let selected_name = |backend: &TestBackend<AppRoot>| {
            let picker = backend.state().session_picker.as_ref().unwrap();
            picker.entries[picker.selected].name.clone()
        };
        let switch = |backend: &mut TestBackend<AppRoot>, tab: usize| {
            backend
                .update_level(crate::Msg::SessionPickerTab(tab))
                .unwrap();
        };

        switch(&mut backend, all);
        assert_eq!(selected_name(&backend), "alpha", "a new tab starts on top");
        backend
            .update_level(crate::Msg::SessionPickerSelect(1))
            .unwrap();

        switch(&mut backend, host);
        assert_eq!(selected_name(&backend), "ops", "the host tab's own row");
        switch(&mut backend, all);
        assert_eq!(selected_name(&backend), "beta", "All's own row");
        switch(&mut backend, local);
        assert_eq!(selected_name(&backend), "alpha", "a new tab starts on top");

        // A search moves the highlight, but the tab is left where the search started.
        switch(&mut backend, host);
        backend
            .update_level(crate::Msg::SessionPickerQueryChanged("dev".into()))
            .unwrap();
        assert_eq!(selected_name(&backend), "dev");
        switch(&mut backend, local);
        switch(&mut backend, host);
        assert_eq!(selected_name(&backend), "ops");

        // A rebuild keeps what the tabs remember, and a row that has gone falls back to the top.
        let epoch = backend.state().session_picker_epoch;
        switch(&mut backend, all);
        backend
            .update_level(crate::Msg::SessionsDiscovered {
                epoch,
                rows: vec![
                    session_row("alpha", None),
                    session_row("dev", Some("workbox")),
                ],
                host_status: Vec::new(),
            })
            .unwrap();
        switch(&mut backend, host);
        assert_eq!(selected_name(&backend), "dev");
    });
}

/// Going back and forth between hosts takes no walk down the list: a host's tab opens on the session
/// last used there, including one this client only came back to from the background.
#[test]
fn a_host_tab_opens_on_the_session_last_used_there() {
    use crate::AppRoot;
    use crate::Msg;
    use crate::session::client::SessionClient;
    use crate::session::remote::RemoteTarget;
    use crate::state::{Attachment, ConnectionState, SessionPickerTab};
    use tui_lipan::TestBackend;

    crate::test_support::on_large_stack(|| {
        crate::test_support::isolate_user_dirs();
        let _persist = crate::test_support::lock_persisted_state();
        let _state = crate::test_support::empty_persisted_state();
        let workbox = RemoteTarget::Alias("workbox".into());
        let rows = || {
            vec![
                session_row("alpha", None),
                session_row("beta", None),
                session_row("api", Some("workbox")),
                session_row("dev", Some("workbox")),
                session_row("ops", Some("workbox")),
            ]
        };
        let show_tab = |backend: &mut TestBackend<AppRoot>, host: Option<&RemoteTarget>| {
            let index = session_picker_tabs(backend.state())
                .iter()
                .position(|tab| *tab == SessionPickerTab::Host(host.cloned()))
                .expect("the host has a tab");
            backend.update_level(Msg::SessionPickerTab(index)).unwrap();
            let picker = backend.state().session_picker.as_ref().unwrap();
            picker.entries[picker.selected].name.clone()
        };

        // Nothing held here: what an earlier run saved decides.
        crate::session::record_last_session(None, "beta");
        crate::session::record_last_session(Some(&workbox), "ops");
        let mut backend = TestBackend::new(AppRoot::default());
        *backend.state_mut().current_mut() = Attachment::new();
        let mut picker = SessionPickerState::new(rows());
        // On neither tab yet, so both are new to this picker.
        picker.tab = SessionPickerTab::All;
        picker.opened_host = Some(workbox.clone());
        backend.state_mut().session_picker = Some(picker);
        backend.state_mut().show_session_picker = true;
        assert_eq!(show_tab(&mut backend, Some(&workbox)), "ops");
        assert_eq!(show_tab(&mut backend, None), "beta");

        // `dev` and `api` wait in the background, `api` used after `dev`.
        let mut receivers = Vec::new();
        for (epoch, name) in [(11, "dev"), (12, "api")] {
            let (client, receiver) = SessionClient::test_channel();
            receivers.push(receiver);
            let mut parked = Attachment::new();
            parked.epoch = epoch;
            parked.parked_seq = epoch;
            parked.session_name = Some(name.into());
            parked.remote_target = Some(workbox.clone());
            parked.session_attached = true;
            parked.connection = ConnectionState::Connected;
            parked.session_client = Some(client);
            backend.state_mut().background.insert(epoch, parked);
        }
        backend.state_mut().session_picker = Some(SessionPickerState::new(rows()));
        assert_eq!(
            show_tab(&mut backend, Some(&workbox)),
            "api",
            "this client's own sessions come before the saved name"
        );

        let dev = backend
            .state()
            .session_picker
            .as_ref()
            .unwrap()
            .entries
            .iter()
            .position(|entry| entry.name == "dev")
            .unwrap();
        backend
            .update_level(Msg::SessionPickerActivate(dev))
            .unwrap();
        assert_eq!(
            backend.state().current().session_name.as_deref(),
            Some("dev")
        );
        assert_eq!(
            crate::session::read_last_session(Some(&workbox)).as_deref(),
            Some("dev"),
            "coming back to a session counts as using it"
        );
    });
}

/// `previous-session` flips between the last two sessions, whichever hosts they are on.
#[test]
fn previous_session_flips_between_the_last_two_sessions() {
    use crate::AppRoot;
    use crate::Msg;
    use crate::commands::palette_visible;
    use crate::input::Action;
    use crate::session::client::SessionClient;
    use crate::session::remote::RemoteTarget;
    use crate::state::{Attachment, ConnectionState};
    use tui_lipan::TestBackend;

    crate::test_support::on_large_stack(|| {
        crate::test_support::isolate_user_dirs();
        let _persist = crate::test_support::lock_persisted_state();
        let _state = crate::test_support::empty_persisted_state();
        let mut receivers = Vec::new();
        let mut held = |epoch: u64, name: &str, host: Option<&str>| {
            let (client, receiver) = SessionClient::test_channel();
            receivers.push(receiver);
            let mut attachment = Attachment::new();
            attachment.epoch = epoch;
            attachment.session_name = Some(name.into());
            attachment.remote_target = host.map(|host| RemoteTarget::Alias(host.into()));
            attachment.session_attached = true;
            attachment.connection = ConnectionState::Connected;
            attachment.session_client = Some(client);
            attachment
        };
        let mut backend = TestBackend::new(AppRoot::default());
        let state = backend.state_mut();
        state.runtime_epoch = 1;
        *state.current_mut() = held(1, "api", Some("workbox"));
        let go_back = |backend: &mut TestBackend<AppRoot>| {
            backend
                .update_level(Msg::RunAction(Action::PreviousSession))
                .unwrap();
            backend.state().current().session_name.clone().unwrap()
        };

        assert!(!palette_visible(Action::PreviousSession, backend.state()));
        assert_eq!(go_back(&mut backend), "api", "nowhere to go back to");

        // Left in this order: `notes`, `dev`, then `gone`, which its host no longer has.
        let state = backend.state_mut();
        state.park_current(1, held(2, "notes", None));
        state.park_current(2, held(3, "dev", None));
        state.park_current(3, held(4, "gone", Some("workbox")));
        state.current_mut().remote_session_lost = true;
        let api = state.unpark(1, 4).unwrap();
        state.runtime_epoch = api;

        assert!(palette_visible(Action::PreviousSession, backend.state()));
        assert_eq!(go_back(&mut backend), "dev");
        assert_eq!(go_back(&mut backend), "api");
        assert_eq!(go_back(&mut backend), "dev");

        // From the launcher there is a session to return to, and none to come back from.
        let state = backend.state_mut();
        *state.current_mut() = Attachment::new();
        state.background.retain(|id, _| *id == 1);
        assert!(state.is_launcher());
        assert_eq!(go_back(&mut backend), "api");
        assert!(backend.state().background.is_empty());
        assert_eq!(go_back(&mut backend), "api");
    });
}

/// Rebuilding the picker, as a refresh and a return from a prompt both do, keeps each tab's row.
#[test]
fn a_rebuilt_picker_keeps_each_tabs_selection() {
    use crate::AppRoot;
    use crate::session::remote::RemoteTarget;
    use crate::state::SessionPickerTab;
    use tui_lipan::TestBackend;

    crate::test_support::on_large_stack(|| {
        crate::test_support::isolate_user_dirs();
        let mut backend = TestBackend::new(AppRoot::default());
        let workbox = RemoteTarget::Alias("workbox".into());
        let remembered = (
            SessionPickerTab::All,
            ("dev".to_string(), Some(workbox.clone())),
        );
        let mut picker = SessionPickerState::new(Vec::new()).on_tab(Some(workbox));
        picker.tab_selected.push(remembered.clone());
        backend.state_mut().session_picker = Some(picker);
        backend.state_mut().show_session_picker = true;
        let kept = |backend: &TestBackend<AppRoot>| {
            backend
                .state()
                .session_picker
                .as_ref()
                .unwrap()
                .tab_selected
                .clone()
        };

        backend
            .update_level(crate::Msg::SessionPickerCreateFromQuery)
            .unwrap();
        assert!(backend.state().overlay_return.is_some());
        backend
            .update_level(crate::Msg::CloseRenameSession)
            .unwrap();
        assert_eq!(
            kept(&backend),
            std::slice::from_ref(&remembered),
            "back from the create prompt"
        );

        // A kill rebuilds the rows too, and closes the picker only when none are left.
        backend.state_mut().current_mut().session_name = Some("here".to_string());
        backend.state_mut().current_mut().session_attached = true;
        backend
            .update_level(crate::Msg::RemoteSessionKilled {
                entry: session_row("gone", Some("workbox")),
                result: Ok(()),
            })
            .unwrap();
        assert_eq!(kept(&backend), [remembered], "after a kill");
    });
}

/// The tab strip is part of the palette, so it keeps its position only as long as tab changes leave
/// the palette mounted, while the search field still starts over on each page.
#[test]
fn switching_picker_tabs_keeps_the_strip_in_place_and_clears_the_search() {
    use crate::AppRoot;
    use crate::session::remote::RemoteTarget;
    use crate::state::{HostProbe, SessionPickerTab};
    use tui_lipan::TestBackend;

    crate::test_support::on_large_stack(|| {
        crate::test_support::isolate_user_dirs();
        let mut backend = TestBackend::new(AppRoot::default());
        backend.set_viewport(Rect {
            x: 0,
            y: 0,
            w: 60,
            h: 24,
        });
        backend.state_mut().config.animations.picker =
            crate::layout::anim::PickerAnimationStyle::Off;
        backend.state_mut().current_mut().session_name = Some("here".to_string());
        backend.state_mut().current_mut().session_attached = true;
        let hosts: Vec<_> = (0..9).map(|i| format!("workbox-{i}")).collect();
        let targets: Vec<_> = hosts
            .iter()
            .map(|host| RemoteTarget::Alias(host.clone()))
            .collect();
        let state = backend.state_mut();
        let remote_config = state.config.remote.clone();
        state.remote.hosts.seed(&remote_config, &targets, &[], &[]);
        for target in &targets {
            state.remote.hosts.get_mut(target).unwrap().probe = HostProbe::Reached;
        }
        let rows = hosts
            .iter()
            .map(|host| session_row("dev", Some(host)))
            .collect();
        let mut picker = SessionPickerState::new(rows).on_tab(Some(targets[8].clone()));
        // Seeds the search field as it mounts; the switch below has to clear it.
        picker.input.set_text("typed".to_string());
        state.session_picker = Some(picker);
        state.show_session_picker = true;
        backend.render();

        let strip = |frame: String| {
            frame
                .lines()
                .find(|line| line.contains("workbox-"))
                .unwrap_or_else(|| panic!("no tab strip in:\n{frame}"))
                .to_string()
        };
        let opened = strip(backend.capture_frame().plain_text());
        assert!(opened.contains("workbox-8"), "opens on its tab: {opened}");

        let tabs = session_picker_tabs(backend.state());
        let neighbor = tabs
            .iter()
            .position(|tab| *tab == SessionPickerTab::Host(Some(targets[7].clone())))
            .unwrap();
        assert!(
            backend.capture_frame().plain_text().contains("typed"),
            "the search field starts seeded"
        );
        backend
            .update_level(crate::Msg::SessionPickerTab(neighbor))
            .unwrap();
        backend.render();
        let frame = backend.capture_frame().plain_text();
        assert_eq!(strip(frame.clone()), opened, "the strip moved:\n{frame}");
        assert!(!frame.contains("typed"), "search not cleared:\n{frame}");
    });
}

#[test]
fn picker_refresh_preserves_identity_and_clears_destructive_arms() {
    use crate::AppRoot;
    use tui_lipan::TestBackend;

    crate::test_support::on_large_stack(|| {
        let mut backend = TestBackend::new(AppRoot::default());
        let mut picker =
            SessionPickerState::new(vec![session_row("alpha", None), session_row("zulu", None)]);
        picker.selected = 1;
        picker.pending_kill = Some(1);
        backend.state_mut().session_picker = Some(picker);
        backend.state_mut().show_session_picker = true;
        let epoch = backend.state().session_picker_epoch;

        backend
            .update_level(crate::Msg::SessionsDiscovered {
                epoch,
                rows: vec![session_row("beta", None), session_row("zulu", None)],
                host_status: Vec::new(),
            })
            .expect("apply picker refresh");

        let picker = backend.state().session_picker.as_ref().expect("picker");
        assert_eq!(picker.entries[picker.selected].name, "zulu");
        assert!(picker.pending_kill.is_none());
        assert!(picker.pending_restart.is_none());
    });
}

/// A remote session this client is *attached* to is live by definition, and it is also in the host
/// cache — the cache is where it came from. The two rows merge by identity, so whichever is pushed
/// first wins, and pushing the cache first handed a session filling the screen a "last seen" label.
#[test]
fn an_attached_remote_session_outranks_its_own_cached_row() {
    use crate::AppRoot;
    use tui_lipan::TestBackend;

    crate::test_support::on_large_stack(|| {
        let target = crate::session::remote::RemoteTarget::Alias("winvm".to_string());
        let mut backend = TestBackend::new(AppRoot::default());
        {
            let state = backend.state_mut();
            state.current_mut().session_name = Some("dev".to_string());
            state.current_mut().remote_host = Some("winvm".to_string());
            state.current_mut().remote_target = Some(target.clone());
            state.current_mut().session_attached = true;
            state.remote.hosts.seed(
                &crate::config::RemoteConfig::default(),
                std::slice::from_ref(&target),
                &[],
                &[],
            );
            crate::session::set_cached_host_sessions(
                &mut state.remote.session_cache,
                &target,
                vec![crate::session::CachedHostSession {
                    name: "dev".to_string(),
                    origin: Default::default(),
                    ephemeral: false,
                    panes: 9,
                }],
            );
            state.session_picker = Some(SessionPickerState::new(Vec::new()));
            state.show_session_picker = true;
        }
        let epoch = backend.state().session_picker_epoch;

        backend
            .update_level(crate::Msg::SessionsDiscovered {
                epoch,
                rows: Vec::new(),
                host_status: Vec::new(),
            })
            .expect("apply picker refresh");

        let picker = backend.state().session_picker.as_ref().expect("picker");
        let dev = picker
            .entries
            .iter()
            .find(|entry| entry.name == "dev")
            .expect("the attached session is listed");
        assert!(
            matches!(
                dev.status,
                crate::session::discovery::DiscoveredSessionStatus::Running { .. }
            ),
            "a session on screen is not a memory of one: {:?}",
            dev.status
        );
        assert_eq!(
            picker.entries.iter().filter(|e| e.name == "dev").count(),
            1,
            "the cached row merges into the live one rather than doubling it"
        );
    });
}

#[test]
fn cached_configured_hosts_are_available_without_a_probe() {
    let mut config = crate::config::RemoteConfig::default();
    config.hosts.insert(
        "winvm".to_string(),
        crate::config::RemoteHostConfig::default(),
    );
    let mut cache = crate::session::HostSessionCache::new();
    cache.insert(
        "winvm".to_string(),
        vec![crate::session::CachedHostSession {
            name: "dev".to_string(),
            origin: Default::default(),
            ephemeral: false,
            panes: 4,
        }],
    );
    let mut rows = vec![session_row("local", None)];

    let mut hosts = crate::state::HostRegistry::default();
    hosts.seed(&config, &[], &[], &[]);
    push_cached_known_remote_rows(&mut rows, &hosts, &cache, &[]);

    let remote = rows
        .iter()
        .find(|row| row.name == "dev")
        .expect("cached remote row");
    assert_eq!(remote.host.as_deref(), Some("winvm"));
    assert_eq!(
        remote.remote_target,
        Some(crate::session::remote::RemoteTarget::Alias(
            "winvm".to_string()
        ))
    );
    // Cached, so it must not be able to pass for a live session anywhere downstream.
    assert!(matches!(
        remote.status,
        crate::session::discovery::DiscoveredSessionStatus::LastSeen { panes: 4 }
    ));
}

#[test]
fn fresh_host_results_replace_cached_rows() {
    let mut config = crate::config::RemoteConfig::default();
    config.hosts.insert(
        "winvm".to_string(),
        crate::config::RemoteHostConfig::default(),
    );
    let target = crate::session::remote::RemoteTarget::Alias("winvm".to_string());
    let mut cache = crate::session::HostSessionCache::new();
    cache.insert(
        "winvm".to_string(),
        vec![crate::session::CachedHostSession {
            name: "stale".to_string(),
            origin: Default::default(),
            ephemeral: false,
            panes: 2,
        }],
    );
    let mut rows = vec![session_row("live", Some("winvm"))];

    let mut hosts = crate::state::HostRegistry::default();
    hosts.seed(&config, &[], &[], &[]);
    push_cached_known_remote_rows(&mut rows, &hosts, &cache, std::slice::from_ref(&target));

    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].name, "live");
}

#[test]
fn cached_recent_and_attached_hosts_are_available_without_a_probe() {
    let recent = crate::session::remote::RemoteTarget::Alias("recent".into());
    let attached = crate::session::remote::RemoteTarget::Alias("attached".into());
    let mut hosts = crate::state::HostRegistry::default();
    hosts.seed(
        &crate::config::RemoteConfig::default(),
        &[],
        std::slice::from_ref(&recent),
        &[(attached.clone(), "attached".into())],
    );
    let mut cache = crate::session::HostSessionCache::new();
    for (target, name) in [(&recent, "recent-dev"), (&attached, "attached-dev")] {
        crate::session::set_cached_host_sessions(
            &mut cache,
            target,
            vec![crate::session::CachedHostSession {
                name: name.into(),
                origin: Default::default(),
                ephemeral: false,
                panes: 1,
            }],
        );
    }
    let mut rows = Vec::new();
    push_cached_known_remote_rows(&mut rows, &hosts, &cache, &[]);
    assert!(rows.iter().any(|row| row.name == "recent-dev"));
    assert!(rows.iter().any(|row| row.name == "attached-dev"));
}

fn ephemeral_state(client_id: u64, controller: u64, clients: Vec<ClientInfo>) -> State {
    let mut state = State::new(Config::default(), ThemePreset::LIPAN.theme());
    state.current_mut().session_name = Some("eph-test".to_string());
    state.current_mut().session_attached = true;
    let mut shared = SharedSessionState::new(client_id);
    shared.controller = Some(controller);
    shared.clients = clients;
    state.current_mut().shared = Some(shared);
    state
}

#[test]
fn follower_request_control_asks_the_controller_without_stealing() {
    use crate::AppRoot;
    use crate::Msg;
    use crate::input::Action;
    use crate::session::client::{ClientOutbound, SessionClient};
    use crate::session::protocol::ClientMessage;
    use tui_lipan::TestBackend;

    crate::test_support::on_large_stack(|| {
        let mut backend = TestBackend::new(AppRoot::default());
        let (client, rx) = SessionClient::test_channel();
        {
            let state = backend.state_mut();
            state.current_mut().session_attached = true;
            state.current_mut().session_client = Some(client);
            // A follower: client 2 holds the lease.
            let mut shared = SharedSessionState::new(1);
            shared.controller = Some(2);
            shared.clients = vec![
                ClientInfo {
                    id: 1,
                    label: "me".into(),
                    read_only: false,
                    requesting_control: false,
                    parked: false,
                    role: None,
                    user: None,
                },
                ClientInfo {
                    id: 2,
                    label: "them".into(),
                    read_only: false,
                    requesting_control: false,
                    parked: false,
                    role: None,
                    user: None,
                },
            ];
            state.current_mut().shared = Some(shared);
        }
        backend.render();
        backend
            .dispatch(Msg::RunAction(Action::RequestControl))
            .expect("dispatch request-control");

        let sent: Vec<ClientOutbound> = rx.try_iter().collect();
        assert!(
            sent.iter().any(|message| matches!(
                message,
                ClientOutbound::Control(ClientMessage::RequestControl)
            )),
            "a follower must ask for control, got {sent:?}"
        );
        assert!(
            !sent.iter().any(|message| matches!(
                message,
                ClientOutbound::Control(ClientMessage::GrantControl { .. })
            )),
            "requesting must never steal the lease"
        );
    });
}

/// Set up a controller on a session shared with one writable client that wants the lease.
fn shared_controller_backend() -> tui_lipan::TestBackend<crate::AppRoot> {
    use crate::AppRoot;
    use crate::session::client::SessionClient;
    use tui_lipan::Rect;
    use tui_lipan::TestBackend;

    let mut backend = TestBackend::new(AppRoot::default());
    backend.set_viewport(Rect {
        x: 0,
        y: 0,
        w: 90,
        h: 28,
    });
    let (client, _rx) = SessionClient::test_channel();
    let state = backend.state_mut();
    state.current_mut().session_name = Some("dev".into());
    state.current_mut().session_attached = true;
    state.current_mut().session_client = Some(client);
    let mut shared = SharedSessionState::new(1);
    shared.controller = Some(1);
    shared.clients = vec![
        ClientInfo {
            id: 1,
            label: "me".into(),
            read_only: false,
            requesting_control: false,
            parked: false,
            role: None,
            user: None,
        },
        ClientInfo {
            id: 2,
            label: "laptop".into(),
            read_only: false,
            requesting_control: true,
            parked: false,
            role: None,
            user: None,
        },
    ];
    state.current_mut().shared = Some(shared);
    backend
}

/// The dialog is rows and chrome, never prose: this client's identity and role ride the top
/// border as a right header, the other clients are rows with compact markers, and the keys that
/// currently apply are footer pills. Nothing states a fact in a sentence.
#[test]
fn collaborators_dialog_is_rows_and_chrome_with_no_prose_line() {
    crate::test_support::on_large_stack(|| {
        let mut backend = shared_controller_backend();
        backend.state_mut().config.animations.picker =
            crate::layout::anim::PickerAnimationStyle::Off;
        backend.state_mut().collaboration = Some(crate::state::CollaborationState::new());

        backend.render();
        let rendered = backend.capture_frame().to_fixed_grid();
        // Title and self-context share the top border, so neither costs a content row.
        assert!(
            rendered.contains("Collaborators"),
            "expected the title on the border: {rendered}"
        );
        assert!(
            rendered.contains("me #1 · ctrl"),
            "expected the self tag as a right header: {rendered}"
        );
        assert!(
            !rendered.contains("You:"),
            "the self context must not be a prose line: {rendered}"
        );
        assert_eq!(rendered.matches("me #1").count(), 1, "{rendered}");
        assert!(rendered.contains("Search other clients"), "{rendered}");
        assert!(rendered.contains("laptop #2"), "{rendered}");
        assert!(rendered.contains("wants ctrl"), "{rendered}");
        // Every key that applies is advertised, and each is a Ctrl chord or Enter, because
        // the query input owns focus and a bare letter has to reach the filter.
        assert!(rendered.contains("grant control Enter"), "{rendered}");
        assert!(rendered.contains("decline Ctrl+D"), "{rendered}");
        assert!(rendered.contains("kick Ctrl+K"), "{rendered}");
    });
}

/// Typing filters the roster instead of triggering actions: the letters that used to navigate
/// or act (`j`, `k`, `g`, `d`, `x`) must reach the query input now that it owns focus.
#[test]
fn plain_letters_reach_the_filter_instead_of_acting() {
    use crate::session::client::{ClientOutbound, SessionClient};
    use crate::session::protocol::ClientMessage;

    crate::test_support::on_large_stack(|| {
        let mut backend = shared_controller_backend();
        backend.state_mut().config.animations.picker =
            crate::layout::anim::PickerAnimationStyle::Off;
        let (client, rx) = SessionClient::test_channel();
        backend.state_mut().current_mut().session_client = Some(client);
        backend.state_mut().collaboration = Some(crate::state::CollaborationState::new());
        backend.render();

        for letter in ['j', 'k', 'g', 'd', 'x'] {
            backend
                .send_key(KeyEvent::new(KeyCode::Char(letter), KeyMods::NONE))
                .expect("send letter");
        }

        let sent: Vec<_> = rx.try_iter().collect();
        assert!(
            !sent.iter().any(|message| matches!(
                message,
                ClientOutbound::Control(
                    ClientMessage::GrantControl { .. }
                        | ClientMessage::DeclineControl { .. }
                        | ClientMessage::EvictClient { .. }
                )
            )),
            "typing must not act on a client, got {sent:?}"
        );
        assert!(
            backend
                .state()
                .collaboration
                .as_ref()
                .is_some_and(|collaboration| collaboration.pending_kick.is_none()),
            "typing must not arm a removal"
        );
        // The letters landed in the filter, which is the whole point of freeing them.
        let rendered = backend.capture_frame().to_fixed_grid();
        assert!(rendered.contains("jkgdx"), "{rendered}");
        assert!(!rendered.contains("laptop #2"), "{rendered}");
    });
}

/// An empty list means two different things, and the message must not claim the wrong one: a
/// query that matched nobody is not the same as a session nobody else is on.
#[test]
fn an_empty_list_says_whether_it_is_the_filter_or_the_roster() {
    crate::test_support::on_large_stack(|| {
        let mut backend = shared_controller_backend();
        backend.state_mut().config.animations.picker =
            crate::layout::anim::PickerAnimationStyle::Off;
        backend.state_mut().collaboration = Some(crate::state::CollaborationState::new());
        backend
            .dispatch(crate::Msg::CollaborationQueryChanged("zzz".to_string()))
            .expect("filter to nothing");
        backend.render();
        let filtered = backend.capture_frame().to_fixed_grid();
        assert!(
            filtered.contains("No client matches `zzz`"),
            "a filtered-out roster must name the query: {filtered}"
        );
        assert!(
            !filtered.contains("No other clients"),
            "clients are attached, so claiming otherwise is false: {filtered}"
        );

        // The same dialog with the roster genuinely empty says so, query or not.
        if let Some(shared) = backend.state_mut().current_mut().shared.as_mut() {
            shared.clients.retain(|client| client.id == 1);
        }
        backend.render();
        let empty = backend.capture_frame().to_fixed_grid();
        assert!(empty.contains("No other clients"), "{empty}");
        assert!(!empty.contains("No client matches"), "{empty}");
    });
}

/// A query that hides every client must leave nothing to act on: the footer stops advertising
/// keys, and `ctrl+k` cannot reach a row scrolled out of sight by the filter.
#[test]
fn a_filter_that_hides_everyone_disarms_the_dialog() {
    use crate::session::client::{ClientOutbound, SessionClient};
    use crate::session::protocol::ClientMessage;

    crate::test_support::on_large_stack(|| {
        let mut backend = shared_controller_backend();
        let (client, rx) = SessionClient::test_channel();
        backend.state_mut().current_mut().session_client = Some(client);
        backend.state_mut().collaboration = Some(crate::state::CollaborationState::new());
        backend.render();

        // Positive control: unfiltered, the chord reaches the interceptor and arms the row.
        // Without this the negative below would pass even if no key arrived at all.
        backend
            .send_key(KeyEvent::new(KeyCode::Char('k'), KeyMods::CTRL))
            .expect("send ctrl+k");
        assert_eq!(
            backend
                .state()
                .collaboration
                .as_ref()
                .and_then(|collaboration| collaboration.pending_kick),
            Some(2),
            "ctrl+k must arm the highlighted client when it is visible"
        );

        backend
            .dispatch(crate::Msg::CollaborationQueryChanged("zzz".to_string()))
            .expect("filter to nothing");
        backend.render();
        let rendered = backend.capture_frame().to_fixed_grid();
        assert!(!rendered.contains("kick"), "{rendered}");
        assert!(!rendered.contains("grant control"), "{rendered}");

        backend
            .send_key(KeyEvent::new(KeyCode::Char('k'), KeyMods::CTRL))
            .expect("send ctrl+k");
        let sent: Vec<_> = rx.try_iter().collect();
        assert!(
            !sent.iter().any(|message| matches!(
                message,
                ClientOutbound::Control(ClientMessage::EvictClient { .. })
            )),
            "a hidden client must not be removable, got {sent:?}"
        );
    });
}

/// Removing a client is destructive to somebody else's attachment, so the first press only arms
/// the row and nothing goes on the wire until the second one.
#[test]
fn kicking_a_collaborator_takes_two_presses() {
    use crate::session::client::{ClientOutbound, SessionClient};
    use crate::session::protocol::ClientMessage;

    crate::test_support::on_large_stack(|| {
        let mut backend = shared_controller_backend();
        // `test_channel` speaks this build's maximum protocol, which is what gates evicting.
        let (client, rx) = SessionClient::test_channel();
        backend.state_mut().current_mut().session_client = Some(client);
        backend.state_mut().collaboration = Some(crate::state::CollaborationState::new());

        backend
            .dispatch(crate::Msg::CollaborationKick(1))
            .expect("arm the removal");
        assert_eq!(
            backend
                .state()
                .collaboration
                .as_ref()
                .and_then(|collaboration| collaboration.pending_kick),
            Some(2),
            "arming is held by client id, not roster position"
        );
        let armed_traffic: Vec<_> = rx.try_iter().collect();
        assert!(
            !armed_traffic.iter().any(|message| matches!(
                message,
                ClientOutbound::Control(ClientMessage::EvictClient { .. })
            )),
            "arming must not remove anyone yet, got {armed_traffic:?}"
        );

        backend
            .dispatch(crate::Msg::CollaborationKick(1))
            .expect("confirm the removal");
        let sent: Vec<_> = rx.try_iter().collect();
        assert!(
            sent.iter().any(|message| matches!(
                message,
                ClientOutbound::Control(ClientMessage::EvictClient { target: 2 })
            )),
            "expected an evict for client 2, got {sent:?}"
        );
        assert!(
            backend
                .state()
                .collaboration
                .as_ref()
                .is_some_and(|collaboration| collaboration.pending_kick.is_none())
        );
    });
}

/// The arming runs on the shared confirmation clock, so a kick left half-pressed lapses like
/// every other destructive gesture rather than waiting indefinitely for a second key.
#[test]
fn an_unconfirmed_kick_lapses_on_the_shared_confirm_window() {
    use crate::session::client::SessionClient;

    crate::test_support::on_large_stack(|| {
        let mut backend = shared_controller_backend();
        let (client, _rx) = SessionClient::test_channel();
        backend.state_mut().current_mut().session_client = Some(client);
        backend.state_mut().collaboration = Some(crate::state::CollaborationState::new());

        backend
            .dispatch(crate::Msg::CollaborationKick(1))
            .expect("arm the removal");
        let armed_epoch = backend.state().confirm_epoch;
        assert!(
            backend
                .state()
                .collaboration
                .as_ref()
                .is_some_and(|collaboration| collaboration.pending_kick.is_some()),
            "arming must register with the shared clock"
        );

        backend
            .dispatch(crate::Msg::ConfirmationExpired(armed_epoch))
            .expect("the window lapses");
        assert!(
            backend
                .state()
                .collaboration
                .as_ref()
                .is_some_and(|collaboration| collaboration.pending_kick.is_none()),
            "an unconfirmed kick must disarm itself"
        );
    });
}

#[test]
fn occupied_session_prompt_keeps_context_in_the_title() {
    use crate::AppRoot;
    use crate::state::FollowPromptState;
    use tui_lipan::Rect;
    use tui_lipan::TestBackend;

    crate::test_support::on_large_stack(|| {
        let mut backend = TestBackend::new(AppRoot::default());
        backend.state_mut().config.animations.picker =
            crate::layout::anim::PickerAnimationStyle::Off;
        backend.set_viewport(Rect {
            x: 0,
            y: 0,
            w: 72,
            h: 20,
        });
        backend.state_mut().follow_prompt = Some(FollowPromptState {
            session: "test".into(),
            controller_label: "razuer".into(),
            allow_takeover: true,
            selected: 0,
        });

        backend.render();
        let rendered = backend.capture_frame().to_fixed_grid();
        assert!(rendered.contains("`test` in use by razuer"), "{rendered}");
        assert!(!rendered.contains("is being driven"), "{rendered}");
        assert!(rendered.contains("no layout control"), "{rendered}");
        assert!(rendered.contains("control moves to you"), "{rendered}");
        assert!(rendered.contains("go back"), "{rendered}");
    });
}

#[test]
fn cancelling_occupied_attach_does_not_retain_it_as_offline() {
    use crate::AppRoot;
    use crate::Msg;
    use crate::session::client::{ClientOutbound, SessionClient};
    use crate::session::protocol::ClientMessage;
    use crate::state::{Attachment, ConnectionState, FollowPromptState};
    use tui_lipan::TestBackend;

    crate::test_support::on_large_stack(|| {
        let mut backend = TestBackend::new(AppRoot::default());
        let (target_client, target_rx) = SessionClient::test_channel();
        let (survivor_client, _survivor_rx) = SessionClient::test_channel();
        {
            let state = backend.state_mut();
            state.runtime_epoch = 10;
            state.current_mut().epoch = 10;
            state.current_mut().session_name = Some("occupied".into());
            state.current_mut().session_attached = true;
            state.current_mut().connection = ConnectionState::Connected;
            state.current_mut().session_client = Some(target_client);
            let mut shared = SharedSessionState::new(2);
            shared.controller = Some(1);
            shared.clients = vec![
                ClientInfo {
                    id: 1,
                    label: "desktop".into(),
                    read_only: false,
                    requesting_control: false,
                    parked: false,
                    role: None,
                    user: None,
                },
                ClientInfo {
                    id: 2,
                    label: "laptop".into(),
                    read_only: false,
                    requesting_control: false,
                    parked: false,
                    role: None,
                    user: None,
                },
            ];
            state.current_mut().shared = Some(shared);

            let mut survivor = Attachment::new();
            survivor.epoch = 5;
            survivor.parked_seq = 1;
            survivor.session_name = Some("previous".into());
            survivor.session_attached = true;
            survivor.connection = ConnectionState::Connected;
            survivor.session_client = Some(survivor_client);
            let mut survivor_shared = SharedSessionState::new(1);
            survivor_shared.controller = Some(1);
            survivor.shared = Some(survivor_shared);
            state.background.insert(5, survivor);
            state.follow_prompt = Some(FollowPromptState {
                session: "occupied".into(),
                controller_label: "desktop".into(),
                allow_takeover: false,
                selected: 2,
            });
        }

        backend
            .dispatch(Msg::FollowPromptChoose(2))
            .expect("cancel occupied attach");

        let state = backend.state();
        assert!(
            state.is_launcher(),
            "cancelling leaves the foreground sessionless rather than auto-attaching"
        );
        assert!(
            state.show_session_picker,
            "the parked previous session remains as a choice"
        );
        assert!(!state.background.contains_key(&10));
        assert!(state.attachment_by_identity("occupied", None).is_none());
        assert!(
            state
                .background
                .values()
                .any(|attachment| { attachment.session_name.as_deref() == Some("previous") }),
            "previous stays parked for an explicit picker choice"
        );
        assert!(
            target_rx
                .try_iter()
                .any(|message| matches!(message, ClientOutbound::Control(ClientMessage::Detach)))
        );
    });
}

#[test]
fn restarting_the_current_session_does_not_park_its_stopped_client() {
    use crate::session::client::{ClientOutbound, SessionClient};
    use crate::session::protocol::ClientMessage;

    crate::test_support::on_large_stack(|| {
        let mut backend = shared_controller_backend();
        let (client, sent) = SessionClient::test_channel();
        let state = backend.state_mut();
        state.config.confirm.kill_session = false;
        state.current_mut().session_client = Some(client);
        state.current_mut().connection = crate::state::ConnectionState::Connected;
        state.current_mut().pending_session_attach = None;
        let old_epoch = state.runtime_epoch;

        backend
            .update_level(crate::Msg::RunAction(crate::input::Action::RestartSession))
            .expect("restart the current session");

        let last = sent.try_iter().last();
        assert!(
            matches!(
                last,
                Some(ClientOutbound::Control(ClientMessage::ShutdownForRestart))
            ),
            "expected shutdown as the last request, got {last:?}"
        );
        let state = backend.state();
        assert!(!state.background.contains_key(&old_epoch));
        let pending = state.current().pending_session_attach.as_ref().unwrap();
        assert_eq!(pending.request.name, "dev");
        assert_eq!(pending.request.mode, crate::state::AttachMode::JoinOrStart);
        assert_ne!(pending.epoch, old_epoch);
        assert_eq!(pending.parked_epoch, None);
    });
}

/// Killing the last session never auto-attaches. From inside the session it lands on the launcher;
/// from the open picker the picker stays up, empty, so a new session is one key away.
#[test]
fn killing_the_last_attached_session_stays_sessionless_without_auto_attach() {
    use crate::AppRoot;
    use crate::Msg;
    use crate::input::Action;
    use crate::session::client::SessionClient;
    use crate::state::ConnectionState;
    use tui_lipan::TestBackend;

    crate::test_support::on_large_stack(|| {
        crate::test_support::isolate_user_dirs();
        let _persist = crate::test_support::lock_persisted_state();
        crate::session::reset_host_session_cache();

        for from_picker in [false, true] {
            let mut backend = TestBackend::new(AppRoot::default());
            let (client, _rx) = SessionClient::test_channel();
            {
                let state = backend.state_mut();
                state.config.confirm.kill_session = false;
                state.current_mut().session_name = Some("solo".into());
                state.current_mut().session_attached = true;
                state.current_mut().connection = ConnectionState::Connected;
                state.current_mut().session_client = Some(client);
                state.current_mut().pending_session_attach = None;
                state.background.clear();
                state.remote.session_cache.clear();
                state.show_session_picker = from_picker;
                state.session_picker =
                    from_picker.then(|| SessionPickerState::new(vec![session_row("solo", None)]));
            }

            if from_picker {
                for _ in 0..2 {
                    backend
                        .dispatch(Msg::SessionPickerKillSelected)
                        .expect("kill last session from the picker");
                }
            } else {
                backend
                    .dispatch(Msg::RunAction(Action::KillSession))
                    .expect("kill last session");
            }

            let state = backend.state();
            assert!(state.is_launcher());
            assert!(state.current().pending_session_attach.is_none());
            // Seeded with an empty discovery set and an empty host-session cache. Do not re-read
            // `has_session_candidates()` here: that predicate looks at process-wide files another
            // test may write after this kill has already decided.
            assert_eq!(state.show_session_picker, from_picker);
            assert_eq!(state.session_picker.is_some(), from_picker);
        }
    });
}

#[test]
fn starting_a_shell_from_the_picker_attaches_the_ephemeral_with_the_launch_seed() {
    use crate::AppRoot;
    use crate::Msg;
    use crate::state::SessionPickerState;
    use tui_lipan::TestBackend;

    crate::test_support::on_large_stack(|| {
        let mut backend = TestBackend::new(AppRoot::default());
        {
            let state = backend.state_mut();
            // The startup picker parks the panes the launch prepared and leaves the
            // foreground empty, which is the launcher the scratch key starts from.
            let mut seed = crate::state::fresh_default_attachment(&state.config);
            seed.workspaces[0].panes[0].identity.cwd = Some("/seeded".into());
            *state.current_mut() = crate::state::Attachment::new();
            state.launcher_seed = Some(seed);
            state.show_session_picker = true;
            state.session_picker = Some(SessionPickerState::new(vec![session_row("dev", None)]));
        }
        assert!(backend.state().is_launcher());

        backend
            .dispatch(Msg::SessionPickerEphemeral)
            .expect("start a shell from the picker");

        let state = backend.state();
        assert!(!state.show_session_picker && state.session_picker.is_none());
        let pending = state
            .current()
            .pending_session_attach
            .as_ref()
            .expect("attaching the ephemeral session");
        assert_eq!(
            pending.request.name,
            crate::session::naming::ephemeral_session_name()
        );
        assert!(
            state.launcher_seed.is_none(),
            "the parked launch panes are consumed, not left for a second start"
        );
        assert_eq!(
            state.current().workspaces[0].panes[0]
                .identity
                .cwd
                .as_deref(),
            Some("/seeded"),
            "the shell starts with the layout the launch intended"
        );
    });
}

#[test]
fn creating_a_session_with_an_existing_name_keeps_the_prompt_and_shows_an_inline_error() {
    use crate::AppRoot;
    use crate::Msg;
    use crate::session::client::SessionClient;
    use crate::state::{ConnectionState, SessionRenameState};
    use tui_lipan::TestBackend;

    crate::test_support::on_large_stack(|| {
        let mut backend = TestBackend::new(AppRoot::default());
        let (client, _rx) = SessionClient::test_channel();
        {
            let state = backend.state_mut();
            // Current attachment owns `dev`, so create must treat that name as taken.
            state.current_mut().session_name = Some("dev".into());
            state.current_mut().session_attached = true;
            state.current_mut().connection = ConnectionState::Connected;
            state.current_mut().session_client = Some(client);
            state.current_mut().pending_session_attach = None;
            state.overlay_return = Some(crate::state::OverlayOrigin::SessionPicker {
                query: String::new(),
                selected_session: None,
                tab: crate::state::SessionPickerTab::Host(None),
                opened_host: None,
                browse_selected: None,
                tab_selected: Vec::new(),
                host: None,
            });
            state.rename_session = Some(SessionRenameState::new("dev", NamingMode::CreateSession));
        }

        backend
            .dispatch(Msg::SubmitRenameSession)
            .expect("submit colliding create");

        let state = backend.state();
        let rename = state
            .rename_session
            .as_ref()
            .expect("create prompt must stay open");
        assert_eq!(
            rename.error.as_deref(),
            Some("Session `dev` is already running")
        );
        assert_eq!(rename.input.text(), "dev");
        assert!(
            state.current().pending_session_attach.is_none(),
            "a rejected create must not start an attach"
        );
        assert_eq!(
            state.current().session_name.as_deref(),
            Some("dev"),
            "the active session must stay put"
        );
        assert!(
            state.overlay_return.is_some(),
            "parent picker origin must survive a rejected create"
        );
    });
}

#[test]
fn create_session_starts_fresh_instead_of_carrying_current_panes() {
    use crate::AppRoot;
    use crate::Msg;
    use crate::state::SessionRenameState;
    use tui_lipan::TestBackend;

    crate::test_support::on_large_stack(|| {
        let mut backend = TestBackend::new(AppRoot::default());
        // A profile name unlikely to exist on disk, so resolution must fall through to a
        // fresh empty session rather than a profile seed.
        let name = format!("create-fresh-{}", std::process::id());
        {
            let state = backend.state_mut();
            state.current_mut().session_name = Some("eph-test".to_string());
            state.current_mut().session_attached = true;
            state.current_mut().engaged = true;
            state.current_mut().pending_session_attach = None;
            state.sidebar.command_epoch = 7;
            state.sidebar.config_epoch = 11;
            // Client-global chrome that must survive a create: an open sidebar on a chosen
            // tab, and live workbar command scheduling state.
            state.sidebar.shown = [true, false];
            state.sidebar.panels[0].active_tab = Some(crate::config::SidebarTabId::new("sessions"));
            state.workbar.command_epoch = 3;
            state
                .workbar
                .command_in_flight
                .insert(crate::config::WorkbarCommand::Shell("date".into()), 3);
            // Simulate a profile-seeded session: the current pane carries a command.
            state.current_mut().workspaces[0].panes[0].identity.launch =
                Some(crate::pane::launch::PaneLaunch::shell("nvim"));
            state.rename_session = Some(SessionRenameState::new(&name, NamingMode::CreateSession));
        }
        backend.render();
        backend.take_cursor_trail_skip();
        // `update_level`, not `dispatch`: every assertion below is about what the create
        // installs synchronously, and no server is ever going to answer for this name.
        // `dispatch` drains until idle, so the create thread's fast failure could land in
        // the same pump and tear the pending attach back down before the test reads it.
        backend
            .update_level(Msg::SubmitRenameSession)
            .expect("dispatch create session");

        let state = backend.state();
        let pending = state
            .current()
            .pending_session_attach
            .as_ref()
            .expect("create queues an attach");
        assert_eq!(pending.request.name, name);
        assert_eq!(pending.request.intent, crate::state::AttachIntent::Plain);
        // Creating from an attached (ephemeral) session parks it rather than detaching, so
        // there is no "left" session named in the toast, and the parked id is recorded so a
        // failed attach can restore it. The parked session is retained in the background.
        assert_eq!(pending.left, None);
        let parked_epoch = pending.parked_epoch.expect("current session was parked");
        assert!(state.background.contains_key(&parked_epoch));
        assert_eq!(
            state.background[&parked_epoch].session_name.as_deref(),
            Some("eph-test")
        );
        // The new session must not inherit the current layout: the installed attachment is a
        // fresh single-pane default with no launch command to respawn.
        assert_eq!(state.current().workspaces[0].panes.len(), 1);
        assert_eq!(state.current().workspaces[0].panes[0].identity.launch, None);
        // Client-global state is not per-session, so installing a fresh attachment leaves it
        // untouched: the config epoch doesn't churn, the sidebar stays open on its tab, and
        // workbar scheduling stays live. This is the whole point of installing an attachment
        // instead of rebuilding State.
        //
        // The sidebar command epoch does advance by one, because the new attachment's focused
        // pane is somewhere else and a command tab describes the project in front of you. The
        // cached rows stay on screen until the new ones land, so this re-lists without a
        // flicker rather than blanking the tab.
        assert_eq!(state.sidebar.command_epoch, 8);
        assert_eq!(state.sidebar.config_epoch, 11);
        assert!(state.sidebar_shown());
        assert_eq!(
            state.sidebar.active_tab(),
            Some(&crate::config::SidebarTabId::new("sessions"))
        );
        assert_eq!(state.workbar.command_epoch, 3);
        assert_eq!(
            state
                .workbar
                .command_in_flight
                .get(&crate::config::WorkbarCommand::Shell("date".into())),
            Some(&3)
        );
        backend.render();
        assert!(
            backend.take_cursor_trail_skip(),
            "creating a session skips the trail even though installation resets workspace history"
        );
        backend.render();
        assert!(
            !backend.take_cursor_trail_skip(),
            "later frames leave normal cursor trails enabled"
        );
    });
}

#[test]
fn controller_grant_control_key_grants_to_the_earliest_requester() {
    use crate::AppRoot;
    use crate::Msg;
    use crate::input::Action;
    use crate::session::client::{ClientOutbound, SessionClient};
    use crate::session::protocol::ClientMessage;
    use tui_lipan::TestBackend;

    crate::test_support::on_large_stack(|| {
        let mut backend = TestBackend::new(AppRoot::default());
        let (client, rx) = SessionClient::test_channel();
        {
            let state = backend.state_mut();
            state.current_mut().session_attached = true;
            state.current_mut().session_client = Some(client);
            // We (client 1) are the controller; clients 2 and 3 both want control.
            let mut shared = SharedSessionState::new(1);
            shared.controller = Some(1);
            let requester = |id| ClientInfo {
                id,
                label: format!("c{id}"),
                read_only: false,
                requesting_control: true,
                parked: false,
                role: None,
                user: None,
            };
            shared.clients = vec![
                ClientInfo {
                    id: 1,
                    label: "me".into(),
                    read_only: false,
                    requesting_control: false,
                    parked: false,
                    role: None,
                    user: None,
                },
                requester(3),
                requester(2),
            ];
            state.current_mut().shared = Some(shared);
        }
        backend.render();
        backend
            .dispatch(Msg::RunAction(Action::GrantControl))
            .expect("dispatch grant-control");

        let sent: Vec<ClientOutbound> = rx.try_iter().collect();
        // The earliest requester (smallest id = 2) is granted, not the roster's first entry.
        assert!(
            sent.iter().any(|message| matches!(
                message,
                ClientOutbound::Control(ClientMessage::GrantControl { to: 2 })
            )),
            "expected a grant to client 2, got {sent:?}"
        );
    });
}

#[test]
fn only_solo_ephemeral_controller_may_shutdown_on_release() {
    let client = |id| ClientInfo {
        id,
        label: format!("client-{id}"),
        read_only: false,
        requesting_control: false,
        parked: false,
        role: None,
        user: None,
    };
    assert!(may_shutdown_ephemeral(&ephemeral_state(
        1,
        1,
        vec![client(1)]
    )));
    assert!(!may_shutdown_ephemeral(&ephemeral_state(
        2,
        1,
        vec![client(1), client(2)]
    )));
    assert!(!may_shutdown_ephemeral(&ephemeral_state(
        1,
        1,
        vec![client(1), client(2)]
    )));
}

/// Leaving a session for another one: whether the one being left is kept alive in the
/// background. Driven through the create-session flow, the same path a switch takes.
fn background_after_leaving_ephemeral(engaged: bool) -> bool {
    use crate::AppRoot;
    use crate::Msg;
    use crate::session::client::SessionClient;
    use crate::state::{NamingMode, SessionRenameState};
    use tui_lipan::TestBackend;

    let (tx, rx) = std::sync::mpsc::channel();
    crate::test_support::on_large_stack(move || {
        let mut backend = TestBackend::new(AppRoot::default());
        let (client, _outbound) = SessionClient::test_channel();
        let name = format!("leave-target-{}", std::process::id());
        {
            let state = backend.state_mut();
            state.current_mut().session_name = Some("eph-startup".to_string());
            state.current_mut().session_attached = true;
            state.current_mut().session_client = Some(client);
            // What a bare launch produces: an ephemeral the client picked the name for.
            state.current_mut().auto_created = true;
            state.current_mut().engaged = engaged;
            state.current_mut().pending_session_attach = None;
            let mut shared = SharedSessionState::new(1);
            shared.controller = Some(1);
            shared.clients = vec![ClientInfo {
                id: 1,
                label: "me".into(),
                read_only: false,
                requesting_control: false,
                parked: false,
                role: None,
                user: None,
            }];
            state.current_mut().shared = Some(shared);
            state.rename_session = Some(SessionRenameState::new(&name, NamingMode::CreateSession));
        }
        backend.render();
        // Synchronous outcome only - see `create_session_starts_fresh…`: draining until
        // idle lets the create thread's failure restore the session this asserts was
        // parked.
        backend
            .update_level(Msg::SubmitRenameSession)
            .expect("dispatch create session");
        tx.send(!backend.state().background.is_empty())
            .expect("report result");
    });
    rx.recv().expect("test result")
}

/// The startup ephemeral is the session nobody asked for. Switching away from an untouched one
/// must remove it, not leave it running where it later shows up as a session to confirm away.
#[test]
fn switching_away_discards_an_untouched_startup_ephemeral() {
    assert!(!background_after_leaving_ephemeral(false));
}

/// The same ephemeral, once worked in, is real work: switching away parks it so it can be
/// switched back to.
#[test]
fn switching_away_parks_a_used_ephemeral() {
    assert!(background_after_leaving_ephemeral(true));
}

/// Attaching to a session that is already retained must retire the Profiles overlay the same way
/// a launch does — otherwise Enter on a running profile leaves the picker covering the session
/// that just came to the foreground.
#[test]
fn attaching_to_parked_session_closes_profile_picker() {
    use crate::AppRoot;
    use crate::Msg;
    use crate::session::client::SessionClient;
    use crate::state::{Attachment, ConnectionState, ProfilePickerState};
    use tui_lipan::TestBackend;

    crate::test_support::on_large_stack(|| {
        let mut backend = TestBackend::new(AppRoot::default());
        let (current_client, _current_rx) = SessionClient::test_channel();
        let (parked_client, _parked_rx) = SessionClient::test_channel();
        {
            let state = backend.state_mut();
            state.runtime_epoch = 1;
            state.current_mut().epoch = 1;
            state.current_mut().session_name = Some("other".into());
            state.current_mut().session_attached = true;
            state.current_mut().connection = ConnectionState::Connected;
            state.current_mut().session_client = Some(current_client);

            let mut parked = Attachment::new();
            parked.epoch = 2;
            parked.parked_seq = 1;
            parked.session_name = Some("dev".into());
            parked.session_attached = true;
            parked.connection = ConnectionState::Connected;
            parked.session_client = Some(parked_client);
            state.background.insert(2, parked);

            state.show_profile_picker = true;
            state.profile_picker = Some(ProfilePickerState::new(Vec::new()));
            state.session_picker = Some(SessionPickerState::new(vec![session_row("dev", None)]));
            state.show_session_picker = true;
        }
        let revision = backend.state().session_view_revision;

        backend
            .dispatch(Msg::SessionPickerActivate(0))
            .expect("attach to parked session");

        assert_eq!(
            backend.state().current().session_name.as_deref(),
            Some("dev")
        );
        assert_eq!(
            backend.state().session_view_revision,
            revision + 1,
            "a parked session coming forward is a new view to reveal"
        );
        assert!(!backend.state().show_profile_picker);
        assert!(backend.state().profile_picker.is_none());
        assert!(!backend.state().show_session_picker);
        assert!(backend.state().session_picker.is_none());
    });
}

/// Park `dev` (epoch 2) with a pane another client added meanwhile, dispatch `while_parked`, then
/// switch back to it from Sessions. Returns the layout `dev` missed while parked.
fn switch_back_to_a_session_that_gained_a_pane(
    while_parked: Vec<crate::Msg>,
) -> (
    tui_lipan::TestBackend<crate::AppRoot>,
    crate::layout::shared::SharedLayout,
) {
    switch_back_to_a_session_holding_exits(false, while_parked)
}

/// [`switch_back_to_a_session_that_gained_a_pane`] with `hold_on_exit` set.
fn switch_back_to_a_session_holding_exits(
    hold_on_exit: bool,
    while_parked: Vec<crate::Msg>,
) -> (
    tui_lipan::TestBackend<crate::AppRoot>,
    crate::layout::shared::SharedLayout,
) {
    use crate::session::client::SessionClient;
    use crate::state::{Attachment, ConnectionState};

    let mut backend = tui_lipan::TestBackend::new(crate::AppRoot::default());
    let (dev_client, _dev_rx) = SessionClient::test_channel();
    let (other_client, _other_rx) = SessionClient::test_channel();
    let layout = {
        let state = backend.state_mut();
        state.config.pane.hold_on_exit = hold_on_exit;
        let mut layout = crate::layout::shared::shared_layout_from_state(state, (100, 28));
        let mut added = layout.workspaces[0].panes[0].clone();
        added.pane_id = 2;
        added.generation = 7;
        layout.workspaces[0].panes.push(added);

        let dev = state.current_mut();
        dev.session_name = Some("dev".into());
        dev.session_attached = true;
        dev.connection = ConnectionState::Connected;
        dev.session_client = Some(dev_client);
        dev.pending_session_attach = None;
        let mut shared = SharedSessionState::new(1);
        shared.canonical_canvas = Some((100, 28));
        shared.pane_scrollback.insert((2, 7), 1000);
        dev.shared = Some(shared);
        dev.pending_background_layout = Some((5, layout.clone()));

        let mut other = Attachment::new();
        other.session_name = Some("other".into());
        other.session_attached = true;
        other.connection = ConnectionState::Connected;
        other.session_client = Some(other_client);
        state.park_current(2, other);
        state.runtime_epoch = 1;
        state.current_mut().epoch = 1;

        state.session_picker = Some(SessionPickerState::new(vec![session_row("dev", None)]));
        state.show_session_picker = true;
        layout
    };
    for message in while_parked {
        backend.dispatch(message).expect("parked event");
    }
    // `update_level` runs the switch without draining what it spawned. A reconnect it starts
    // really dials `dev`, which no server answers here; moving it to a fresh epoch with a test
    // client turns that dial's failure into a stale frame, so the test decides how it lands.
    backend
        .update_level(crate::Msg::SessionPickerActivate(0))
        .expect("switch back to the parked session");
    let state = backend.state_mut();
    if state.current().pending_session_attach.is_some() {
        let epoch = state.mint_attachment_id();
        state.runtime_epoch = epoch;
        state.current_mut().epoch = epoch;
        let (client, _rx) = SessionClient::test_channel();
        let pending = state.current_mut().pending_session_attach.as_mut().unwrap();
        pending.epoch = epoch;
        pending.client = Some(client);
    }
    (backend, layout)
}

fn parked_disconnect() -> crate::Msg {
    crate::Msg::SessionDisconnected {
        epoch: 2,
        name: "dev".into(),
    }
}

/// A pane another client added while this session was parked is there when the session comes back,
/// already open and taking input. One closed meanwhile is gone. Neither animates: it is old news.
#[test]
fn a_pane_added_while_parked_opens_when_the_session_returns() {
    crate::test_support::on_large_stack(|| {
        let (backend, mut layout) = switch_back_to_a_session_that_gained_a_pane(Vec::new());
        let pane = crate::pane::lifecycle::find_pane(backend.state(), 2).expect("added pane");
        assert!(
            !crate::layout::anim::pane_opening_transition(pane) && pane.terminal_active,
            "opening: {}, terminal_active: {}",
            pane.opening,
            pane.terminal_active
        );

        layout.workspaces[0].panes.retain(|pane| pane.pane_id != 1);
        let (backend, _) =
            switch_back_to_a_session_that_gained_a_pane(vec![crate::Msg::SessionLayoutCommitted {
                epoch: 2,
                rev: 6,
                author: 9,
                layout,
                live: false,
            }]);
        let panes: Vec<_> = backend.state().current().workspaces[0]
            .panes
            .iter()
            .map(|pane| pane.id)
            .collect();
        assert_eq!(panes, [2]);
        assert_eq!(
            backend.state().animation,
            crate::layout::anim::GeometryAnimation::None
        );
    });
}

/// A pane that opened and exited while its session was parked never existed here when its exit
/// arrived. It closes once control returns, like any pane that exits. A new program the server
/// announced under the same id since is left alone, and `hold_on_exit` keeps the pane, exited.
#[test]
fn a_pane_that_opened_and_exited_while_parked_closes_when_control_returns() {
    use crate::Msg;
    use tui_lipan::prelude::ManagedTerminalStatus;

    crate::test_support::on_large_stack(|| {
        for (replaced, hold, left) in [
            (false, false, None),
            (true, false, Some(ManagedTerminalStatus::Ready)),
            (false, true, Some(ManagedTerminalStatus::Exited(3))),
        ] {
            let mut while_parked = vec![Msg::SessionExited {
                epoch: 2,
                pane_id: 2,
                local: false,
                generation: 7,
                code: 3,
            }];
            if replaced {
                while_parked.push(Msg::SessionPaneMetadata {
                    epoch: 2,
                    local: false,
                    meta: crate::session::protocol::PaneMeta::for_test(2, 7, 1000),
                    cell_width: 0,
                    cell_height: 0,
                });
            }
            let (mut backend, _) = switch_back_to_a_session_holding_exits(hold, while_parked);
            backend
                .dispatch(Msg::SessionControllerChanged {
                    epoch: 2,
                    controller: Some(1),
                    reason: crate::session::protocol::ControllerChangeReason::Granted,
                })
                .expect("the server grants control");
            let status = |id| {
                crate::pane::lifecycle::find_pane(backend.state(), id)
                    .filter(|pane| !pane.closing)
                    .map(|pane| pane.terminal.status.clone())
            };
            assert_eq!(status(2), left, "replaced: {replaced}, hold: {hold}");
            assert!(status(1).is_some(), "the pane that kept running stays");
        }
    });
}

/// The server reports a pane's agent once and then only when it changes. For a pane that opened
/// while its session was parked, that report comes before the pane exists here. Its handoffs light
/// it all the same once the session returns.
#[test]
fn an_agent_in_a_pane_added_while_parked_is_known_when_the_session_returns() {
    use crate::control::AgentRequestState::{Active, Queued};
    use crate::session::protocol::{
        AgentIdentity, AgentRecord, AgentRef, DetectedAgent, DetectedAgentState, PaneRuntimeState,
    };

    crate::test_support::on_large_stack(|| {
        let runtime = |generation, sequence, name: &str| crate::Msg::SessionPaneRuntimeChanged {
            epoch: 2,
            pane_id: 2,
            local: false,
            generation,
            agents: vec![AgentRecord::from(AgentRef::for_test(2, 1, None))],
            state: PaneRuntimeState {
                sequence,
                detected_agent: Some(DetectedAgent {
                    blocker: None,
                    agent: AgentIdentity::new(name, name).into(),
                    state: DetectedAgentState::Working,
                }),
                ..Default::default()
            },
        };
        let (mut backend, _) = switch_back_to_a_session_that_gained_a_pane(vec![
            runtime(6, 9, "replaced"),
            runtime(7, 2, "codex"),
            runtime(7, 1, "overtaken"),
        ]);
        let pane = crate::pane::lifecycle::find_pane(backend.state(), 2).expect("added pane");
        assert_eq!(
            pane.terminal
                .detected_agent
                .as_ref()
                .map(|agent| agent.agent.label.as_str()),
            Some("codex")
        );

        backend.state_mut().config.animations.enabled = true;
        backend.state_mut().config.animations.agent_handoff = true;
        for state in [Queued, Active] {
            let request = crate::control::AgentRequestSummary {
                id: "rq_1".into(),
                root: "rq_1".into(),
                conversation: None,
                parent: None,
                from: None,
                from_label: None,
                from_handle: None,
                to: AgentRef::for_test(2, 1, None),
                to_label: None,
                to_handle: None,
                from_address: None,
                no_reply: false,
                state,
                reason: None,
                response_source: None,
                response_complete: None,
                response_truncated: None,
                created_at_unix_ms: 1000,
                updated_at_unix_ms: 1000,
                delivery: None,
                delivered_at_unix_ms: None,
                to_session: None,
                earlier_evicted: false,
            };
            backend
                .update_level(crate::Msg::AgentRequestsChanged {
                    epoch: 2,
                    requests: vec![request],
                    server_now_unix_ms: 1000,
                })
                .expect("the request moves on");
        }
        let ripple = backend
            .state()
            .agent_handoff
            .ripple(crate::state::HandoffTarget {
                attachment: 2,
                pane: 2,
                pty_generation: 7,
            });
        assert!(ripple.is_some(), "the receiving pane lights up");
    });
}

/// A pane whose neighbours closed while its session was parked is drawn larger as soon as the
/// session returns, before the server answers the request for layout control. The widget reports
/// that size once, so its program must get it when control arrives rather than the size it had.
#[test]
fn a_pane_that_grew_while_parked_resizes_its_program_once_control_returns() {
    use crate::Msg;
    use crate::session::client::{ClientOutbound, SessionClient};
    use crate::session::protocol::{ClientMessage, ControllerChangeReason};
    use crate::state::{Attachment, ConnectionState};

    crate::test_support::on_large_stack(|| {
        let mut backend = tui_lipan::TestBackend::new(crate::AppRoot::default());
        backend.set_viewport(tui_lipan::prelude::Rect {
            x: 0,
            y: 0,
            w: 100,
            h: 28,
        });
        let (dev_client, sent) = SessionClient::test_channel();
        {
            let state = backend.state_mut();
            state.config.animations.enabled = false;
            state.config.pane = crate::config::PaneConfig::default();
            state.config.pane.resize_debounce_ms = 0;
            // The same terminal arranged this session before, so nothing moves when control returns.
            let canvas = (100, 27);
            let layout = crate::layout::shared::shared_layout_from_state(state, canvas);

            let dev = state.current_mut();
            dev.session_name = Some("dev".into());
            dev.session_attached = true;
            dev.connection = ConnectionState::Connected;
            dev.session_client = Some(dev_client);
            dev.pending_session_attach = None;
            // The size the pane had beside the neighbour that is gone now.
            dev.workspaces[0].panes[0]
                .terminal
                .apply_server_resize(38, 11);
            let mut shared = SharedSessionState::new(1);
            shared.canonical_canvas = Some(canvas);
            shared.last_committed_layout = Some(layout);
            dev.shared = Some(shared);

            let mut other = Attachment::new();
            other.session_name = Some("other".into());
            other.session_attached = true;
            other.connection = ConnectionState::Connected;
            other.session_client = Some(SessionClient::test_channel().0);
            state.park_current(2, other);
            state.runtime_epoch = 1;
            state.current_mut().epoch = 1;
            state.session_picker = Some(SessionPickerState::new(vec![session_row("dev", None)]));
            state.show_session_picker = true;
        }
        backend.render();
        backend
            .dispatch(Msg::SessionPickerActivate(0))
            .expect("switch back to the parked session");
        backend.render();
        backend
            .settle(std::time::Duration::from_millis(100))
            .expect("the first frame's reports");

        let sizes = || -> Vec<(u16, u16)> {
            sent.try_iter()
                .filter_map(|message| match message {
                    ClientOutbound::Control(ClientMessage::Resize {
                        pane_id: 1,
                        cols,
                        rows,
                        ..
                    }) => Some((cols, rows)),
                    _ => None,
                })
                .collect()
        };
        assert_eq!(sizes(), [], "a client without control must not size panes");

        backend
            .dispatch(Msg::SessionControllerChanged {
                epoch: 2,
                controller: Some(1),
                reason: ControllerChangeReason::Granted,
            })
            .expect("the server grants control");
        backend
            .settle(std::time::Duration::from_millis(100))
            .expect("reports after the grant");
        assert_eq!(sizes(), [(98, 23)]);
    });
}

/// A parked session that lost its transport learns its layout again from the reconnect, which
/// carries the pane metadata the layout it missed while parked needs and no longer has.
#[test]
fn a_disconnected_parked_session_takes_its_layout_from_the_reconnect() {
    crate::test_support::on_large_stack(|| {
        let (backend, _) = switch_back_to_a_session_that_gained_a_pane(vec![parked_disconnect()]);

        let dev = backend.state().current();
        assert_eq!(dev.session_name.as_deref(), Some("dev"));
        assert!(dev.pending_session_attach.is_some(), "reconnect started");
        assert!(crate::pane::lifecycle::find_pane(backend.state(), 2).is_none());
    });
}

/// The server keeps a pane that exited placed; closing it is this client's job. A pane that exited
/// while its session was parked and then disconnected still closes once the reconnect lands,
/// whether the server kept its layout or a replacement server attaches empty and is reseeded from
/// this client's panes.
#[test]
fn a_pane_that_exited_while_parked_closes_after_the_reconnect() {
    crate::test_support::on_large_stack(|| {
        let pane_one = tui_lipan::TestBackend::new(crate::AppRoot::default())
            .state()
            .current()
            .workspaces[0]
            .panes[0]
            .pty_generation;
        for server_kept_layout in [true, false] {
            let exited = crate::Msg::SessionExited {
                epoch: 2,
                pane_id: 1,
                local: false,
                generation: pane_one,
                code: 0,
            };
            let (mut backend, layout) =
                switch_back_to_a_session_that_gained_a_pane(vec![exited, parked_disconnect()]);
            assert!(
                !crate::pane::lifecycle::find_pane(backend.state(), 1)
                    .unwrap()
                    .closing
            );

            let epoch = backend.state().runtime_epoch;
            let (panes, layout) = if server_kept_layout {
                let mut exited_meta =
                    crate::session::protocol::PaneMeta::for_test(1, pane_one, 1000);
                exited_meta.exited = Some(0);
                let added = layout.workspaces[0].panes[1].generation;
                let added = crate::session::protocol::PaneMeta::for_test(2, added, 1000);
                (vec![exited_meta, added], Some(layout))
            } else {
                (Vec::new(), None)
            };
            backend
                .dispatch(crate::Msg::SessionAttached {
                    epoch,
                    session_instance: crate::session::protocol::SessionInstanceId::for_test("dev"),
                    session: "dev".to_string(),
                    client_id: 1,
                    panes,
                    layout_rev: 6,
                    layout,
                    controller: Some(1),
                    clients: Vec::new(),
                    input_locked: false,
                    allow_takeover: true,
                    read_only: false,
                    origin: crate::session::origin::SessionOrigin::default(),
                    handoff_claimed: None,
                })
                .expect("reconnect lands");

            assert!(
                crate::pane::lifecycle::find_pane(backend.state(), 1)
                    .is_none_or(|pane| pane.closing),
                "the exited pane is open after the reconnect (server kept layout: {server_kept_layout})"
            );
        }
    });
}

/// A cold attach (session running, not retained here) must dismiss Profiles as soon as the
/// switch starts — not wait for `SessionAttached`, which left the overlay up over Connecting.
#[test]
fn cold_attach_closes_profile_picker_before_connect() {
    use crate::AppRoot;
    use crate::Msg;
    use crate::session::client::SessionClient;
    use crate::state::{ConnectionState, ProfilePickerState};
    use tui_lipan::TestBackend;

    crate::test_support::on_large_stack(|| {
        let mut backend = TestBackend::new(AppRoot::default());
        let (client, _rx) = SessionClient::test_channel();
        {
            let state = backend.state_mut();
            state.runtime_epoch = 1;
            state.current_mut().epoch = 1;
            state.current_mut().session_name = Some("other".into());
            state.current_mut().session_attached = true;
            state.current_mut().connection = ConnectionState::Connected;
            state.current_mut().session_client = Some(client);
            state.show_profile_picker = true;
            state.profile_picker = Some(ProfilePickerState::new(Vec::new()));
            state.session_picker = Some(SessionPickerState::new(vec![session_row("dev", None)]));
            state.show_session_picker = true;
        }

        // `update_level`, not `dispatch`: the assertions below are about the state the
        // switch leaves behind *before* it connects, and "dev" is not a session that
        // exists here. `dispatch` drains until idle, so the attach thread's fast failure
        // could land in the same pump and clear `pending_session_attach` out from under
        // the test - which it did, on roughly one run in five.
        backend
            .update_level(Msg::SessionPickerActivate(0))
            .expect("start cold attach");

        assert!(!backend.state().show_profile_picker);
        assert!(backend.state().profile_picker.is_none());
        assert!(
            backend
                .state()
                .current()
                .pending_session_attach
                .as_ref()
                .is_some_and(|pending| pending.request.name == "dev")
        );
    });
}

#[test]
fn activating_restorable_session_autostarts_its_server() {
    crate::test_support::on_large_stack(|| {
        use crate::AppRoot;
        use crate::Msg;
        use tui_lipan::TestBackend;

        let mut backend = TestBackend::new(AppRoot::default());
        let mut row = session_row("saved", None);
        row.status = crate::session::discovery::DiscoveredSessionStatus::Restorable;
        backend.state_mut().session_picker = Some(SessionPickerState::new(vec![row]));
        backend.state_mut().show_session_picker = true;

        backend
            .update_level(Msg::SessionPickerActivate(0))
            .expect("start snapshot restore");

        let pending = backend
            .state()
            .current()
            .pending_session_attach
            .as_ref()
            .expect("snapshot attach");
        assert_eq!(pending.request.name, "saved");
        assert_eq!(pending.request.mode, crate::state::AttachMode::JoinOrStart);
    });
}

/// The row said running, and the server stopped before the restart got there. Attaching now would
/// restore its snapshot, which is the opposite of what a restart asks for.
#[test]
fn restarting_a_session_that_has_since_stopped_does_not_attach_to_it() {
    crate::test_support::on_large_stack(|| {
        use crate::AppRoot;
        use crate::Msg;
        use tui_lipan::TestBackend;

        let name = format!("stale-row-{}", std::process::id());
        let mut backend = TestBackend::new(AppRoot::default());
        backend.state_mut().session_picker =
            Some(SessionPickerState::new(vec![session_row(&name, None)]));
        backend.state_mut().show_session_picker = true;

        for press in ["arm", "confirm"] {
            backend
                .dispatch(Msg::SessionPickerRestartSelected)
                .unwrap_or_else(|err| panic!("{press} the restart: {err:?}"));
        }

        assert!(
            backend
                .state()
                .current()
                .pending_session_attach
                .as_ref()
                .is_none_or(|pending| pending.request.name != name),
            "a session with no server has nothing to restart, and starting one would restore it"
        );
        assert!(
            backend.state().show_session_picker,
            "the picker stays open, so Enter remains the way to restore"
        );
    });
}

#[test]
fn restart_is_inert_for_a_restorable_session() {
    crate::test_support::on_large_stack(|| {
        use crate::AppRoot;
        use crate::Msg;
        use tui_lipan::TestBackend;

        let mut backend = TestBackend::new(AppRoot::default());
        let mut row = session_row("saved", None);
        row.status = crate::session::discovery::DiscoveredSessionStatus::Restorable;
        backend.state_mut().session_picker = Some(SessionPickerState::new(vec![row]));
        backend.state_mut().show_session_picker = true;

        backend
            .dispatch(Msg::SessionPickerRestartSelected)
            .expect("restart a restorable row");

        let picker = backend.state().session_picker.as_ref().expect("picker");
        assert!(
            picker.pending_restart.is_none(),
            "restart must not arm against a snapshot"
        );
        assert!(
            backend.state().show_session_picker,
            "restart must not consume the picker the way a restore would"
        );
        assert!(
            backend
                .state()
                .current()
                .pending_session_attach
                .as_ref()
                .is_none_or(|pending| pending.request.name != "saved"),
            "restart must not restore the snapshot"
        );
    });
}

#[test]
fn activating_the_current_session_only_closes_the_picker() {
    crate::test_support::on_large_stack(|| {
        use crate::AppRoot;
        use crate::Msg;
        use tui_lipan::TestBackend;

        let mut backend = TestBackend::new(AppRoot::default());
        {
            let state = backend.state_mut();
            state.current_mut().session_name = Some("dev".into());
            state.current_mut().session_attached = true;
            state.current_mut().pending_session_attach = None;
            state.session_picker = Some(SessionPickerState::new(vec![session_row("dev", None)]));
            state.show_session_picker = true;
        }

        backend
            .update_level(Msg::SessionPickerActivate(0))
            .expect("activate the current session");

        assert!(
            !backend.state().show_session_picker && backend.state().session_picker.is_none(),
            "Enter on the current session goes back to it"
        );
        assert_eq!(
            backend.state().current().session_name.as_deref(),
            Some("dev")
        );
        assert!(backend.state().background.is_empty());
        assert!(
            backend.state().replaceable_toasts.is_empty(),
            "already being there must not toast"
        );
        assert!(
            backend.state().current().pending_session_attach.is_none(),
            "must not start a new attach"
        );
    });
}

#[test]
fn disconnecting_the_current_session_is_inert() {
    crate::test_support::on_large_stack(|| {
        use crate::AppRoot;
        use crate::Msg;
        use tui_lipan::TestBackend;

        let mut backend = TestBackend::new(AppRoot::default());
        {
            let state = backend.state_mut();
            state.current_mut().session_name = Some("dev".into());
            state.current_mut().session_attached = true;
            state.session_picker = Some(SessionPickerState::new(vec![session_row("dev", None)]));
            state.show_session_picker = true;
        }

        backend
            .dispatch(Msg::SessionPickerDisconnectAttachment)
            .expect("disconnect the current session");

        assert!(backend.state().show_session_picker);
        assert!(
            backend.state().replaceable_toasts.is_empty(),
            "a chord the footer omitted must not toast"
        );
    });
}

#[test]
fn disconnecting_a_session_we_do_not_hold_is_inert() {
    crate::test_support::on_large_stack(|| {
        use crate::AppRoot;
        use crate::Msg;
        use tui_lipan::TestBackend;

        let mut backend = TestBackend::new(AppRoot::default());
        {
            let state = backend.state_mut();
            state.current_mut().session_name = Some("here".into());
            state.current_mut().session_attached = true;
            state.session_picker = Some(SessionPickerState::new(vec![session_row("there", None)]));
            state.show_session_picker = true;
        }

        backend
            .dispatch(Msg::SessionPickerDisconnectAttachment)
            .expect("disconnect a session we do not hold");

        assert!(backend.state().show_session_picker);
        assert!(
            backend.state().replaceable_toasts.is_empty(),
            "not-connected must not toast when disconnect is not offered"
        );
    });
}

/// The rule the whole model rests on: an action operates on the scope its surface *shows*. Global
/// Sessions shows every host at once, so its `Ctrl+T` starts a local shell — even with a remote
/// session filling the screen behind the overlay. Inheriting `workbox` from whatever happened to be
/// attached would make one key mean two things on one screen.
#[test]
fn the_global_pickers_scratch_key_stays_local_behind_a_remote_session() {
    use crate::AppRoot;
    use crate::Msg;
    use tui_lipan::TestBackend;

    crate::test_support::on_large_stack(|| {
        let mut backend = TestBackend::new(AppRoot::default());
        let workbox = crate::session::remote::RemoteTarget::Alias("workbox".into());
        {
            let state = backend.state_mut();
            state.current_mut().session_name = Some("backend".into());
            state.current_mut().session_attached = true;
            state.current_mut().remote_host = Some("workbox".into());
            state.current_mut().remote_target = Some(workbox);
            state.session_picker = Some(SessionPickerState::new(vec![session_row(
                "backend",
                Some("workbox"),
            )]));
            state.show_session_picker = true;
        }

        backend
            .update_level(Msg::SessionPickerEphemeral)
            .expect("start the scratch session from the global picker");

        let state = backend.state();
        let pending = state
            .current()
            .pending_session_attach
            .as_ref()
            .expect("an attach is in flight");
        assert_eq!(
            pending.request.name,
            crate::session::naming::ephemeral_session_name()
        );
        assert!(
            pending.request.remote.is_none(),
            "the global picker's scratch key must not inherit the attached session's host"
        );
        assert!(backend.state().current().remote_target.is_none());
    });
}

/// A scratch session started from inside another session opens with a shell, the same as one
/// started from the launcher or a fresh named session. The session it leaves takes its panes with
/// it, and the new server is seeded from the panes installed in its place, so an empty install
/// would open an empty session.
#[test]
fn a_scratch_session_started_from_an_attached_session_opens_with_a_pane() {
    use crate::AppRoot;
    use crate::Msg;
    use tui_lipan::TestBackend;

    crate::test_support::on_large_stack(|| {
        let mut backend = TestBackend::new(AppRoot::default());
        let (client, _outbound) = crate::session::client::SessionClient::test_channel();
        {
            let state = backend.state_mut();
            let mut dev = crate::state::fresh_default_attachment(&state.config);
            dev.session_name = Some("dev".into());
            dev.session_attached = true;
            dev.session_client = Some(client);
            *state.current_mut() = dev;
            state.session_picker = Some(SessionPickerState::new(vec![session_row("dev", None)]));
            state.show_session_picker = true;
        }

        backend
            .update_level(Msg::SessionPickerEphemeral)
            .expect("start the scratch session from inside `dev`");

        let state = backend.state();
        let pending = state
            .current()
            .pending_session_attach
            .as_ref()
            .expect("an attach is in flight");
        assert_eq!(
            pending.request.name,
            crate::session::naming::ephemeral_session_name()
        );
        assert_eq!(
            state
                .current()
                .workspaces
                .iter()
                .map(|workspace| workspace.panes.len())
                .sum::<usize>(),
            1,
            "the new scratch session is seeded with one pane"
        );
    });
}

/// A remote scratch session on screen is a different session from the local one, so the key that
/// reaches the local one must still act rather than reading "you are already there".
#[test]
fn a_remote_scratch_session_does_not_answer_for_the_local_one() {
    use crate::AppRoot;
    use crate::Msg;
    use tui_lipan::TestBackend;

    crate::test_support::on_large_stack(|| {
        let mut backend = TestBackend::new(AppRoot::default());
        {
            let state = backend.state_mut();
            state.current_mut().session_name =
                Some(crate::session::naming::remote_ephemeral_session_name());
            state.current_mut().session_attached = true;
            state.current_mut().remote_host = Some("workbox".into());
            state.current_mut().remote_target = Some(crate::session::remote::RemoteTarget::Alias(
                "workbox".into(),
            ));
            state.session_picker = Some(SessionPickerState::new(Vec::new()));
            state.show_session_picker = true;
        }

        backend
            .dispatch(Msg::SessionPickerEphemeral)
            .expect("reach the local scratch session");

        let state = backend.state();
        let pending = state
            .current()
            .pending_session_attach
            .as_ref()
            .expect("an attach is in flight rather than a silent close");
        assert_eq!(
            pending.request.name,
            crate::session::naming::ephemeral_session_name()
        );
        assert!(pending.request.remote.is_none());
    });
}

/// The launcher, unlike the global picker, *does* name a machine — that is the whole content of its
/// `REMOTE · <host>` badge — so its one offer starts the shell there.
#[test]
fn a_scoped_launcher_starts_its_shell_on_the_host_it_names() {
    use crate::AppRoot;
    use crate::Msg;
    use crate::input::Action;
    use tui_lipan::TestBackend;

    crate::test_support::on_large_stack(|| {
        let mut backend = TestBackend::new(AppRoot::default());
        {
            let state = backend.state_mut();
            *state.current_mut() = crate::state::Attachment::new();
            state.launcher_scope = Some(crate::session::remote::RemoteTarget::Alias(
                "workbox".into(),
            ));
        }
        assert!(backend.state().is_launcher());

        backend
            .update_level(Msg::RunAction(Action::Spawn))
            .expect("start the launcher's shell");

        let state = backend.state();
        let pending = state
            .current()
            .pending_session_attach
            .as_ref()
            .expect("an attach is in flight");
        assert_eq!(
            pending.request.name,
            crate::session::naming::remote_ephemeral_session_name()
        );
        assert_eq!(pending.request.remote_label().as_deref(), Some("workbox"));
        assert_eq!(
            state
                .current()
                .remote_target
                .as_ref()
                .map(|target| target.display_label()),
            Some("workbox".to_string()),
        );
    });
}

/// A launcher scope is not a connection, and is only a scope while the foreground is empty. With a
/// session up, the field is a record of where the user is working — reading it as a scope would let
/// a host browsed earlier decide where a later kill lands.
#[test]
fn a_launcher_scope_is_only_read_while_the_foreground_is_empty() {
    let mut state = State::new(Config::default(), ThemePreset::LIPAN.theme());
    // A launch seeds an initial pane; the launcher is what is left once nothing is in front.
    *state.current_mut() = crate::state::Attachment::new();
    state.launcher_scope = Some(crate::session::remote::RemoteTarget::Alias(
        "workbox".into(),
    ));
    assert!(state.is_launcher());
    assert!(state.active_launcher_scope().is_some());

    state.current_mut().session_name = Some("dev".into());
    assert!(!state.is_launcher());
    assert!(state.active_launcher_scope().is_none());
}

/// `Ctrl+X` walks away from a host; it does not clean it out. A named remote session keeps running
/// whichever client started it — killing it is `Ctrl+K`'s job alone. The one thing torn down is a
/// scratch session this client made on the user's behalf and that they never worked in: nothing can
/// reattach to it by name, so leaving it would only litter a machine we are done with.
#[test]
fn disconnecting_a_host_keeps_named_sessions_and_drops_only_the_disposable_scratch_one() {
    use crate::AppRoot;
    use crate::Msg;
    use crate::session::client::{ClientOutbound, SessionClient};
    use crate::session::protocol::ClientMessage;
    use crate::state::SessionPickerState;
    use tui_lipan::TestBackend;

    crate::test_support::on_large_stack(|| {
        let mut backend = TestBackend::new(AppRoot::default());
        let workbox = crate::session::remote::RemoteTarget::Alias("workbox".into());
        let (named_client, named_rx) = SessionClient::test_channel();
        let (scratch_client, scratch_rx) = SessionClient::test_channel();
        {
            let state = backend.state_mut();
            state.launcher_scope = Some(workbox.clone());

            let mut named = crate::state::Attachment::new();
            named.epoch = 11;
            named.session_name = Some("backend".into());
            named.session_attached = true;
            named.remote_host = Some("workbox".into());
            named.remote_target = Some(workbox.clone());
            named.session_client = Some(named_client);
            state.background.insert(11, named);

            // Auto-created and never engaged: the definition of disposable.
            let mut scratch = crate::state::Attachment::new();
            scratch.epoch = 12;
            scratch.session_name = Some(crate::session::naming::remote_ephemeral_session_name());
            scratch.session_attached = true;
            scratch.auto_created = true;
            scratch.engaged = false;
            scratch.remote_host = Some("workbox".into());
            scratch.remote_target = Some(workbox.clone());
            scratch.session_client = Some(scratch_client);
            state.background.insert(12, scratch);

            // The surface `Ctrl+X` is pressed on: the workbox Sessions tab.
            state.session_picker =
                Some(SessionPickerState::new(Vec::new()).on_tab(Some(workbox.clone())));
            state.show_session_picker = true;
        }

        backend
            .update_level(Msg::Host(crate::msg::HostMsg::Disconnect))
            .expect("disconnect the host from its own picker");

        let named_sent: Vec<ClientOutbound> = named_rx.try_iter().collect();
        assert!(
            named_sent
                .iter()
                .any(|message| matches!(message, ClientOutbound::Control(ClientMessage::Detach))),
            "a named remote session is detached, not ended: {named_sent:?}"
        );
        assert!(
            !named_sent
                .iter()
                .any(|message| matches!(message, ClientOutbound::Control(ClientMessage::Shutdown))),
            "disconnecting a host must never kill a named session"
        );

        let scratch_sent: Vec<ClientOutbound> = scratch_rx.try_iter().collect();
        assert!(
            scratch_sent
                .iter()
                .any(|message| matches!(message, ClientOutbound::Control(ClientMessage::Shutdown))),
            "an untouched scratch session on the host we are leaving is closed: {scratch_sent:?}"
        );

        let state = backend.state();
        assert!(
            state.background.is_empty(),
            "no attachment survives the host"
        );
        assert!(
            state.launcher_scope.is_none(),
            "the launcher stops being scoped to a host we just disconnected from"
        );
        assert!(
            state.replaceable_toasts.is_empty(),
            "the picker and host status already show the disconnect"
        );
    });
}

/// The launcher scope is the launcher's, not the overlay's. Dismissing the workbox Sessions tab is not a withdrawal of the request to work on `workbox`, so the client
/// that dismisses the picker is still standing on the machine it opened.
#[test]
fn backing_out_of_a_host_keeps_the_launcher_scoped_to_it() {
    use crate::AppRoot;
    use crate::Msg;
    use crate::state::SessionPickerState;
    use tui_lipan::TestBackend;

    crate::test_support::on_large_stack(|| {
        let mut backend = TestBackend::new(AppRoot::default());
        let workbox = crate::session::remote::RemoteTarget::Alias("workbox".into());
        {
            let state = backend.state_mut();
            // A launch seeds an initial pane; the launcher is what is left once nothing is in
            // front of it.
            *state.current_mut() = crate::state::Attachment::new();
            state.launcher_scope = Some(workbox.clone());
            state.session_picker =
                Some(SessionPickerState::new(Vec::new()).on_tab(Some(workbox.clone())));
            state.show_session_picker = true;
        }
        assert!(backend.state().is_launcher());

        backend
            .update_level(Msg::CloseSessionPicker)
            .expect("dismiss host sessions");

        let state = backend.state();
        assert!(
            !state.show_session_picker,
            "Esc closes the shared Sessions picker"
        );
        assert_eq!(
            state.active_launcher_scope(),
            Some(&workbox),
            "the launcher still names the host that was opened"
        );
    });
}

#[test]
fn disconnecting_the_launcher_picker_host_moves_to_local_before_starting_a_shell() {
    use crate::{AppRoot, Msg};
    use tui_lipan::TestBackend;

    crate::test_support::on_large_stack(|| {
        let mut backend = TestBackend::new(AppRoot::default());
        let workbox = crate::session::remote::RemoteTarget::Alias("workbox".into());
        {
            let state = backend.state_mut();
            *state.current_mut() = crate::state::Attachment::new();
            state.launcher_scope = Some(workbox.clone());
            state.session_picker = Some(
                SessionPickerState::new(vec![
                    session_row("backend", Some("workbox")),
                    session_row("local-dev", None),
                ])
                .on_tab(Some(workbox)),
            );
            state.show_session_picker = true;
        }

        backend
            .update_level(Msg::Host(crate::msg::HostMsg::Disconnect))
            .expect("disconnect the launcher picker's host");

        assert!(backend.state().launcher_scope.is_none());
        let picker = backend.state().session_picker.as_ref().unwrap();
        assert_eq!(picker.tab, crate::state::SessionPickerTab::Host(None));
        assert_eq!(picker.entries[picker.selected].name, "local-dev");

        backend
            .update_level(Msg::SessionPickerEphemeral)
            .expect("start a local scratch session");
        let pending = backend
            .state()
            .current()
            .pending_session_attach
            .as_ref()
            .expect("local attach is pending");
        assert_eq!(
            pending.request.name,
            crate::session::naming::ephemeral_session_name()
        );
        assert!(pending.request.remote.is_none());
        assert!(backend.state().current().remote_target.is_none());
    });
}

/// A scope is a tie to a host with no attachment behind it, and `Ctrl+X` is the key that cuts one.
/// Offering it only for held sessions would leave `REMOTE · workbox` — the one state the badge
/// exists to describe — as the one state with no way out of it.
#[test]
fn a_host_held_only_by_the_launcher_scope_can_still_be_disconnected() {
    use crate::AppRoot;
    use crate::Msg;
    use crate::state::SessionPickerState;
    use tui_lipan::TestBackend;

    crate::test_support::on_large_stack(|| {
        crate::test_support::isolate_user_dirs();
        for query in ["", "missing"] {
            let mut backend = TestBackend::new(AppRoot::default());
            let workbox = crate::session::remote::RemoteTarget::Alias("workbox".into());
            {
                let state = backend.state_mut();
                *state.current_mut() = crate::state::Attachment::new();
                state.launcher_scope = Some(workbox.clone());
                state.session_picker =
                    Some(SessionPickerState::new(Vec::new()).on_tab(Some(workbox.clone())));
                state.session_picker.as_mut().unwrap().input.set_text(query);
                state.config.animations.picker = crate::layout::anim::PickerAnimationStyle::Off;
                state.show_session_picker = true;
            }
            assert!(
                crate::ops::session::host_can_disconnect(backend.state(), &workbox),
                "the scope alone is enough to have something to disconnect"
            );

            backend.render();
            let rendered = backend.capture_frame().to_fixed_grid();
            assert!(
                rendered.contains("disconnect host"),
                "query {query:?}: {rendered}"
            );

            backend
                .update_level(Msg::Host(crate::msg::HostMsg::Disconnect))
                .expect("disconnect a host we only point at");

            assert!(
                backend.state().launcher_scope.is_none(),
                "the launcher stops naming a host we just walked away from"
            );
            assert!(
                !crate::ops::session::host_can_disconnect(backend.state(), &workbox),
                "with the scope gone there is nothing left to disconnect"
            );
        }
    });
}

/// The scope is only a scope while the foreground is empty, so a host merely recorded behind a
/// live session is not something `Ctrl+X` offers to disconnect from.
#[test]
fn a_recorded_scope_behind_a_live_session_is_not_a_host_connection() {
    let workbox = crate::session::remote::RemoteTarget::Alias("workbox".into());
    let mut state = State::new(Config::default(), ThemePreset::LIPAN.theme());
    *state.current_mut() = crate::state::Attachment::new();
    state.launcher_scope = Some(workbox.clone());
    assert!(crate::ops::session::host_can_disconnect(&state, &workbox));

    // A local session in front: the field is now a record of where the user was working.
    state.current_mut().session_name = Some("dev".into());
    assert!(!crate::ops::session::host_can_disconnect(&state, &workbox));
}

/// Forgetting a last-seen row drops that session from the host cache and off the picker. It does
/// not hide the name forever: writing the same observation back lists it again.
#[test]
fn forgetting_a_last_seen_row_drops_only_that_cached_observation() {
    use crate::AppRoot;
    use crate::session::CachedHostSession;
    use tui_lipan::TestBackend;

    crate::test_support::on_large_stack(|| {
        let _persist = crate::test_support::lock_persisted_state();
        let target = crate::session::remote::RemoteTarget::Alias("winvm".to_string());
        let remembered = crate::session::discovery::DiscoveredSession {
            name: "test".to_string(),
            origin: Default::default(),
            ephemeral: false,
            host: Some("winvm".to_string()),
            remote_target: Some(target.clone()),
            status: crate::session::discovery::DiscoveredSessionStatus::LastSeen { panes: 1 },
        };
        let sibling = CachedHostSession {
            name: "keep".to_string(),
            origin: Default::default(),
            ephemeral: false,
            panes: 2,
        };
        let mut backend = TestBackend::new(AppRoot::default());
        {
            let state = backend.state_mut();
            *state.current_mut() = crate::state::Attachment::new();
            state.show_session_picker = true;
            state.config.remote.hosts.insert(
                "winvm".to_string(),
                crate::config::RemoteHostConfig::default(),
            );
            state.remote.hosts.seed(&state.config.remote, &[], &[], &[]);
            crate::session::set_cached_host_sessions(
                &mut state.remote.session_cache,
                &target,
                vec![
                    CachedHostSession {
                        name: "test".to_string(),
                        origin: Default::default(),
                        ephemeral: false,
                        panes: 1,
                    },
                    sibling.clone(),
                ],
            );
            // A remembered row is only listed under a host tab, here the one opened explicitly.
            state.session_picker =
                Some(SessionPickerState::new(vec![remembered]).on_tab(Some(target.clone())));
        }

        backend
            .dispatch(crate::Msg::SessionPickerKillSelected)
            .expect("arm forget");
        assert_eq!(
            backend
                .state()
                .session_picker
                .as_ref()
                .and_then(|picker| picker.pending_kill),
            Some(0)
        );

        backend
            .dispatch(crate::Msg::SessionPickerKillSelected)
            .expect("confirm forget");

        let cache =
            crate::session::host_sessions_for(&backend.state().remote.session_cache, &target)
                .unwrap_or_default();
        assert!(
            cache.iter().all(|session| session.name != "test"),
            "the forgotten observation is gone: {cache:?}"
        );
        assert!(
            cache.iter().any(|session| session.name == "keep"),
            "a sibling on the same host is left alone: {cache:?}"
        );
        let picker = backend
            .state()
            .session_picker
            .as_ref()
            .expect("picker stays open");
        assert!(
            picker.entries.iter().all(|entry| entry.name != "test"),
            "the row leaves the picker: {:?}",
            picker.entries
        );

        let restored = vec![
            CachedHostSession {
                name: "test".to_string(),
                origin: Default::default(),
                ephemeral: false,
                panes: 1,
            },
            sibling,
        ];
        crate::session::record_host_sessions(&target, restored.clone());
        crate::session::set_cached_host_sessions(
            &mut backend.state_mut().remote.session_cache,
            &target,
            restored,
        );
        let epoch = backend.state().session_picker_epoch;
        backend
            .update_level(crate::Msg::SessionsDiscovered {
                epoch,
                rows: Vec::new(),
                host_status: Vec::new(),
            })
            .expect("replay a later probe");
        let picker = backend.state().session_picker.as_ref().expect("picker");
        assert!(
            picker.entries.iter().any(|entry| {
                entry.name == "test"
                    && matches!(
                        entry.status,
                        crate::session::discovery::DiscoveredSessionStatus::LastSeen { .. }
                    )
            }),
            "a rediscovered session is listed again: {:?}",
            picker.entries
        );
    });
}

#[test]
fn remote_kill_result_updates_live_rows_without_waiting_for_host_monitor() {
    crate::test_support::on_large_stack(|| {
        let _persist = crate::test_support::lock_persisted_state();
        for succeeds in [true, false] {
            let mut backend = tui_lipan::TestBackend::new(crate::AppRoot::default());
            let killed = session_row("dev", Some("workbox"));
            let sibling = session_row("keep", Some("workbox"));
            let elsewhere = session_row("dev", Some("otherbox"));
            let target = killed.remote_target.clone().unwrap();
            {
                let state = backend.state_mut();
                *state.current_mut() = crate::state::Attachment::new();
                state.command_link = None;
                for host in ["workbox", "otherbox"] {
                    state
                        .config
                        .remote
                        .hosts
                        .insert(host.into(), crate::config::RemoteHostConfig::default());
                }
                state
                    .remote
                    .monitors
                    .push(crate::session::remote::monitor::Monitor::dormant(
                        target.clone(),
                        7,
                    ));
                state
                    .remote
                    .monitors
                    .push(crate::session::remote::monitor::Monitor::dormant(
                        elsewhere.remote_target.clone().unwrap(),
                        8,
                    ));
                state.show_session_picker = true;
                state.remote.live_sessions =
                    vec![killed.clone(), sibling.clone(), elsewhere.clone()];
                state
                    .remote
                    .killing_sessions
                    .push((killed.name.clone(), target.clone()));
                state.remote.hosts.seed(
                    &state.config.remote,
                    std::slice::from_ref(&target),
                    &[],
                    &[],
                );
                state.remote.hosts.get_mut(&target).unwrap().probe =
                    crate::state::HostProbe::Reached;
                state
                    .remote
                    .hosts
                    .get_mut(elsewhere.remote_target.as_ref().unwrap())
                    .unwrap()
                    .probe = crate::state::HostProbe::Reached;
                state.session_picker = Some(
                    SessionPickerState::new(state.remote.live_sessions.clone())
                        .on_tab(Some(target.clone())),
                );
                let cached = crate::ops::session::discovery::cached_sessions_for_target(
                    &state.remote.live_sessions,
                    &target,
                );
                crate::session::record_host_sessions(&target, cached.clone());
                crate::session::set_cached_host_sessions(
                    &mut state.remote.session_cache,
                    &target,
                    cached,
                );
            }
            // A pending shutdown cannot be armed again or activated while awaiting its result.
            backend
                .dispatch(crate::Msg::SessionPickerKillSelected)
                .unwrap();
            backend
                .dispatch(crate::Msg::SessionPickerActivate(0))
                .unwrap();
            assert!(
                backend
                    .state()
                    .session_picker
                    .as_ref()
                    .unwrap()
                    .pending_kill
                    .is_none()
            );
            assert!(backend.state().current().pending_session_attach.is_none());
            backend.state_mut().command_link = None;
            backend
                .dispatch(crate::Msg::RemoteSessionKilled {
                    entry: killed.clone(),
                    result: if succeeds {
                        Ok(())
                    } else {
                        Err("shutdown refused".into())
                    },
                })
                .unwrap();
            assert_eq!(
                backend
                    .state()
                    .remote
                    .monitors
                    .iter()
                    .any(|monitor| monitor.target == target),
                !succeeds
            );
            assert!(
                backend
                    .state()
                    .remote
                    .monitors
                    .iter()
                    .any(|monitor| Some(&monitor.target) == elsewhere.remote_target.as_ref())
            );
            if succeeds {
                // Model sync replacing the canceled monitor without starting an SSH worker.
                backend.state_mut().remote.monitors.push(
                    crate::session::remote::monitor::Monitor::dormant(target.clone(), 9),
                );
            }
            // This snapshot began before shutdown completed and arrived after its result.
            backend
                .dispatch(crate::Msg::HostMetadata {
                    target: target.clone(),
                    generation: 7,
                    rows: Ok(vec![killed.clone(), sibling.clone()]),
                    agents: Vec::new(),
                    projects: Vec::new(),
                })
                .unwrap();
            let state = backend.state();
            assert!(state.remote.killing_sessions.is_empty());
            assert_eq!(state.remote.live_sessions.contains(&killed), !succeeds);
            assert!(state.remote.live_sessions.contains(&sibling));
            assert!(state.remote.live_sessions.contains(&elsewhere));
            assert_eq!(
                    state
                        .sidebar
                        .sessions
                        .iter()
                        .any(|row| row.name == killed.name
                            && row.remote_target == killed.remote_target),
                    !succeeds
                );
            let persisted = crate::session::read_host_session_cache();
            assert_eq!(
                crate::session::host_sessions_for(&persisted, &target)
                    .unwrap()
                    .iter()
                    .any(|row| row.name == killed.name),
                !succeeds
            );
            let picker = state.session_picker.as_ref().unwrap();
            assert_eq!(picker.entries.contains(&killed), !succeeds);
            let cached =
                crate::session::host_sessions_for(&state.remote.session_cache, &target).unwrap();
            assert_eq!(
                cached.iter().any(|session| session.name == "dev"),
                !succeeds
            );
        }
    });
}

#[test]
fn killing_current_remote_session_removes_its_live_snapshot_immediately() {
    crate::test_support::on_large_stack(|| {
        let _persist = crate::test_support::lock_persisted_state();
        let mut backend = tui_lipan::TestBackend::new(crate::AppRoot::default());
        let killed = session_row("dev", Some("workbox"));
        let sibling = session_row("keep", Some("workbox"));
        {
            let state = backend.state_mut();
            *state.current_mut() = crate::state::Attachment::new();
            state.current_mut().session_name = Some(killed.name.clone());
            state.current_mut().remote_target = killed.remote_target.clone();
            state.current_mut().remote_host = killed.host.clone();
            state.current_mut().session_attached = true;
            state.command_link = None;
            state
                .remote
                .monitors
                .push(crate::session::remote::monitor::Monitor::dormant(
                    killed.remote_target.clone().unwrap(),
                    7,
                ));
            state.remote.live_sessions = vec![killed.clone(), sibling.clone()];
            state.show_session_picker = true;
            state.session_picker = Some(
                SessionPickerState::new(state.remote.live_sessions.clone())
                    .on_tab(killed.remote_target.clone()),
            );
        }
        backend
            .dispatch(crate::Msg::SessionPickerKillSelected)
            .unwrap();
        backend
            .dispatch(crate::Msg::SessionPickerKillSelected)
            .unwrap();
        backend
            .dispatch(crate::Msg::HostMetadata {
                target: killed.remote_target.clone().unwrap(),
                generation: 7,
                rows: Ok(vec![killed.clone(), sibling.clone()]),
                agents: Vec::new(),
                projects: Vec::new(),
            })
            .unwrap();
        assert!(!backend.state().remote.live_sessions.contains(&killed));
        assert!(backend.state().remote.live_sessions.contains(&sibling));
        assert!(
            !backend
                .state()
                .session_picker
                .as_ref()
                .unwrap()
                .entries
                .contains(&killed)
        );
    });
}

#[test]
fn collaborators_dialog_shows_role_and_guest_account_and_guest_refuses_lifecycle_actions() {
    crate::test_support::on_large_stack(|| {
        let mut backend = shared_controller_backend();
        backend.state_mut().config.animations.picker =
            crate::layout::anim::PickerAnimationStyle::Off;
        let current = backend.state_mut().current_mut();
        current.session_name = Some("alice/dev".into());
        let shared = current.shared.as_mut().unwrap();
        shared.role = Some(crate::session::protocol::SessionRole::Controller);
        shared.clients = vec![
            ClientInfo {
                id: 1,
                label: "me".into(),
                read_only: false,
                requesting_control: false,
                parked: false,
                role: Some(crate::session::protocol::SessionRole::Controller),
                user: Some("carol".into()),
            },
            ClientInfo {
                id: 2,
                label: "bob".into(),
                read_only: false,
                requesting_control: false,
                parked: false,
                role: Some(crate::session::protocol::SessionRole::Editor),
                user: Some("bob".into()),
            },
        ];
        backend.state_mut().collaboration = Some(crate::state::CollaborationState::new());

        backend.render();
        let rendered = backend.capture_frame().to_fixed_grid();
        assert!(
            rendered.contains("me #1 · ctrl · controller"),
            "expected the guest's role in its own tag: {rendered}"
        );
        assert!(
            rendered.contains("bob #2")
                && rendered.contains("editor")
                && !rendered.contains("@bob"),
            "expected the guest's role, with its account named once: {rendered}"
        );

        assert!(!crate::commands::command_available(
            crate::input::Action::KillSession,
            backend.state(),
        ));
        assert!(!crate::commands::command_available(
            crate::input::Action::RestartSession,
            backend.state(),
        ));
        assert!(!crate::commands::command_available(
            crate::input::Action::RenameSession,
            backend.state(),
        ));

        backend
            .dispatch(crate::Msg::RunAction(crate::input::Action::RenameSession))
            .unwrap();
        assert!(backend.state().rename_session.is_none());

        let err = super::lifecycle::shutdown_discovered_session(
            &session_row("alice/dev", None),
            &crate::config::RemoteConfig::default(),
        )
        .expect_err("cannot kill another user's session");
        assert!(err.to_string().contains("another user's session"), "{err}");
    });
}

/// A pane mid-close or mid-open finishes its transition after the session on screen moves to a new
/// epoch, on the timing it started with. Its timers were armed under the old epoch and no longer
/// count; without fresh ones the closing pane is never pruned and the opening one never shows.
/// Giving up on a remote reconnect moves the session to a new epoch and keeps it on screen,
/// offline, with nothing dialled.
#[test]
fn pane_transitions_under_way_finish_on_a_new_epoch() {
    use crate::layout::anim::PaneAnimationStyle;
    use crate::session::remote::RemoteTarget;
    use crate::state::{AttachMode, AttachRequest, ConnectionState, Pane, PendingSessionAttach};
    use std::time::Duration;

    crate::test_support::on_large_stack(|| {
        let mut backend = tui_lipan::TestBackend::new(crate::AppRoot::default());
        let (epoch, second_stage) = {
            let state = backend.state_mut();
            let animations = &mut state.config.animations;
            animations.enabled = true;
            animations.spawn = true;
            animations.close = true;
            animations.pane_open_style = PaneAnimationStyle::Scale;
            animations.pane_close_style = PaneAnimationStyle::Scale;
            animations.open_delay = Duration::from_millis(150);
            let animations = *animations;
            let second_stage = animations.selected_animation(false).open_duration;
            // Giving up records the epoch in a process-wide set of cancelled remote attaches, so
            // use one no other test's fresh state starts on.
            let epoch = 0x7ab0_d0e5;
            state.runtime_epoch = epoch;
            let target = RemoteTarget::Alias("workbox".into());
            let current = state.current_mut();
            current.epoch = epoch;
            current.session_name = Some("dev".into());
            current.remote_host = Some("workbox".into());
            current.remote_target = Some(target.clone());
            current.connection = ConnectionState::Reconnecting;
            current.pending_session_attach = Some(PendingSessionAttach::new(
                epoch,
                AttachRequest::new("dev", AttachMode::Reconnect).on_host(Some(target)),
            ));
            let rect = current.workspaces[0].panes[0].floating_rect;
            let mut closing = Pane::new(2, 100, rect);
            closing.opening = false;
            closing.terminal_active = true;
            closing.closing = true;
            closing.begin_close_animation(animations);
            let mut opening = Pane::new(3, 100, rect);
            opening.opening = true;
            opening.terminal_active = false;
            opening.begin_open_animation(animations);
            // Past the first stage of opening, waiting only to take input.
            let mut activating = Pane::new(4, 100, rect);
            activating.opening = false;
            activating.terminal_active = false;
            activating.begin_open_animation(animations);
            current.workspaces[0]
                .panes
                .extend([closing, opening, activating]);
            // Turned off after the panes began their transitions: each still finishes on the recipe
            // it began with.
            state.config.animations.close = false;
            state.config.animations.spawn = false;
            (epoch, second_stage)
        };

        backend
            .dispatch(crate::Msg::AbandonSessionReconnect)
            .expect("give up the reconnect");
        assert_ne!(backend.state().runtime_epoch, epoch, "a new epoch");
        // `advance` fires what is due on the virtual clock; `pump` delivers it.
        backend.advance(Duration::from_millis(1));
        backend.pump().expect("deliver due timers");
        assert!(
            crate::pane::lifecycle::find_pane(backend.state(), 2).is_some(),
            "the closing pane was pruned before its close animation ended"
        );
        assert!(
            crate::pane::lifecycle::find_pane(backend.state(), 3)
                .expect("opening pane")
                .opening,
            "the opening pane skipped the open delay it began with"
        );
        assert!(
            !crate::pane::lifecycle::find_pane(backend.state(), 4)
                .expect("activating pane")
                .terminal_active,
            "the pane past its first stage skipped the open motion it began with"
        );
        // The second stage plus a few frames, still well short of a repeated 150 ms first stage.
        backend.advance(second_stage + Duration::from_millis(50));
        backend.pump().expect("deliver due timers");
        assert!(
            crate::pane::lifecycle::find_pane(backend.state(), 4)
                .expect("activating pane")
                .terminal_active,
            "the pane past its first stage waited for the first stage again"
        );
        // Batch timers run on the virtual clock; a pane's second stage on the wall clock.
        backend.advance(Duration::from_secs(2));
        backend
            .settle(Duration::from_millis(500))
            .expect("transition timers");

        let state = backend.state();
        assert_eq!(state.current().session_name.as_deref(), Some("dev"));
        assert!(
            crate::pane::lifecycle::find_pane(state, 2).is_none(),
            "the closing pane was never pruned"
        );
        let opening = crate::pane::lifecycle::find_pane(state, 3).expect("opening pane");
        assert!(
            !opening.opening && opening.terminal_active,
            "opening: {}, terminal_active: {}",
            opening.opening,
            opening.terminal_active
        );
    });
}

/// A session held in the background whose server ended on a host that still answers.
fn backend_holding_dead_session(
    on_screen: bool,
) -> (
    tui_lipan::TestBackend<crate::AppRoot>,
    crate::session::remote::RemoteTarget,
) {
    let mut backend = tui_lipan::TestBackend::new(crate::AppRoot::default());
    let target = crate::session::remote::RemoteTarget::Alias("workbox".into());
    let state = backend.state_mut();
    state.command_link = None;
    state.sidebar.hide_all();
    state.remote.hosts.seed(
        &state.config.remote,
        std::slice::from_ref(&target),
        &[],
        &[],
    );
    state.remote.hosts.get_mut(&target).unwrap().probe = crate::state::HostProbe::Reached;
    state
        .remote
        .monitors
        .push(crate::session::remote::monitor::Monitor::dormant(
            target.clone(),
            7,
        ));
    let mut held = crate::state::Attachment::new();
    held.session_name = Some("gone".into());
    held.remote_host = Some("workbox".into());
    held.remote_target = Some(target.clone());
    held.connection = crate::state::ConnectionState::Unreachable;
    if on_screen {
        *state.current_mut() = held;
    } else {
        *state.current_mut() = crate::state::Attachment::new();
        held.epoch = 41;
        held.connection = crate::state::ConnectionState::Connected;
        held.session_attached = true;
        state.background.insert(41, held);
    }
    (backend, target)
}

fn host_lists(
    backend: &mut tui_lipan::TestBackend<crate::AppRoot>,
    target: &crate::session::remote::RemoteTarget,
    rows: Vec<DiscoveredSession>,
) {
    backend
        .update_level(crate::Msg::HostMetadata {
            target: target.clone(),
            generation: 7,
            rows: Ok(rows),
            agents: Vec::new(),
            projects: Vec::new(),
        })
        .unwrap();
}

#[test]
fn a_background_session_its_host_no_longer_lists_is_lost_in_either_order() {
    crate::test_support::on_large_stack(|| {
        let _persist = crate::test_support::lock_persisted_state();
        for list_first in [true, false] {
            let (mut backend, target) = backend_holding_dead_session(false);
            let hang_up = |backend: &mut tui_lipan::TestBackend<crate::AppRoot>| {
                backend
                    .update_level(crate::Msg::SessionDisconnected {
                        epoch: 41,
                        name: "gone".into(),
                    })
                    .unwrap();
            };
            if list_first {
                host_lists(&mut backend, &target, Vec::new());
                assert!(
                    !backend.state().background[&41].remote_session_lost,
                    "a live connection outranks the host's list"
                );
                hang_up(&mut backend);
            } else {
                hang_up(&mut backend);
                assert!(
                    !backend.state().background[&41].remote_session_lost,
                    "nothing is known before the host has listed its sessions"
                );
                host_lists(&mut backend, &target, Vec::new());
            }
            assert!(backend.state().background[&41].remote_session_lost);
            let row = session_row("gone", Some("workbox"));
            assert_eq!(
                crate::view::vocabulary::session_row_presence(backend.state(), &row).label(),
                "Session lost"
            );

            // Opening it offers to recreate it, without a reconnect that cannot succeed.
            let mut opened = backend_holding_dead_session(false).0;
            opened.state_mut().background = std::mem::take(&mut backend.state_mut().background);
            opened
                .update_level(crate::Msg::SidebarSessionActivate(row.clone()))
                .unwrap();
            let current = opened.state().current();
            assert_eq!(current.session_name.as_deref(), Some("gone"));
            assert!(current.pending_session_attach.is_none());
            assert!(current.remote_session_lost);
        }

        // Someone started it again: it is reconnectable, and recreating it would be refused.
        let (mut backend, target) = backend_holding_dead_session(true);
        host_lists(&mut backend, &target, Vec::new());
        assert!(backend.state().current().remote_session_lost);
        host_lists(
            &mut backend,
            &target,
            vec![session_row("gone", Some("workbox"))],
        );
        assert!(!backend.state().current().remote_session_lost);
    });
}

/// A host's list omits temporary sessions and other accounts', so it cannot say they ended.
#[test]
fn sessions_a_host_never_lists_are_not_lost() {
    crate::test_support::on_large_stack(|| {
        let _persist = crate::test_support::lock_persisted_state();
        for name in ["eph-0123456789abcdef", "alice/dev"] {
            let (mut backend, target) = backend_holding_dead_session(true);
            backend.state_mut().current_mut().session_name = Some(name.into());
            host_lists(&mut backend, &target, Vec::new());
            assert!(!backend.state().current().remote_session_lost, "{name}");
        }
    });
}

#[test]
fn killing_a_dead_session_drops_it_from_the_background_and_the_screen() {
    crate::test_support::on_large_stack(|| {
        let _persist = crate::test_support::lock_persisted_state();
        for on_screen in [true, false] {
            let (mut backend, target) = backend_holding_dead_session(on_screen);
            backend
                .update_level(crate::Msg::RemoteSessionKilled {
                    entry: session_row("gone", Some("workbox")),
                    result: Ok(()),
                })
                .unwrap();
            assert!(
                backend
                    .state()
                    .attachment_by_identity("gone", Some(&target))
                    .is_none(),
                "on screen: {on_screen}"
            );
        }
    });
}

/// A dead session on screen is killed on its host like any other row: the kill runs and reports
/// back, rather than leaving the row at "Killing…" for good.
#[test]
fn killing_the_dead_session_on_screen_from_the_picker_runs_the_kill() {
    crate::test_support::on_large_stack(|| {
        let _persist = crate::test_support::lock_persisted_state();
        let (mut backend, target) = backend_holding_dead_session(true);
        let state = backend.state_mut();
        // Refused before ssh is started, so the kill fails without contacting anything.
        state.config.remote.hosts.insert(
            "workbox".into(),
            crate::config::RemoteHostConfig {
                binary_path: Some("rozi\nnext".into()),
                ..Default::default()
            },
        );
        state.show_session_picker = true;
        state.session_picker = Some(
            SessionPickerState::new(vec![session_row("gone", Some("workbox"))])
                .on_tab(Some(target.clone())),
        );
        for _ in 0..2 {
            backend
                .dispatch(crate::Msg::SessionPickerKillSelected)
                .unwrap();
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !backend.state().remote.killing_sessions.is_empty() {
            assert!(
                std::time::Instant::now() < deadline,
                "the kill never reported back"
            );
            backend.pump().unwrap();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            backend
                .state()
                .attachment_by_identity("gone", Some(&target))
                .is_some(),
            "a kill that never reached the host keeps the session"
        );
    });
}

#[test]
fn jump_history_restores_the_view_and_drops_the_forward_branch_on_new_focus() {
    use crate::{
        AppRoot, Msg, commands::palette_visible, input::Action, layout::model::LayoutKind,
        state::Pane,
    };
    use tui_lipan::{FloatRect, TestBackend};

    crate::test_support::on_large_stack(|| {
        crate::test_support::isolate_user_dirs();
        let mut backend = TestBackend::new(AppRoot::default());
        let session = backend.state_mut().current_mut();
        session.pending_session_attach = None;
        session.session_attached = true;
        let ws = session.active_workspace_mut();
        ws.layout_kind = LayoutKind::Spatial;
        ws.panes.push(Pane::new(2, 100, FloatRect::default()));
        ws.ensure_places(Some(1), (80, 24));
        ws.spatial.origin = Some((-7, -3));
        ws.spatial.scale = 0.8;
        let first_view = ws.spatial;
        let back = Action::from_id("jump-back").unwrap();
        let forward = Action::from_id("jump-forward").unwrap();
        backend.update_level(Msg::RefreshPaintLayers).unwrap();
        backend.update_level(Msg::FocusPane(2)).unwrap();
        backend.state_mut().active_workspace_mut().spatial.origin = Some((60, 0));
        backend.update_level(Msg::FocusPane(2)).unwrap();
        let second_view = backend.state().active_workspace_ref().spatial;
        // A pane behind a fullscreen one cannot take keyboard input.
        backend.state_mut().active_workspace_mut().panes[1].fullscreen = true;
        assert!(!palette_visible(back, backend.state()));
        backend.state_mut().active_workspace_mut().panes[1].fullscreen = false;
        assert!(palette_visible(back, backend.state()));
        backend.update_level(Msg::RunAction(back)).unwrap();
        assert_eq!(backend.state().focused_pane(), Some(1));
        assert_eq!(backend.state().active_workspace_ref().spatial, first_view);
        assert!(!palette_visible(back, backend.state()));
        assert!(palette_visible(forward, backend.state()));
        backend.update_level(Msg::RunAction(forward)).unwrap();
        assert_eq!(backend.state().focused_pane(), Some(2));
        assert_eq!(backend.state().active_workspace_ref().spatial, second_view);
        backend.update_level(Msg::RunAction(back)).unwrap();

        // A fresh workspace visit replaces the route forward to pane 2.
        backend
            .update_level(Msg::RunAction(Action::SwitchWorkspace(2)))
            .unwrap();
        assert!(!palette_visible(forward, backend.state()));
        backend.update_level(Msg::RunAction(back)).unwrap();
        assert_eq!(backend.state().focused_pane(), Some(1));
        backend.update_level(Msg::RunAction(forward)).unwrap();
        assert_eq!(backend.state().current().active_workspace, 2);
    });
}

#[test]
fn jump_history_follows_a_held_session_across_reconnect_and_skips_stale_panes() {
    use crate::{
        AppRoot, Msg,
        commands::palette_visible,
        input::Action,
        session::{client::SessionClient, remote::RemoteTarget},
        state::{ConnectionState, Pane, fresh_default_attachment},
    };
    use tui_lipan::{FloatRect, TestBackend};

    crate::test_support::on_large_stack(|| {
        crate::test_support::isolate_user_dirs();
        let _persist = crate::test_support::lock_persisted_state();
        let _state = crate::test_support::empty_persisted_state();
        let mut backend = TestBackend::new(AppRoot::default());
        let state = backend.state_mut();
        let mut receivers = Vec::new();
        let mut held = |epoch| {
            let (client, receiver) = SessionClient::test_channel();
            receivers.push(receiver);
            let mut session = fresh_default_attachment(&state.config);
            session.epoch = epoch;
            session.session_name = Some("dev".into());
            session.session_attached = true;
            session.connection = ConnectionState::Connected;
            session.session_client = Some(client);
            session
        };
        let local = held(1);
        let mut remote = held(2);
        remote.remote_target = Some(RemoteTarget::Alias("workbox".into()));
        remote.workspaces[0]
            .panes
            .push(Pane::new(2, 100, FloatRect::default()));
        state.runtime_epoch = 1;
        *state.current_mut() = local;
        state.background.insert(2, remote);
        backend.update_level(Msg::FocusPane(1)).unwrap();
        backend
            .update_level(Msg::RunAction(Action::PreviousSession))
            .unwrap();
        backend.update_level(Msg::FocusPane(2)).unwrap();
        let mut layout =
            crate::layout::shared::shared_layout_from_state(backend.state(), (100, 28));
        backend
            .update_level(Msg::RunAction(Action::PreviousSession))
            .unwrap();
        let state = backend.state_mut();
        let fresh = state.renumber_parked(2).unwrap();
        // Another client closed 2. Its disappearance is deferred until this session is shown.
        layout.remove_pane(2).unwrap();
        state
            .background
            .get_mut(&fresh)
            .unwrap()
            .pending_background_layout = Some((5, layout));
        backend
            .update_level(Msg::RunAction(Action::Jump(false)))
            .unwrap();
        assert_eq!(backend.state().runtime_epoch, fresh);
        assert_eq!(backend.state().focused_pane(), Some(1));
        backend
            .update_level(Msg::RunAction(Action::Jump(true)))
            .unwrap();
        assert_eq!(backend.state().runtime_epoch, 1);
        backend
            .state_mut()
            .background
            .get_mut(&fresh)
            .unwrap()
            .mark_disconnected();
        assert!(!palette_visible(Action::Jump(false), backend.state()));
    });
}
