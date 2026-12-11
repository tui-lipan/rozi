//! Desktop windows that own workspaces of this session.
//!
//! The layout controller arranges the main view; a client attached as a desktop window
//! ([`protocol::Capability::WindowWorkspaces`]) arranges the workspaces the shared layout gives its
//! window. Each writer's commits land only on its own workspaces (see
//! [`crate::layout::shared::merge_commit`]), so writers do not reject each other's revisions:
//! a commit is stale only when someone else changed one of the committer's own workspaces since
//! the revision it was based on.
//!
//! A window that detaches gives its workspaces back to the main view at once. One that drops off
//! the network, or that was handed workspaces and never attached, keeps them for
//! [`ABSENT_WINDOW_HOLD`] so a reconnect finds them where it left them.

use super::*;
use crate::layout::shared::{LayoutWriter, WindowToken};

/// How long workspaces wait for a window that is not attached before they return to the main view.
pub(super) const ABSENT_WINDOW_HOLD: Duration = Duration::from_secs(20);

/// Who last changed each part of the shared layout, so a commit based on an older revision is
/// refused only when it would undo someone else's change to what the committer arranges.
#[derive(Default)]
pub(super) struct LayoutAuthorship {
    /// The revision and author of the last change to each workspace, by index.
    workspaces: HashMap<usize, (u64, ClientId)>,
    /// The revision and author of the last change to the document's canvas and geometry.
    document: Option<(u64, ClientId)>,
}

impl SessionServer {
    /// What `client_id` may arrange: the main view as the lease holder, or the workspaces of the
    /// desktop window it draws. `None` for a client that may not write the layout.
    pub(super) fn layout_writer(&self, client_id: ClientId) -> Option<LayoutWriter> {
        if self.client_read_only(client_id) {
            return None;
        }
        if let Some(window) = self.client(client_id).and_then(|client| client.window) {
            return self
                .client_allows(client_id, protocol::Permission::Layout)
                .then_some(LayoutWriter::Window(window));
        }
        self.is_controller(client_id)
            .then_some(LayoutWriter::Controller)
    }

    /// `proposed` as it lands from `writer`: its own workspaces from `proposed`, the rest as the
    /// server holds them (see [`crate::layout::shared::merge_commit`]).
    ///
    /// A pane closed in a workspace someone else arranges leaves the server before that writer's
    /// commit takes it out of the layout, and the writer may never send that commit: a window can
    /// close first. The workspaces kept from the current layout therefore drop panes the server no
    /// longer has, so no revision refers to one and every later commit still validates.
    pub(super) fn merge_layout_commit(
        &self,
        current: &SharedLayout,
        proposed: SharedLayout,
        writer: LayoutWriter,
    ) -> SharedLayout {
        let editable = writer.editable(current, &proposed);
        let mut merged = crate::layout::shared::merge_commit(current, proposed, writer);
        let dead: Vec<PaneId> = merged
            .workspaces
            .iter()
            .filter(|workspace| !editable.contains(&workspace.index))
            .flat_map(|workspace| &workspace.panes)
            .filter(|pane| !self.holds_shared_pane(pane.pane_id, pane.generation))
            .map(|pane| pane.pane_id)
            .collect();
        for pane_id in dead {
            merged.remove_pane(pane_id);
        }
        merged
    }

    fn holds_shared_pane(&self, pane_id: PaneId, generation: u64) -> bool {
        self.panes
            .get(&pane_id)
            .is_some_and(|pane| pane.generation == generation)
    }

    /// Whether `client_id` may drive shared pane `pane_id`: resize its terminal, close it, or set
    /// what it reports. The lease holder drives the panes of the main view, and a desktop window
    /// the panes of its own workspaces.
    pub(super) fn may_drive_shared_pane(&self, client_id: ClientId, pane_id: PaneId) -> bool {
        let window_of_pane = self.layout.as_ref().and_then(|layout| {
            layout
                .workspaces
                .iter()
                .find(|workspace| workspace.panes.iter().any(|pane| pane.pane_id == pane_id))
                .map(|workspace| workspace.window)
        });
        match self.client(client_id).and_then(|client| client.window) {
            Some(window) => window_of_pane == Some(Some(window)),
            None => self.is_controller(client_id) && window_of_pane.flatten().is_none(),
        }
    }

    /// Whether a commit from `client_id` based on `base_rev` would overwrite a change someone
    /// else made since to what `writer` arranges.
    ///
    /// Without desktop windows only the lease holder writes, so every revision since `base_rev`
    /// was its own and the commit is stale exactly when the revisions differ.
    pub(super) fn layout_commit_is_stale(
        &self,
        client_id: ClientId,
        writer: LayoutWriter,
        base_rev: u64,
        proposed: &SharedLayout,
    ) -> bool {
        if base_rev == self.layout_rev {
            return false;
        }
        let Some(current) = self.layout.as_ref() else {
            return true;
        };
        let windowed = matches!(writer, LayoutWriter::Window(_))
            || crate::layout::shared::has_window_workspaces(current)
            || crate::layout::shared::has_window_workspaces(proposed);
        if !windowed {
            return true;
        }
        let changed_by_another = |change: Option<&(u64, ClientId)>| {
            change.is_some_and(|&(rev, author)| rev > base_rev && author != client_id)
        };
        if writer == LayoutWriter::Controller
            && changed_by_another(self.layout_authorship.document.as_ref())
        {
            return true;
        }
        writer
            .editable(current, proposed)
            .iter()
            .any(|index| changed_by_another(self.layout_authorship.workspaces.get(index)))
    }

    /// Note who changed which parts of the layout going from `previous` to `next` at `rev`.
    pub(super) fn record_layout_authorship(
        &mut self,
        previous: Option<&SharedLayout>,
        next: &SharedLayout,
        author: ClientId,
        rev: u64,
    ) {
        let authorship = &mut self.layout_authorship;
        let document_changed = previous.is_none_or(|previous| {
            (
                previous.canvas_cols,
                previous.canvas_rows,
                previous.pane_geometry,
            ) != (next.canvas_cols, next.canvas_rows, next.pane_geometry)
        });
        if document_changed {
            authorship.document = Some((rev, author));
        }
        for index in 0..crate::layout::model::WORKSPACE_COUNT {
            let before =
                previous.and_then(|layout| crate::layout::shared::workspace_at(layout, index));
            let after = crate::layout::shared::workspace_at(next, index);
            if before != after {
                authorship.workspaces.insert(index, (rev, author));
            }
        }
    }

    /// Move workspace `index` from `from` (`None` is the main view) to what `client_id` arranges,
    /// with its panes and layout. Nothing happens once `from` no longer holds it, or for a client
    /// that arranges nothing.
    pub(super) fn claim_workspace(
        &mut self,
        client_id: ClientId,
        index: usize,
        from: Option<WindowToken>,
    ) -> Vec<(Target, ServerMessage)> {
        let Some(writer) = self.layout_writer(client_id) else {
            return Vec::new();
        };
        let to = match writer {
            LayoutWriter::Controller => None,
            LayoutWriter::Window(window) => Some(window),
        };
        let Some(mut layout) = self.layout.clone() else {
            return Vec::new();
        };
        let Some(workspace) = layout
            .workspaces
            .iter_mut()
            .find(|workspace| workspace.index == index)
        else {
            return Vec::new();
        };
        if workspace.window != from || from == to {
            return Vec::new();
        }
        workspace.window = to;
        workspace.canvas = None;
        workspace.reopen = None;
        // The server's revision: the claimer has not made the change itself, so it must not take
        // the revision for the echo of its own commit and skip it.
        self.publish_shared_layout(layout, 0, false)
    }

    /// Give every workspace of `windows` back to the main view, as a revision the server authors.
    /// With `reopen`, for a window that went away without closing, each remembers its window.
    pub(super) fn release_window_workspaces(
        &mut self,
        windows: &[WindowToken],
        reopen: bool,
    ) -> Vec<(Target, ServerMessage)> {
        for window in windows {
            self.absent_windows.remove(window);
        }
        let Some(mut layout) = self.layout.clone() else {
            return Vec::new();
        };
        if !crate::layout::shared::release_windows(&mut layout, windows, reopen) {
            return Vec::new();
        }
        // A window that closed a pane and left before committing its removal.
        let dead: Vec<PaneId> = layout
            .workspaces
            .iter()
            .flat_map(|workspace| &workspace.panes)
            .filter(|pane| !self.holds_shared_pane(pane.pane_id, pane.generation))
            .map(|pane| pane.pane_id)
            .collect();
        for pane_id in dead {
            layout.remove_pane(pane_id);
        }
        self.publish_shared_layout(layout, 0, false)
    }

    /// A desktop window detached: it gives its workspaces back to the main view now, unless
    /// another client still draws the same window. A window that drops off instead keeps them for
    /// [`ABSENT_WINDOW_HOLD`] (see [`Self::expire_absent_windows`]).
    pub(super) fn window_detached(&mut self, window: WindowToken) {
        if self
            .clients
            .iter()
            .any(|client| client.attached && client.window == Some(window))
        {
            return;
        }
        for (target, message) in self.release_window_workspaces(&[window], false) {
            self.enqueue(0, target, message);
        }
    }

    /// Return the workspaces of every window that has stayed away for [`ABSENT_WINDOW_HOLD`]: one
    /// that dropped off, or one whose workspaces were handed over and that never attached.
    pub(super) fn expire_absent_windows(&mut self) {
        let Some(layout) = self.layout.as_ref() else {
            self.absent_windows.clear();
            return;
        };
        let now = Instant::now();
        let mut expired = Vec::new();
        let present: Vec<WindowToken> = crate::layout::shared::window_tokens(layout);
        self.absent_windows
            .retain(|window, _| present.contains(window));
        for window in present {
            if self
                .clients
                .iter()
                .any(|client| client.attached && client.window == Some(window))
            {
                self.absent_windows.remove(&window);
                continue;
            }
            let since = *self.absent_windows.entry(window).or_insert(now);
            if now.saturating_duration_since(since) >= ABSENT_WINDOW_HOLD {
                expired.push(window);
            }
        }
        if !expired.is_empty() {
            for (target, message) in self.release_window_workspaces(&expired, true) {
                self.enqueue(0, target, message);
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::layout::shared::{SHARED_LAYOUT_VERSION, SharedWorkspace};
    use crate::session::server::tests::{add_client, attach_client};
    use std::os::unix::net::UnixStream;

    const WINDOW: WindowToken = 7;

    fn attach_window(server: &mut SessionServer) -> (ClientId, UnixStream) {
        let (id, stream) = add_client(server);
        server.handle_message(
            id,
            ClientMessage::Attach {
                capabilities: Some(protocol::Capabilities::current()),
                session: server.session_name.clone(),
                protocol_version: PROTOCOL_VERSION,
                min_protocol_version: PROTOCOL_VERSION,
                label: format!("window-{id}"),
                read_only: false,
                shares_filesystem: true,
                expected_server_nonce: None,
                handoff_token: None,
                window: Some(WINDOW),
            },
        );
        assert!(server.client_attached(id));
        (id, stream)
    }

    fn workspace(index: usize, name: &str, window: Option<WindowToken>) -> SharedWorkspace {
        let mut workspace = crate::session::server::tests::shared_layout_for_panes(&[])
            .workspaces
            .remove(0);
        workspace.index = index;
        workspace.name = Some(name.to_string());
        workspace.window = window;
        workspace
    }

    fn layout(workspaces: Vec<SharedWorkspace>) -> SharedLayout {
        SharedLayout {
            version: SHARED_LAYOUT_VERSION,
            pane_geometry: Default::default(),
            canvas_cols: 80,
            canvas_rows: 24,
            workspaces,
        }
    }

    fn commit(server: &mut SessionServer, client: ClientId, base_rev: u64, layout: SharedLayout) {
        server.handle_message(
            client,
            ClientMessage::CommitLayout {
                base_rev,
                layout,
                live: false,
            },
        );
    }

    fn names(server: &SessionServer) -> Vec<(usize, Option<String>, Option<WindowToken>)> {
        server
            .layout
            .as_ref()
            .expect("a layout")
            .workspaces
            .iter()
            .map(|workspace| (workspace.index, workspace.name.clone(), workspace.window))
            .collect()
    }

    /// A workspace tab dropped on another window: the window it lands on takes the workspace from
    /// the one that held it, and a claim on a workspace that has moved on since is ignored.
    #[test]
    fn a_workspace_dropped_on_another_window_moves_to_it() {
        let mut server = SessionServer::new_named("dev");
        let (main, _s1) = attach_client(&mut server);
        commit(
            &mut server,
            main,
            0,
            layout(vec![
                workspace(0, "main", None),
                workspace(1, "torn", Some(WINDOW)),
            ]),
        );
        let (window, _s2) = attach_window(&mut server);
        let claim = |server: &mut SessionServer, client, index, from| {
            server.handle_message(client, ClientMessage::ClaimWorkspace { index, from });
        };

        claim(&mut server, window, 0, None);
        assert_eq!(
            names(&server),
            vec![
                (0, Some("main".into()), Some(WINDOW)),
                (1, Some("torn".into()), Some(WINDOW))
            ]
        );

        claim(&mut server, main, 1, None);
        assert_eq!(
            names(&server)[1].2,
            Some(WINDOW),
            "1 is not the main view's to give"
        );

        let responses = server.handle_message(
            main,
            ClientMessage::ClaimWorkspace {
                index: 1,
                from: Some(WINDOW),
            },
        );
        assert_eq!(names(&server)[1], (1, Some("torn".into()), None));
        // Its own commits are echoes a client skips; this one it has to apply.
        assert!(
            responses.iter().any(|(_, message)| matches!(
                message,
                ServerMessage::LayoutCommitted { author, .. } if *author != main
            )),
            "{responses:?}"
        );
    }

    /// The main view and a window each arrange their own workspaces at once: neither undoes the
    /// other's work, and neither is refused for basing a commit on a revision the other moved on.
    #[test]
    fn a_window_and_the_main_view_each_commit_only_their_own_workspaces() {
        let mut server = SessionServer::new_named("dev");
        let (main, _s1) = attach_client(&mut server);
        commit(
            &mut server,
            main,
            0,
            layout(vec![
                workspace(0, "main", None),
                workspace(1, "torn", Some(WINDOW)),
            ]),
        );
        let (window, _s2) = attach_window(&mut server);
        assert_eq!(
            server.controller,
            Some(main),
            "a window never takes the lease"
        );

        // The window renames its workspace and tries to rename the main view's.
        commit(
            &mut server,
            window,
            1,
            layout(vec![
                workspace(0, "hijacked", None),
                workspace(1, "mine", Some(WINDOW)),
            ]),
        );
        // The main view, still on revision 1, renames its own and repeats the window's old name.
        commit(
            &mut server,
            main,
            1,
            layout(vec![
                workspace(0, "renamed", None),
                workspace(1, "torn", Some(WINDOW)),
            ]),
        );
        assert_eq!(server.layout_rev, 3);
        assert_eq!(
            names(&server),
            vec![
                (0, Some("renamed".into()), None),
                (1, Some("mine".into()), Some(WINDOW)),
            ]
        );

        // Revisions since the window's base that only the window itself made are no conflict:
        // its commits pipeline on revisions the other writer keeps moving.
        commit(
            &mut server,
            window,
            1,
            layout(vec![workspace(1, "pipelined", Some(WINDOW))]),
        );
        assert_eq!(server.layout_rev, 4);
        assert_eq!(names(&server)[1].1.as_deref(), Some("pipelined"));
        assert_eq!(names(&server)[0].1.as_deref(), Some("renamed"));

        // One that would undo the main view's change to a workspace the window takes is refused.
        commit(
            &mut server,
            main,
            4,
            layout(vec![
                workspace(0, "renamed", None),
                workspace(1, "pipelined", Some(WINDOW)),
                workspace(2, "spare", None),
            ]),
        );
        commit(
            &mut server,
            window,
            4,
            layout(vec![
                workspace(1, "pipelined", Some(WINDOW)),
                workspace(2, "claimed", Some(WINDOW)),
            ]),
        );
        assert_eq!(server.layout_rev, 5, "the stale claim was refused");
        assert_eq!(names(&server)[2], (2, Some("spare".into()), None));
    }

    /// Closing, resizing or retitling a pane goes to whoever arranges its workspace. A window
    /// whose kill was dropped saw its closed pane come back to life.
    #[test]
    fn each_writer_drives_only_the_panes_it_arranges() {
        let mut server = SessionServer::new_named("dev");
        let (main, _s1) = attach_client(&mut server);
        let (window, _s2) = attach_window(&mut server);
        let mut main_workspace = workspace(0, "main", None);
        let mut window_workspace = workspace(1, "torn", Some(WINDOW));
        main_workspace.panes = crate::session::server::tests::shared_layout_for_panes(&[(1, 1)])
            .workspaces
            .remove(0)
            .panes;
        window_workspace.panes = crate::session::server::tests::shared_layout_for_panes(&[(2, 1)])
            .workspaces
            .remove(0)
            .panes;
        server.layout = Some(layout(vec![main_workspace, window_workspace]));

        assert!(server.may_drive_shared_pane(main, 1));
        assert!(!server.may_drive_shared_pane(main, 2));
        assert!(server.may_drive_shared_pane(window, 2));
        assert!(!server.may_drive_shared_pane(window, 1));
    }

    /// A window that closes a pane and leaves before committing the pane's removal must not leave
    /// the layout naming a pane the server no longer has: every later commit and spawn would be
    /// refused.
    #[test]
    fn a_pane_closed_by_a_window_that_leaves_does_not_outlive_it_in_the_layout() {
        let mut server = SessionServer::new_named("dev");
        let (main, _s1) = attach_client(&mut server);
        let (window, _s2) = attach_window(&mut server);
        server
            .panes
            .insert(1, crate::session::server::tests::test_pane(1));
        server
            .panes
            .insert(2, crate::session::server::tests::test_pane(1));
        let with_panes = |index, name, window, panes: &[(PaneId, u64)]| {
            let mut workspace = workspace(index, name, window);
            workspace.panes = crate::session::server::tests::shared_layout_for_panes(panes)
                .workspaces
                .remove(0)
                .panes;
            workspace
        };
        server.layout = Some(layout(vec![
            with_panes(0, "main", None, &[(1, 1)]),
            with_panes(1, "torn", Some(WINDOW), &[(2, 1)]),
        ]));

        server.handle_message(
            window,
            ClientMessage::Kill {
                pane_id: 2,
                local: false,
                generation: 1,
            },
        );
        // Until the window commits, the main view still commits around its workspace.
        let rev = server.layout_rev;
        commit(
            &mut server,
            main,
            rev,
            layout(vec![with_panes(0, "renamed", None, &[(1, 1)])]),
        );
        assert_eq!(server.layout_rev, rev + 1, "the main view's commit landed");

        server.process_client_frame(window, Frame::Control(ClientMessage::Detach));
        let layout = server.layout.clone().expect("a layout");
        assert!(server.validate_shared_layout_against_panes(&layout));
        assert_eq!(names(&server)[1], (1, Some("torn".into()), None));
    }

    /// A commit that leaves a window's workspaces as they are is no revision: every other writer
    /// would have one more to answer.
    #[test]
    fn a_commit_that_changes_nothing_is_not_published() {
        let mut server = SessionServer::new_named("dev");
        let (main, _s1) = attach_client(&mut server);
        let document = layout(vec![
            workspace(0, "main", None),
            workspace(1, "torn", Some(WINDOW)),
        ]);
        commit(&mut server, main, 0, document.clone());
        let (window, _s2) = attach_window(&mut server);
        let mut unchanged = document;
        unchanged.canvas_cols = 40;
        let responses = server.handle_message(
            window,
            ClientMessage::CommitLayout {
                base_rev: 1,
                layout: unchanged,
                live: false,
            },
        );
        assert_eq!(server.layout_rev, 1);
        assert!(
            matches!(
                responses.as_slice(),
                [(
                    Target::Sender,
                    ServerMessage::LayoutCommitted { rev: 1, .. }
                )]
            ),
            "only the writer hears its commit stands: {responses:?}"
        );
    }

    #[test]
    fn a_window_that_detaches_gives_its_workspaces_back_at_once() {
        let mut server = SessionServer::new_named("dev");
        let (main, _s1) = attach_client(&mut server);
        commit(
            &mut server,
            main,
            0,
            layout(vec![
                workspace(0, "main", None),
                workspace(1, "torn", Some(WINDOW)),
            ]),
        );
        let (window, _s2) = attach_window(&mut server);
        server.process_client_frame(window, Frame::Control(ClientMessage::Detach));
        assert_eq!(
            names(&server),
            vec![
                (0, Some("main".into()), None),
                (1, Some("torn".into()), None)
            ]
        );
        assert_eq!(
            reopen(&server),
            [None, None],
            "a closed window is not reopened"
        );
    }

    /// A window that drops off, or that is handed workspaces and never attaches, keeps them for a
    /// while so a reconnect finds them, then the main view gets them back, marked to reopen.
    #[test]
    fn an_absent_window_keeps_its_workspaces_until_the_hold_ends() {
        let mut server = SessionServer::new_named("dev");
        let (main, _s1) = attach_client(&mut server);
        commit(
            &mut server,
            main,
            0,
            layout(vec![workspace(1, "torn", Some(WINDOW))]),
        );
        server.expire_absent_windows();
        assert_eq!(names(&server), vec![(1, Some("torn".into()), Some(WINDOW))]);

        let long_ago = Instant::now()
            .checked_sub(ABSENT_WINDOW_HOLD + Duration::from_secs(1))
            .expect("a monotonic clock that has run a while");
        server.absent_windows.insert(WINDOW, long_ago);
        server.expire_absent_windows();
        assert_eq!(names(&server), vec![(1, Some("torn".into()), None)]);
        assert_eq!(
            reopen(&server),
            [Some(WINDOW)],
            "a window that went away without closing opens again on the next desktop start"
        );
    }

    fn reopen(server: &SessionServer) -> Vec<Option<WindowToken>> {
        let layout = server.layout.as_ref().expect("a layout");
        layout
            .workspaces
            .iter()
            .map(|workspace| workspace.reopen)
            .collect()
    }
}
