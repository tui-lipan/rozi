//! The desktop windows of this process, so choosing a pane or workspace another window shows can
//! bring that window forward instead of doing nothing.
//!
//! rozi-desktop runs every window on one event loop thread, so the registry is thread-local. Each
//! window keeps its own entry current after every update; a window that has gone is dropped the
//! first time the host refuses to focus it.

use std::cell::RefCell;

use tui_lipan::host::HostWindowId;
use tui_lipan::prelude::*;

use crate::layout::shared::{ClientId, WindowToken};
use crate::pane::id::PaneId;
use crate::session::remote::RemoteTarget;
use crate::{AppRoot, Msg};

/// Which part of a session a window shows: its main view (`token` `None`), or the workspaces a
/// detached window owns.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Shows {
    session: String,
    remote: Option<RemoteTarget>,
    token: Option<WindowToken>,
    /// The window's client of the session, once attached.
    client: Option<ClientId>,
}

/// What another window is asked to bring into view before it is focused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reveal {
    Workspace(usize),
    Pane(PaneId),
    /// Open a new pane on this workspace.
    NewPane(usize),
}

struct Entry {
    host: HostWindowId,
    shows: Option<Shows>,
    reveal: Callback<Reveal>,
}

thread_local! {
    static WINDOWS: RefCell<Vec<Entry>> = const { RefCell::new(Vec::new()) };
}

fn shows(ctx: &Context<AppRoot>) -> Option<Shows> {
    let attachment = ctx.state.current();
    Some(Shows {
        session: attachment.session_name.clone()?,
        remote: attachment.remote_target.clone(),
        token: ctx.state.desktop_window,
        client: attachment.shared.as_ref().map(|shared| shared.client_id),
    })
}

/// Record what this window shows. Cheap when nothing changed.
pub(crate) fn sync(ctx: &Context<AppRoot>) {
    let Some(host) = ctx.host().window_id() else {
        return;
    };
    let shows = shows(ctx);
    WINDOWS.with_borrow_mut(|windows| {
        if let Some(entry) = windows.iter_mut().find(|entry| entry.host == host) {
            entry.shows = shows;
        } else {
            windows.push(Entry {
                host,
                shows,
                reveal: ctx.link().callback(Msg::RevealFromWindow),
            });
        }
    });
}

pub(crate) fn has_multiple_windows() -> bool {
    WINDOWS.with_borrow(|windows| windows.len() > 1)
}

/// How many windows of this process show session `session` on `remote`. Each is a client of the
/// session, and none of them is somebody else sharing it.
pub(crate) fn windows_showing(session: &str, remote: Option<&RemoteTarget>) -> u32 {
    WINDOWS.with_borrow(|windows| {
        windows
            .iter()
            .filter_map(|entry| entry.shows.as_ref())
            .filter(|shows| shows.session == session && shows.remote.as_ref() == remote)
            .count() as u32
    })
}

/// The clients of session `session` on `remote` that are windows of this process.
pub(crate) fn own_clients(session: &str, remote: Option<&RemoteTarget>) -> Vec<ClientId> {
    WINDOWS.with_borrow(|windows| {
        windows
            .iter()
            .filter_map(|entry| entry.shows.as_ref())
            .filter(|shows| shows.session == session && shows.remote.as_ref() == remote)
            .filter_map(|shows| shows.client)
            .collect()
    })
}

/// Stand in for another window of this process showing `session` through `client`; `None` forgets
/// every window.
#[cfg(test)]
pub(crate) fn pretend_window(window: Option<(u64, &str, ClientId)>) {
    WINDOWS.with_borrow_mut(|windows| match window {
        Some((host, session, client)) => windows.push(Entry {
            host: HostWindowId(host),
            shows: Some(Shows {
                session: session.into(),
                remote: None,
                token: Some(host),
                client: Some(client),
            }),
            reveal: Callback::new(|_| {}),
        }),
        None => windows.clear(),
    });
}

/// Forget this window, which is closing.
pub(crate) fn forget(ctx: &Context<AppRoot>) {
    if let Some(host) = ctx.host().window_id() {
        WINDOWS.with_borrow_mut(|windows| windows.retain(|entry| entry.host != host));
    }
}

/// Bring workspace `index` forward in the window that shows it, when that is not this one: that
/// window reveals `what` and the host focuses it. Returns whether another window took it.
pub(crate) fn reveal_elsewhere(ctx: &mut Context<AppRoot>, index: usize, what: Reveal) -> bool {
    let Some(workspace) = ctx.state.current().workspaces.get(index) else {
        return false;
    };
    // An empty workspace of the main view is one this window can take for itself.
    if workspace.window == ctx.state.desktop_window
        || (workspace.window.is_none() && workspace.panes.is_empty())
    {
        return false;
    }
    let attachment = ctx.state.current();
    let Some(session) = attachment.session_name.as_ref() else {
        return false;
    };
    let own = ctx.host().window_id();
    let target = WINDOWS.with_borrow(|windows| {
        windows
            .iter()
            // Each window attaches as a different client of the same session.
            .find(|entry| {
                Some(entry.host) != own
                    && entry.shows.as_ref().is_some_and(|shows| {
                        &shows.session == session
                            && shows.remote == attachment.remote_target
                            && shows.token == workspace.window
                    })
            })
            .map(|entry| (entry.host, entry.reveal.clone()))
    });
    let Some((host, reveal)) = target else {
        return false;
    };
    if ctx.host().focus_window(host).is_err() {
        WINDOWS.with_borrow_mut(|windows| windows.retain(|entry| entry.host != host));
        return false;
    }
    reveal.emit(what);
    true
}

/// Another window handed this one `what` to show; it has already asked the host for focus.
pub(crate) fn revealed(ctx: &mut Context<AppRoot>, what: Reveal) -> Update {
    match what {
        Reveal::Pane(pane) => {
            if !crate::ops::focus::focus_pane_anywhere(ctx, pane) {
                return Update::none();
            }
        }
        Reveal::Workspace(index) => {
            if !ctx.state.shows_workspace(index) {
                return Update::none();
            }
            crate::ops::focus::switch_workspace(&mut ctx.state, index);
            crate::ops::focus::request_current_pane_focus(ctx);
        }
        Reveal::NewPane(index) => {
            if !ctx.state.shows_workspace(index) {
                return Update::none();
            }
            return crate::update::sidebar::spawn_new_pane(ctx, index);
        }
    }
    Update::full()
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use tui_lipan::FloatRect;
    use tui_lipan::TestBackend;
    use tui_lipan::host::HostCall;

    use super::*;
    use crate::input::Action;
    use crate::state::Pane;

    /// A main window of session `demo` whose workspace 1 holds pane 7 and belongs to window token
    /// 9, which host window 5 shows. Returns what window 5 was asked to reveal.
    fn main_window_beside_window_nine() -> (TestBackend<AppRoot>, Rc<RefCell<Vec<Reveal>>>) {
        let mut backend = TestBackend::new(AppRoot::default());
        let attachment = backend.state_mut().current_mut();
        attachment.session_name = Some("demo".into());
        attachment.workspaces[1]
            .panes
            .push(Pane::new(7, 100, FloatRect::default()));
        attachment.workspaces[1].window = Some(9);
        let revealed = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&revealed);
        WINDOWS.with_borrow_mut(|windows| {
            windows.push(Entry {
                host: HostWindowId(5),
                shows: Some(Shows {
                    session: "demo".into(),
                    remote: None,
                    token: Some(9),
                    client: Some(5),
                }),
                reveal: Callback::new(move |what| sink.borrow_mut().push(what)),
            });
        });
        let _ = backend.take_host_calls();
        (backend, revealed)
    }

    /// A session shown in a main window and a detached window of this process is shared with
    /// nobody: the Sessions picker counts only clients of other people or processes.
    #[test]
    fn this_processs_own_windows_do_not_count_as_others_sharing_a_session() {
        use crate::session::discovery::{DiscoveredSession, DiscoveredSessionStatus};
        WINDOWS.with_borrow_mut(Vec::clear);
        let (mut backend, _) = main_window_beside_window_nine();
        backend.dispatch(Msg::RefreshPaintLayers).unwrap();
        let row = |clients| DiscoveredSession {
            name: "demo".into(),
            origin: Default::default(),
            ephemeral: false,
            host: None,
            remote_target: None,
            status: DiscoveredSessionStatus::Running {
                terminal_engine: None,
                panes: 1,
                has_layout: true,
                clients,
                effective_protocol: None,
                rozi_version: None,
            },
        };
        let presence = crate::view::vocabulary::session_row_presence(backend.state(), &row(2));
        assert_eq!(crate::view::vocabulary::other_clients(&row(2), presence), 0);
        assert_eq!(crate::view::vocabulary::other_clients(&row(3), presence), 1);
        WINDOWS.with_borrow_mut(Vec::clear);
    }

    /// Choosing a workspace that a detached window shows used to do nothing at all: the window that
    /// shows it has to bring it forward and take focus, from a workspace key or `rozi workspace`.
    #[test]
    fn choosing_another_windows_workspace_raises_that_window() {
        for by_command in [false, true] {
            WINDOWS.with_borrow_mut(Vec::clear);
            let (mut backend, revealed) = main_window_beside_window_nine();

            if by_command {
                let (reply, response) = std::sync::mpsc::channel();
                backend
                    .dispatch(Msg::ControlRequest(crate::control::ControlEnvelope {
                        request: crate::control::ControlRequest {
                            command: crate::control::ControlCommand::SwitchWorkspace { index: 2 },
                            source_pane: None,
                            source_session: None,
                            extension: None,
                            caller_context: None,
                            credential: None,
                        },
                        reply,
                        worker: None,
                        caller: None,
                    }))
                    .expect("workspace command");
                assert!(response.recv().unwrap().ok);
            } else {
                backend
                    .dispatch(Msg::RunAction(Action::SwitchWorkspace(1)))
                    .expect("switch workspace");
            }

            assert_eq!(*revealed.borrow(), [Reveal::Workspace(1)], "{by_command}");
            assert!(
                backend
                    .take_host_calls()
                    .contains(&HostCall::FocusWindow(HostWindowId(5)))
            );
            assert_eq!(backend.state().current().active_workspace, 0);
        }
    }

    /// "New pane" under another window's workspace switched the main window there and opened a
    /// pane the server then refused. The window that owns the workspace opens it instead.
    #[test]
    fn a_new_pane_for_another_windows_workspace_opens_in_that_window() {
        crate::test_support::on_large_stack(|| {
            let (mut backend, revealed) = main_window_beside_window_nine();
            let state = backend.state_mut();
            state.sidebar.shown = [true, false];
            state.sidebar.panels[0].active_tab = Some(crate::config::SidebarTabId::new("panes"));
            let index = backend
                .state()
                .sidebar_rows(&crate::config::SidebarTab::Panes)
                .iter()
                .position(|item| {
                    matches!(
                        item.target,
                        crate::state::RowTarget::NewPane { workspace: 1 }
                    )
                })
                .expect("workspace 2 has a new-pane row");

            backend
                .dispatch(Msg::SidebarRowActivate { panel: 0, index })
                .expect("activate new pane");

            assert_eq!(*revealed.borrow(), [Reveal::NewPane(1)]);
            let attachment = backend.state().current();
            assert_eq!(attachment.active_workspace, 0);
            assert_eq!(attachment.workspaces[1].panes.len(), 1);
        });
    }
}
