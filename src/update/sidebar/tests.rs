use super::*;
use crate::config::{SidebarTab, SidebarTabId, UserCommandAction};
use crate::state::{Pane, SidebarCommandOutput, SidebarCommandRow};
use tui_lipan::TestBackend;
use tui_lipan::{FileTreeChange, FileTreeChangeStatus, FileTreeDirectoryListing, FloatRect};

fn row(text: &str) -> SidebarCommandRow {
    SidebarCommandRow {
        raw: text.to_string(),
        display: text.to_string(),
        error: false,
        header: false,
    }
}

/// A command tab describes the project in front of you, so it has to notice a `cd`. Waiting out the
/// poll interval would leave it describing the previous directory for up to half a minute, and a
/// poll already running was launched against the old one.
#[test]
fn a_command_tab_repolls_when_the_focused_pane_changes_directory() {
    crate::test_support::on_large_stack(|| {
        let mut backend = settled_backend();
        let id = SidebarTabId::new("rows");
        {
            let state = backend.state_mut();
            state.sidebar.shown = [true, false];
            state.config.sidebar.tabs = vec![SidebarTab::Command {
                name: id.clone(),
                label: "Rows".to_string(),
                command: "printf row".to_string(),
                interval_secs: 30,
                on_click: None,
                group_prefix: None,
                env: Vec::new(),
                format: crate::config::SidebarCommandFormat::Lines,
            }];
            state.sidebar.panels[0].tabs = vec![id.clone()];
            state.sidebar.panels[0].active_tab = Some(id.clone());
            state.sidebar.command_output.insert(
                id.clone(),
                SidebarCommandOutput {
                    epoch: 1,
                    tree: None,
                    cwd: None,
                    rows: vec![row("stale")],
                },
            );
            state.sidebar.command_in_flight.insert(id.clone(), 1);
        }

        let focused = backend.state().current().workspaces[0].panes[0].id;
        backend.state_mut().current_mut().focused_pane = Some(focused);
        backend.state_mut().current_mut().workspaces[0].focused_pane = Some(focused);
        let before = backend.state().sidebar.command_epoch;
        backend.state_mut().current_mut().workspaces[0].panes[0]
            .terminal
            .cwd = Some("/home/x/project".to_string());
        backend
            .dispatch(crate::Msg::SidebarTreeFocused)
            .expect("any message runs the per-message sidebar sync");

        let state = backend.state();
        assert_eq!(
            state.sidebar.command_cwd.as_deref(),
            Some("/home/x/project")
        );
        assert_ne!(state.sidebar.command_epoch, before);
        // The poll that was running described the old directory, so its result is no longer
        // awaited: whatever is in flight now belongs to the new epoch, not the stale one.
        assert!(
            state
                .sidebar
                .command_in_flight
                .get(&id)
                .is_none_or(|epoch| *epoch != 1)
        );
        // The rows already on screen stay until the new ones arrive: a re-list, not a blank tab.
        assert_eq!(state.sidebar.command_output[&id].rows, vec![row("stale")]);
    });
}

/// A command tab polls on the client. Moving from a local session to a `--remote` one must not keep
/// the last local directory - that project is no longer in front of the user - and must never adopt
/// the remote pane's path, which names a directory on another machine.
#[test]
fn a_command_tab_never_carries_a_directory_into_a_remote_session() {
    crate::test_support::on_large_stack(|| {
        let mut backend = settled_backend();
        let focused = backend.state().current().workspaces[0].panes[0].id;
        backend.state_mut().current_mut().focused_pane = Some(focused);
        backend.state_mut().current_mut().workspaces[0].focused_pane = Some(focused);
        backend.state_mut().current_mut().workspaces[0].panes[0]
            .terminal
            .cwd = Some("/home/x/project".to_string());
        backend
            .dispatch(crate::Msg::SidebarTreeFocused)
            .expect("any message runs the per-message sidebar sync");
        assert_eq!(
            backend.state().sidebar.command_cwd.as_deref(),
            Some("/home/x/project")
        );

        backend.state_mut().current_mut().remote_host = Some("pc".to_string());
        backend.state_mut().current_mut().workspaces[0].panes[0]
            .terminal
            .cwd = Some("/home/remote/project".to_string());
        backend
            .dispatch(crate::Msg::SidebarTreeFocused)
            .expect("any message runs the per-message sidebar sync");
        // The tab re-lists for the new directory, keyed by its host so the same path elsewhere is
        // never the same directory, and a client-run poll still starts in no pane directory.
        assert_ne!(
            backend.state().sidebar.command_cwd.as_deref(),
            Some("/home/x/project")
        );
        assert_eq!(super::polling::client_poll_cwd(backend.state()), None);
    });
}

/// A tab that is off screen stops polling, so its cache outlives the directory it was collected in.
/// Showing it again must not answer for the project you left, even for the frame before the next
/// poll lands.
#[test]
fn a_hidden_command_tab_never_shows_output_from_a_directory_it_has_left() {
    crate::test_support::on_large_stack(|| {
        let mut backend = settled_backend();
        let id = SidebarTabId::new("rows");
        let tab = SidebarTab::Command {
            name: id.clone(),
            label: "Rows".to_string(),
            command: "printf row".to_string(),
            interval_secs: 30,
            on_click: None,
            group_prefix: None,
            env: Vec::new(),
            format: crate::config::SidebarCommandFormat::Lines,
        };
        backend.state_mut().config.sidebar.tabs = vec![tab.clone()];
        let cwd = backend.state().sidebar.command_cwd.clone();
        backend.state_mut().sidebar.command_output.insert(
            id.clone(),
            SidebarCommandOutput {
                epoch: 1,
                tree: None,
                cwd: cwd.clone(),
                rows: vec![row("first-project")],
            },
        );
        // While the pane has not moved, the cache is the answer.
        assert!(backend.state().fresh_command_output(&id).is_some());
        assert_eq!(backend.state().sidebar_rows(&tab).len(), 1);

        backend.state_mut().sidebar.command_cwd = Some("/somewhere/else".to_string());
        // The rows are still cached - a poll may yet return the same ones - but nothing renders
        // them, so the tab shows its placeholder instead of the last project's tasks.
        assert!(backend.state().sidebar.command_output.contains_key(&id));
        assert!(backend.state().fresh_command_output(&id).is_none());
        assert!(backend.state().sidebar_rows(&tab).is_empty());
    });
}

fn discovered(name: &str) -> crate::session::discovery::DiscoveredSession {
    crate::session::discovery::DiscoveredSession {
        name: name.to_string(),
        origin: Default::default(),
        ephemeral: false,
        host: None,
        remote_target: None,
        status: crate::session::discovery::DiscoveredSessionStatus::Running {
            terminal_engine: None,
            panes: 1,
            clients: 0,
            has_layout: true,
            effective_protocol: None,
            rozi_version: None,
        },
    }
}

/// Mount a sidebar backend and settle its mount, so `state.command_link` is wired before the
/// test starts asserting.
///
/// The mount hands the link back from a background task, and a plain `dispatch` only drains
/// whatever has already been queued - it does not wait for that task. So a test that mounted
/// and asserted straight away was reading whichever side of the race the executor happened to
/// land on. With the link still missing, everything that sends through it silently no-ops:
/// `ensure_sessions_refresh_armed` (and with it the host-registry seed) and
/// `request_command_poll` both bail early. Under parallel load that lost race was frequent
/// enough to fail roughly one run in five.
///
/// Pumping until the link arrives makes both sides deterministic: tests that need it can rely
/// on it, and tests that need it *gone* have something real to drop.
fn settled_backend() -> TestBackend<AppRoot> {
    let mut backend = TestBackend::new(AppRoot::default());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while backend.state().command_link.is_none() {
        assert!(
            std::time::Instant::now() < deadline,
            "the mount never delivered the command link"
        );
        backend.pump().expect("settle the mount");
        std::thread::yield_now();
    }
    backend
}

fn show_files_tab(backend: &mut TestBackend<AppRoot>) {
    let tab = SidebarTab::Tree {
        view: crate::config::SidebarTreeView::Files,
        config: crate::config::SidebarTreeConfig::for_view(crate::config::SidebarTreeView::Files),
    };
    let id = tab.id();
    let state = backend.state_mut();
    state.sidebar.shown = [true, false];
    state.sidebar.panels[0].tabs = vec![id.clone()];
    state.sidebar.panels[0].active_tab = Some(id);
    state.config.sidebar.tabs = vec![tab];
}

#[test]
fn visible_tree_refresh_ticks_git_and_rejects_stale_chains() {
    crate::test_support::on_large_stack(|| {
        let mut backend = settled_backend();
        show_files_tab(&mut backend);
        backend.state_mut().sidebar.tree_refresh_armed_epoch = Some(7);
        backend.state_mut().sidebar.tree_entry_refresh_token = 3;
        backend.state_mut().sidebar.git_refresh_token = 5;

        backend
            .dispatch(crate::Msg::SidebarTreeRefresh { epoch: 6 })
            .expect("stale tick dispatches");
        assert_eq!(backend.state().sidebar.tree_entry_refresh_token, 3);
        assert_eq!(backend.state().sidebar.git_refresh_token, 5);

        backend
            .dispatch(crate::Msg::SidebarTreeRefresh { epoch: 7 })
            .expect("current tick dispatches");
        assert_eq!(
            backend.state().sidebar.tree_entry_refresh_token,
            3,
            "entries follow the tree's watcher, not the tick"
        );
        assert_eq!(backend.state().sidebar.git_refresh_token, 6);
        assert_eq!(backend.state().sidebar.tree_refresh_armed_epoch, Some(7));
    });
}

#[test]
fn tree_refresh_loop_arms_once_and_disarms_when_hidden() {
    crate::test_support::on_large_stack(|| {
        let mut backend = settled_backend();
        show_files_tab(&mut backend);

        backend
            .dispatch(crate::Msg::SidebarTreeFocused)
            .expect("tree focus dispatches");
        let epoch = backend
            .state()
            .sidebar
            .tree_refresh_armed_epoch
            .expect("visible tree arms refresh");

        backend
            .dispatch(crate::Msg::SidebarTreeFocused)
            .expect("second tree focus dispatches");
        assert_eq!(
            backend.state().sidebar.tree_refresh_armed_epoch,
            Some(epoch),
            "repeated updates do not fork the chain"
        );

        backend.state_mut().sidebar.hide_all();
        backend
            .dispatch(crate::Msg::SidebarTreeRefresh { epoch })
            .expect("hidden tick dispatches");
        assert_eq!(backend.state().sidebar.tree_refresh_armed_epoch, None);
    });
}

/// Open the Sessions tab with its auto-refresh loop disarmed, for a test that drives discovery
/// by hand.
///
/// Armed, the loop kicks a *real* discovery sweep onto a background thread under the same
/// epoch the test dispatches, and whichever of the two lands last wins - so an assertion about
/// the resulting rows races the machine's actual sessions. Dropping the command link stops it:
/// `ensure_sessions_refresh_armed` and `request_sessions_refresh` both need one to send
/// through.
///
/// The order matters. [`settled_backend`] is what makes the link there to drop, and the tab
/// must still be closed while it settles - `command_link_ready` kicks an immediate sweep when
/// it finds the tab already open.
///
/// Only for tests that assert on discovered rows. Anything exercising a flow that sends
/// through the link needs it left alone.
fn open_sessions_tab_unswept(backend: &mut TestBackend<AppRoot>, epoch: u64) {
    assert!(
        backend.state().command_link.is_some(),
        "settle the mount with `settled_backend` before disarming the loop"
    );
    let state = backend.state_mut();
    state.sidebar.shown = [true, false];
    state.sidebar.panels[0].active_tab = Some(SidebarTabId::new("sessions"));
    state.sidebar.sessions_epoch = epoch;
    state.command_link = None;
}

/// Pretend an attach is already in flight so PTY-creating sidebar actions queue into
/// `pending_spawns` instead of starting a real ephemeral (see `needs_session_for_pty`).
fn hold_attach_open(backend: &mut TestBackend<AppRoot>) {
    backend.state_mut().current_mut().pending_session_attach =
        Some(crate::state::PendingSessionAttach {
            epoch: backend.state().runtime_epoch,
            request: crate::state::AttachRequest::new("test", crate::state::AttachMode::Join),
            client: None,
            left: None,
            parked_epoch: None,
        });
}

/// A scratch directory scoped to this process and test name, matching how the rest of the
/// suite isolates filesystem fixtures. Removed first so a previous crashed run cannot leak in.
struct ScratchDir(std::path::PathBuf);

impl ScratchDir {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("rozi-sidebar-tree-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("scratch dir");
        Self(path)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A repository whose `.git` is a plain file, the shape git uses for worktrees and submodules.
/// Testing existence rather than directory-ness is what makes those work.
#[test]
fn repo_root_walks_ancestors_and_accepts_a_git_file() {
    let dir = ScratchDir::new("gitfile");
    let repo = dir.path().join("repo");
    let nested = repo.join("src/deep");
    std::fs::create_dir_all(&nested).expect("nested dirs");
    std::fs::write(repo.join(".git"), "gitdir: /elsewhere").expect("git file");

    let repo_str = repo.to_string_lossy().into_owned();
    assert_eq!(
        crate::platform::paths::discover_project_root(&nested.to_string_lossy()),
        Some(repo_str.clone())
    );
    assert_eq!(
        crate::platform::paths::discover_project_root(&repo_str),
        Some(repo_str.clone())
    );
    assert_eq!(
        crate::platform::paths::discover_project_root(&dir.path().to_string_lossy()),
        None
    );
    assert_eq!(
        crate::platform::paths::display_cwd(&nested.to_string_lossy()),
        std::path::Path::new("repo")
            .join("src/deep")
            .to_string_lossy()
    );
    assert_eq!(crate::platform::paths::display_cwd(&repo_str), "repo");
}

/// The roots follow the focused pane, and a repeated directory report — which a shell emits at
/// every prompt — must not redo the ancestor walk or churn the git refresh token.
#[test]
fn tree_roots_track_the_focused_pane_and_settle_when_unchanged() {
    let dir = ScratchDir::new("roots");
    let repo = dir.path().join("repo");
    let nested = repo.join("src");
    std::fs::create_dir_all(&nested).expect("nested dirs");
    std::fs::create_dir_all(repo.join(".git")).expect("git dir");
    let nested = nested.to_string_lossy().into_owned();
    let repo = repo.to_string_lossy().into_owned();
    let outside = dir.path().to_string_lossy().into_owned();

    crate::test_support::on_large_stack(move || {
        let mut backend = settled_backend();
        let pane = backend.state().current().workspaces[0].panes[0].id;
        {
            let state = backend.state_mut();
            state.current_mut().focused_pane = Some(pane);
            state.current_mut().workspaces[0].focused_pane = Some(pane);
            state.current_mut().workspaces[0].panes[0].terminal.cwd = Some(nested.clone());
        }
        backend
            .dispatch(crate::Msg::SidebarTabSelected { panel: 0, index: 0 })
            .expect("sync runs after any message");
        assert_eq!(backend.state().sidebar.tree_cwd.as_deref(), Some(&*nested));
        assert_eq!(backend.state().sidebar.tree_repo.as_deref(), Some(&*repo));
        let settled = backend.state().sidebar.git_refresh_token;
        assert!(settled > 0, "resolving a root schedules a git refresh");

        // Same directory reported again: no walk, no refresh.
        backend
            .dispatch(crate::Msg::SidebarTabSelected { panel: 0, index: 0 })
            .expect("repeat sync");
        assert_eq!(backend.state().sidebar.git_refresh_token, settled);

        // Attachment identity is part of the source even when another session reports the
        // same path. Never retain one remote host's provided rows under another host.
        backend
            .state_mut()
            .sidebar
            .tree_listings
            .push(FileTreeDirectoryListing::error(
                nested.clone(),
                "old attachment",
            ));
        backend.state_mut().runtime_epoch = 99;
        backend
            .dispatch(crate::Msg::SidebarTabSelected { panel: 0, index: 0 })
            .expect("attachment change sync");
        assert!(backend.state().sidebar.tree_listings.is_empty());
        assert_eq!(backend.state().sidebar.tree_source_epoch, Some(99));
        let settled = backend.state().sidebar.git_refresh_token;

        // Leaving the repository clears the repo root but keeps the working directory.
        backend.state_mut().current_mut().workspaces[0].panes[0]
            .terminal
            .cwd = Some(outside.clone());
        backend
            .dispatch(crate::Msg::SidebarTabSelected { panel: 0, index: 0 })
            .expect("cwd change sync");
        assert_eq!(backend.state().sidebar.tree_cwd.as_deref(), Some(&*outside));
        assert_eq!(backend.state().sidebar.tree_repo, None);
        assert!(backend.state().sidebar.git_refresh_token > settled);
    });
}

#[test]
fn stale_remote_tree_results_cannot_repopulate_a_replaced_root() {
    crate::test_support::on_large_stack(|| {
        let mut backend = settled_backend();
        let epoch = backend.state().runtime_epoch;
        backend
            .state_mut()
            .sidebar
            .tree_pending
            .insert("/new".to_string());
        backend.state_mut().sidebar.tree_changes_pending_root = Some("/new".to_string());

        backend
            .dispatch(crate::Msg::SessionDirectoryListing {
                epoch,
                path: "/old".to_string(),
                entries: Vec::new(),
                error: None,
            })
            .expect("stale directory result");
        backend
            .dispatch(crate::Msg::SessionChangeListing {
                epoch,
                root: "/old".to_string(),
                changes: Vec::new(),
                error: None,
            })
            .expect("stale changes result");

        assert!(backend.state().sidebar.tree_listings.is_empty());
        assert!(backend.state().sidebar.tree_changes_root.is_none());
        assert!(backend.state().sidebar.tree_pending.contains("/new"));
        assert_eq!(
            backend.state().sidebar.tree_changes_pending_root.as_deref(),
            Some("/new")
        );
    });
}

#[test]
fn transient_remote_refresh_errors_keep_the_last_successful_data() {
    crate::test_support::on_large_stack(|| {
        let mut backend = settled_backend();
        let epoch = backend.state().runtime_epoch;
        backend
            .state_mut()
            .sidebar
            .tree_listings
            .push(FileTreeDirectoryListing::new(
                "/repo",
                [FileTreeEntry::file("kept.rs")],
            ));
        backend.state_mut().sidebar.tree_changes_root = Some("/repo".to_string());
        backend
            .state_mut()
            .sidebar
            .tree_changes
            .push(FileTreeChange::new(
                "kept.rs",
                FileTreeChangeStatus::Modified,
            ));
        backend
            .state_mut()
            .sidebar
            .tree_pending
            .insert("/repo".to_string());
        backend.state_mut().sidebar.tree_changes_pending_root = Some("/repo".to_string());

        backend
            .dispatch(crate::Msg::SessionDirectoryListing {
                epoch,
                path: "/repo".to_string(),
                entries: Vec::new(),
                error: Some("retry later".to_string()),
            })
            .expect("directory refresh error");
        backend
            .dispatch(crate::Msg::SessionChangeListing {
                epoch,
                root: "/repo".to_string(),
                changes: Vec::new(),
                error: Some("retry later".to_string()),
            })
            .expect("change refresh error");

        assert_eq!(backend.state().sidebar.tree_listings.len(), 1);
        assert_eq!(backend.state().sidebar.tree_changes.len(), 1);

        backend.state_mut().sidebar.tree_changes.clear();
        backend.state_mut().sidebar.tree_changes_root = None;
        backend.state_mut().sidebar.tree_changes_pending_root = Some("/other".to_string());
        backend
            .dispatch(crate::Msg::SessionChangeListing {
                epoch,
                root: "/other".to_string(),
                changes: Vec::new(),
                error: Some("timed out".to_string()),
            })
            .expect("initial change error");
        assert_eq!(
            backend.state().sidebar.tree_changes_error.as_deref(),
            Some("timed out")
        );
        assert!(backend.state().sidebar.tree_changes_root.is_none());
    });
}

/// Git status is refreshed immediately on the edge into `Completed` — the moment a command
/// finished changing the working tree — without waiting for the periodic fallback.
#[test]
fn finishing_a_command_refreshes_git_status_once() {
    crate::test_support::on_large_stack(|| {
        let mut backend = settled_backend();
        let pane = backend.state().current().workspaces[0].panes[0].id;
        {
            let state = backend.state_mut();
            state.current_mut().focused_pane = Some(pane);
            state.current_mut().workspaces[0].focused_pane = Some(pane);
            state.current_mut().workspaces[0].panes[0]
                .terminal
                .command_phase = crate::session::protocol::PaneCommandPhase::Executing;
        }
        backend
            .dispatch(crate::Msg::SidebarTabSelected { panel: 0, index: 0 })
            .expect("observe executing");
        let running = backend.state().sidebar.git_refresh_token;

        backend.state_mut().current_mut().workspaces[0].panes[0]
            .terminal
            .command_phase = crate::session::protocol::PaneCommandPhase::Completed {
            exit_status: Some(0),
        };
        backend
            .dispatch(crate::Msg::SidebarTabSelected { panel: 0, index: 0 })
            .expect("observe completion");
        let finished = backend.state().sidebar.git_refresh_token;
        assert_eq!(finished, running + 1, "one refresh per finished command");

        // Still completed on the next message: no repeat refresh.
        backend
            .dispatch(crate::Msg::SidebarTabSelected { panel: 0, index: 0 })
            .expect("steady state");
        assert_eq!(backend.state().sidebar.git_refresh_token, finished);
    });
}

/// Activating a file runs the tab's action; activating a directory only expands it in the
/// widget and must not run the action, and a stale config epoch drops the click entirely. A
/// dropped activation returns `Update::none()`, so `dispatch` reports no redraw.
#[test]
fn tree_activation_runs_for_files_and_skips_directories_and_stale_clicks() {
    crate::test_support::on_large_stack(|| {
        let mut backend = settled_backend();
        backend.state_mut().config.sidebar.tabs = vec![SidebarTab::Tree {
            view: crate::config::SidebarTreeView::Files,
            config: crate::config::SidebarTreeConfig::for_view(
                crate::config::SidebarTreeView::Files,
            ),
        }];
        backend.state_mut().sidebar.config_epoch = 6;
        let activate = |backend: &mut TestBackend<AppRoot>, is_dir: bool, epoch: u64| {
            backend
                .dispatch(crate::Msg::SidebarTreeActivate {
                    config_epoch: epoch,
                    tab_id: SidebarTabId::new("files"),
                    path: "/repo/src/main.rs".to_string(),
                    is_dir,
                })
                .expect("tree click")
        };

        // A file activation runs the action (a send, which redraws); a directory and a stale
        // click are both dropped without running anything.
        assert!(activate(&mut backend, false, 6), "file runs the action");
        assert!(!activate(&mut backend, true, 6), "directory only expands");
        assert!(!activate(&mut backend, false, 5), "stale epoch is dropped");
    });
}

/// Ctrl path insertion sends literal bytes independently of custom click commands.
#[test]
fn ctrl_tree_activation_inserts_literal_paths_and_never_runs_the_click_command() {
    use crate::session::client::{ClientOutbound, SessionClient};
    crate::test_support::on_large_stack(|| {
        let mut backend = settled_backend();
        let (client, outbound) = SessionClient::test_channel();
        let mut config =
            crate::config::SidebarTreeConfig::for_view(crate::config::SidebarTreeView::Files);
        config.on_click = Some(UserCommandAction::run("should-not-run"));
        {
            let state = backend.state_mut();
            state.config.sidebar.tabs = vec![SidebarTab::Tree {
                view: crate::config::SidebarTreeView::Files,
                config,
            }];
            state.sidebar.config_epoch = 6;
            state.current_mut().session_attached = true;
            state.current_mut().session_client = Some(client);
            state.current_mut().connection = crate::state::ConnectionState::Connected;
            state.current_mut().pending_session_attach = None;
        }
        for path in [
            "/repo/directory with spaces/",
            "/repo/file 'quoted'; $name.rs",
        ] {
            backend
                .dispatch(crate::Msg::SidebarTreeInsertPath {
                    config_epoch: 6,
                    tab_id: SidebarTabId::new("files"),
                    path: path.into(),
                })
                .unwrap();
            let bytes = outbound
                .try_iter()
                .filter_map(|message| match message {
                    ClientOutbound::PaneInput { bytes, .. } => Some(bytes),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(
                bytes,
                [path.as_bytes().to_vec()],
                "exact path, with no command or Enter"
            );
        }
        for (epoch, tab) in [(5, "files"), (6, "removed-tab")] {
            assert!(
                !backend
                    .dispatch(crate::Msg::SidebarTreeInsertPath {
                        config_epoch: epoch,
                        tab_id: SidebarTabId::new(tab),
                        path: "/repo/stale".into(),
                    })
                    .unwrap()
            );
            assert!(
                !outbound
                    .try_iter()
                    .any(|message| matches!(message, ClientOutbound::PaneInput { .. }))
            );
        }
    });
}

fn open_file_menu(backend: &mut TestBackend<AppRoot>, tab: &str, path: &str) {
    use crate::ops::context_menu::ContextMenuMsg;
    backend.dispatch(crate::Msg::SidebarTreeFocused).unwrap();
    let state = backend.state();
    let file = crate::state::SidebarFileMenu {
        tab: SidebarTabId::new(tab),
        root: state.sidebar.tree_cwd.clone().unwrap(),
        path: path.into(),
        directory: false,
        epoch: state.runtime_epoch,
        config_epoch: state.sidebar.config_epoch,
    };
    let open = ContextMenuMsg::SidebarFile(file, (5, 5));
    backend.dispatch(crate::Msg::ContextMenu(open)).unwrap();
    let menu = backend.state().context_menu.as_ref().unwrap();
    assert_eq!(menu.contributed.len(), 1);
}

fn choose_file_row(backend: &mut TestBackend<AppRoot>) {
    use crate::ops::context_menu::{ContextMenuMsg, contributed};
    let choose = ContextMenuMsg::Activate(contributed::action_id(0, 0).into());
    backend.dispatch(crate::Msg::ContextMenu(choose)).unwrap();
}

#[test]
fn file_context_menu_rechecks_the_row_and_machine_before_opening_a_popup() {
    use crate::config::{InputFrontend, load_config_candidate};
    crate::test_support::on_large_stack(|| {
        let mut backend = settled_backend();
        show_files_tab(&mut backend);
        let state = backend.state_mut();
        let (client, _outbound) = crate::session::client::SessionClient::test_channel();
        state.current_mut().session_client = Some(client);
        state.current_mut().session_attached = true;
        state.current_mut().remote_host = Some("pc".into());
        state.current_mut().workspaces[0].panes[0].terminal.cwd = Some("/repo".into());
        let config = "[[context_menus]]\nlabel = 'Show'\non = ['file']\npopup = 'true'";
        let loaded = load_config_candidate(config, InputFrontend::Terminal);
        state.config.context_menus = loaded.config.context_menus;
        for (hidden, scratch) in [(true, false), (false, true), (false, false)] {
            open_file_menu(&mut backend, "files", "/repo/main.rs");
            backend.state_mut().config.context_menus[0].hidden = hidden;
            backend.state_mut().scratch_visible = scratch;
            choose_file_row(&mut backend);
            assert_eq!(backend.state().popup.is_some(), !hidden && !scratch);
            backend.state_mut().config.context_menus[0].hidden = false;
            backend.state_mut().scratch_visible = false;
        }
        let before = backend.state().sidebar.git_refresh_token;
        backend.dispatch(crate::Msg::ClosePopup).unwrap();
        assert_ne!(backend.state().sidebar.git_refresh_token, before);
    });
}

#[cfg(unix)]
#[test]
fn file_context_menu_passes_a_deleted_git_path_verbatim_from_the_focused_directory() {
    use crate::config::{InputFrontend, SidebarTreeConfig, SidebarTreeView, load_config_candidate};
    crate::test_support::on_large_stack(|| {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap().display().to_string();
        let deleted = format!("{root}/gone ' 🦀 $(echo oops); \"$HOME\"");
        let view = SidebarTreeView::Changes;
        let mut backend = focused_sidebar_backend(vec![SidebarTab::Tree {
            view,
            config: SidebarTreeConfig::for_view(view),
        }]);
        let state = backend.state_mut();
        let id = state.focused_pane().unwrap();
        state.current_mut().workspaces[0].panes[0].terminal.cwd = Some(root.clone());
        let config = format!(
            r#"[[context_menus]]
label = "Inspect path"
on = ["git-file"]
exec = 'printf "%s\n" "$ROZI_MENU_TARGET" "$ROZI_SOURCE_PANE" "$PWD" "$ROZI_FILE" > "{root}/result"'
"#
        );
        let loaded = load_config_candidate(&config, InputFrontend::Terminal);
        state.config.context_menus = loaded.config.context_menus;
        open_file_menu(&mut backend, "git", &deleted);
        backend.render();
        let frame = backend.capture_frame().to_fixed_grid_lines().join("\n");
        assert!(frame.contains("Inspect path"), "{frame}");
        choose_file_row(&mut backend);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            backend.pump().unwrap();
            if let Ok(text) = std::fs::read_to_string(temp.path().join("result"))
                && text.lines().count() == 4
            {
                assert_eq!(text, format!("git-file\n{id}\n{root}\n{deleted}\n"));
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "file command did not finish"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    });
}

/// A `run` action opens a pane whose command is untouched, with the activated path handed over
/// as `ROZI_FILE`. This is what lets a diff viewer be scoped to the clicked file without the
/// filename ever entering the command line: a repository can contain a file named
/// `; rm -rf ~`, and the spawned command string must not be able to carry it.
#[test]
fn tree_run_actions_pass_the_path_as_env_never_in_the_command() {
    crate::test_support::on_large_stack(|| {
        let mut backend = settled_backend();
        let mut config =
            crate::config::SidebarTreeConfig::for_view(crate::config::SidebarTreeView::Changes);
        config.on_click = Some(UserCommandAction::run("git diff -- \"$ROZI_FILE\""));
        backend.state_mut().config.sidebar.tabs = vec![SidebarTab::Tree {
            view: crate::config::SidebarTreeView::Changes,
            config,
        }];
        backend.state_mut().sidebar.config_epoch = 1;
        backend.state_mut().current_mut().pending_spawns.clear();
        hold_attach_open(&mut backend);

        let hostile = "/repo/; rm -rf ~/.rs";
        backend
            .dispatch(crate::Msg::SidebarTreeActivate {
                config_epoch: 1,
                tab_id: SidebarTabId::new("git"),
                path: hostile.to_string(),
                is_dir: false,
            })
            .expect("file click");

        let spawn = backend
            .state()
            .current()
            .pending_spawns
            .last()
            .cloned()
            .expect("run action queues a pane spawn");
        // The command is exactly what the config said — the path is nowhere in it.
        let command = spawn
            .launch
            .as_ref()
            .and_then(crate::pane::launch::PaneLaunch::shell_command);
        assert_eq!(command, Some("git diff -- \"$ROZI_FILE\""));
        assert!(
            !command.unwrap().contains("rm -rf"),
            "the filename never reaches the command line"
        );
        // It arrives as environment instead, verbatim.
        assert!(
            spawn
                .env
                .iter()
                .any(|(key, value)| key == "ROZI_FILE" && value == hostile),
            "the activated path is handed over as ROZI_FILE: {:?}",
            spawn.env
        );
    });
}

/// `{path}` is substituted only into `send` text; a `run`/`popup` command is left as-is because
/// config validation already rejected the placeholder there.
#[test]
fn path_substitution_is_literal_and_send_only() {
    assert_eq!(
        substitute(
            &UserCommandAction::Send("{path}".into()),
            "{path}",
            "/repo/src/main.rs"
        ),
        UserCommandAction::Send("/repo/src/main.rs".into())
    );
    assert_eq!(
        substitute(
            &UserCommandAction::run("ls {path}"),
            "{path}",
            "/etc/passwd"
        ),
        UserCommandAction::run("ls {path}")
    );
}

#[test]
fn sidebar_focus_switches_workspace_and_clears_activity() {
    crate::test_support::on_large_stack(|| {
        let mut backend = settled_backend();
        let mut pane = Pane::new(
            2,
            100,
            FloatRect {
                x: 0.0,
                y: 0.0,
                w: 40.0,
                h: 20.0,
            },
        );
        pane.activity.has_unseen_output = true;
        backend.state_mut().current_mut().workspaces[1]
            .panes
            .push(pane);
        backend
            .dispatch(crate::Msg::SidebarFocusPane(2))
            .expect("focus sidebar pane");
        assert_eq!(backend.state().current().active_workspace, 1);
        assert_eq!(backend.state().current().focused_pane, Some(2));
        assert!(
            !backend.state().current().workspaces[1].panes[0]
                .activity
                .has_unseen_output
        );
    });
}

#[test]
fn stale_session_results_are_ignored_after_close_switch_and_reload_epochs() {
    crate::test_support::on_large_stack(|| {
        let mut backend = settled_backend();
        let current = vec![discovered("dev")];
        {
            let state = backend.state_mut();
            state.sidebar.shown = [true, false];
            state.sidebar.panels[0].active_tab = Some(SidebarTabId::new("sessions"));
            state.sidebar.sessions = current.clone();
            state.sidebar.sessions_epoch = 10;
        }
        let stale = vec![discovered("old")];

        backend
            .dispatch(crate::Msg::RunAction(crate::input::Action::ToggleSidebar))
            .expect("close sidebar");
        assert_eq!(
            backend.state().sidebar.sessions,
            current,
            "closing keeps the listed sessions on screen while the dock slides out"
        );
        backend
            .dispatch(crate::Msg::SidebarSessionsDiscovered {
                epoch: 10,
                rows: Ok(stale.clone()),
                host_status: Vec::new(),
            })
            .expect("stale close result");
        assert_eq!(backend.state().sidebar.sessions, current);

        backend.state_mut().sidebar.shown = [true, false];
        backend.state_mut().sidebar.panels[0].active_tab = Some(SidebarTabId::new("panes"));
        backend.state_mut().sidebar.invalidate_sessions();
        backend
            .dispatch(crate::Msg::SidebarSessionsDiscovered {
                epoch: 11,
                rows: Ok(stale.clone()),
                host_status: Vec::new(),
            })
            .expect("stale tab result");
        assert_eq!(backend.state().sidebar.sessions, current);

        backend
            .state_mut()
            .sidebar
            .reconcile(&crate::config::SidebarConfig::default());
        backend
            .dispatch(crate::Msg::SidebarSessionsDiscovered {
                epoch: 12,
                rows: Ok(stale),
                host_status: Vec::new(),
            })
            .expect("stale reload result");
        assert_eq!(backend.state().sidebar.sessions, current);
    });
}

#[test]
fn current_session_results_apply() {
    crate::test_support::on_large_stack(|| {
        let mut backend = settled_backend();
        open_sessions_tab_unswept(&mut backend, 7);
        backend
            .dispatch(crate::Msg::SidebarSessionsDiscovered {
                epoch: 7,
                rows: Ok(vec![discovered("dev")]),
                host_status: Vec::new(),
            })
            .expect("current result");
        assert_eq!(backend.state().sidebar.sessions, vec![discovered("dev")]);
    });
}

/// The host title and description form one connect/disconnect row. Connecting marks the host in
/// flight; disconnecting takes two activations of that same row.
#[test]
fn host_connect_and_two_click_disconnect() {
    crate::test_support::on_large_stack(|| {
        let mut backend = settled_backend();
        let target = crate::session::remote::RemoteTarget::Alias("winvm".to_string());
        {
            let state = backend.state_mut();
            state.config.remote.hosts.insert(
                "winvm".to_string(),
                crate::config::RemoteHostConfig::default(),
            );
            // Seeded here rather than by the sweep below, which no longer runs to do it.
            state.remote.hosts.seed(&state.config.remote, &[], &[], &[]);
        }
        // Disarm the sweep before touching this host's probe. Once it is anything but `Idle`,
        // `update::hosts::sync` starts a real ssh metadata monitor for it, and whatever that finds
        // is written over the state this test sets: on NetBSD it came back with "Could not resolve
        // hostname winvm" and on a box with no `ssh` with "ssh was not found on PATH", either way
        // replacing the `Reached` the assertion below is about. What is under test is that one ✕
        // arms and a second confirms, not that a host answers.
        open_sessions_tab_unswept(&mut backend, 9);
        backend
            .dispatch(crate::Msg::SidebarPointerMoved(0))
            .expect("run the post-update chokepoint over the open tab");
        assert!(
            backend.state().remote.hosts.get(&target).is_some(),
            "the configured host is seeded into the registry"
        );

        // `row_activate` rebuilds the rows from the current state before the post-update sweep
        // repopulates local sessions, so clearing them here makes the layout deterministic:
        //   0 LOCAL header · 1 "No local sessions" · 2 "+ New session" · 3 WINVM (one line)
        //   4 "Connect a host…"
        backend.state_mut().sidebar.sessions.clear();
        backend
            .dispatch(crate::Msg::SidebarRowActivate { panel: 0, index: 3 })
            .expect("connect through host row");
        assert_eq!(
            backend.state().remote.hosts.get(&target).unwrap().probe,
            crate::state::HostProbe::InFlight,
            "connecting marks the host in flight"
        );

        // Now online, the row is one line and carries no activation at all: disconnecting is its
        // ✕, which takes the same two clicks every other closable row does.
        backend
            .state_mut()
            .remote
            .hosts
            .get_mut(&target)
            .unwrap()
            .probe = crate::state::HostProbe::Reached;
        backend.state_mut().sidebar.sessions.clear();
        backend
            .dispatch(crate::Msg::SidebarRowClose { panel: 0, index: 3 })
            .expect("arm disconnect");
        assert_eq!(
            backend.state().sidebar.pending_row_close,
            Some(crate::state::SidebarClose::Host {
                target: target.clone()
            }),
            "the first ✕ arms the confirmation"
        );
        assert_eq!(
            backend.state().remote.hosts.get(&target).unwrap().probe,
            crate::state::HostProbe::Reached,
            "and changes nothing yet"
        );

        backend
            .state_mut()
            .remote
            .hosts
            .get_mut(&target)
            .unwrap()
            .probe = crate::state::HostProbe::Reached;
        backend.state_mut().sidebar.sessions.clear();
        backend
            .dispatch(crate::Msg::SidebarRowClose { panel: 0, index: 3 })
            .expect("confirm disconnect");
        assert_eq!(
            backend.state().remote.hosts.get(&target).unwrap().probe,
            crate::state::HostProbe::Idle,
            "confirming disconnect returns the host to offline"
        );
        assert!(backend.state().sidebar.pending_row_close.is_none());
    });
}

/// A host nothing has probed still has its cached last-seen rows in the sidebar list. Those are a
/// memory, not an answer: the header must stay offline and connectable, as the picker shows it,
/// rather than read as "Reached" with the disconnect ✕.
#[test]
fn cached_rows_do_not_mark_an_idle_host_reached() {
    crate::test_support::on_large_stack(|| {
        let mut backend = settled_backend();
        let target = crate::session::remote::RemoteTarget::Alias("winvm".to_string());
        {
            let state = backend.state_mut();
            state.config.remote.hosts.insert(
                "winvm".to_string(),
                crate::config::RemoteHostConfig::default(),
            );
            state.remote.hosts.seed(&state.config.remote, &[], &[], &[]);
        }
        open_sessions_tab_unswept(&mut backend, 9);
        {
            let state = backend.state_mut();
            state.sidebar.sessions.clear();
            state
                .sidebar
                .sessions
                .push(crate::session::discovery::DiscoveredSession {
                    name: "work".to_string(),
                    origin: Default::default(),
                    status: crate::session::discovery::DiscoveredSessionStatus::LastSeen {
                        panes: 2,
                    },
                    ephemeral: false,
                    host: Some("winvm".to_string()),
                    remote_target: Some(target.clone()),
                });
        }
        //   0 LOCAL header · 1 "No local sessions" · 2 "+ New session" · 3 WINVM
        let items = backend.state().sidebar_rows(&SidebarTab::Sessions);
        assert_eq!(
            items[3].target,
            crate::state::RowTarget::HostConnect(target.clone()),
            "the offline host row connects"
        );
        assert!(items[3].close.is_none(), "and offers no disconnect ✕");
    });
}

/// The ✕ on a pane row takes two clicks: the first arms a confirmation, the second kills the
/// pane. Clicking the row body in between abandons the arming rather than carrying it, so a
/// confirmation can never be committed by a gesture that meant something else.
#[test]
fn the_close_affordance_takes_two_clicks_and_is_disarmed_by_acting_elsewhere() {
    crate::test_support::on_large_stack(|| {
        let mut backend = settled_backend();
        {
            let state = backend.state_mut();
            state.sidebar.shown = [true, false];
            state.sidebar.panels[0].active_tab = Some(SidebarTabId::new("panes"));
        }
        let id = backend
            .state()
            .current()
            .focused_pane
            .expect("the default attachment has a focused pane");
        // Row 0 is the workspace header; row 1 is the only pane.
        let pane_row = 1;

        backend
            .dispatch(crate::Msg::SidebarRowClose {
                panel: 0,
                index: pane_row,
            })
            .expect("arm the close");
        assert_eq!(
            backend.state().sidebar.pending_row_close,
            Some(crate::state::SidebarClose::Pane(id)),
            "the first click arms the confirmation"
        );

        // Activating the row instead of confirming abandons the arming.
        backend
            .dispatch(crate::Msg::SidebarRowActivate {
                panel: 0,
                index: pane_row,
            })
            .expect("activate the row");
        assert!(
            backend.state().sidebar.pending_row_close.is_none(),
            "acting on the row disarms the pending close"
        );
        assert!(
            crate::pane::lifecycle::find_pane(backend.state(), id)
                .is_some_and(|pane| !pane.closing),
            "an abandoned confirmation leaves the pane alone"
        );

        backend
            .dispatch(crate::Msg::SidebarRowClose {
                panel: 0,
                index: pane_row,
            })
            .expect("re-arm the close");
        backend
            .dispatch(crate::Msg::SidebarRowClose {
                panel: 0,
                index: pane_row,
            })
            .expect("confirm the close");
        assert!(
            backend.state().sidebar.pending_row_close.is_none(),
            "committing consumes the arming"
        );
        assert!(
            crate::pane::lifecycle::find_pane(backend.state(), id).is_none_or(|pane| pane.closing),
            "the confirming click closes the pane"
        );
    });
}

/// "+ New pane" under a workspace heading spawns on that workspace, the same as Sessions'
/// "+ New session" creates on that host.
#[test]
fn new_pane_row_spawns_on_the_named_workspace() {
    crate::test_support::on_large_stack(|| {
        let mut backend = settled_backend();
        {
            let state = backend.state_mut();
            state.sidebar.shown = [true, false];
            state.sidebar.panels[0].active_tab = Some(SidebarTabId::new("panes"));
            // Empty but active, so the group still lists (heading + New pane) and the spawn has
            // nothing to split from.
            state.current_mut().active_workspace = 1;
        }
        let before = backend.state().current().workspaces[1]
            .panes
            .iter()
            .filter(|pane| !pane.closing)
            .count();
        let index = backend
            .state()
            .sidebar_rows(&SidebarTab::Panes)
            .iter()
            .position(|item| {
                matches!(
                    item.target,
                    crate::state::RowTarget::NewPane { workspace: 1 }
                )
            })
            .expect("workspace 2 has a new-pane row");
        backend
            .dispatch(crate::Msg::SidebarRowActivate { panel: 0, index })
            .expect("activate new pane");
        assert_eq!(
            backend.state().current().workspaces[1]
                .panes
                .iter()
                .filter(|pane| !pane.closing)
                .count(),
            before + 1,
            "the new pane lands on the workspace the row named"
        );
        assert_eq!(
            backend.state().current().active_workspace,
            1,
            "spawning there switches to that workspace"
        );
    });
}

/// Grab a split as a held mouse button would, so a sidebar row can fire mid-gesture.
fn hold_split_drag(backend: &mut TestBackend<AppRoot>) {
    let pane = backend.state().focused_pane().unwrap_or(1);
    backend
        .dispatch(crate::Msg::BeginResizeSplit(pane, true, 40, 10))
        .expect("grab a split");
    assert!(backend.state().split_drag.is_some());
}

/// The sidebar spawns through neither the action dispatcher nor the control socket, so the shared
/// spawn primitive itself ends a pointer gesture: the spawn must not share the gesture's live
/// revision.
#[test]
fn a_sidebar_spawn_ends_a_split_drag_first() {
    crate::test_support::on_large_stack(|| {
        let mut backend = settled_backend();
        {
            let state = backend.state_mut();
            state.sidebar.shown = [true, false];
            state.sidebar.panels[0].active_tab = Some(SidebarTabId::new("panes"));
        }
        let index = backend
            .state()
            .sidebar_rows(&SidebarTab::Panes)
            .iter()
            .position(|item| matches!(item.target, crate::state::RowTarget::NewPane { .. }))
            .expect("a new-pane row");
        hold_split_drag(&mut backend);
        backend
            .dispatch(crate::Msg::SidebarRowActivate { panel: 0, index })
            .expect("activate new pane");
        assert!(
            backend.state().split_drag.is_none(),
            "the spawn ended the gesture"
        );
    });
}

/// Likewise a user's close from the sidebar ends the gesture before the pane goes.
#[test]
fn a_sidebar_close_ends_a_split_drag_first() {
    crate::test_support::on_large_stack(|| {
        let mut backend = settled_backend();
        {
            let state = backend.state_mut();
            state.sidebar.shown = [true, false];
            state.sidebar.panels[0].active_tab = Some(SidebarTabId::new("panes"));
        }
        let index = backend
            .state()
            .sidebar_rows(&SidebarTab::Panes)
            .iter()
            .position(|item| matches!(item.close, Some(crate::state::SidebarClose::Pane(_))))
            .expect("a closable pane row");
        backend
            .dispatch(crate::Msg::SidebarRowClose { panel: 0, index })
            .expect("arm the close");
        hold_split_drag(&mut backend);
        backend
            .dispatch(crate::Msg::SidebarRowClose { panel: 0, index })
            .expect("confirm the close");
        assert!(
            backend.state().current().workspaces[0]
                .panes
                .iter()
                .any(|pane| pane.closing),
            "the pane closes"
        );
        assert!(
            backend.state().split_drag.is_none(),
            "the close ended the gesture"
        );
    });
}

/// An arming lapses on its own after [`crate::ops::confirm::CONFIRM_WINDOW`]. The expiry is
/// matched by token rather than by wall time here: an expiry belonging to an arming that has
/// already been replaced must leave the replacement alone, which is the case a bare timer would
/// get wrong.
#[test]
fn a_lapsed_confirmation_clears_itself_and_never_disarms_a_later_one() {
    crate::test_support::on_large_stack(|| {
        let mut backend = settled_backend();
        {
            let state = backend.state_mut();
            state.sidebar.shown = [true, false];
            state.sidebar.panels[0].active_tab = Some(SidebarTabId::new("panes"));
        }
        let pane_row = 1;
        backend
            .dispatch(crate::Msg::SidebarRowClose {
                panel: 0,
                index: pane_row,
            })
            .expect("arm the close");
        let armed_epoch = backend.state().confirm_epoch;
        assert!(backend.state().sidebar.pending_row_close.is_some());

        // Re-arming (here, the same row after a disarm) advances the token, so the first
        // arming's expiry is now stale and must not clear what replaced it.
        backend
            .dispatch(crate::Msg::SidebarRowActivate {
                panel: 0,
                index: pane_row,
            })
            .expect("disarm");
        backend
            .dispatch(crate::Msg::SidebarRowClose {
                panel: 0,
                index: pane_row,
            })
            .expect("re-arm");
        assert_ne!(backend.state().confirm_epoch, armed_epoch);
        backend
            .dispatch(crate::Msg::ConfirmationExpired(armed_epoch))
            .expect("stale expiry");
        assert!(
            backend.state().sidebar.pending_row_close.is_some(),
            "a stale expiry leaves the current arming alone"
        );

        let current = backend.state().confirm_epoch;
        backend
            .dispatch(crate::Msg::ConfirmationExpired(current))
            .expect("the window lapses");
        assert!(
            backend.state().sidebar.pending_row_close.is_none(),
            "the arming lapses on its own"
        );
    });
}

/// A stale leave from the previous row must not clear the row the pointer entered afterward.
#[test]
fn row_hover_ignores_a_stale_leave_from_the_previous_row() {
    crate::test_support::on_large_stack(|| {
        let mut backend = settled_backend();
        backend
            .dispatch(crate::Msg::SidebarRowHover {
                panel: 0,
                index: 1,
                hovered: true,
            })
            .expect("enter the row");
        assert_eq!(backend.state().sidebar.panels[0].hovered_row, Some(1));

        backend
            .dispatch(crate::Msg::SidebarRowHover {
                panel: 0,
                index: 4,
                hovered: true,
            })
            .expect("enter the next row");
        assert_eq!(
            backend.state().sidebar.panels[0].hovered_row,
            Some(4),
            "the newly entered row owns hover"
        );

        // A leave naming a row that is no longer the hovered one is stale and must not clear it.
        backend
            .dispatch(crate::Msg::SidebarRowHover {
                panel: 0,
                index: 1,
                hovered: false,
            })
            .expect("stale leave");
        assert_eq!(backend.state().sidebar.panels[0].hovered_row, Some(4));

        backend
            .dispatch(crate::Msg::SidebarRowHover {
                panel: 0,
                index: 4,
                hovered: false,
            })
            .expect("leave the sidebar");
        assert_eq!(backend.state().sidebar.panels[0].hovered_row, None);
    });
}

/// After a session switch bumps the sessions epoch — which kills the old refresh loop — the
/// post-update chokepoint re-arms it while the tab is open, so the Sessions tab keeps updating
/// instead of freezing on "No local sessions" until it is reopened.
#[test]
fn bumping_the_sessions_epoch_rearms_the_refresh_loop() {
    crate::test_support::on_large_stack(|| {
        // `settled_backend` wires the command link, which the re-arm sends through.
        let mut backend = settled_backend();
        {
            let state = backend.state_mut();
            state.sidebar.shown = [true, false];
            state.sidebar.panels[0].active_tab = Some(SidebarTabId::new("sessions"));
            // Simulate a session switch: epoch advanced, old loop's armed epoch left behind.
            state.sidebar.sessions_epoch = 99;
            state.sidebar.sessions_refresh_armed_epoch = Some(98);
        }
        backend
            .dispatch(crate::Msg::SidebarPointerMoved(0))
            .expect("post-update runs");
        assert_eq!(
            backend.state().sidebar.sessions_refresh_armed_epoch,
            Some(99),
            "the refresh loop must re-arm for the new epoch"
        );

        // Leaving the sessions tab clears the arm so it re-arms cleanly on return.
        backend.state_mut().sidebar.panels[0].active_tab = Some(SidebarTabId::new("panes"));
        backend
            .dispatch(crate::Msg::SidebarPointerMoved(0))
            .expect("tab left");
        assert_eq!(backend.state().sidebar.sessions_refresh_armed_epoch, None);
    });
}

/// Disconnecting the host the *current* session lives on must not quit and must not auto-attach.
/// A parked local session remains as a choice, so the client lands sessionless with the picker
/// open. The regression underneath: the sidebar dropped the update `disconnect_host` returns,
/// so a hop command never ran and left a pending attach nothing would complete.
#[test]
fn disconnecting_the_current_host_opens_the_picker_instead_of_auto_attaching() {
    crate::test_support::on_large_stack(|| {
        let mut backend = settled_backend();
        let target = crate::session::remote::RemoteTarget::Alias("winvm".to_string());
        {
            let state = backend.state_mut();
            state.config.remote.hosts.insert(
                "winvm".to_string(),
                crate::config::RemoteHostConfig::default(),
            );
            state.sidebar.shown = [true, false];
            state.sidebar.panels[0].active_tab = Some(SidebarTabId::new("sessions"));
        }
        backend
            .dispatch(crate::Msg::SidebarPointerMoved(0))
            .expect("run the post-update chokepoint over the open tab");

        {
            let state = backend.state_mut();
            // The local session used before hopping onto the remote one: parked, still live.
            let mut incoming = crate::state::fresh_default_attachment(&state.config);
            incoming.session_name = Some("build".to_string());
            incoming.session_attached = true;
            incoming.connection = crate::state::ConnectionState::Connected;
            incoming.remote_target = Some(target.clone());
            incoming.remote_host = Some("winvm".to_string());
            state.current_mut().session_name = Some("dev".to_string());
            state.current_mut().session_attached = true;
            // Settled, not mid-connect: the launch attach this test never completes would
            // otherwise leave it pending.
            state.current_mut().pending_session_attach = None;
            state.current_mut().connection = crate::state::ConnectionState::Connected;
            let parked_epoch = state.runtime_epoch;
            state.park_current(parked_epoch, incoming);
            state.runtime_epoch = state.mint_attachment_id();

            // Online, and armed, so the next ✕ on the host row commits the disconnect.
            state.remote.hosts.get_mut(&target).unwrap().probe = crate::state::HostProbe::Reached;
            state.sidebar.pending_row_close = Some(crate::state::SidebarClose::Host {
                target: target.clone(),
            });
            state.sidebar.sessions.clear();
        }

        // Row 3 is the WINVM host row — see `host_connect_and_two_click_disconnect`.
        backend
            .dispatch(crate::Msg::SidebarRowClose { panel: 0, index: 3 })
            .expect("confirm disconnect");

        let state = backend.state();
        assert!(
            state.is_launcher(),
            "disconnecting the active host leaves the foreground sessionless"
        );
        assert!(
            state.show_session_picker,
            "the parked local session remains as a choice, so the picker opens"
        );
        assert!(
            state.background.values().any(|attachment| {
                attachment.session_name.as_deref() == Some("dev")
                    && attachment.remote_target.is_none()
            }),
            "the local parked session stays retained for an explicit picker choice"
        );
        assert!(
            state.current().pending_session_attach.is_none(),
            "nothing auto-attaches after a disconnect"
        );
    });
}

/// Killing the session on screen must not auto-attach a parked session and must not mint a
/// fresh ephemeral. The killed one is gone; other choices stay available via the picker.
#[test]
fn killing_the_current_session_opens_the_picker_instead_of_auto_attaching() {
    crate::test_support::on_large_stack(|| {
        let mut backend = settled_backend();
        {
            let state = backend.state_mut();
            state.sidebar.shown = [true, false];
            state.sidebar.panels[0].active_tab = Some(SidebarTabId::new("sessions"));
        }
        backend
            .dispatch(crate::Msg::SidebarPointerMoved(0))
            .expect("run the post-update chokepoint over the open tab");
        {
            let state = backend.state_mut();
            // `dev` is the session used before `build`: parked, settled, still live.
            let mut incoming = crate::state::fresh_default_attachment(&state.config);
            incoming.session_name = Some("build".to_string());
            incoming.session_attached = true;
            state.current_mut().session_name = Some("dev".to_string());
            state.current_mut().session_attached = true;
            state.current_mut().pending_session_attach = None;
            state.current_mut().connection = crate::state::ConnectionState::Connected;
            let parked_epoch = state.runtime_epoch;
            state.park_current(parked_epoch, incoming);
            state.runtime_epoch = state.mint_attachment_id();
            //   0 LOCAL header · 1 `build` · 2 "+ New session"
            state.sidebar.sessions = vec![discovered("build")];
            // Hide the sidebar so the recurring sweep stops replacing this fixed row list with
            // whatever sessions happen to be running on the machine the test runs on. Row
            // activation reads the active tab, not visibility, so the rows still resolve.
            state.sidebar.hide_all();
        }

        // The ✕ on the current session's row: arm, then confirm.
        backend
            .dispatch(crate::Msg::SidebarRowClose { panel: 0, index: 1 })
            .expect("arm the kill");
        backend
            .dispatch(crate::Msg::SidebarRowClose { panel: 0, index: 1 })
            .expect("confirm the kill");

        let state = backend.state();
        assert!(
            state.is_launcher(),
            "killing the active session leaves the foreground sessionless"
        );
        assert!(
            state.show_session_picker,
            "a parked session remains as a choice, so the picker opens"
        );
        assert!(
            state
                .background
                .values()
                .any(|attachment| { attachment.session_name.as_deref() == Some("dev") }),
            "the parked session stays retained for an explicit picker choice"
        );
        assert!(
            state.current().pending_session_attach.is_none(),
            "nothing auto-attaches after a kill"
        );
    });
}

/// A host the user connected keeps being swept even after a probe fails. Connecting is an
/// intent; a failure is one sweep's outcome. Dropping failed hosts from the sweep meant a single
/// blip demoted a connected host to Offline for good, taking its sessions with it —
/// only `Idle`, the disconnected state, is left alone.
#[test]
fn a_connected_host_is_still_swept_after_a_probe_fails() {
    crate::test_support::on_large_stack(|| {
        let mut backend = settled_backend();
        let target = crate::session::remote::RemoteTarget::Alias("winvm".to_string());
        {
            let state = backend.state_mut();
            state.config.remote.hosts.insert(
                "winvm".to_string(),
                crate::config::RemoteHostConfig::default(),
            );
            state.sidebar.shown = [true, false];
            state.sidebar.panels[0].active_tab = Some(SidebarTabId::new("sessions"));
            state.sidebar.sessions_epoch = 7;
        }
        backend
            .dispatch(crate::Msg::SidebarPointerMoved(0))
            .expect("run the post-update chokepoint over the open tab");
        backend
            .dispatch(crate::Msg::SidebarSessionsDiscovered {
                epoch: 7,
                rows: Ok(Vec::new()),
                host_status: vec![(target.clone(), Some("connection reset".to_string()))],
            })
            .expect("failed probe");
        assert!(matches!(
            backend.state().remote.hosts.get(&target).unwrap().probe,
            crate::state::HostProbe::Failed(_)
        ));

        // The next sweep must still contact it, so the failure can clear on its own.
        assert!(
            probe_targets_for_test(backend.state()).contains(&target),
            "a failed-but-connected host stays in the sweep"
        );

        // Disconnecting is what takes it out.
        backend
            .state_mut()
            .remote
            .hosts
            .get_mut(&target)
            .unwrap()
            .probe = crate::state::HostProbe::Idle;
        assert!(!probe_targets_for_test(backend.state()).contains(&target));
    });
}

/// Mirrors the `probe_targets` filter in [`refresh_sessions`].
fn probe_targets_for_test(
    state: &crate::state::State,
) -> Vec<crate::session::remote::RemoteTarget> {
    state
        .remote
        .hosts
        .iter()
        .filter(|host| {
            !matches!(host.probe, crate::state::HostProbe::Idle)
                || state
                    .background
                    .values()
                    .chain(std::iter::once(state.current()))
                    .any(|attachment| attachment.remote_target.as_ref() == Some(&host.target))
        })
        .map(|host| host.target.clone())
        .collect()
}

/// A probe failure records the reason on the host's registry entry (surfaced inline on its
/// group header) as a failed probe; a subsequent success flips it to reached. The host is
/// seeded from config by the handler, so the registry entry exists to receive the outcome.
#[test]
fn host_probe_errors_are_recorded_then_cleared() {
    crate::test_support::on_large_stack(|| {
        let mut backend = settled_backend();
        let target = crate::session::remote::RemoteTarget::Alias("prod".to_string());
        {
            let state = backend.state_mut();
            state.config.remote.hosts.insert(
                "prod".to_string(),
                crate::config::RemoteHostConfig::default(),
            );
        }
        // Disarm the sweep. Applying a probe outcome schedules the next refresh, and that refresh
        // re-probes every host that is not `Idle` - which, after this test records an outcome, is
        // the very host it is asserting on. The sweep runs real discovery, so on a machine without
        // `ssh` it came back instantly with `Failed("ssh was not found on PATH")` and overwrote
        // `Reached` before the assertion read it. What is under test is that the handler applies an
        // outcome, not that a live host answers.
        open_sessions_tab_unswept(&mut backend, 3);
        backend
            .dispatch(crate::Msg::SidebarSessionsDiscovered {
                epoch: 3,
                rows: Ok(Vec::new()),
                host_status: vec![(target.clone(), Some("no route to host".to_string()))],
            })
            .expect("failed probe");
        assert_eq!(
            backend
                .state()
                .remote
                .hosts
                .get(&target)
                .unwrap()
                .probe
                .error(),
            Some("no route to host")
        );

        backend
            .dispatch(crate::Msg::SidebarSessionsDiscovered {
                epoch: 3,
                rows: Ok(Vec::new()),
                host_status: vec![(target.clone(), None)],
            })
            .expect("recovered probe");
        assert_eq!(
            backend.state().remote.hosts.get(&target).unwrap().probe,
            crate::state::HostProbe::Reached
        );
    });
}

#[test]
fn command_rows_are_sanitized_bounded_and_keep_raw_separate_from_display() {
    let long = "x".repeat(COMMAND_RAW_ROW_CHARS + 20);
    let stdout = format!("\x1b[31mred\x1b[0m\n{long}\n{}", "row\n".repeat(600));
    let rows = command_rows(
        Ok(crate::platform::command::CommandOutput {
            stdout: stdout.into_bytes(),
            stderr: Vec::new(),
            status: Some(0),
            timed_out: false,
        }),
        None,
    );
    assert_eq!(rows.len(), COMMAND_MAX_ROWS);
    assert_eq!(rows[0].raw, "red");
    assert_eq!(rows[1].raw.chars().count(), COMMAND_RAW_ROW_CHARS);
    assert_eq!(
        rows[1].display.chars().count(),
        COMMAND_DISPLAY_ROW_CHARS + 1
    );
}

#[test]
fn command_errors_cover_timeout_nonzero_stderr_and_spawn_failure() {
    let timeout = command_rows(
        Ok(crate::platform::command::CommandOutput {
            stdout: b"ignored".to_vec(),
            stderr: Vec::new(),
            status: None,
            timed_out: true,
        }),
        None,
    );
    assert!(timeout[0].error && timeout[0].raw.contains("timed out"));

    let nonzero = command_rows(
        Ok(crate::platform::command::CommandOutput {
            stdout: Vec::new(),
            stderr: b"\x1b[31mbad\x1b[0m".to_vec(),
            status: Some(7),
            timed_out: false,
        }),
        None,
    );
    assert_eq!(nonzero[0].raw, "Error: bad");

    let spawn = command_rows(
        Err(std::io::Error::new(std::io::ErrorKind::NotFound, "missing")),
        None,
    );
    assert!(spawn[0].error && spawn[0].raw.contains("missing"));
}

#[test]
fn line_substitution_is_literal_and_send_only() {
    assert_eq!(
        resolve_row_action(
            &UserCommandAction::Send("open [{line}] {line}\n".to_string()),
            "$(touch /tmp/nope); 'quoted'"
        ),
        UserCommandAction::Send(
            "open [$(touch /tmp/nope); 'quoted'] $(touch /tmp/nope); 'quoted'\n".to_string()
        )
    );
    assert_eq!(
        resolve_row_action(&UserCommandAction::run("show fixed".to_string()), "ignored"),
        UserCommandAction::run("show fixed".to_string())
    );
}

/// Build a one-entry launcher tab and activate it, returning the spawn request it queued. An
/// in-flight attach (`hold_attach_open`) keeps the request in `pending_spawns` so the test can
/// assert the payload without starting a real ephemeral session.
fn activate_launcher(
    action: UserCommandAction,
    cwd: Option<&str>,
) -> crate::state::PendingPaneSpawn {
    let mut backend = settled_backend();
    let id = SidebarTabId::new("launch");
    backend.state_mut().config.sidebar.tabs = vec![SidebarTab::Launcher {
        name: id.clone(),
        label: "Launch".to_string(),
        env: Vec::new(),
        entries: vec![crate::config::SidebarLauncherEntry {
            label: "Entry".to_string(),
            group: None,
            action,
        }],
    }];
    backend.state_mut().sidebar.config_epoch = 1;
    if let Some(cwd) = cwd {
        let focused = backend.state().current().workspaces[0].panes[0].id;
        backend.state_mut().current_mut().workspaces[0].focused_pane = Some(focused);
        backend.state_mut().current_mut().focused_pane = Some(focused);
        backend.state_mut().current_mut().workspaces[0].panes[0]
            .terminal
            .cwd = Some(cwd.to_string());
    }
    backend.state_mut().current_mut().pending_spawns.clear();
    hold_attach_open(&mut backend);
    backend
        .dispatch(crate::Msg::SidebarLauncherActivate {
            config_epoch: 1,
            tab_id: id,
            entry_index: 0,
        })
        .expect("launcher click");
    backend
        .state()
        .current()
        .pending_spawns
        .last()
        .cloned()
        .expect("launcher click queues a spawn")
}

/// A launcher `run` opens where the focused pane is, not where the session server was started:
/// `cargo build` means "build the project I am looking at". It also holds the pane after the
/// command exits, so a build that fails in milliseconds leaves its errors on screen.
#[test]
fn launcher_run_inherits_the_focused_pane_cwd_and_holds_the_pane_open() {
    crate::test_support::on_large_stack(|| {
        let spawn = activate_launcher(
            UserCommandAction::run("cargo build"),
            Some("/home/x/work/rozi"),
        );
        assert_eq!(
            spawn
                .launch
                .as_ref()
                .and_then(crate::pane::launch::PaneLaunch::shell_command),
            Some("cargo build")
        );
        assert_eq!(spawn.cwd.as_deref(), Some("/home/x/work/rozi"));
        assert!(spawn.keep_open);
    });
}

/// The popup carries the same two properties. Its `keep_open` used to be dropped between the
/// identity and the wire request, so a popup running a fast command flashed and vanished.
#[test]
fn launcher_popup_inherits_cwd_and_keeps_its_identity_keep_open() {
    crate::test_support::on_large_stack(|| {
        let spawn = activate_launcher(UserCommandAction::popup("date"), Some("/home/x/notes"));
        assert_eq!(spawn.pane_id, crate::pane::id::POPUP_PANE_ID);
        assert_eq!(spawn.cwd.as_deref(), Some("/home/x/notes"));
        assert!(
            spawn.keep_open,
            "the wire request must agree with the pane identity"
        );

        let opt_out = activate_launcher(
            UserCommandAction::Popup {
                command: "fzf".to_string(),
                keep_open: false,
            },
            None,
        );
        assert!(!opt_out.keep_open);
    });
}

/// Headers are extra rows the click path never saw before: the rows have to
/// keep every entry index pointing at the entry the row actually shows, or a click under one header
/// runs an action from another section.
#[test]
fn grouped_launcher_rows_stay_inert_at_headers_and_keep_entry_indices_aligned() {
    crate::test_support::on_large_stack(|| {
        let backend = settled_backend();
        let id = SidebarTabId::new("agents");
        let entry = |label: &str, group: Option<&str>| crate::config::SidebarLauncherEntry {
            label: label.to_string(),
            group: group.map(str::to_string),
            action: UserCommandAction::run("true".to_string()),
        };
        let tab = SidebarTab::Launcher {
            name: id.clone(),
            label: "Agents".to_string(),
            env: Vec::new(),
            entries: vec![
                entry("Shell", None),
                entry("rozi", Some("claude")),
                entry("docs", Some("claude")),
                entry("rozi", Some("codex")),
            ],
        };
        let indices: Vec<Option<usize>> = backend
            .state()
            .sidebar_rows(&tab)
            .into_iter()
            .map(|item| match item.target {
                crate::state::RowTarget::Launcher { entry_index, .. } => Some(entry_index),
                _ => None,
            })
            .collect();
        // Ungrouped entry, then a header ahead of each section's first entry.
        assert_eq!(
            indices,
            vec![Some(0), None, Some(1), Some(2), None, Some(3)]
        );
    });
}

/// A `group_prefix` line labels the rows under it. It carries no command of its own, so it must not
/// be clickable even on a tab whose every other row is.
#[test]
fn group_prefix_lines_become_inert_headers_with_the_marker_stripped() {
    let rows = command_rows(
        Ok(crate::platform::command::CommandOutput {
            stdout: b"# claude\nrozi\n#\n# codex\ndocs".to_vec(),
            stderr: Vec::new(),
            status: Some(0),
            timed_out: false,
        }),
        Some("#"),
    );
    assert_eq!(
        rows.iter()
            .map(|row| (row.display.as_str(), row.header))
            .collect::<Vec<_>>(),
        // The bare marker labels nothing, so it drops out the way a blank line does.
        vec![
            ("claude", true),
            ("rozi", false),
            ("codex", true),
            ("docs", false),
        ]
    );
    assert!(rows.iter().all(|row| !row.error));

    crate::test_support::on_large_stack(move || {
        let mut backend = settled_backend();
        let id = SidebarTabId::new("rows");
        let tab = SidebarTab::Command {
            name: id.clone(),
            label: "Rows".to_string(),
            command: "printf x".to_string(),
            interval_secs: 30,
            on_click: Some(UserCommandAction::Send("{line}\n".to_string())),
            group_prefix: Some("#".to_string()),
            env: Vec::new(),
            format: crate::config::SidebarCommandFormat::Lines,
        };
        backend.state_mut().config.sidebar.tabs = vec![tab.clone()];
        let cwd = backend.state().sidebar.command_cwd.clone();
        backend.state_mut().sidebar.command_output.insert(
            id,
            SidebarCommandOutput {
                epoch: 1,
                tree: None,
                cwd,
                rows,
            },
        );
        let selectable: Vec<bool> = backend
            .state()
            .sidebar_rows(&tab)
            .iter()
            .map(crate::view::sidebar::SidebarRow::selectable)
            .collect();
        // A header over each of the two output rows.
        assert_eq!(selectable, vec![false, true, false, true]);
    });
}

#[test]
fn launcher_click_revalidates_config_epoch_tab_and_index() {
    crate::test_support::on_large_stack(|| {
        let mut backend = settled_backend();
        let id = SidebarTabId::new("launch");
        backend.state_mut().config.sidebar.tabs = vec![SidebarTab::Launcher {
            name: id.clone(),
            label: "Launch".to_string(),
            env: Vec::new(),
            entries: vec![crate::config::SidebarLauncherEntry {
                label: "Run".to_string(),
                group: None,
                action: UserCommandAction::run("printf safe".to_string()),
            }],
        }];
        backend.state_mut().sidebar.config_epoch = 4;
        let initial = backend.state().current().workspaces[0].panes.len();
        backend
            .dispatch(crate::Msg::SidebarLauncherActivate {
                config_epoch: 3,
                tab_id: id.clone(),
                entry_index: 0,
            })
            .expect("stale launcher click");
        backend
            .dispatch(crate::Msg::SidebarLauncherActivate {
                config_epoch: 4,
                tab_id: SidebarTabId::new("other"),
                entry_index: 0,
            })
            .expect("wrong tab click");
        assert_eq!(backend.state().current().workspaces[0].panes.len(), initial);
        backend
            .dispatch(crate::Msg::SidebarLauncherActivate {
                config_epoch: 4,
                tab_id: id,
                entry_index: 0,
            })
            .expect("current launcher click");
        assert_eq!(
            backend.state().current().workspaces[0].panes.len(),
            initial + 1
        );
    });
}

#[test]
fn command_click_rejects_stale_output_epoch_and_changed_raw_line() {
    crate::test_support::on_large_stack(|| {
        let mut backend = settled_backend();
        let id = SidebarTabId::new("rows");
        backend.state_mut().config.sidebar.tabs = vec![SidebarTab::Command {
            name: id.clone(),
            label: "Rows".to_string(),
            command: "printf row".to_string(),
            interval_secs: 30,
            on_click: Some(UserCommandAction::run("printf fixed".to_string())),
            group_prefix: None,
            env: Vec::new(),
            format: crate::config::SidebarCommandFormat::Lines,
        }];
        backend.state_mut().sidebar.config_epoch = 2;
        // Cached output only counts while it still describes where the focused pane is.
        let cwd = backend.state().sidebar.command_cwd.clone();
        backend.state_mut().sidebar.command_output.insert(
            id.clone(),
            SidebarCommandOutput {
                epoch: 9,
                tree: None,
                cwd,
                rows: vec![row("safe")],
            },
        );
        let initial = backend.state().current().workspaces[0].panes.len();
        for (output_epoch, line) in [(8, "safe"), (9, "changed")] {
            backend
                .dispatch(crate::Msg::SidebarCommandRowActivate {
                    config_epoch: 2,
                    tab_id: id.clone(),
                    output_epoch,
                    line: line.to_string(),
                })
                .expect("stale row click");
        }
        assert_eq!(backend.state().current().workspaces[0].panes.len(), initial);
        backend
            .dispatch(crate::Msg::SidebarCommandRowActivate {
                config_epoch: 2,
                tab_id: id,
                output_epoch: 9,
                line: "safe".to_string(),
            })
            .expect("current row click");
        assert_eq!(
            backend.state().current().workspaces[0].panes.len(),
            initial + 1
        );
    });
}

#[test]
fn stale_command_result_clears_only_its_run_and_cannot_replace_output() {
    crate::test_support::on_large_stack(|| {
        let mut backend = settled_backend();
        let id = SidebarTabId::new("rows");
        {
            let state = backend.state_mut();
            state.sidebar.shown = [true, false];
            state.sidebar.panels[0].active_tab = Some(id.clone());
            state.sidebar.command_epoch = 8;
            state.sidebar.command_in_flight.insert(id.clone(), 7);
            state.sidebar.command_output.insert(
                id.clone(),
                SidebarCommandOutput {
                    epoch: 3,
                    tree: None,
                    cwd: None,
                    rows: vec![row("current")],
                },
            );
        }
        backend
            .dispatch(crate::Msg::SidebarCommandOutput {
                epoch: 7,
                tree: None,
                tab_id: id.clone(),
                rows: vec![row("stale")],
            })
            .expect("stale command result");
        assert!(!backend.state().sidebar.command_in_flight.contains_key(&id));
        assert_eq!(
            backend.state().sidebar.command_output[&id].rows,
            vec![row("current")]
        );
    });
}

#[test]
fn polling_rejects_hidden_inactive_stale_and_overlapping_runs() {
    crate::test_support::on_large_stack(|| {
        let mut backend = settled_backend();
        let id = SidebarTabId::new("rows");
        {
            let state = backend.state_mut();
            state.config.sidebar.tabs = vec![SidebarTab::Command {
                name: id.clone(),
                label: "Rows".to_string(),
                command: "sleep 1".to_string(),
                interval_secs: 5,
                on_click: None,
                group_prefix: None,
                env: Vec::new(),
                format: crate::config::SidebarCommandFormat::Lines,
            }];
            state.sidebar.panels[0].active_tab = Some(id.clone());
            state.sidebar.command_epoch = 6;
        }
        for (visible, epoch, active) in [(false, 6, "rows"), (true, 5, "rows"), (true, 6, "other")]
        {
            backend.state_mut().sidebar.shown = [visible, false];
            backend.state_mut().sidebar.panels[0].active_tab = Some(SidebarTabId::new(active));
            backend
                .dispatch(crate::Msg::SidebarCommandPoll {
                    epoch,
                    tab_id: id.clone(),
                })
                .expect("guarded poll");
            assert!(!backend.state().sidebar.command_in_flight.contains_key(&id));
        }

        let state = backend.state_mut();
        state.sidebar.shown = [true, false];
        state.sidebar.panels[0].active_tab = Some(id.clone());
        state.sidebar.command_in_flight.insert(id.clone(), 5);
        backend
            .dispatch(crate::Msg::SidebarCommandPoll {
                epoch: 6,
                tab_id: id.clone(),
            })
            .expect("overlap guard");
        assert_eq!(backend.state().sidebar.command_in_flight.get(&id), Some(&5));
        backend.state_mut().sidebar.hide_all();
    });
}

#[test]
fn sessions_and_command_panels_refresh_together() {
    crate::test_support::on_large_stack(|| {
        // The command panel starts through the command link, so it has to be wired first.
        let mut backend = settled_backend();
        let command_id = SidebarTabId::new("rows");
        {
            let state = backend.state_mut();
            state.sidebar.shown = [true, false];
            state.config.sidebar.tabs = vec![
                SidebarTab::Sessions,
                SidebarTab::Panes,
                SidebarTab::Command {
                    name: command_id.clone(),
                    label: "Rows".to_string(),
                    command: "echo command-panel".to_string(),
                    interval_secs: 5,
                    on_click: None,
                    group_prefix: None,
                    env: Vec::new(),
                    format: crate::config::SidebarCommandFormat::Lines,
                },
            ];
            state.sidebar.panels = vec![
                crate::state::SidebarPanelState {
                    tabs: vec![SidebarTabId::new("sessions")],
                    active_tab: Some(SidebarTabId::new("sessions")),
                    ..Default::default()
                },
                crate::state::SidebarPanelState {
                    home: 1,
                    tabs: vec![SidebarTabId::new("panes"), command_id.clone()],
                    active_tab: Some(SidebarTabId::new("panes")),
                    ..Default::default()
                },
            ];
        }

        backend
            .dispatch(crate::Msg::SidebarTabSelected { panel: 1, index: 1 })
            .expect("select command beside sessions");
        assert!(
            backend
                .state()
                .sidebar
                .command_in_flight
                .contains_key(&command_id)
                || backend
                    .state()
                    .sidebar
                    .command_output
                    .contains_key(&command_id),
            "the command panel must start even while Sessions is visible"
        );
        backend.state_mut().sidebar.hide_all();
    });
}

/// An attached session with `tabs` in the first sidebar panel, rendered, with the sidebar holding
/// the keyboard. Animations are off so the sidebar is on screen at its full width from the start.
fn focused_sidebar_backend(tabs: Vec<SidebarTab>) -> TestBackend<AppRoot> {
    let mut backend = settled_backend();
    backend.set_viewport(Rect {
        x: 0,
        y: 0,
        w: 100,
        h: 12,
    });
    let state = backend.state_mut();
    let session = state.current_mut();
    session.session_name = Some("dev".into());
    session.session_attached = true;
    session.connection = crate::state::ConnectionState::Connected;
    session.pending_session_attach = None;
    state.config.animations.enabled = false;
    state.sidebar.shown = [true, false];
    state.sidebar.panels[0].tabs = tabs.iter().map(SidebarTab::id).collect();
    state.sidebar.panels[0].active_tab = tabs.first().map(SidebarTab::id);
    state.config.sidebar.tabs = tabs;
    backend.render();
    backend
        .dispatch(crate::Msg::RunAction(crate::input::Action::FocusSidebar))
        .expect("focus the sidebar");
    backend.render();
    assert!(backend.state().sidebar.focused);
    backend
}

#[test]
fn sidebar_context_menu_hides_and_recovers_the_clicked_inactive_tab() {
    use crate::ops::context_menu::ContextMenuMsg;
    use crate::state::ContextMenuTarget;
    use tui_lipan::core::event::{MouseButton, MouseEvent, MouseKind};

    crate::test_support::on_large_stack(|| {
        let _config = crate::test_support::lock_config_file();
        let mut backend = focused_sidebar_backend(vec![SidebarTab::activity(), SidebarTab::Panes]);
        let activity = SidebarTab::activity().id();
        let panes = SidebarTab::Panes.id();
        let lines = backend.capture_frame().to_fixed_grid_lines();
        let (y, line) = lines
            .iter()
            .enumerate()
            .find(|(_, line)| line.contains("Activity") && line.contains("Panes"))
            .expect("sidebar tab strip");
        let (before, _) = line.split_once("Panes").expect("Panes tab");
        let x = before.chars().count() as u16;
        let right_click = |backend: &mut TestBackend<AppRoot>, x| {
            for kind in [
                MouseKind::Down(MouseButton::Right),
                MouseKind::Up(MouseButton::Right),
            ] {
                backend
                    .send_mouse(MouseEvent {
                        x,
                        y: y as u16,
                        kind,
                        mods: KeyMods::NONE,
                    })
                    .expect("right-click sidebar");
            }
        };

        right_click(&mut backend, x);
        assert_eq!(backend.state().sidebar.active_tab(), Some(&activity));
        assert_eq!(
            backend
                .state()
                .context_menu
                .as_ref()
                .map(|menu| &menu.target),
            Some(&ContextMenuTarget::SidebarTab(panes.clone()))
        );
        backend
            .dispatch(crate::Msg::ContextMenu(ContextMenuMsg::Activate(
                "hide-tab".into(),
            )))
            .expect("hide inactive tab");
        assert!(!backend.state().sidebar.panels[0].tabs.contains(&panes));

        right_click(&mut backend, x);
        assert!(matches!(
            backend
                .state()
                .context_menu
                .as_ref()
                .map(|menu| &menu.target),
            Some(ContextMenuTarget::SidebarPanel(_, _))
        ));
        backend
            .dispatch(crate::Msg::ContextMenu(ContextMenuMsg::Activate(
                "show:panes".into(),
            )))
            .expect("show hidden tab");
        assert!(backend.state().sidebar.panels[0].tabs.contains(&panes));
        assert_eq!(backend.state().sidebar.active_tab(), Some(&activity));
    });
}

#[test]
fn sidebar_context_menu_moves_an_inactive_tab_and_follows_it_with_focus() {
    use crate::config::SidebarPosition::Left;
    use crate::ops::context_menu::ContextMenuMsg;

    crate::test_support::on_large_stack(|| {
        let _config = crate::test_support::lock_config_file();
        for existing_panel in [false, true] {
            let mut tabs = vec![SidebarTab::activity(), SidebarTab::Panes];
            if existing_panel {
                tabs.push(SidebarTab::Sessions);
            }
            let mut backend = focused_sidebar_backend(tabs);
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 100,
                h: 30,
            });
            let panes = SidebarTab::Panes.id();
            {
                let state = backend.state_mut();
                let layout = &mut state.config.sidebar.layout;
                layout.left.panels.truncate(1);
                if existing_panel {
                    layout.place("sessions", Left, 1);
                }
                state.sidebar.apply_configured_panels(&state.config.sidebar);
            }
            backend.render();
            assert_eq!(
                backend.state().sidebar.active_tab(),
                Some(&SidebarTab::activity().id())
            );

            backend
                .dispatch(crate::Msg::ContextMenu(ContextMenuMsg::SidebarTab(
                    panes.clone(),
                    (12, 0),
                )))
                .expect("open tab menu");
            // Move to → Left sidebar → first enabled destination.
            for key in [
                KeyCode::Down,
                KeyCode::Right,
                KeyCode::Right,
                KeyCode::Enter,
            ] {
                send_sidebar_key(&mut backend, key, KeyMods::NONE);
            }
            assert_eq!(
                backend
                    .state()
                    .config
                    .sidebar
                    .layout
                    .location(panes.as_str()),
                Some((Left, 1))
            );
            assert_eq!(backend.state().sidebar.active_tab(), Some(&panes));
            assert!(
                backend
                    .focused_key()
                    .is_some_and(|key| key.as_ref() == "rozi-sidebar-body-left-1"),
                "existing_panel={existing_panel}, focus={:?}",
                backend.focused_key()
            );
        }
    });
}

fn send_sidebar_key(backend: &mut TestBackend<AppRoot>, code: KeyCode, mods: KeyMods) {
    backend
        .send_key(KeyEvent::new(code, mods))
        .expect("send sidebar key");
    backend.render();
}

#[test]
fn launchers_tab_starts_the_selected_host_command_and_respects_availability() {
    use crate::control::{ControlResponse, LaunchableAgent, LaunchableAgentList};
    use crate::state::AttachedReply;
    crate::test_support::on_large_stack(|| {
        let mut backend = focused_sidebar_backend(vec![SidebarTab::Panes, SidebarTab::Launchers]);
        let (client, _outbound) = crate::session::client::SessionClient::test_channel();
        backend.state_mut().current_mut().session_client = Some(client);
        send_sidebar_key(&mut backend, KeyCode::Tab, KeyMods::NONE);
        let epoch = backend.state().runtime_epoch;
        let request_id = backend
            .state()
            .pending_attached_controls
            .iter()
            .find(|(_, request)| matches!(request.reply, AttachedReply::LaunchableAgents))
            .map(|(&id, _)| id)
            .unwrap();
        let command = "printf '%s' 'hello world'";
        backend
            .dispatch(crate::Msg::SessionAttachedControlResult {
                epoch,
                request_id,
                response: ControlResponse::ok(LaunchableAgentList {
                    agents: vec![
                        LaunchableAgent {
                            id: "codex".into(),
                            label: "Codex".into(),
                            argv: Some(vec!["codex".into()]),
                            command: None,
                        },
                        LaunchableAgent {
                            id: "custom:Demo".into(),
                            label: "Demo".into(),
                            argv: None,
                            command: Some(command.into()),
                        },
                    ],
                }),
            })
            .unwrap();
        backend.render();
        send_sidebar_key(&mut backend, KeyCode::Down, KeyMods::NONE);
        send_sidebar_key(&mut backend, KeyCode::Enter, KeyMods::NONE);
        let panes = &backend.state().active_workspace_ref().panes;
        let launch = panes
            .iter()
            .find_map(|p| p.identity.launch.as_ref())
            .unwrap();
        assert_eq!(launch.shell_command(), Some(command));
        backend.state_mut().scratch_visible = true;
        assert!(
            backend
                .state()
                .sidebar_rows(&SidebarTab::Launchers)
                .is_empty()
        );
    });
}

/// Looking at a finished command in another workspace must not acknowledge it, resize
/// its terminal, or leave keyboard navigation in a different workspace or sidebar row.
#[test]
fn previewing_a_pane_keeps_the_sidebar_and_unread_output() {
    crate::test_support::on_large_stack(|| {
        let mut backend = focused_sidebar_backend(vec![SidebarTab::Panes]);
        let mut pane = Pane::new(77, 100, FloatRect::default());
        pane.opening = false;
        pane.terminal.process_server_output(b"test run complete");
        pane.terminal.command_unseen = true;
        let size = (pane.terminal.cols, pane.terminal.rows);
        backend.state_mut().current_mut().workspaces[1]
            .panes
            .push(pane);
        backend.render();
        let index = backend
            .state()
            .sidebar_rows(&SidebarTab::Panes)
            .iter()
            .position(|row| row.target == crate::state::RowTarget::Pane(77))
            .unwrap();
        backend
            .dispatch(crate::Msg::SidebarRowSelected { panel: 0, index })
            .unwrap();
        backend.render();
        let focus = backend.focused_key().cloned();
        let focused_pane = backend.state().focused_pane();
        send_sidebar_key(&mut backend, KeyCode::Char(' '), KeyMods::CTRL);
        let frame = backend.capture_frame().to_fixed_grid_lines().join("\n");
        assert!(frame.contains("test run complete"), "{frame}");
        assert!(backend.state().pane_is_rendered(77));
        send_sidebar_key(&mut backend, KeyCode::Esc, KeyMods::NONE);
        assert!(backend.state().pane_preview.is_none());
        assert_eq!(backend.focused_key(), focus.as_ref());
        let state = backend.state();
        assert_eq!(state.sidebar.panels[0].cursor, index);
        assert_eq!(state.focused_pane(), focused_pane);
        assert_eq!(state.current().active_workspace, 0);
        let pane = &state.current().workspaces[1].panes[0];
        assert!(pane.terminal.command_unseen);
        assert_eq!(size, (pane.terminal.cols, pane.terminal.rows));
    });
}

/// Sidebar tabs with nothing to show still have to hold the keyboard. In an empty workspace the
/// file tree has no root and Worktrees has no repository, and cycling between them used to drop
/// SIDEBAR mode because the tree's placeholder was not a focus target.
#[test]
fn cycling_tabs_in_an_empty_workspace_keeps_the_sidebar_focused() {
    crate::test_support::on_large_stack(|| {
        let files = SidebarTab::Tree {
            view: crate::config::SidebarTreeView::Files,
            config: crate::config::SidebarTreeConfig::for_view(
                crate::config::SidebarTreeView::Files,
            ),
        };
        let mut backend =
            focused_sidebar_backend(vec![SidebarTab::Worktrees, files, SidebarTab::activity()]);
        let workspace = backend.state_mut().active_workspace_mut();
        workspace.panes.clear();
        workspace.focused_pane = None;
        backend.render();

        for step in 0..4 {
            send_sidebar_key(&mut backend, KeyCode::Tab, KeyMods::NONE);
            let frame = backend.capture_frame().to_fixed_grid_lines().join("\n");
            assert!(
                backend.state().sidebar.focused,
                "step {step} left SIDEBAR mode on {:?}:\n{frame}",
                backend.state().sidebar.panels[0].active_tab
            );
        }
    });
}

/// Every modified arrow in the sidebar has an `hjkl` twin. Shifted letters arrive uppercase with
/// `shift` set; Alt directions use the same spatial arrangement as the arrows.
#[test]
fn modified_vim_keys_mirror_the_modified_arrows() {
    crate::test_support::on_large_stack(|| {
        let _config = crate::test_support::lock_config_file();
        let mut backend = focused_sidebar_backend(vec![
            SidebarTab::activity(),
            SidebarTab::Panes,
            SidebarTab::Worktrees,
        ]);
        assert_eq!(backend.state().sidebar.panels.len(), 2, "two panels");
        let alt = KeyMods {
            alt: true,
            ..KeyMods::NONE
        };

        let width = backend.state().config.sidebar.layout.left.width;
        send_sidebar_key(&mut backend, KeyCode::Char('L'), KeyMods::SHIFT);
        assert_eq!(
            backend.state().config.sidebar.layout.left.width,
            width + 2,
            "Shift+l widens"
        );
        send_sidebar_key(&mut backend, KeyCode::Char('H'), KeyMods::SHIFT);
        assert_eq!(
            backend.state().config.sidebar.layout.left.width,
            width,
            "Shift+h narrows"
        );

        let ratio = backend.state().config.sidebar.layout.left.panels[0].weight;
        send_sidebar_key(&mut backend, KeyCode::Char('J'), KeyMods::SHIFT);
        assert!(
            backend.state().config.sidebar.layout.left.panels[0].weight > ratio,
            "Shift+j moves the split down"
        );
        send_sidebar_key(&mut backend, KeyCode::Char('K'), KeyMods::SHIFT);
        assert!(
            (backend.state().config.sidebar.layout.left.panels[0].weight - ratio).abs() < 0.001,
            "Shift+k moves it back"
        );

        send_sidebar_key(&mut backend, KeyCode::Char('j'), KeyMods::CTRL);
        assert_eq!(
            backend.state().sidebar.active_panel_index(),
            1,
            "Ctrl+j focuses the lower panel"
        );
        send_sidebar_key(&mut backend, KeyCode::Char('k'), KeyMods::CTRL);
        assert_eq!(
            backend.state().sidebar.active_panel_index(),
            0,
            "Ctrl+k focuses the upper panel"
        );

        let activity = SidebarTab::activity().id();
        send_sidebar_key(&mut backend, KeyCode::Char('l'), alt);
        assert_eq!(
            backend.state().sidebar.panels[0].tabs.get(1),
            Some(&activity),
            "Alt+l reorders right"
        );
        send_sidebar_key(&mut backend, KeyCode::Char('h'), alt);
        assert_eq!(
            backend.state().sidebar.panels[0].tabs.first(),
            Some(&activity),
            "Alt+h reorders left"
        );

        send_sidebar_key(&mut backend, KeyCode::Char('j'), alt);
        assert_eq!(backend.state().sidebar.active_panel_index(), 1);
        assert!(
            backend.state().sidebar.panels[1].tabs.contains(&activity),
            "Alt+j moves the tab to the lower panel"
        );
        assert!(backend.state().sidebar.focused);
    });
}

/// `G` is Shift+g, and the shifted-key branch must not swallow it before it reaches the cursor.
#[test]
fn shift_g_still_jumps_to_the_last_row() {
    crate::test_support::on_large_stack(|| {
        let mut backend = focused_sidebar_backend(vec![SidebarTab::Panes]);
        let rect = backend.state().current().workspaces[0].panes[0].floating_rect;
        for id in [2, 3] {
            backend.state_mut().current_mut().workspaces[0]
                .panes
                .push(Pane::new(id, 100, rect));
        }
        backend.render();

        send_sidebar_key(&mut backend, KeyCode::End, KeyMods::NONE);
        let last = backend.state().sidebar.panels[0].cursor;
        send_sidebar_key(&mut backend, KeyCode::Home, KeyMods::NONE);
        let first = backend.state().sidebar.panels[0].cursor;
        assert_ne!(first, last, "the list needs more than one row");

        send_sidebar_key(&mut backend, KeyCode::Char('G'), KeyMods::SHIFT);
        assert_eq!(backend.state().sidebar.panels[0].cursor, last);
        assert!(backend.state().sidebar.focused);
    });
}

#[test]
fn a_mounted_remote_tree_delivers_its_outstanding_request_after_a_layout_change() {
    crate::test_support::on_large_stack(|| {
        use crate::session::client::{ClientOutbound, SessionClient};
        use crate::session::protocol::{ClientMessage, WireDirEntry};
        let mut backend = settled_backend();
        let (client, outbound) = SessionClient::test_channel();
        show_files_tab(&mut backend);
        {
            let state = backend.state_mut();
            state.config.animations.enabled = false;
            state.sidebar.shown = [true, false];
            for panel in state.sidebar.panels.iter_mut().skip(1) {
                panel.tabs.clear();
                panel.active_tab = None;
            }
            state.current_mut().remote_host = Some("tree-host".into());
            state.current_mut().session_client = Some(client);
            let pane = state.current().workspaces[0].panes[0].id;
            state.current_mut().focused_pane = Some(pane);
            state.current_mut().workspaces[0].focused_pane = Some(pane);
            state.current_mut().workspaces[0].panes[0].terminal.cwd = Some("/remote/repo".into());
        }
        // Synchronize the source before mounting the provided tree, without draining callbacks.
        backend
            .update_level(crate::Msg::SidebarPointerMoved(0))
            .unwrap();
        backend.render();
        let epoch = backend.state().sidebar.layout_epoch;
        assert!(backend.state().sidebar.tree_pending.is_empty());
        assert!(outbound.try_iter().all(|message| !matches!(
            message,
            ClientOutbound::Control(ClientMessage::ListDirectory { .. })
        )));
        let tree_key = "rozi-sidebar-body-left-0-files-/remote/repo-tree".into();
        assert!(
            backend.focus_key(&tree_key),
            "the original tree is mounted: {}",
            backend.capture_ui_snapshot().to_markdown()
        );
        let mounted = backend.focused();
        // Process the dock command before the directory callback already queued by FileTree.
        backend
            .update_level(crate::Msg::RunAction(
                crate::input::Action::ToggleRightSidebar,
            ))
            .unwrap();
        backend.render();
        assert_ne!(backend.state().sidebar.layout_epoch, epoch);
        assert_eq!(backend.focused(), mounted, "the tree was not remounted");
        backend.pump().unwrap();
        let requests: Vec<_> = outbound
            .try_iter()
            .filter_map(|message| match message {
                ClientOutbound::Control(ClientMessage::ListDirectory { path, .. }) => Some(path),
                _ => None,
            })
            .collect();
        assert_eq!(requests, ["/remote/repo"]);
        assert!(
            backend
                .state()
                .sidebar
                .tree_pending
                .contains("/remote/repo")
        );
        backend
            .dispatch(crate::Msg::SessionDirectoryListing {
                epoch: backend.state().runtime_epoch,
                path: "/remote/repo".into(),
                entries: vec![WireDirEntry {
                    name: "loaded.rs".into(),
                    is_dir: false,
                    is_symlink: false,
                    symlink_target: None,
                    ignored: false,
                    git_staged: None,
                    git_unstaged: None,
                }],
                error: None,
            })
            .unwrap();
        assert!(
            backend
                .capture_frame()
                .to_fixed_grid_lines()
                .iter()
                .any(|line| line.contains("loaded.rs"))
        );
        assert!(
            !backend
                .state()
                .sidebar
                .tree_pending
                .contains("/remote/repo")
        );
    });
}

fn listed_directories(
    outbound: &std::sync::mpsc::Receiver<crate::session::client::ClientOutbound>,
) -> Vec<String> {
    use crate::session::client::ClientOutbound;
    use crate::session::protocol::ClientMessage;
    outbound
        .try_iter()
        .filter_map(|message| match message {
            ClientOutbound::Control(ClientMessage::ListDirectory { path, .. }) => Some(path),
            _ => None,
        })
        .collect()
}

fn frame_shows(backend: &mut tui_lipan::TestBackend<AppRoot>, text: &str) -> bool {
    backend
        .capture_frame()
        .to_fixed_grid_lines()
        .iter()
        .any(|line| line.contains(text))
}

/// Run the per-message sync, then draw and drain what the tree asks for.
fn sync_tree_frame(backend: &mut tui_lipan::TestBackend<AppRoot>) {
    backend
        .update_level(crate::Msg::SidebarPointerMoved(0))
        .unwrap();
    backend.render();
    backend.pump().unwrap();
}

/// A connected remote session showing the Files tab rooted at `/remote/repo`, which lists `file`.
fn remote_tree_showing(
    file: &str,
) -> (
    tui_lipan::TestBackend<AppRoot>,
    std::sync::mpsc::Receiver<crate::session::client::ClientOutbound>,
) {
    use crate::session::client::SessionClient;
    use crate::session::protocol::WireDirEntry;
    let mut backend = settled_backend();
    let (client, outbound) = SessionClient::test_channel();
    show_files_tab(&mut backend);
    {
        let state = backend.state_mut();
        state.config.animations.enabled = false;
        state.sidebar.shown = [true, false];
        state.current_mut().remote_host = Some("tree-host".into());
        state.current_mut().session_client = Some(client);
        let pane = state.current().workspaces[0].panes[0].id;
        state.current_mut().focused_pane = Some(pane);
        state.current_mut().workspaces[0].focused_pane = Some(pane);
        state.current_mut().workspaces[0].panes[0].terminal.cwd = Some("/remote/repo".into());
    }
    sync_tree_frame(&mut backend);
    assert_eq!(listed_directories(&outbound), ["/remote/repo"]);
    backend
        .dispatch(crate::Msg::SessionDirectoryListing {
            epoch: backend.state().runtime_epoch,
            path: "/remote/repo".into(),
            entries: vec![WireDirEntry {
                name: file.into(),
                is_dir: false,
                is_symlink: false,
                symlink_target: None,
                ignored: false,
                git_staged: None,
                git_unstaged: None,
            }],
            error: None,
        })
        .unwrap();
    assert!(frame_shows(&mut backend, file));
    (backend, outbound)
}

#[test]
fn nested_ssh_keeps_the_remote_tree_on_the_session_host() {
    crate::test_support::on_large_stack(|| {
        let (mut backend, outbound) = remote_tree_showing("loaded.rs");
        let pane = &mut backend.state_mut().current_mut().workspaces[0].panes[0];
        pane.identity.cwd = Some("/launch".into());
        pane.terminal.cwd = Some("/other/repo".into());
        pane.terminal.cwd_host = Some("other".into());
        pane.terminal.project_root = Some("/other".into());
        sync_tree_frame(&mut backend);
        assert_eq!(listed_directories(&outbound), ["/launch"]);
        assert_eq!(backend.state().sidebar.tree_repo, None);
        assert_eq!(
            crate::pane::lifecycle::session_spawn_cwd(backend.state()).as_deref(),
            Some("/launch")
        );
    });
}

#[test]
fn remote_changes_follow_the_repository_even_when_only_the_root_changes() {
    use crate::config::SidebarTreeRoot;
    use crate::session::protocol::{WireChange, WireChangeState};
    crate::test_support::on_large_stack(|| {
        let (mut backend, _outbound) = remote_tree_showing("loaded.rs");
        backend.state_mut().current_mut().workspaces[0].panes[0]
            .terminal
            .project_root = Some("/remote".into());
        sync_tree_frame(&mut backend);
        let sidebar = &backend.state().sidebar;
        assert_eq!(sidebar.tree_root(SidebarTreeRoot::Repo), Some("/remote"));
        assert_eq!(
            sidebar.tree_root(SidebarTreeRoot::Cwd),
            Some("/remote/repo")
        );
        assert!(frame_shows(&mut backend, "loaded.rs"));
        backend
            .dispatch(crate::Msg::SessionChangeListing {
                epoch: backend.state().runtime_epoch,
                root: "/remote".into(),
                changes: ["other.rs", "repo/loaded.rs"]
                    .map(|path| WireChange {
                        path: path.into(),
                        state: WireChangeState::Modified,
                        staged: false,
                    })
                    .into(),
                error: None,
            })
            .unwrap();
        let changes = &backend.state().sidebar.tree_changes;
        assert_eq!(&*changes[0].path, "/remote/other.rs");
        assert_eq!(&*changes[1].path, "/remote/repo/loaded.rs");
    });
}

#[test]
fn remote_untracked_directory_is_a_directory_in_the_git_tree() {
    use crate::session::protocol::{WireChange, WireChangeState};
    crate::test_support::on_large_stack(|| {
        let (mut backend, _outbound) = remote_tree_showing("loaded.rs");
        backend
            .dispatch(crate::Msg::SessionChangeListing {
                epoch: backend.state().runtime_epoch,
                root: "/remote/repo".into(),
                changes: vec![WireChange {
                    path: "folder/".into(),
                    state: WireChangeState::Untracked,
                    staged: true,
                }],
                error: None,
            })
            .unwrap();
        assert_eq!(
            backend.state().sidebar.tree_changes[0].kind,
            Some(tui_lipan::FileKind::Directory)
        );
    });
}

#[test]
fn remote_tree_run_refuses_to_open_a_local_scratch_pane() {
    crate::test_support::on_large_stack(|| {
        let (mut backend, _outbound) = remote_tree_showing("loaded.rs");
        let state = backend.state_mut();
        let SidebarTab::Tree { config, .. } = &mut state.config.sidebar.tabs[0] else {
            unreachable!()
        };
        config.on_click = Some(UserCommandAction::run("editor"));
        state.current_mut().session_attached = true;
        state
            .scratch
            .panes
            .push(Pane::new_local(101, 100, FloatRect::default()));
        crate::layout::tiling::append_tiled_window(&mut state.scratch, 101);
        state.scratch.focused_pane = Some(101);
        state.scratch_visible = true;
        backend
            .dispatch(crate::Msg::SidebarTreeActivate {
                config_epoch: backend.state().sidebar.config_epoch,
                tab_id: SidebarTabId::new("files"),
                path: "/remote/repo/loaded.rs".into(),
                is_dir: false,
            })
            .unwrap();
        assert_eq!(backend.state().scratch.panes.len(), 1);
        assert!(frame_shows(&mut backend, "Close the scratchpad"));
    });
}

#[test]
fn sidebar_roots_follow_the_scratchpad_only_for_local_sessions() {
    crate::test_support::on_large_stack(|| {
        let (mut backend, outbound) = remote_tree_showing("loaded.rs");
        let dir = tempfile::tempdir().unwrap();
        let here = dir.path().to_str().unwrap();
        let mut scratch = Pane::new_local(101, 100, FloatRect::default());
        scratch.terminal.cwd = Some(here.into());
        let state = backend.state_mut();
        state.scratch.panes.push(scratch);
        crate::layout::tiling::append_tiled_window(&mut state.scratch, 101);
        state.scratch.focused_pane = Some(101);
        state.scratch_visible = true;
        sync_tree_frame(&mut backend);

        assert_eq!(listed_directories(&outbound), Vec::<String>::new());
        let sidebar = &backend.state().sidebar;
        assert_eq!(sidebar.tree_cwd.as_deref(), Some("/remote/repo"));
        assert_eq!(sidebar.command_cwd.as_deref(), Some("/remote/repo"));

        backend.state_mut().current_mut().remote_host = None;
        sync_tree_frame(&mut backend);
        let sidebar = &backend.state().sidebar;
        assert_eq!(sidebar.tree_cwd.as_deref(), Some(here));
        assert_eq!(sidebar.command_cwd.as_deref(), Some(here));
    });
}

/// A remote link that drops and reconnects leaves the tree waiting on requests the dead transport
/// never answered. Reconnecting must refetch it through the new client instead of leaving the tree
/// loading until the user moves to another pane.
#[test]
fn a_remote_tree_refetches_through_the_client_that_reconnects() {
    crate::test_support::on_large_stack(|| {
        let (mut backend, _) = remote_tree_showing("loaded.rs");

        // The link drops and the reconnect starts under a new epoch, with no client yet. The
        // session stays on screen, so its view revision does not move.
        {
            let state = backend.state_mut();
            state.current_mut().mark_disconnected();
            state.runtime_epoch = state.mint_attachment_id();
            state.current_mut().epoch = state.runtime_epoch;
        }
        sync_tree_frame(&mut backend);
        assert!(
            frame_shows(&mut backend, "loaded.rs"),
            "the last listing stays on screen while the link is down"
        );

        let (client, outbound) = crate::session::client::SessionClient::test_channel();
        backend.state_mut().current_mut().session_client = Some(client);
        sync_tree_frame(&mut backend);
        assert_eq!(listed_directories(&outbound), ["/remote/repo"]);
    });
}

/// Switching to another remote session whose link is already down must not keep the tree of the
/// session left behind, even where both report the same directory, and must still load its own
/// tree once it reconnects.
#[test]
fn a_remote_session_switched_to_offline_never_shows_the_previous_sessions_tree() {
    crate::test_support::on_large_stack(|| {
        let (mut backend, _) = remote_tree_showing("loaded-from-a.rs");

        // What switching to a parked session whose link dropped leaves behind: a new epoch and
        // session view, and no client while its reconnect runs. Its pane reports the same path.
        {
            let state = backend.state_mut();
            state.current_mut().mark_disconnected();
            state.runtime_epoch = state.mint_attachment_id();
            state.current_mut().epoch = state.runtime_epoch;
            state.session_view_revision += 1;
        }
        sync_tree_frame(&mut backend);
        assert!(
            !frame_shows(&mut backend, "loaded-from-a.rs"),
            "{}",
            backend.capture_ui_snapshot().to_markdown()
        );
        // Later messages while still offline leave the cleared tree alone.
        let token = backend.state().sidebar.tree_entry_refresh_token;
        sync_tree_frame(&mut backend);
        assert_eq!(backend.state().sidebar.tree_entry_refresh_token, token);

        let (client, outbound) = crate::session::client::SessionClient::test_channel();
        backend.state_mut().current_mut().session_client = Some(client);
        sync_tree_frame(&mut backend);
        assert_eq!(listed_directories(&outbound), ["/remote/repo"]);
        assert!(!frame_shows(&mut backend, "loaded-from-a.rs"));
    });
}

#[test]
fn remote_directory_requests_reject_old_sessions_but_survive_configuration_changes() {
    crate::test_support::on_large_stack(|| {
        use crate::session::client::{ClientOutbound, SessionClient};
        use crate::session::protocol::ClientMessage;
        let mut backend = settled_backend();
        let (client, outbound) = SessionClient::test_channel();
        backend.state_mut().current_mut().remote_host = Some("tree-host".into());
        backend.state_mut().current_mut().session_client = Some(client);
        let epoch = backend.state().runtime_epoch;
        backend
            .dispatch(crate::Msg::SidebarTreeEntryRequest {
                epoch: epoch.wrapping_add(1),
                path: "/stale".into(),
            })
            .unwrap();
        assert!(!backend.state().sidebar.tree_pending.contains("/stale"));
        assert!(outbound.try_iter().all(|message| !matches!(
            message,
            ClientOutbound::Control(ClientMessage::ListDirectory { .. })
        )));
        backend.state_mut().sidebar.config_epoch += 1;
        for _ in 0..2 {
            backend
                .dispatch(crate::Msg::SidebarTreeEntryRequest {
                    epoch,
                    path: "/current".into(),
                })
                .unwrap();
        }
        let paths: Vec<_> = outbound
            .try_iter()
            .filter_map(|message| match message {
                ClientOutbound::Control(ClientMessage::ListDirectory { path, .. }) => Some(path),
                _ => None,
            })
            .collect();
        assert_eq!(paths, ["/current"], "valid requests remain deduplicated");
    });
}

fn monitored_agent(
    session: &str,
    pane: crate::pane::id::PaneId,
    state: &str,
) -> crate::session::protocol::AgentSummary {
    crate::session::protocol::AgentSummary {
        reference: crate::session::protocol::AgentRef::for_test(pane, 0, None),
        session: session.into(),
        agent: "codex".into(),
        label: "Codex".into(),
        state: crate::session::protocol::AgentState::from_status(state),
        reason: None,
        blocker: None,
        task: None,
        screen_title: None,
        completions: 0,
        answered: 0,
        held: 0,
        awaiting: 0,
        helper: false,
        background: false,
        follow_ups: None,
        seen: None,
        changed_at: 0,
        handle: None,
        numbered: false,
    }
}

/// A local Claude Code agent in `rozi` on `master` that finished a run nobody has looked at, and a
/// Codex agent blocked in `api` on the host `workbox`. Returns the local agent's pane.
fn agents_across_hosts(backend: &mut TestBackend<AppRoot>) -> crate::pane::id::PaneId {
    backend.set_viewport(Rect {
        x: 0,
        y: 0,
        w: 100,
        h: 30,
    });
    let state = backend.state_mut();
    let pane = &mut state.current_mut().workspaces[0].panes[0];
    pane.terminal.detected_agent = Some(crate::session::protocol::DetectedAgent {
        blocker: None,
        agent: crate::session::protocol::AgentIdentity::new("claude", "Claude Code").into(),
        state: crate::session::protocol::DetectedAgentState::Idle,
    });
    pane.terminal.cwd = Some("/x/rozi".into());
    pane.terminal.project_root = Some("/x/rozi".into());
    pane.terminal.git_branch = Some("master".into());
    let id = pane.id;
    pane.agents = vec![
        crate::session::protocol::AgentRef {
            pane: crate::session::protocol::PaneRef {
                session_instance: crate::session::protocol::SessionInstanceId::generate(),
                pane_id: id,
                generation: 0,
            },
            slot: None,
            incarnation: 1,
        }
        .into(),
    ];
    let reference = pane.agents[0].reference.clone();
    pane.agents[0].completions = 1;
    state
        .agent_attention
        .observe(&reference, 0, crate::state::FirstSighting::Baseline);
    state.sidebar.apply_configured_panels(&state.config.sidebar);
    state.sidebar.panels[0].active_tab = Some(SidebarTab::agents().id());
    let workbox = crate::session::remote::RemoteTarget::Alias("workbox".into());
    state.remote.agents.insert(
        workbox.clone(),
        vec![monitored_agent("backend", 4, "blocked")],
    );
    state.remote.projects.insert(
        workbox,
        vec![project("backend", "/srv/api", None, "main", &[4])],
    );
    id
}

fn agents_tab_lines(backend: &mut TestBackend<AppRoot>) -> Vec<String> {
    backend.render();
    backend.capture_frame().to_fixed_grid_lines()
}

/// The first line below the tab bar that contains `needle`; the bar names the session's
/// directory too.
fn line_of(lines: &[String], needle: &str) -> usize {
    lines
        .iter()
        .skip(1)
        .position(|line| line.contains(needle))
        .map(|index| index + 1)
        .unwrap_or_else(|| panic!("the sidebar shows {needle:?}:\n{}", lines.join("\n")))
}

/// Whether `needles` appear in this order, each on a later line than the one before.
fn in_order(lines: &[String], needles: &[&str]) -> bool {
    let mut from = 1;
    needles.iter().all(
        |needle| match lines[from..].iter().position(|line| line.contains(needle)) {
            Some(index) => {
                from += index + 1;
                true
            }
            None => false,
        },
    )
}

/// Activate the row of the configured Agents tab whose expansion state is kept under `row`,
/// folding or opening it.
fn toggle_agents_row(backend: &mut TestBackend<AppRoot>, row: &str) {
    let tab = backend.state().config.sidebar.tabs[0].clone();
    let index = backend
        .state()
        .sidebar_rows(&tab)
        .iter()
        .position(|item| item.expansion.as_ref().is_some_and(|key| key.row == row))
        .unwrap_or_else(|| panic!("a foldable row {row:?}"));
    backend
        .dispatch(crate::Msg::SidebarRowActivate { panel: 0, index })
        .unwrap();
}

/// The Agents tab lists every agent, on every host, under the checkout it works in. Hosts keep
/// their order whatever their agents do - the blocked remote agent stays under its heading rather
/// than jumping above this machine's - and an agent stays listed after its news has been read.
#[test]
fn the_agents_tab_lists_every_agent_by_checkout_on_each_host() {
    crate::test_support::on_large_stack(|| {
        let mut backend = focused_sidebar_backend(vec![SidebarTab::agents()]);
        let pane = agents_across_hosts(&mut backend);
        let lines = agents_tab_lines(&mut backend);
        assert!(
            in_order(
                &lines,
                &["LOCAL", "rozi", "Claude Code", "WORKBOX", "api", "Codex"]
            ),
            "host, checkout, then agent, this machine first:\n{}",
            lines.join("\n")
        );
        let checkout = &lines[line_of(&lines, "master")];
        assert!(checkout.contains("rozi"), "{}", lines.join("\n"));
        // A checkout reads as a heading, in Rozi's colour and bold as Activity's are.
        let row = line_of(&lines, "master");
        let column = lines[row].chars().position(|c| c == 'r').unwrap();
        let cell = backend
            .capture_frame()
            .cell(column as u16, row as u16)
            .clone();
        let heading = crate::view::rozi_fg(&backend.state().theme);
        assert_eq!(cell.fg, heading.fg.unwrap(), "{}", lines.join("\n"));
        assert!(cell.modifiers.bold, "{}", lines.join("\n"));
        let checkout = &lines[line_of(&lines, "main")];
        assert!(checkout.contains("api"), "{}", lines.join("\n"));

        let index = backend
            .state()
            .sidebar_rows(&SidebarTab::agents())
            .iter()
            .position(|item| {
                matches!(
                    &item.target,
                    crate::state::RowTarget::Agent(crate::state::AgentLocation::Here {
                        pane: here,
                        ..
                    }) if *here == pane
                )
            })
            .expect("the local agent's row");
        backend.state_mut().current_mut().focused_pane = None;
        backend
            .dispatch(crate::Msg::SidebarRowActivate { panel: 0, index })
            .unwrap();
        assert_eq!(backend.state().current().focused_pane, Some(pane));

        // Looked at, the finish is no longer news; the agent is still there, idle.
        crate::ops::focus::acknowledge_pane_input(backend.state_mut(), pane);
        let lines = agents_tab_lines(&mut backend);
        assert!(
            lines[line_of(&lines, "Claude Code")..]
                .iter()
                .take(2)
                .any(|line| line.contains("Idle")),
            "{}",
            lines.join("\n")
        );
    });
}

/// An agent that published no task is named by what its terminal title says, as Activity names it:
/// in the session on screen from its pane, and on another host from the title its server
/// summarized. The agent's name then gives way to the detail line.
#[test]
fn the_agents_tab_names_untitled_runs_by_their_terminal_title() {
    crate::test_support::on_large_stack(|| {
        let mut backend = focused_sidebar_backend(vec![SidebarTab::agents()]);
        let pane = agents_across_hosts(&mut backend);
        let state = backend.state_mut();
        state
            .current_mut()
            .workspaces
            .iter_mut()
            .flat_map(|workspace| &mut workspace.panes)
            .find(|candidate| candidate.id == pane)
            .unwrap()
            .terminal
            .title = Some("✳ Fix SSH reconnect".into());
        let workbox = crate::session::remote::RemoteTarget::Alias("workbox".into());
        state.remote.agents.get_mut(&workbox).unwrap()[0].screen_title =
            Some("Review backend".into());
        let lines = agents_tab_lines(&mut backend);
        for (title, agent) in [
            ("Fix SSH reconnect", "Claude Code"),
            ("Review backend", "Codex"),
        ] {
            let row = line_of(&lines, title);
            assert!(
                !lines[row].contains('✳'),
                "the title's glyph is dropped:\n{}",
                lines.join("\n")
            );
            assert!(
                lines[row + 1].contains(agent),
                "{agent} gives way to its run's title:\n{}",
                lines.join("\n")
            );
        }
    });
}

/// A folded checkout keeps counting the agents it hides, idle ones too: the tab lists every agent,
/// and an idle one has not gone anywhere. Folding is the user's: the checkout stays folded when its
/// agent's state changes.
#[test]
fn a_folded_checkout_counts_every_agent_it_hides() {
    crate::test_support::on_large_stack(|| {
        let mut backend = focused_sidebar_backend(vec![SidebarTab::agents()]);
        let pane = agents_across_hosts(&mut backend);
        agents_tab_lines(&mut backend);
        toggle_agents_row(&mut backend, "checkout:/x/rozi");
        let lines = agents_tab_lines(&mut backend);
        assert!(
            !lines.iter().any(|line| line.contains("Claude Code")),
            "folded:\n{}",
            lines.join("\n")
        );
        assert!(
            lines[line_of(&lines, "master")].contains("●1"),
            "{}",
            lines.join("\n")
        );

        crate::ops::focus::acknowledge_pane_input(backend.state_mut(), pane);
        let lines = agents_tab_lines(&mut backend);
        assert!(
            lines[line_of(&lines, "master")].contains("○1"),
            "still folded, counting the idle agent:\n{}",
            lines.join("\n")
        );
    });
}

/// One agent running more than once in a checkout is a row of its own with its runs beneath it,
/// titled by what each works on. Folded, it counts them by state.
#[test]
fn several_runs_of_one_agent_in_a_checkout_cluster_under_it() {
    crate::test_support::on_large_stack(|| {
        let mut backend = focused_sidebar_backend(vec![SidebarTab::agents()]);
        backend.set_viewport(Rect {
            x: 0,
            y: 0,
            w: 100,
            h: 30,
        });
        let mut blocked = monitored_agent("backend", 4, "blocked");
        blocked.task = Some("Fix SSH reconnect".into());
        let mut idle = monitored_agent("backend", 5, "idle");
        idle.task = Some("Review the graphics PR".into());
        backend.state_mut().local_agent_snapshot =
            Some(crate::session::discovery::LocalAgentSnapshot {
                sessions: Vec::new(),
                agents: vec![idle, blocked],
                projects: vec![project("backend", "/x/rozi", None, "master", &[4, 5])],
            });
        let lines = agents_tab_lines(&mut backend);
        assert!(
            in_order(&lines, &["master", "Codex", "Fix SSH", "Review the"]),
            "the cluster, then its runs most urgent first:\n{}",
            lines.join("\n")
        );
        assert_eq!(
            backend.state().sidebar_rows(&SidebarTab::agents()).len(),
            4,
            "checkout, cluster, and two runs"
        );

        toggle_agents_row(&mut backend, "cluster:checkout:/x/rozi|codex");
        let lines = agents_tab_lines(&mut backend);
        assert!(!lines.iter().any(|line| line.contains("Fix SSH reconnect")));
        let cluster = &lines[line_of(&lines, "Codex")];
        assert!(
            cluster.contains("▲1") && cluster.contains("○1"),
            "{}",
            lines.join("\n")
        );
    });
}

/// Two runs of one agent with the same task inside an expanded cluster still tell apart by their
/// numbered names (`Codex 2` vs `Codex 5`), even in a narrow tab with a long reason, while
/// unnumbered runs from separate sessions omit the redundant agent label beneath their cluster.
#[test]
fn clustered_task_rows_keep_numbered_agent_names_visible() {
    crate::test_support::on_large_stack(|| {
        let mut backend = focused_sidebar_backend(vec![SidebarTab::agents()]);
        backend.set_viewport(Rect {
            x: 0,
            y: 0,
            w: 100,
            h: 30,
        });
        backend.state_mut().config.sidebar.layout.left.width = 32;
        let mut first = monitored_agent("backend", 4, "working");
        first.handle = Some("codex-2".into());
        first.numbered = true;
        first.task = Some("Fix SSH reconnect".into());
        first.reason = Some("Background work running".into());
        let mut second = monitored_agent("backend", 5, "working");
        second.handle = Some("codex-5".into());
        second.numbered = true;
        second.task = Some("Fix SSH reconnect".into());
        second.reason = Some("Background work running".into());
        backend.state_mut().local_agent_snapshot =
            Some(crate::session::discovery::LocalAgentSnapshot {
                sessions: Vec::new(),
                agents: vec![first, second],
                projects: vec![project("backend", "/x/rozi", None, "master", &[4, 5])],
            });
        let lines = agents_tab_lines(&mut backend);
        let sidebar: Vec<String> = lines
            .iter()
            .map(|line| line.chars().take(32).collect())
            .collect();
        assert!(
            sidebar.iter().any(|line| line.contains("Codex 2"))
                && sidebar.iter().any(|line| line.contains("Codex 5")),
            "numbered names outrank the reason in a narrow cluster:\n{}",
            sidebar.join("\n")
        );

        let mut dev = monitored_agent("dev", 4, "working");
        dev.handle = Some("codex-1".into());
        dev.numbered = false;
        dev.task = Some("Fix SSH reconnect".into());
        let mut api = monitored_agent("api", 5, "working");
        api.handle = Some("codex-1".into());
        api.numbered = false;
        api.task = Some("Fix SSH reconnect".into());
        backend.state_mut().local_agent_snapshot =
            Some(crate::session::discovery::LocalAgentSnapshot {
                sessions: Vec::new(),
                agents: vec![dev, api],
                projects: vec![
                    project("dev", "/x/rozi", None, "master", &[4]),
                    project("api", "/x/rozi", None, "master", &[5]),
                ],
            });
        let lines = agents_tab_lines(&mut backend);
        let codex_lines = lines.iter().filter(|line| line.contains("Codex")).count();
        assert_eq!(
            codex_lines,
            1,
            "unnumbered runs beneath a Codex cluster do not repeat the bare agent name:\n{}",
            lines.join("\n")
        );
    });
}

/// An agent run reads the same in Agents as in Activity: its work with its session on the right, then
/// its state, then why. A long task cannot push the session off its line, and in a narrow tab the
/// agent's name gives way before the reason, and the reason before the state.
#[test]
fn an_agent_run_keeps_its_session_and_its_state_in_a_narrow_tab() {
    crate::test_support::on_large_stack(|| {
        let mut backend = focused_sidebar_backend(vec![SidebarTab::agents()]);
        backend.set_viewport(Rect {
            x: 0,
            y: 0,
            w: 100,
            h: 30,
        });
        let mut working = monitored_agent("backend", 4, "working");
        working.task = Some("cursor trail sigwinch resize regression".into());
        working.reason = Some("Background work running".into());
        backend.state_mut().local_agent_snapshot =
            Some(crate::session::discovery::LocalAgentSnapshot {
                sessions: Vec::new(),
                agents: vec![working],
                projects: vec![project("backend", "/x/rozi", None, "master", &[4])],
            });
        for width in [32, 60] {
            backend.state_mut().config.sidebar.layout.left.width = width;
            let lines = agents_tab_lines(&mut backend);
            let sidebar: Vec<String> = lines
                .iter()
                .map(|line| line.chars().take(usize::from(width)).collect())
                .collect();
            let title = line_of(&sidebar, "cursor trail");
            assert!(
                sidebar[title]
                    .trim_end_matches(['│', ' '])
                    .ends_with("backend"),
                "the session holds the right of the title line at {width}:\n{}",
                sidebar.join("\n")
            );
            let detail = &sidebar[title + 1];
            assert!(
                detail.trim_start().starts_with("Working"),
                "the state leads the detail line:\n{}",
                sidebar.join("\n")
            );
            assert!(detail.contains("Background"), "{}", sidebar.join("\n"));
            assert_eq!(
                detail.contains("Codex"),
                width == 60,
                "the agent's name is the first to give way:\n{}",
                sidebar.join("\n")
            );
        }

        // A long session name is cut before the title has less than two thirds of the line.
        let session = "worktree-stable-docking-shell";
        let mut working = monitored_agent(session, 4, "working");
        working.task = Some("cursor trail sigwinch resize regression".into());
        backend.state_mut().local_agent_snapshot =
            Some(crate::session::discovery::LocalAgentSnapshot {
                sessions: Vec::new(),
                agents: vec![working, monitored_agent(session, 5, "idle")],
                projects: vec![
                    project(
                        session,
                        "/x/rozi-search",
                        Some("/x/rozi"),
                        "worktree-settings-search-ranking",
                        &[4],
                    ),
                    project(session, "/x/rozi", None, "master", &[5]),
                ],
            });
        backend.state_mut().config.sidebar.layout.left.width = 32;
        let lines = agents_tab_lines(&mut backend);
        let sidebar: Vec<String> = lines
            .iter()
            .map(|line| line.chars().take(32).collect())
            .collect();
        let title = &sidebar[line_of(&sidebar, "cursor trail")];
        assert!(
            title.contains("cursor trail si")
                && title.contains("worktr")
                && !title.contains(session),
            "the title keeps most of the line and the session shortens:\n{}",
            sidebar.join("\n")
        );

        // Beside another checkout of its repository, a branch too long for its row keeps its end
        // and uses all the room the repository's name, which stays whole, leaves it.
        let checkout = sidebar[line_of(&sidebar, "search-ranking")].trim_end_matches(['│', ' ']);
        assert!(
            checkout.ends_with("search-ranking") && checkout.contains("rozi  …"),
            "the branch keeps its end and fills the row:\n{}",
            sidebar.join("\n")
        );
    });
}

/// With `worktrees = "repository"` the Agents tab names a repository once, with a line per checkout
/// and that checkout's agents beneath it.
#[test]
fn the_agents_tab_can_name_each_repository_once() {
    crate::test_support::on_large_stack(|| {
        let tab = SidebarTab::Agents {
            config: crate::config::SidebarAgentsConfig {
                worktrees: crate::config::WorktreeLayout::Repository,
                ..Default::default()
            },
        };
        let mut backend = focused_sidebar_backend(vec![tab.clone()]);
        backend.set_viewport(Rect {
            x: 0,
            y: 0,
            w: 100,
            h: 30,
        });
        let mut primary = monitored_agent("backend", 4, "working");
        primary.task = Some("Tidy the docs".into());
        let mut worktree = monitored_agent("review", 5, "blocked");
        worktree.task = Some("Fix SSH reconnect".into());
        backend.state_mut().local_agent_snapshot =
            Some(crate::session::discovery::LocalAgentSnapshot {
                sessions: Vec::new(),
                agents: vec![worktree, primary],
                projects: vec![
                    project("backend", "/x/rozi", None, "master", &[4]),
                    project("review", "/x/rozi-ssh", Some("/x/rozi"), "fix/ssh", &[5]),
                ],
            });
        let lines = agents_tab_lines(&mut backend);
        assert!(
            in_order(
                &lines,
                &["rozi", "master", "Tidy the docs", "fix/ssh", "Fix SSH"]
            ),
            "the primary checkout first, then worktrees by branch:\n{}",
            lines.join("\n")
        );
        let sidebar: Vec<&str> = lines
            .iter()
            .skip(1)
            .map(|line| line.split('│').next().unwrap_or_default())
            .collect();
        assert_eq!(
            sidebar.iter().filter(|line| line.contains("rozi")).count(),
            1,
            "{}",
            lines.join("\n")
        );

        // Folded, the repository takes the colour of its most urgent agent - the blocked one in
        // the worktree - however its checkouts are ordered.
        toggle_agents_row(&mut backend, "repository:/x/rozi");
        let warning = backend.state().theme.status.warning;
        let rows = backend.state().sidebar_rows(&tab);
        let repository = rows
            .iter()
            .find(|row| {
                row.expansion
                    .as_ref()
                    .is_some_and(|key| key.row == "repository:/x/rozi")
            })
            .expect("the repository row");
        assert_eq!(repository.expanded(), Some(false));
        assert_eq!(repository.arrow_style, Some(Style::new().fg(warning)));
    });
}

/// Outside any checkout nothing relates two panes, so one agent in unrelated directories of two
/// sessions is two rows. Runs one pane holds still cluster.
#[test]
fn agents_elsewhere_cluster_only_within_one_pane() {
    crate::test_support::on_large_stack(|| {
        let mut backend = focused_sidebar_backend(vec![SidebarTab::agents()]);
        let slot = |pane, id: &str| {
            let mut agent = monitored_agent("three", pane, "working");
            agent.reference = crate::session::protocol::AgentRef::for_test(
                pane,
                0,
                Some(crate::session::protocol::RowKey::new("sessions", id)),
            );
            agent
        };
        backend.state_mut().local_agent_snapshot =
            Some(crate::session::discovery::LocalAgentSnapshot {
                sessions: Vec::new(),
                agents: vec![
                    monitored_agent("one", 4, "idle"),
                    monitored_agent("two", 4, "blocked"),
                    slot(7, "a"),
                    slot(7, "b"),
                ],
                projects: Vec::new(),
            });
        agents_tab_lines(&mut backend);
        let clusters: Vec<String> = backend
            .state()
            .sidebar_rows(&SidebarTab::agents())
            .iter()
            .filter_map(|row| row.expansion.as_ref())
            .map(|key| key.row.clone())
            .filter(|row| row.starts_with("cluster:"))
            .collect();
        assert_eq!(clusters, ["cluster:elsewhere|three|7|codex"]);
    });
}

/// Windows shells can report one directory in different casings. Two sessions that do are in one
/// checkout, by the host's own path rules.
#[test]
fn one_windows_checkout_spelled_two_ways_is_one_checkout() {
    crate::test_support::on_large_stack(|| {
        let mut backend = focused_sidebar_backend(vec![SidebarTab::agents()]);
        backend.state_mut().local_agent_snapshot =
            Some(crate::session::discovery::LocalAgentSnapshot {
                sessions: Vec::new(),
                agents: vec![
                    monitored_agent("one", 4, "idle"),
                    monitored_agent("two", 5, "working"),
                ],
                projects: vec![
                    project("one", "C:\\Work\\rozi", None, "master", &[4]),
                    project("two", "c:\\work\\rozi", None, "master", &[5]),
                ],
            });
        agents_tab_lines(&mut backend);
        let rows = backend.state().sidebar_rows(&SidebarTab::agents());
        let checkouts: Vec<String> = rows
            .iter()
            .filter_map(|row| row.expansion.as_ref())
            .map(|key| key.row.clone())
            .filter(|row| row.starts_with("checkout:"))
            .collect();
        assert_eq!(checkouts, ["checkout:c:\\work\\rozi"]);
        assert_eq!(
            rows.len(),
            4,
            "the checkout, the Codex cluster, and its two runs"
        );
    });
}

/// `focus-next-agent-needing-attention` steps past the agent on screen to the next one that needs
/// the user, wrapping round, and has nothing to offer when the agent on screen is the only one.
#[test]
fn the_next_agent_needing_attention_steps_past_the_one_on_screen() {
    crate::test_support::on_large_stack(|| {
        let mut backend = focused_sidebar_backend(vec![SidebarTab::agents()]);
        let blocked = |id: crate::pane::id::PaneId, rect| {
            let mut pane = Pane::new(id, 100, rect);
            pane.opening = false;
            pane.terminal.detected_agent = Some(crate::session::protocol::DetectedAgent {
                blocker: None,
                agent: crate::session::protocol::AgentIdentity::new("codex", "Codex").into(),
                state: crate::session::protocol::DetectedAgentState::Blocked,
            });
            pane
        };
        {
            let state = backend.state_mut();
            let rect = state.current().workspaces[0].panes[0].floating_rect;
            state.current_mut().workspaces[0].panes = vec![blocked(1, rect), blocked(2, rect)];
            state.current_mut().focused_pane = Some(1);
        }
        let next = crate::input::Action::FocusNextAgentNeedingAttention;
        for expected in [2, 1] {
            backend.dispatch(crate::Msg::RunAction(next)).unwrap();
            assert_eq!(backend.state().current().focused_pane, Some(expected));
        }

        backend.state_mut().current_mut().workspaces[0].panes[1]
            .terminal
            .detected_agent = None;
        assert!(crate::ops::agents::next_agent_needing_attention(backend.state()).is_none());
        assert!(!crate::commands::palette_visible(next, backend.state()));
    });
}

fn project(
    session: &str,
    root: &str,
    repository: Option<&str>,
    branch: &str,
    panes: &[crate::pane::id::PaneId],
) -> crate::session::protocol::ProjectSummary {
    crate::session::protocol::ProjectSummary {
        session: session.into(),
        root: root.into(),
        repository: repository.map(str::to_string),
        branch: Some(branch.into()),
        panes: panes.to_vec(),
        rows: Vec::new(),
    }
}

/// Repeated session rows preserve focus within a checkout, while other checkouts remain reachable.
#[test]
fn project_session_activation_preserves_focus_within_the_current_checkout() {
    crate::test_support::on_large_stack(|| {
        let mut backend = focused_sidebar_backend(vec![SidebarTab::Projects]);
        {
            let state = backend.state_mut();
            let rect = state.current().workspaces[0].panes[0].floating_rect;
            state.current_mut().workspaces[0].panes =
                [(1, "/x/rozi"), (2, "/x/rozi"), (3, "/x/other")]
                    .into_iter()
                    .map(|(id, root)| {
                        let mut pane = Pane::new(id, 100, rect);
                        pane.opening = false;
                        pane.terminal.project_root = Some(root.into());
                        pane
                    })
                    .collect();
        }
        for (focused, root, expected) in [(2, "/x/rozi", 2), (3, "/x/rozi", 1), (2, "/x/other", 3)]
        {
            backend.state_mut().current_mut().focused_pane = Some(focused);
            backend.render();
            let id = format!("session:{root}:dev");
            let index = backend
                .state()
                .tree_items(&SidebarTab::Projects)
                .unwrap()
                .iter()
                .position(|item| item.line().is_some_and(|line| line.row.id == id))
                .expect("checkout session row");
            backend
                .dispatch(crate::Msg::SidebarRowActivate { panel: 0, index })
                .unwrap();
            assert_eq!(
                backend.state().focused_pane(),
                Some(expected),
                "focused {focused}, clicked {root}"
            );
        }
    });
}

#[test]
fn projects_keep_long_session_names_and_work_counts_visible() {
    crate::test_support::on_large_stack(|| {
        let mut backend = focused_sidebar_backend(vec![SidebarTab::Projects]);
        backend.state_mut().local_agent_snapshot =
            Some(crate::session::discovery::LocalAgentSnapshot {
                sessions: Vec::new(),
                agents: Vec::new(),
                projects: vec![project(
                    "session-with-a-very-long-name",
                    "/x/project",
                    None,
                    "main",
                    &[1],
                )],
            });
        for width in [24, 32, 44] {
            backend.state_mut().config.sidebar.layout.left.width = width;
            backend.render();
            let lines = backend.capture_frame().to_fixed_grid_lines();
            assert!(
                lines
                    .iter()
                    .any(|line| line.contains("sess") && line.contains("1 pane")),
                "both session identity and work count at width {width}: {lines:#?}"
            );
        }
    });
}

/// A repository reads as a heading, bold in Rozi's colour as Activity's and Agents' projects do;
/// its checkouts and sessions keep the ordinary row colour.
#[test]
fn projects_head_each_repository_as_the_other_agent_tabs_do() {
    crate::test_support::on_large_stack(|| {
        let mut backend = focused_sidebar_backend(vec![SidebarTab::Projects]);
        backend.state_mut().local_agent_snapshot =
            Some(crate::session::discovery::LocalAgentSnapshot {
                sessions: Vec::new(),
                agents: Vec::new(),
                projects: vec![project("backend", "/x/shop", None, "main", &[1])],
            });
        backend.render();
        let frame = backend.capture_frame();
        let lines = frame.to_fixed_grid_lines();
        let cell = |needle: &str| {
            let row = line_of(&lines, needle);
            let column = lines[row].find(needle).unwrap();
            let column = lines[row][..column].chars().count();
            frame.cell(column as u16, row as u16).clone()
        };
        let theme = &backend.state().theme;
        let repository = cell("shop");
        assert_eq!(
            repository.fg,
            crate::view::rozi_fg(theme).fg.unwrap(),
            "{}",
            lines.join("\n")
        );
        assert!(repository.modifiers.bold, "{}", lines.join("\n"));
        for row in ["main", "backend"] {
            let cell = cell(row);
            assert!(!cell.modifiers.bold, "{row}: {}", lines.join("\n"));
            assert_eq!(
                cell.fg,
                crate::view::fg_only(&theme.primary).fg.unwrap(),
                "{row}: {}",
                lines.join("\n")
            );
        }
    });
}

#[test]
fn project_guides_gain_hover_contrast_and_restore_their_color_on_leave() {
    crate::test_support::on_large_stack(|| {
        let mut backend = focused_sidebar_backend(vec![SidebarTab::Projects]);
        backend.state_mut().local_agent_snapshot =
            Some(crate::session::discovery::LocalAgentSnapshot {
                sessions: Vec::new(),
                agents: Vec::new(),
                projects: vec![project("other", "/x/hover-project", None, "main", &[1])],
            });
        backend.render();
        let frame = backend.capture_frame();
        let lines = frame.to_fixed_grid_lines();
        let y = lines
            .iter()
            .position(|line| line.contains("other"))
            .expect("session row") as u16;
        let x = lines[y as usize]
            .chars()
            .position(|c| matches!(c, '└' | '├' | '│'))
            .expect("session guide") as u16;
        let before = frame.cell(x, y).clone();
        backend
            .send_mouse(tui_lipan::core::event::MouseEvent {
                x: 8,
                y,
                kind: tui_lipan::core::event::MouseKind::Moved,
                mods: KeyMods::NONE,
            })
            .unwrap();
        backend.render();
        let after = backend.capture_frame().cell(x, y).clone();
        assert_ne!(after.bg, before.bg, "hover covers the guide column");
        assert_ne!(
            after.fg, before.fg,
            "guides stay readable on the hovered background"
        );
        backend
            .send_mouse(tui_lipan::core::event::MouseEvent {
                x: 60,
                y,
                kind: tui_lipan::core::event::MouseKind::Moved,
                mods: KeyMods::NONE,
            })
            .unwrap();
        backend.render();
        assert_eq!(backend.capture_frame().cell(x, y).fg, before.fg);
        assert_eq!(backend.capture_frame().cell(x, y).bg, before.bg);
    });
}

/// Label activation must resolve expansion in the clicked panel, independently of keyboard focus.
#[test]
fn project_label_clicks_toggle_the_clicked_panel_when_another_panel_is_active() {
    crate::test_support::on_large_stack(|| {
        let mut backend = focused_sidebar_backend(vec![SidebarTab::Projects, SidebarTab::Sessions]);
        {
            let state = backend.state_mut();
            state.sidebar.panels[0].tabs = vec![SidebarTab::Projects.id()];
            state.sidebar.panels[0].active_tab = Some(SidebarTab::Projects.id());
            state.sidebar.panels[1].tabs = vec![SidebarTab::Sessions.id()];
            state.sidebar.panels[1].active_tab = Some(SidebarTab::Sessions.id());
            state.sidebar.panels[0].cursor = 1;
            state.local_agent_snapshot = Some(crate::session::discovery::LocalAgentSnapshot {
                sessions: Vec::new(),
                agents: Vec::new(),
                projects: vec![project("other", "/x/clickable-project", None, "main", &[1])],
            });
        }
        backend.render();
        // Move widget focus as well as the active panel. Changing the state alone
        // leaves Tree drawing the keyboard cursor in Projects.
        send_sidebar_key(&mut backend, KeyCode::Char('j'), KeyMods::CTRL);
        assert!(backend.state().sidebar.panel_has_keyboard_focus(1));
        let y = backend
            .capture_frame()
            .to_fixed_grid_lines()
            .iter()
            .position(|line| {
                line.chars()
                    .take(31)
                    .collect::<String>()
                    .contains("clickable-project")
            })
            .expect("project label is visible") as u16;
        let resting_bg = backend.capture_frame().cell(8, y).bg;
        backend
            .send_mouse(tui_lipan::core::event::MouseEvent {
                x: 8,
                y,
                kind: tui_lipan::core::event::MouseKind::Moved,
                mods: KeyMods::NONE,
            })
            .unwrap();
        backend.render();
        let hovered_bg = backend.capture_frame().cell(8, y).bg;
        assert_ne!(hovered_bg, resting_bg, "entering the row shows hover");
        for kind in [
            tui_lipan::core::event::MouseKind::Down(tui_lipan::core::event::MouseButton::Left),
            tui_lipan::core::event::MouseKind::Up(tui_lipan::core::event::MouseButton::Left),
        ] {
            backend
                .send_mouse(tui_lipan::core::event::MouseEvent {
                    x: 8,
                    y,
                    kind,
                    mods: KeyMods::NONE,
                })
                .unwrap();
            backend.render();
        }
        assert_eq!(
            backend
                .state()
                .tree_items(&SidebarTab::Projects)
                .unwrap()
                .len(),
            1,
            "the clicked project collapses even while the Sessions panel is active"
        );
        assert_eq!(
            backend.capture_frame().cell(8, y).bg,
            hovered_bg,
            "clicking keeps hover visible until the pointer leaves"
        );
        backend
            .send_mouse(tui_lipan::core::event::MouseEvent {
                x: 40,
                y,
                kind: tui_lipan::core::event::MouseKind::Moved,
                mods: KeyMods::NONE,
            })
            .unwrap();
        backend.render();
        assert_eq!(backend.state().sidebar.panels[0].hovered_row, None);
        assert!(backend.state().sidebar.panel_has_keyboard_focus(1));
        assert_eq!(
            backend.capture_frame().cell(8, y).bg,
            resting_bg,
            "the inactive panel loses its hover when the pointer leaves"
        );
        assert_eq!(backend.state().sidebar.panels[0].cursor, 0);
        send_sidebar_key(&mut backend, KeyCode::Char('k'), KeyMods::CTRL);
        assert!(backend.state().sidebar.panel_has_keyboard_focus(0));
        let selected_bg = backend.capture_frame().cell(8, y).bg;
        assert_ne!(selected_bg, resting_bg, "the clicked row retains selection");
        assert_ne!(
            selected_bg, hovered_bg,
            "keyboard selection differs from hover"
        );
    });
}

/// The Projects tab draws repository, checkout, and session as a tree, and the keyboard opens and
/// closes it: Left on a session steps out to its checkout, Left again collapses it, Right reopens.
#[test]
fn the_projects_tab_is_a_tree_the_keyboard_opens_and_closes() {
    crate::test_support::on_large_stack(|| {
        let mut backend = focused_sidebar_backend(vec![SidebarTab::Projects]);
        {
            let state = backend.state_mut();
            state.sidebar.apply_configured_panels(&state.config.sidebar);
            state.sidebar.panels[0].active_tab = Some(SidebarTab::Projects.id());
            state.local_agent_snapshot = Some(crate::session::discovery::LocalAgentSnapshot {
                sessions: Vec::new(),
                agents: vec![monitored_agent("fix", 3, "blocked")],
                projects: vec![
                    project("api", "/x/rozi", None, "master", &[1]),
                    project("fix", "/x/rozi/.wt/fix", Some("/x/rozi"), "fix/ssh", &[3]),
                ],
            });
        }
        backend.render();
        let frame = backend.capture_frame().to_fixed_grid_lines();
        let sidebar: Vec<String> = frame
            .iter()
            .map(|line| line.chars().take(31).collect::<String>())
            .collect();
        let at = |needle: &str| {
            sidebar
                .iter()
                .position(|line| line.contains(needle))
                .unwrap_or_else(|| panic!("the sidebar shows {needle:?}:\n{}", sidebar.join("\n")))
        };
        assert!(at("rozi") < at("master"));
        assert!(at("master") < at("api"));
        assert!(at("fix/ssh") < at("▲1"));
        assert!(
            !sidebar[at("fix/ssh")].contains("▲1"),
            "expanded parents omit counts"
        );
        assert!(
            sidebar[at("api")].contains("└─ api"),
            "leaf guides continue through the unused arrow cell: {:?}",
            sidebar[at("api")]
        );
        assert!(
            sidebar[at("fix/ssh")].contains('└'),
            "the last checkout ends its branch"
        );

        let items = backend
            .state()
            .tree_items(&SidebarTab::Projects)
            .expect("projects is hierarchical");
        let fix = items
            .iter()
            .position(|item| {
                item.line()
                    .is_some_and(|line| line.row.content.label == "fix")
            })
            .expect("the fix session row");
        backend.state_mut().sidebar.panels[0].cursor = fix;
        // Synchronize the controlled Tree selection before sending a widget key.
        backend.render();
        send_sidebar_key(&mut backend, KeyCode::Left, KeyMods::NONE);
        let cursor = backend.state().sidebar.panels[0].cursor;
        assert_eq!(
            items[cursor]
                .line()
                .map(|line| line.row.content.label.as_str()),
            Some("fix/ssh"),
            "Left steps out to the checkout"
        );
        send_sidebar_key(&mut backend, KeyCode::Left, KeyMods::NONE);
        let collapsed = backend.state().tree_items(&SidebarTab::Projects).unwrap();
        assert!(
            !collapsed.iter().any(|item| item
                .line()
                .is_some_and(|line| line.row.content.label == "fix")),
            "Left collapses the checkout"
        );
        backend.render();
        assert!(
            backend
                .capture_frame()
                .to_fixed_grid_lines()
                .iter()
                .any(|line| line.contains("fix/ssh") && line.contains("▲1")),
            "collapsed checkouts show their hidden agents' counts"
        );

        send_sidebar_key(&mut backend, KeyCode::Right, KeyMods::NONE);
        assert_eq!(
            backend
                .state()
                .tree_items(&SidebarTab::Projects)
                .unwrap()
                .len(),
            items.len(),
            "Right expands it again"
        );
        let click_label = |backend: &mut TestBackend<AppRoot>, x, y| {
            backend
                .send_mouse(tui_lipan::core::event::MouseEvent {
                    x,
                    y,
                    kind: tui_lipan::core::event::MouseKind::Moved,
                    mods: KeyMods::NONE,
                })
                .unwrap();
            backend.render();
            for kind in [
                tui_lipan::core::event::MouseKind::Down(tui_lipan::core::event::MouseButton::Left),
                tui_lipan::core::event::MouseKind::Up(tui_lipan::core::event::MouseButton::Left),
            ] {
                backend
                    .send_mouse(tui_lipan::core::event::MouseEvent {
                        x,
                        y,
                        kind,
                        mods: KeyMods::NONE,
                    })
                    .unwrap();
                backend.render();
            }
            backend.render();
        };
        click_label(&mut backend, 5, at("rozi") as u16);
        assert_eq!(
            backend
                .state()
                .tree_items(&SidebarTab::Projects)
                .unwrap()
                .len(),
            1,
            "clicking the repository label collapses its subtree"
        );
        click_label(&mut backend, 5, at("rozi") as u16);
        assert_eq!(
            backend
                .state()
                .tree_items(&SidebarTab::Projects)
                .unwrap()
                .len(),
            items.len(),
            "clicking the repository label reopens its subtree"
        );
        click_label(&mut backend, 10, at("fix/ssh") as u16);
        assert_eq!(
            backend
                .state()
                .tree_items(&SidebarTab::Projects)
                .unwrap()
                .len(),
            items.len() - 1,
            "clicking the branch label collapses its session rows"
        );
        click_label(&mut backend, 10, at("fix/ssh") as u16);
        assert_eq!(
            backend
                .state()
                .tree_items(&SidebarTab::Projects)
                .unwrap()
                .len(),
            items.len(),
            "clicking the branch label reopens its session rows"
        );
    });
}

/// Open a `sidebar-publish` stream the way the control listener does, returning what the UI wrote
/// back to it and the producer it was admitted as.
fn open_stream(
    backend: &mut TestBackend<AppRoot>,
    stream_id: u64,
    tab: &str,
    name: Option<&str>,
) -> (
    std::sync::mpsc::Receiver<String>,
    std::result::Result<(SidebarTabId, String), crate::control::ControlResponse>,
) {
    let (sender, events) = std::sync::mpsc::sync_channel(64);
    let (ack, admitted) = std::sync::mpsc::channel();
    backend
        .dispatch(crate::Msg::SidebarStreamOpen {
            open: Box::new(crate::ops::sidebar_streams::StreamOpen {
                stream_id,
                tab: tab.into(),
                name: name.map(str::to_string),
                extension: None,
                worker: None,
            }),
            sender,
            ack,
        })
        .expect("open the stream");
    (events, admitted.recv().expect("admission answered"))
}

fn stream_snapshot(json: &str) -> crate::state::SidebarSnapshot {
    serde_json::from_str(json).expect("snapshot parses")
}

/// Two producers share one stream tab, each owning its rows under its own heading; activating and
/// expanding a row is reported to the producer that owns it, and a replaced stream's late close
/// withdraws nothing.
#[test]
fn stream_tabs_merge_producers_and_route_events_to_the_owner() {
    crate::test_support::on_large_stack(|| {
        let id = SidebarTabId::new("deploys");
        let mut backend = focused_sidebar_backend(vec![SidebarTab::Stream {
            name: id.clone(),
            label: "Deploys".into(),
        }]);
        {
            let state = backend.state_mut();
            state
                .config
                .sidebar
                .layout
                .place(id.as_str(), crate::config::SidebarPosition::Left, 0);
            state.sidebar.apply_configured_panels(&state.config.sidebar);
            state.sidebar.panels[0].tabs = vec![id.clone()];
            state.sidebar.panels[0].active_tab = Some(id.clone());
        }
        let (a_events, admitted) = open_stream(&mut backend, 1, "deploys", Some("prod"));
        let (_, a) = admitted.expect("a config stream tab admits a local producer");
        let (b_events, admitted) = open_stream(&mut backend, 2, "deploys", Some("staging"));
        let (_, b) = admitted.expect("a second producer joins");
        assert_eq!(
            a_events.try_recv().as_deref(),
            Ok("{\"visible\":true}\n"),
            "a producer learns its tab is on screen"
        );
        for (stream, producer, json) in [
            (
                1,
                &a,
                r#"{"rows":[{"id":"api","label":"api","tone":"working"},{"id":"main","parent":"api","label":"main","expandable":true,"expanded":false}]}"#,
            ),
            (
                2,
                &b,
                r#"{"rows":[{"id":"api","label":"api","tone":"blocked"}]}"#,
            ),
        ] {
            backend
                .dispatch(crate::Msg::SidebarStreamSnapshot {
                    stream_id: stream,
                    tab: id.clone(),
                    producer: producer.clone(),
                    snapshot: stream_snapshot(json),
                })
                .expect("snapshot");
        }
        backend.render();
        let lines = backend.capture_frame().to_fixed_grid_lines();
        let text = lines.join("\n");
        assert!(text.contains("LOCAL · prod"), "{text}");
        assert!(text.contains("LOCAL · staging"), "{text}");

        let items = backend.state().tree_items(&SidebarTab::Stream {
            name: id.clone(),
            label: "Deploys".into(),
        });
        let items = items.expect("stream tabs are hierarchical");
        let main = items
            .iter()
            .position(|item| item.line().is_some_and(|line| line.row.id == "main"))
            .expect("main row");
        backend.state_mut().sidebar.panels[0].cursor = main;
        backend.render();
        let _ = a_events.try_recv();
        let _ = b_events.try_recv();
        send_sidebar_key(&mut backend, KeyCode::Enter, KeyMods::NONE);
        assert_eq!(
            a_events.try_recv().as_deref(),
            Ok("{\"activate\":\"main\"}\n")
        );
        assert!(
            b_events.try_recv().is_err(),
            "the other producer hears nothing"
        );
        send_sidebar_key(&mut backend, KeyCode::Right, KeyMods::NONE);
        assert_eq!(
            a_events.try_recv().as_deref(),
            Ok("{\"expand\":\"main\"}\n")
        );

        // `prod` restarts: its new stream takes over, and the old one closing afterwards must not
        // take the new stream's rows with it.
        let (_, admitted) = open_stream(&mut backend, 3, "deploys", Some("prod"));
        assert_eq!(admitted.expect("readmitted").1, a);
        backend
            .dispatch(crate::Msg::SidebarStreamClosed {
                stream_id: 1,
                tab: id.clone(),
                producer: a.clone(),
            })
            .expect("stale close");
        assert_eq!(
            backend.state().sidebar_streams.tabs[&id][&a].rows.len(),
            2,
            "the replacement keeps the rows until its own snapshot"
        );
        backend
            .dispatch(crate::Msg::SidebarStreamClosed {
                stream_id: 2,
                tab: id.clone(),
                producer: b.clone(),
            })
            .expect("close");
        assert!(!backend.state().sidebar_streams.tabs[&id].contains_key(&b));
    });
}

/// A local process cannot publish into an extension's tab, or into a tab that is not a stream.
#[test]
fn stream_admission_refuses_other_owners_and_other_kinds() {
    crate::test_support::on_large_stack(|| {
        let mut backend = focused_sidebar_backend(vec![SidebarTab::Panes]);
        let (_, refused) = open_stream(&mut backend, 1, "git-tools.branches", None);
        assert!(refused.is_err(), "an extension's tab");
        let (_, refused) = open_stream(&mut backend, 2, "panes", None);
        assert!(refused.is_err(), "not a stream tab");
        let (_, refused) = open_stream(&mut backend, 3, "missing", None);
        assert!(refused.is_err(), "no such tab");
    });
}

fn json_output(
    stdout: &str,
    status: i32,
) -> std::io::Result<crate::platform::command::CommandOutput> {
    Ok(crate::platform::command::CommandOutput {
        stdout: stdout.as_bytes().to_vec(),
        stderr: Vec::new(),
        status: Some(status),
        timed_out: false,
    })
}

/// A JSON tab's output becomes a tree of rows; a broken script still says why, as error rows.
#[test]
fn json_command_output_becomes_rows_or_says_why_not() {
    let parse = CommandParse {
        group_prefix: None,
        format: crate::config::SidebarCommandFormat::Json,
    };
    let (rows, tree) = command_listing(
        json_output(
            r#"{"rows":[{"id":"api","label":"api"},{"id":"main","parent":"api","label":"main"}]}"#,
            0,
        ),
        &parse,
    );
    assert!(rows.is_empty());
    let tree = tree.expect("a snapshot");
    assert_eq!(tree[1].parent.as_deref(), Some("api"));

    let (rows, tree) = command_listing(json_output("api\nmain\n", 0), &parse);
    assert!(tree.is_none());
    assert!(
        rows[0].error && rows[0].raw.contains("not a JSON snapshot"),
        "{rows:?}"
    );

    let (rows, tree) = command_listing(json_output("{}", 3), &parse);
    assert!(tree.is_none());
    assert!(
        rows[0].error && rows[0].raw.contains("status 3"),
        "{rows:?}"
    );
}

/// Activating a JSON tab's row runs its `on_click` with the row's id and label.
#[test]
fn a_json_tab_row_runs_on_click_with_its_id() {
    crate::test_support::on_large_stack(|| {
        let id = SidebarTabId::new("deps");
        let tab = SidebarTab::Command {
            name: id.clone(),
            label: "Deps".into(),
            command: "true".into(),
            interval_secs: 30,
            on_click: Some(UserCommandAction::Send("open {line}".into())),
            group_prefix: None,
            env: Vec::new(),
            format: crate::config::SidebarCommandFormat::Json,
        };
        let mut backend = focused_sidebar_backend(vec![tab.clone()]);
        {
            let state = backend.state_mut();
            state.sidebar.command_output.insert(
                id.clone(),
                SidebarCommandOutput {
                    epoch: 4,
                    tree: Some(vec![crate::state::SidebarRowSpec {
                        id: "serde".into(),
                        parent: None,
                        label: "serde 1.0".into(),
                        description: None,
                        detail: None,
                        tone: crate::state::SidebarTone::Warning,
                        active: false,
                        disabled: None,
                        expandable: false,
                        expanded: None,
                        heading: false,
                        actions: None,
                        meta: None,
                    }]),
                    cwd: state.sidebar.command_cwd.clone(),
                    rows: Vec::new(),
                },
            );
        }
        let items = backend.state().sidebar_rows(&tab);
        assert_eq!(
            items[0].target,
            crate::state::RowTarget::CommandTreeRow {
                config_epoch: backend.state().sidebar.config_epoch,
                tab_id: id.clone(),
                output_epoch: 4,
                id: "serde".into(),
            }
        );
        assert_eq!(
            crate::update::sidebar::activation::resolve_row_action(
                &UserCommandAction::Send("open {line}".into()),
                "serde 1.0"
            ),
            UserCommandAction::Send("open serde 1.0".into())
        );
    });
}

/// A producer's confirming action arms on its key, says so on the row, and fires on the second
/// press; its `close` action is the row's ✕, confirmed the same way.
#[test]
fn stream_actions_confirm_on_the_row_before_they_fire() {
    crate::test_support::on_large_stack(|| {
        let id = SidebarTabId::new("deploys");
        let mut backend = focused_sidebar_backend(vec![SidebarTab::Stream {
            name: id.clone(),
            label: "Deploys".into(),
        }]);
        let (events, admitted) = open_stream(&mut backend, 1, "deploys", None);
        let (_, producer) = admitted.expect("admitted");
        backend
            .dispatch(crate::Msg::SidebarStreamSnapshot {
                stream_id: 1,
                tab: id.clone(),
                producer,
                snapshot: stream_snapshot(
                    r#"{"rows":[{"id":"api","label":"api"}],
                        "actions":[{"id":"rollback","key":"r","label":"roll back","confirm":true},
                                   {"id":"remove","key":"d","label":"remove","close":true}]}"#,
                ),
            })
            .expect("snapshot");
        backend.render();
        while events.try_recv().is_ok() {}

        send_sidebar_key(&mut backend, KeyCode::Char('r'), KeyMods::NONE);
        assert!(events.try_recv().is_err(), "the first press only arms");
        let text = backend.capture_frame().to_fixed_grid_lines().join("\n");
        assert!(text.contains("Again to roll back"), "{text}");
        send_sidebar_key(&mut backend, KeyCode::Char('r'), KeyMods::NONE);
        assert_eq!(
            events.try_recv().as_deref(),
            Ok("{\"action\":\"rollback\",\"row\":\"api\"}\n")
        );

        send_sidebar_key(&mut backend, KeyCode::Char('x'), KeyMods::NONE);
        assert!(events.try_recv().is_err(), "the ✕ arms first");
        send_sidebar_key(&mut backend, KeyCode::Char('x'), KeyMods::NONE);
        assert_eq!(
            events.try_recv().as_deref(),
            Ok("{\"action\":\"remove\",\"row\":\"api\"}\n")
        );
    });
}
