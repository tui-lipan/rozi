//! The Worktrees tab: the checkouts of the focused pane's repository, on the session's host.
//!
//! It follows the focused pane the way the Files and Git tabs do, and refreshes on the same signal
//! they do — a new root, a finished command, or the repository refresh tick — so a checkout added
//! from a shell appears without a manual refresh. Git runs on the session host's worktree worker;
//! nothing here blocks the UI.

use tui_lipan::prelude::*;

use crate::AppRoot;
use crate::session::protocol::{WorktreeRequest, WorktreeResult};
use crate::state::SidebarWorktrees;

/// The tab's stable id, as `[sidebar] tabs` and panel placement name it.
pub(crate) const TAB_ID: &str = "worktrees";

pub(crate) fn worktrees_active(ctx: &Context<AppRoot>) -> bool {
    ctx.state.sidebar_shown()
        && ctx
            .state
            .visible_sidebar_tabs()
            .any(|id| id.as_str() == TAB_ID)
}

/// Whether the repository the tab lists is still the focused pane's. Compared by borrow: this runs
/// after every message, so the steady state must not allocate.
pub(crate) fn source_is_current(ctx: &Context<AppRoot>) -> bool {
    let listing = &ctx.state.sidebar.worktrees;
    match crate::ops::worktrees::repository_scope_ref(&ctx.state) {
        Ok((cwd, target)) => listing
            .source
            .as_ref()
            .is_some_and(|(listed_target, listed_cwd)| {
                listed_cwd == cwd && listed_target.as_ref() == target
            }),
        Err(reason) => listing.source.is_none() && listing.unavailable.as_deref() == Some(reason),
    }
}

/// Chokepoint: keep the tab on the focused pane's repository and ask for its checkouts whenever
/// the repository refresh signal moves. Returns whether what the tab shows changed.
pub(crate) fn sync_worktrees_tab(ctx: &mut Context<AppRoot>) -> bool {
    if !worktrees_active(ctx) {
        return false;
    }
    let mut changed = false;
    if ctx.state.sidebar.worktrees.source_epoch != Some(ctx.state.runtime_epoch) {
        let listing = &mut ctx.state.sidebar.worktrees;
        listing.source_epoch = Some(ctx.state.runtime_epoch);
        listing.pending = None;
        listing.pending_status = None;
        listing.requested_token = None;
        listing.list_refresh = Default::default();
        listing.status_refresh = Default::default();
    }
    // A session that has just opened has no focused-pane repository for a moment. Keep showing
    // the last list through that rather than clearing it and filling it back in.
    let hold = ctx.state.sidebar.worktrees.source.is_some()
        && crate::ops::worktrees::repository_scope_pending(&ctx.state);
    if !hold && !source_is_current(ctx) {
        let listing = match crate::ops::worktrees::repository_scope(&ctx.state) {
            Ok((cwd, target)) => {
                // Start from the last list for this repository rather than an empty one, so moving
                // between projects swaps rows instead of flashing a loading state.
                let cached = ctx
                    .state
                    .worktree_lists
                    .get_repository(target.as_ref(), &cwd);
                // Moving into another checkout of the repository on screen keeps what is known
                // about its sessions too, until the host's next answer replaces it.
                let previous = &ctx.state.sidebar.worktrees;
                let same_repository = previous
                    .source
                    .as_ref()
                    .is_some_and(|(previous_target, _)| *previous_target == target)
                    && previous.entries.iter().any(|tree| tree.path == cwd);
                SidebarWorktrees {
                    source_epoch: Some(ctx.state.runtime_epoch),
                    statuses: if same_repository {
                        previous.statuses.clone()
                    } else {
                        ctx.state.worktree_statuses.get(target.as_ref(), &cwd)
                    },
                    loaded: cached.is_some(),
                    entries: cached.map(<[_]>::to_vec).unwrap_or_default(),
                    sessions: if same_repository {
                        previous.sessions.clone()
                    } else {
                        Default::default()
                    },
                    source: Some((target, cwd)),
                    ..SidebarWorktrees::default()
                }
            }
            Err(reason) => SidebarWorktrees {
                source_epoch: Some(ctx.state.runtime_epoch),
                unavailable: Some(reason.to_string()),
                ..SidebarWorktrees::default()
            },
        };
        ctx.state.sidebar.worktrees = listing;
        // A confirmation belongs to the listing it was armed in. Another repository, or the same
        // path on another host, can have a checkout at that path that must not inherit it.
        if matches!(
            ctx.state.sidebar.pending_row_close,
            Some(crate::state::SidebarClose::Worktree { .. })
        ) {
            ctx.state.sidebar.pending_row_close = None;
        }
        changed = true;
    }
    let listing = &ctx.state.sidebar.worktrees;
    if !hold
        && listing.source.is_some()
        && listing.pending.is_none()
        && listing.requested_token != Some(ctx.state.sidebar.git_refresh_token)
        && (listing.list_refresh.failures == 0 || listing.list_refresh.ready())
    {
        request_list(ctx);
    }
    changed
}

/// Ask the session host for the listed repository's checkouts, and which sessions use them.
pub(crate) fn request_list(ctx: &mut Context<AppRoot>) {
    let Some((_, cwd)) = ctx.state.sidebar.worktrees.source.clone() else {
        return;
    };
    let Some(client) = ctx.state.current().session_client.clone() else {
        return;
    };
    if ctx.state.sidebar.worktrees.pending.is_some() {
        return;
    }
    let id = crate::ops::worktrees::request_id(ctx);
    let listing = &mut ctx.state.sidebar.worktrees;
    listing.pending = Some(id);
    listing.requested_token = Some(ctx.state.sidebar.git_refresh_token);
    client.worktree(id, WorktreeRequest::List { cwd: cwd.clone() });
    if ctx.state.sidebar.worktrees.pending_status.is_none()
        && (ctx.state.sidebar.worktrees.status_refresh.failures == 0
            || ctx.state.sidebar.worktrees.status_refresh.ready())
    {
        let pending = ctx
            .state
            .worktree_picker
            .as_ref()
            .filter(|picker| {
                ctx.state
                    .sidebar
                    .worktrees
                    .source
                    .as_ref()
                    .is_some_and(|(host, root)| {
                        picker.target == *host
                            && (picker.cwd == *root
                                || picker.entries.iter().any(|tree| tree.path == *root))
                    })
            })
            .and_then(|picker| picker.pending_status);
        let id = pending.unwrap_or_else(|| crate::ops::worktrees::request_id(ctx));
        ctx.state.sidebar.worktrees.pending_status = Some(id);
        if pending.is_none() {
            client.worktree(
                id,
                WorktreeRequest::Status {
                    cwd,
                    refresh: false,
                },
            );
        }
    }
}

/// The host answered the tab's list request.
pub(crate) fn listed(ctx: &mut Context<AppRoot>, result: WorktreeResult) -> Update {
    let listing = &mut ctx.state.sidebar.worktrees;
    listing.pending = None;
    let Some((target, cwd)) = listing.source.clone() else {
        return Update::none();
    };
    match result {
        WorktreeResult::Listed {
            worktrees,
            sessions,
        } => {
            let unchanged = listing.loaded
                && listing.error.is_none()
                && listing.entries == worktrees
                && listing.sessions == sessions;
            listing.entries = worktrees.clone();
            listing.sessions = sessions;
            listing.loaded = true;
            listing.list_refresh.completed(false, false);
            listing.error = None;
            ctx.state.refresh_worktree_warnings(&cwd, &worktrees);
            ctx.state.worktree_lists.put(target, cwd, worktrees);
            if unchanged {
                // The periodic refresh usually finds nothing new; skip the repaint.
                return Update::none();
            }
        }
        WorktreeResult::Failed { message } => {
            listing
                .list_refresh
                .completed(true, crate::git::pull_requests::transient_error(&message));
            listing.loaded = true;
            listing.error = Some(message);
        }
        _ => return Update::none(),
    }
    Update::full()
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::Receiver;

    use tui_lipan::TestBackend;

    use crate::config::{SidebarTab, SidebarTabId};
    use crate::session::client::{ClientOutbound, SessionClient};
    use crate::session::protocol::{ClientMessage, WorktreeRequest, WorktreeResult};
    use crate::{AppRoot, Msg};

    const REPO: &str = "/src/repo";
    const LINKED: &str = "/src/repo-worktrees/feat";

    fn tree(path: &str, linked: bool) -> crate::git::worktrees::WorktreeInfo {
        crate::git::worktrees::WorktreeInfo {
            path: path.into(),
            branch: Some(if linked { "feat" } else { "main" }.into()),
            detached: false,
            bare: false,
            prunable: false,
            linked,
            lock: None,
        }
    }

    /// A Worktrees tab on screen, following a focused pane in `REPO`, on a session whose outgoing
    /// messages the test reads.
    fn backend() -> (TestBackend<AppRoot>, Receiver<ClientOutbound>) {
        crate::test_support::isolate_user_dirs();
        let mut backend = TestBackend::new(AppRoot::default());
        let (client, outbound) = SessionClient::test_channel();
        let state = backend.state_mut();
        state.sidebar.shown = [true, false];
        state.config.sidebar.tabs = vec![SidebarTab::Worktrees];
        state.sidebar.panels[0].tabs = vec![SidebarTabId::new(super::TAB_ID)];
        state.sidebar.panels[0].active_tab = Some(SidebarTabId::new(super::TAB_ID));
        state.current_mut().session_client = Some(client);
        let mut shared = crate::state::SharedSessionState::new(1);
        shared.controller = Some(1);
        state.current_mut().shared = Some(shared);
        report_location(&mut backend, REPO);
        (backend, outbound)
    }

    /// The focused pane reports that its shell is in `root`, as its runtime state does.
    fn report_location(backend: &mut TestBackend<AppRoot>, root: &str) {
        let state = backend.state_mut();
        let focused = state.focused_pane().expect("a focused pane");
        let terminal = &mut crate::pane::lifecycle::find_pane_mut(state, focused)
            .unwrap()
            .terminal;
        terminal.cwd = Some(root.into());
        terminal.project_root = Some(root.into());
        terminal.runtime_sequence += 1;
    }

    /// Any message runs the chokepoint that keeps the tab in step with the focused pane.
    fn nudge(backend: &mut TestBackend<AppRoot>) {
        backend.dispatch(Msg::SidebarPointerMoved(0)).unwrap();
    }

    fn sent_worktree_requests(outbound: &Receiver<ClientOutbound>) -> Vec<(u64, WorktreeRequest)> {
        outbound
            .try_iter()
            .filter_map(|message| match message {
                ClientOutbound::Control(ClientMessage::Worktree {
                    request_id,
                    request,
                }) if !matches!(request, WorktreeRequest::Status { .. }) => {
                    Some((request_id, request))
                }
                _ => None,
            })
            .collect()
    }

    fn list(backend: &mut TestBackend<AppRoot>, request_id: u64) {
        let epoch = backend.state().runtime_epoch;
        backend
            .dispatch(Msg::SessionWorktreeResult {
                epoch,
                request_id,
                result: WorktreeResult::Listed {
                    worktrees: vec![tree(REPO, false), tree(LINKED, true)],
                    sessions: Default::default(),
                },
            })
            .unwrap();
    }

    #[test]
    fn the_tab_follows_the_focused_repository_and_caches_its_checkouts() {
        crate::test_support::on_large_stack(|| {
            let (mut backend, outbound) = backend();
            nudge(&mut backend);
            let requests = sent_worktree_requests(&outbound);
            let [(id, WorktreeRequest::List { cwd })] = requests.as_slice() else {
                panic!("one list request, got {requests:?}");
            };
            assert_eq!(cwd, REPO);
            assert_eq!(
                backend.state().sidebar.worktrees.source,
                Some((None, REPO.into()))
            );

            list(&mut backend, *id);
            let state = backend.state();
            assert_eq!(state.sidebar.worktrees.entries.len(), 2);
            assert_eq!(
                state.worktree_lists.get(None, REPO).map(<[_]>::len),
                Some(2)
            );
            // Nothing moved the refresh signal, so no second list is asked for.
            nudge(&mut backend);
            assert!(sent_worktree_requests(&outbound).is_empty());
        });
    }

    #[test]
    fn a_new_attachment_retries_status_and_drops_the_old_reply() {
        crate::test_support::on_large_stack(|| {
            let (mut backend, outbound) = backend();
            nudge(&mut backend);
            let old_epoch = backend.state().runtime_epoch;
            let old_status = backend.state().sidebar.worktrees.pending_status.unwrap();
            sent_worktree_requests(&outbound);
            backend.state_mut().runtime_epoch = old_epoch.wrapping_add(1);
            nudge(&mut backend);
            let new_status = backend.state().sidebar.worktrees.pending_status.unwrap();
            assert_ne!(old_status, new_status);
            backend
                .dispatch(Msg::SessionWorktreeResult {
                    epoch: old_epoch,
                    request_id: old_status,
                    result: WorktreeResult::Statuses {
                        statuses: crate::git::pull_requests::WorktreeStatuses {
                            unavailable: true,
                            ..Default::default()
                        },
                    },
                })
                .unwrap();
            assert!(!backend.state().sidebar.worktrees.statuses.unavailable);
            assert_eq!(
                backend.state().sidebar.worktrees.pending_status,
                Some(new_status)
            );
        });
    }

    /// Opening a checkout's new session passes through a moment where its pane has not said where
    /// it is. The tab holds its list through that, then finds the new checkout's list by
    /// repository instead of loading it again.
    #[test]
    fn opening_a_checkouts_session_keeps_the_list_on_screen() {
        crate::test_support::on_large_stack(|| {
            let (mut backend, outbound) = backend();
            nudge(&mut backend);
            let (id, _) = sent_worktree_requests(&outbound).remove(0);
            let epoch = backend.state().runtime_epoch;
            let running = crate::session::protocol::WorktreeSession {
                name: "wt-feat".into(),
                running: true,
            };
            backend
                .dispatch(Msg::SessionWorktreeResult {
                    epoch,
                    request_id: id,
                    result: WorktreeResult::Listed {
                        worktrees: vec![tree(REPO, false), tree(LINKED, true)],
                        sessions: [(LINKED.to_string(), vec![running.clone()])].into(),
                    },
                })
                .unwrap();

            // The new session's pane exists but has not reported its directory yet.
            {
                let state = backend.state_mut();
                let focused = state.focused_pane().unwrap();
                let terminal = &mut crate::pane::lifecycle::find_pane_mut(state, focused)
                    .unwrap()
                    .terminal;
                terminal.cwd = None;
                terminal.project_root = None;
                terminal.runtime_sequence = 0;
            }
            nudge(&mut backend);
            let listing = &backend.state().sidebar.worktrees;
            assert_eq!(
                listing.source,
                Some((None, REPO.into())),
                "the list is held"
            );
            assert_eq!(listing.entries.len(), 2);

            // It reports the checkout: the same repository's list, from the cache, still loaded.
            report_location(&mut backend, LINKED);
            nudge(&mut backend);
            let listing = &backend.state().sidebar.worktrees;
            assert_eq!(listing.source, Some((None, LINKED.into())));
            assert!(listing.loaded, "no loading state between sessions");
            assert_eq!(listing.entries.len(), 2);
            assert_eq!(listing.sessions.get(LINKED), Some(&vec![running]));
        });
    }

    /// Closing every pane leaves nothing to follow. The tab says so instead of holding the last
    /// repository's checkouts, which no pane on screen points at any more.
    #[test]
    fn closing_every_pane_drops_the_list_instead_of_holding_it() {
        crate::test_support::on_large_stack(|| {
            let (mut backend, outbound) = backend();
            nudge(&mut backend);
            let (id, _) = sent_worktree_requests(&outbound).remove(0);
            list(&mut backend, id);
            assert_eq!(backend.state().sidebar.worktrees.entries.len(), 2);

            {
                // Attached: the attach that delivered the panes is over.
                backend.state_mut().current_mut().pending_session_attach = None;
                let workspace = backend.state_mut().active_workspace_mut();
                workspace.panes.clear();
                workspace.focused_pane = None;
            }
            nudge(&mut backend);
            let listing = &backend.state().sidebar.worktrees;
            assert_eq!(listing.source, None);
            assert!(listing.entries.is_empty(), "{:?}", listing.entries);
            assert_eq!(
                listing.unavailable.as_deref(),
                Some("Focus a pane in a Git repository")
            );
            assert!(sent_worktree_requests(&outbound).is_empty());
        });
    }

    fn stale_lock() -> Option<crate::git::worktrees::WorktreeLock> {
        Some(crate::git::worktrees::WorktreeLock {
            reason: "claude session feat (pid 9 start 1)".into(),
            stale: true,
        })
    }

    /// A stale lock does not hide the ✕: its removal asks the host to lift the lock first.
    #[test]
    fn a_stale_locked_checkout_is_removed_with_its_lock_lifted() {
        crate::test_support::on_large_stack(|| {
            let (mut backend, outbound) = backend();
            nudge(&mut backend);
            let (id, _) = sent_worktree_requests(&outbound).remove(0);
            list(&mut backend, id);
            backend.state_mut().sidebar.worktrees.entries[1].lock = stale_lock();
            let close = Msg::SidebarRowClose { panel: 0, index: 2 };

            backend.dispatch(close.clone()).unwrap();
            assert!(sent_worktree_requests(&outbound).is_empty(), "arms first");
            backend.dispatch(close).unwrap();
            let requests = sent_worktree_requests(&outbound);
            let [(_, WorktreeRequest::Remove { unlock_stale, .. })] = requests.as_slice() else {
                panic!("one remove request, got {requests:?}");
            };
            assert!(*unlock_stale);
        });
    }

    /// In the picker, Ctrl+K on a clean checkout arms like the session picker's kill: nothing is
    /// sent until the second press, which removes without forcing.
    #[test]
    fn the_picker_arms_a_clean_removal_before_sending_it() {
        crate::test_support::on_large_stack(|| {
            let (mut backend, outbound) = backend();
            nudge(&mut backend);
            let _ = sent_worktree_requests(&outbound);
            let mut picker = crate::state::WorktreePickerState::new(REPO.into(), None);
            picker.entries = vec![tree(REPO, false), tree(LINKED, true)];
            picker.selected = 1;
            backend.state_mut().worktree_picker = Some(picker);

            backend.dispatch(Msg::WorktreeRemoveSelected).unwrap();
            assert!(sent_worktree_requests(&outbound).is_empty(), "arms first");
            assert_eq!(
                backend
                    .state()
                    .worktree_picker
                    .as_ref()
                    .and_then(|picker| picker.pending_remove.as_ref())
                    .map(|pending| pending.kind),
                Some(crate::state::PendingWorktreeRemoveKind::Clean)
            );

            backend.dispatch(Msg::WorktreeRemoveSelected).unwrap();
            let requests = sent_worktree_requests(&outbound);
            let [(_, WorktreeRequest::Remove { path, force, .. })] = requests.as_slice() else {
                panic!("one remove request, got {requests:?}");
            };
            assert_eq!((path.as_str(), *force), (LINKED, false));
        });
    }

    /// In the picker, Ctrl+K on a stale lock arms before it removes, and Ctrl+U unlocks any lock.
    #[test]
    fn the_picker_arms_a_stale_removal_and_unlocks_on_request() {
        crate::test_support::on_large_stack(|| {
            let (mut backend, outbound) = backend();
            nudge(&mut backend);
            let _ = sent_worktree_requests(&outbound);
            let mut picker = crate::state::WorktreePickerState::new(REPO.into(), None);
            let mut stale = tree(LINKED, true);
            stale.lock = stale_lock();
            picker.entries = vec![tree(REPO, false), stale];
            picker.selected = 1;
            let listing = &mut backend.state_mut().sidebar.worktrees;
            listing.entries = picker.entries.clone();
            listing.loaded = true;
            backend.state_mut().worktree_picker = Some(picker);

            backend.dispatch(Msg::WorktreeRemoveSelected).unwrap();
            assert!(sent_worktree_requests(&outbound).is_empty(), "arms first");
            assert_eq!(
                backend
                    .state()
                    .worktree_picker
                    .as_ref()
                    .and_then(|picker| picker.pending_remove.as_ref())
                    .map(|pending| pending.kind),
                Some(crate::state::PendingWorktreeRemoveKind::StaleLock)
            );
            backend.dispatch(Msg::WorktreeRemoveSelected).unwrap();
            let requests = sent_worktree_requests(&outbound);
            let [
                (
                    id,
                    WorktreeRequest::Remove {
                        force: false,
                        unlock_stale: true,
                        ..
                    },
                ),
            ] = requests.as_slice()
            else {
                panic!("one stale removal, got {requests:?}");
            };
            let epoch = backend.state().runtime_epoch;
            backend
                .dispatch(Msg::SessionWorktreeResult {
                    epoch,
                    request_id: *id,
                    result: WorktreeResult::Failed {
                        message: "worktree is locked".into(),
                    },
                })
                .unwrap();

            // A second press while the unlock runs must not queue one that can only fail.
            backend.dispatch(Msg::WorktreeUnlockSelected).unwrap();
            backend.dispatch(Msg::WorktreeUnlockSelected).unwrap();
            assert_eq!(backend.state().worktree_operations.len(), 1);
            // The failure also refreshed the tab's list; the unlock is the one mutation sent.
            let unlocks: Vec<_> = sent_worktree_requests(&outbound)
                .into_iter()
                .filter_map(|(_, request)| match request {
                    WorktreeRequest::Unlock { path, .. } => Some(path),
                    _ => None,
                })
                .collect();
            assert_eq!(unlocks, vec![LINKED.to_string()]);
            // Nor does the tab offer a removal that the queued unlock would refuse.
            let closable = |state: &crate::state::State| {
                state.worktree_tab_items().iter().any(|item| {
                    matches!(item, crate::state::WorktreeTabItem::Checkout(row)
                        if row.tree.path == LINKED && row.closable)
                })
            };
            assert!(!closable(backend.state()));
            backend.state_mut().worktree_operations.clear();
            assert!(closable(backend.state()));
        });
    }

    /// The tab listing `LINKED` under a live lock, with the list request already read.
    fn locked_listing() -> (TestBackend<AppRoot>, Receiver<ClientOutbound>) {
        let (mut backend, outbound) = backend();
        nudge(&mut backend);
        let _ = sent_worktree_requests(&outbound);
        let mut locked = tree(LINKED, true);
        locked.lock = Some(crate::git::worktrees::WorktreeLock {
            reason: "agent".into(),
            stale: false,
        });
        let listing = &mut backend.state_mut().sidebar.worktrees;
        listing.entries = vec![tree(REPO, false), locked];
        listing.loaded = true;
        (backend, outbound)
    }

    /// The locked checkout's unlock glyph. Rows: header, primary, linked checkout, "New worktree".
    const LOCKED_ROW_CLOSE: Msg = Msg::SidebarRowClose { panel: 0, index: 2 };

    /// While a newly attached session has not reported its repository, the tab keeps showing the
    /// last one. Its rows act on a host the current client may not reach, so they do nothing.
    #[test]
    fn a_held_listing_sends_nothing_through_the_new_attachment() {
        crate::test_support::on_large_stack(|| {
            let (mut backend, outbound) = locked_listing();
            let state = backend.state_mut();
            let focused = state.focused_pane().expect("a focused pane");
            let terminal = &mut crate::pane::lifecycle::find_pane_mut(state, focused)
                .unwrap()
                .terminal;
            // The focused pane has not reported where it is yet, as in a session just attached.
            terminal.cwd = None;
            terminal.project_root = None;
            nudge(&mut backend);
            assert_eq!(
                backend.state().sidebar.worktrees.source,
                Some((None, REPO.into())),
                "the last repository stays on screen"
            );

            backend.dispatch(LOCKED_ROW_CLOSE).unwrap();
            assert!(backend.state().worktree_operations.is_empty());
            assert!(sent_worktree_requests(&outbound).is_empty());
        });
    }

    /// An armed ✕ does not carry over to a checkout at the same path in the next repository listed.
    #[test]
    fn an_armed_removal_does_not_follow_its_path_to_another_listing() {
        crate::test_support::on_large_stack(|| {
            let (mut backend, outbound) = backend();
            nudge(&mut backend);
            let (id, _) = sent_worktree_requests(&outbound).remove(0);
            list(&mut backend, id);
            // Rows: header, primary, linked checkout, "New worktree".
            let close = Msg::SidebarRowClose { panel: 0, index: 2 };
            backend.dispatch(close.clone()).unwrap();
            assert!(backend.state().sidebar.pending_row_close.is_some());

            const OTHER: &str = "/src/other";
            report_location(&mut backend, OTHER);
            nudge(&mut backend);
            let requests = sent_worktree_requests(&outbound);
            let [(id, WorktreeRequest::List { cwd })] = requests.as_slice() else {
                panic!("one list request, got {requests:?}");
            };
            assert_eq!(cwd, OTHER);
            let epoch = backend.state().runtime_epoch;
            backend
                .dispatch(Msg::SessionWorktreeResult {
                    epoch,
                    request_id: *id,
                    result: WorktreeResult::Listed {
                        worktrees: vec![tree(OTHER, false), tree(LINKED, true)],
                        sessions: Default::default(),
                    },
                })
                .unwrap();
            assert_eq!(backend.state().sidebar.pending_row_close, None);

            backend.dispatch(close).unwrap();
            assert!(
                sent_worktree_requests(&outbound).is_empty(),
                "the first press in the new listing only arms"
            );
        });
    }

    /// The listing outlives the tab: an unlock that finishes while another tab is on screen is
    /// announced, since no row shows it.
    #[test]
    fn an_unlock_finishing_off_screen_is_announced() {
        crate::test_support::on_large_stack(|| {
            let (mut backend, outbound) = locked_listing();
            backend.dispatch(LOCKED_ROW_CLOSE).unwrap();
            let requests = sent_worktree_requests(&outbound);
            let [(id, WorktreeRequest::Unlock { .. })] = requests.as_slice() else {
                panic!("one unlock request, got {requests:?}");
            };
            backend.state_mut().sidebar.shown = [false, false];
            let epoch = backend.state().runtime_epoch;
            backend
                .dispatch(Msg::SessionWorktreeResult {
                    epoch,
                    request_id: *id,
                    result: WorktreeResult::Unlocked {
                        path: LINKED.into(),
                    },
                })
                .unwrap();
            assert!(!backend.state().replaceable_toasts.is_empty());
        });
    }

    /// A live lock's row offers an unlock in place of the ✕, which acts on the first press.
    #[test]
    fn a_locked_checkout_unlocks_from_the_tab_on_one_press() {
        crate::test_support::on_large_stack(|| {
            let (mut backend, outbound) = locked_listing();
            let close = LOCKED_ROW_CLOSE;

            backend.dispatch(close.clone()).unwrap();
            // A second press while the unlock is queued must not send another.
            backend.dispatch(close).unwrap();
            assert_eq!(backend.state().sidebar.pending_row_close, None);
            let requests = sent_worktree_requests(&outbound);
            let [(id, WorktreeRequest::Unlock { path, .. })] = requests.as_slice() else {
                panic!("one unlock request, got {requests:?}");
            };
            assert_eq!(path, LINKED);

            // The glyph stays put while the unlock runs, then the row turns removable at once,
            // without waiting for the host to list the checkouts again.
            let row = |state: &crate::state::State| {
                state
                    .worktree_tab_items()
                    .into_iter()
                    .find_map(|item| match item {
                        crate::state::WorktreeTabItem::Checkout(row) if row.tree.path == LINKED => {
                            Some((row.unlockable, row.closable))
                        }
                        _ => None,
                    })
            };
            assert_eq!(row(backend.state()), Some((true, false)));
            let epoch = backend.state().runtime_epoch;
            backend
                .dispatch(Msg::SessionWorktreeResult {
                    epoch,
                    request_id: *id,
                    result: WorktreeResult::Unlocked {
                        path: LINKED.into(),
                    },
                })
                .unwrap();
            assert_eq!(row(backend.state()), Some((false, true)));
            assert!(
                backend.state().replaceable_toasts.is_empty(),
                "the row changing is the feedback"
            );
        });
    }

    #[test]
    fn queued_sidebar_removal_skips_a_refusal_without_stealing_the_next_press() {
        crate::test_support::on_large_stack(|| {
            for supported in [true, false] {
                let (mut backend, outbound) = backend();
                backend
                    .state_mut()
                    .config
                    .worktrees
                    .skip_ignored_confirmation = true;
                if !supported {
                    let client = &mut backend.state_mut().current_mut().session_client;
                    *client = Some(client.take().unwrap().with_capabilities(Default::default()));
                }
                nudge(&mut backend);
                let (id, _) = sent_worktree_requests(&outbound).remove(0);
                list(&mut backend, id);
                let second = "/src/repo-worktrees/second";
                let third = "/src/repo-worktrees/third";
                backend
                    .state_mut()
                    .sidebar
                    .worktrees
                    .entries
                    .extend([tree(second, true), tree(third, true)]);
                let close = |index| Msg::SidebarRowClose { panel: 0, index };
                for index in [2, 2, 3, 3, 4] {
                    backend.dispatch(close(index)).unwrap();
                }
                let epoch = backend.state().runtime_epoch;
                let sent = sent_worktree_requests(&outbound);
                assert_eq!(sent.len(), if supported { 2 } else { 1 });
                assert!(matches!(&sent[0].1,
                    WorktreeRequest::Remove { force: false, allow_ignored, .. } if *allow_ignored == supported
                ));
                if supported {
                    assert!(
                        matches!(&sent[1].1, WorktreeRequest::CheckRemove { path, allow_ignored: true, .. } if path == second)
                    );
                    backend
                        .dispatch(Msg::SessionWorktreeResult {
                            epoch,
                            request_id: sent[1].0,
                            result: WorktreeResult::RemovalChecked {
                                warning: Some("Uncommitted changes".into()),
                            },
                        })
                        .unwrap();
                }
                backend
                    .dispatch(Msg::SessionWorktreeResult {
                        epoch,
                        request_id: sent[0].0,
                        result: WorktreeResult::Failed {
                            message: "dirty, use --force".into(),
                        },
                    })
                    .unwrap();
                assert_eq!(
                    backend.state().sidebar.pending_row_close,
                    Some(crate::state::SidebarClose::Worktree {
                        path: third.into(),
                        force: false
                    })
                );
                backend.dispatch(close(4)).unwrap();
                let next = sent_worktree_requests(&outbound);
                let expected = if supported { third } else { second };
                assert!(
                    next.iter().any(|(_, request)| matches!(request, WorktreeRequest::Remove { path, force: false, .. } if path == expected)),
                    "{next:?}"
                );
            }
        });
    }

    #[test]
    fn a_checkout_is_removed_on_the_second_press_and_a_dirty_one_rearms_to_force() {
        crate::test_support::on_large_stack(|| {
            let (mut backend, outbound) = backend();
            nudge(&mut backend);
            let (id, _) = sent_worktree_requests(&outbound).remove(0);
            list(&mut backend, id);
            // Rows: header, primary, linked checkout, "New worktree".
            let linked_row = 2;
            let close = Msg::SidebarRowClose {
                panel: 0,
                index: linked_row,
            };

            backend.dispatch(close.clone()).unwrap();
            assert_eq!(
                backend.state().sidebar.pending_row_close,
                Some(crate::state::SidebarClose::Worktree {
                    path: LINKED.into(),
                    force: false
                }),
                "the first press only arms"
            );
            assert!(sent_worktree_requests(&outbound).is_empty());

            backend.dispatch(close.clone()).unwrap();
            let requests = sent_worktree_requests(&outbound);
            let [(remove_id, WorktreeRequest::Remove { path, force, .. })] = requests.as_slice()
            else {
                panic!("one remove request, got {requests:?}");
            };
            assert_eq!((path.as_str(), *force), (LINKED, false));

            let epoch = backend.state().runtime_epoch;
            backend
                .dispatch(Msg::SessionWorktreeResult {
                    epoch,
                    request_id: *remove_id,
                    result: WorktreeResult::Failed {
                        message: "fatal: contains modified files, use --force to delete it".into(),
                    },
                })
                .unwrap();
            let state = backend.state();
            assert!(state.worktree_needs_force(REPO, &tree(LINKED, true)));
            assert_eq!(
                state.sidebar.pending_row_close,
                Some(crate::state::SidebarClose::Worktree {
                    path: LINKED.into(),
                    force: true
                }),
                "Git's refusal re-arms the row as a forced removal"
            );

            backend.dispatch(close).unwrap();
            let forced = sent_worktree_requests(&outbound)
                .into_iter()
                .find_map(|(_, request)| match request {
                    WorktreeRequest::Remove { force, .. } => Some(force),
                    _ => None,
                });
            assert_eq!(forced, Some(true));
        });
    }
    /// The directories of the panes the client asked its server to spawn.
    fn spawned_pane_dirs(outbound: &Receiver<ClientOutbound>) -> Vec<Option<String>> {
        outbound
            .try_iter()
            .filter_map(|message| match message {
                ClientOutbound::Control(ClientMessage::SpawnPane { cwd, .. }) => Some(cwd),
                _ => None,
            })
            .collect()
    }

    /// A checkout opens as a session or as a pane; Ctrl+click and Ctrl+Enter open the other.
    #[test]
    fn a_checkout_opens_as_the_configured_kind_and_ctrl_opens_the_other() {
        use crate::config::WorktreeOpen;
        crate::test_support::on_large_stack(|| {
            for (default, plain_pane, ctrl_pane) in [
                (WorktreeOpen::Session, false, true),
                (WorktreeOpen::Pane, true, false),
            ] {
                let (mut backend, outbound) = backend();
                backend.state_mut().config.worktrees.sidebar_open = default;
                nudge(&mut backend);
                let (id, _) = sent_worktree_requests(&outbound).remove(0);
                list(&mut backend, id);
                // Rows: header, primary, linked checkout, "New worktree".
                let activate = |index| Msg::SidebarRowActivate { panel: 0, index };
                let ctrl = |index| Msg::SidebarRowCtrlActivate { panel: 0, index };
                let panes = |backend: &mut TestBackend<AppRoot>, msg: Msg| {
                    drop(spawned_pane_dirs(&outbound));
                    backend.dispatch(msg).unwrap();
                    spawned_pane_dirs(&outbound)
                };

                let plain = panes(&mut backend, activate(2));
                assert_eq!(
                    plain,
                    plain_pane
                        .then(|| Some(LINKED.to_string()))
                        .into_iter()
                        .collect::<Vec<_>>(),
                    "{default:?} click"
                );
                let alternate = panes(&mut backend, ctrl(2));
                assert_eq!(
                    alternate,
                    ctrl_pane
                        .then(|| Some(LINKED.to_string()))
                        .into_iter()
                        .collect::<Vec<_>>(),
                    "{default:?} ctrl-click"
                );
            }
        });
    }

    /// Ctrl+Enter on the focused sidebar's cursor row is the keyboard form of Ctrl+click.
    #[test]
    fn ctrl_enter_on_a_checkout_opens_the_other_kind() {
        use tui_lipan::{KeyCode, KeyEvent, KeyMods, Rect};
        crate::test_support::on_large_stack(|| {
            let (mut backend, outbound) = backend();
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 100,
                h: 16,
            });
            backend.state_mut().config.animations.enabled = false;
            nudge(&mut backend);
            let (id, _) = sent_worktree_requests(&outbound).remove(0);
            list(&mut backend, id);
            backend.render();
            backend
                .dispatch(Msg::RunAction(crate::input::Action::FocusSidebar))
                .unwrap();
            backend.render();
            assert!(backend.state().sidebar.focused);
            backend
                .dispatch(Msg::SidebarRowSelected { panel: 0, index: 2 })
                .unwrap();
            backend.render();
            drop(spawned_pane_dirs(&outbound));

            backend
                .send_key(KeyEvent::new(KeyCode::Enter, KeyMods::CTRL))
                .unwrap();
            assert_eq!(spawned_pane_dirs(&outbound), vec![Some(LINKED.to_string())]);
        });
    }

    /// A removable checkout under the pointer names what a click opens beside its ✕, and holding
    /// Ctrl names what Ctrl+click opens instead.
    #[test]
    fn a_hovered_checkout_names_its_click_beside_the_close_and_ctrl_names_the_other() {
        use tui_lipan::{KeyMods, Rect};
        crate::test_support::on_large_stack(|| {
            let (mut backend, outbound) = backend();
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 100,
                h: 16,
            });
            backend.state_mut().config.animations.enabled = false;
            nudge(&mut backend);
            let (id, _) = sent_worktree_requests(&outbound).remove(0);
            list(&mut backend, id);
            // Rows: header, primary, linked checkout, "New worktree".
            let hover = |hovered| Msg::SidebarRowHover {
                panel: 0,
                index: 2,
                hovered,
            };
            let checkout_line = |backend: &mut TestBackend<AppRoot>| {
                backend.render();
                backend
                    .capture_frame()
                    .to_fixed_grid_lines()
                    .into_iter()
                    .find(|line| line.contains("feat"))
                    .expect("the checkout row")
            };

            backend.dispatch(hover(true)).unwrap();
            assert!(backend.modifier_key_reporting_enabled());
            let plain = checkout_line(&mut backend);
            assert!(
                plain.contains("new session") && plain.contains('✕'),
                "{plain}"
            );

            // The word wears the accent until the pointer moves onto the ✕, which is muted.
            let colours = |backend: &mut TestBackend<AppRoot>| {
                backend.render();
                let frame = backend.capture_frame();
                let lines = frame.to_fixed_grid_lines();
                let y = lines.iter().position(|line| line.contains("feat")).unwrap();
                let column = |needle: &str| {
                    let byte = lines[y].find(needle).unwrap();
                    lines[y][..byte].chars().count() as u16
                };
                (
                    frame.cell(column("new session"), y as u16).fg,
                    frame.cell(column("✕"), y as u16).fg,
                )
            };
            let (word, close) = colours(&mut backend);
            assert_ne!(word, close, "the action word is accented");
            backend
                .dispatch(Msg::SidebarCloseHover {
                    panel: 0,
                    index: 2,
                    hovered: true,
                })
                .unwrap();
            let (word, close) = colours(&mut backend);
            assert_eq!(word, close, "aiming at the ✕ mutes the action word");
            backend
                .dispatch(Msg::SidebarCloseHover {
                    panel: 0,
                    index: 2,
                    hovered: false,
                })
                .unwrap();

            backend
                .set_held_modifiers(KeyMods {
                    ctrl: true,
                    ..KeyMods::NONE
                })
                .unwrap();
            let held = checkout_line(&mut backend);
            assert!(held.contains("new pane") && held.contains('✕'), "{held}");

            // Crossing rows leaves one before entering the next, and Ctrl is reported only when it
            // changes, so the moment between them must not forget it.
            let primary = |hovered| Msg::SidebarRowHover {
                panel: 0,
                index: 1,
                hovered,
            };
            for message in [hover(false), primary(true), primary(false), hover(true)] {
                backend.dispatch(message).unwrap();
            }
            let crossed = checkout_line(&mut backend);
            assert!(crossed.contains("new pane"), "{crossed}");

            backend.dispatch(hover(false)).unwrap();
            assert!(!backend.modifier_key_reporting_enabled());
        });
    }

    /// Ctrl+click has no second meaning on a row that is not a checkout.
    #[test]
    fn ctrl_activating_another_row_does_what_a_plain_activation_does() {
        crate::test_support::on_large_stack(|| {
            let (mut backend, outbound) = backend();
            nudge(&mut backend);
            let (id, _) = sent_worktree_requests(&outbound).remove(0);
            list(&mut backend, id);
            backend
                .dispatch(Msg::SidebarRowCtrlActivate { panel: 0, index: 3 })
                .unwrap();
            assert!(
                backend.state().worktree_picker.is_some(),
                "the New worktree row opens its form"
            );
            assert!(spawned_pane_dirs(&outbound).is_empty());
        });
    }

    /// A click on the body of a row that is being removed must not open the vanishing checkout.
    #[test]
    fn a_checkout_being_removed_cannot_be_opened() {
        crate::test_support::on_large_stack(|| {
            let (mut backend, outbound) = backend();
            nudge(&mut backend);
            let (id, _) = sent_worktree_requests(&outbound).remove(0);
            list(&mut backend, id);
            let linked_row = 2;
            let target_of_row = |backend: &TestBackend<AppRoot>| {
                let state = backend.state();
                let tab = state.active_sidebar_tab(0).cloned().expect("a tab");
                state.sidebar_rows(&tab).swap_remove(linked_row).target
            };
            assert!(matches!(
                target_of_row(&backend),
                crate::state::RowTarget::Worktree(_)
            ));

            let close = Msg::SidebarRowClose {
                panel: 0,
                index: linked_row,
            };
            backend.dispatch(close.clone()).unwrap();
            backend.dispatch(close).unwrap();
            assert!(backend.state().worktree_removing(LINKED, None));
            assert!(matches!(
                target_of_row(&backend),
                crate::state::RowTarget::Inert
            ));

            let sent = sent_worktree_requests(&outbound);
            assert_eq!(sent.len(), 1, "only the removal was sent: {sent:?}");
            backend
                .dispatch(Msg::SidebarRowActivate {
                    panel: 0,
                    index: linked_row,
                })
                .unwrap();
            assert!(sent_worktree_requests(&outbound).is_empty());
            assert!(backend.state().worktree_picker.is_none());
        });
    }

    #[test]
    fn a_failed_sidebar_refresh_keeps_checkouts_visible_and_schedules_a_retry() {
        crate::test_support::on_large_stack(|| {
            let (mut backend, outbound) = backend();
            nudge(&mut backend);
            let (id, _) = sent_worktree_requests(&outbound).remove(0);
            list(&mut backend, id);
            backend.state_mut().sidebar.worktrees.pending = Some(99);
            let epoch = backend.state().runtime_epoch;
            backend
                .dispatch(Msg::SessionWorktreeResult {
                    epoch,
                    request_id: 99,
                    result: WorktreeResult::Failed {
                        message: "git timed out".into(),
                    },
                })
                .unwrap();
            let listing = &backend.state().sidebar.worktrees;
            assert_eq!(listing.entries.len(), 2);
            assert!(listing.list_refresh.due.is_some());
            assert!(
                backend
                    .state()
                    .worktree_tab_items()
                    .iter()
                    .any(|item| matches!(item, crate::state::WorktreeTabItem::Checkout(_)))
            );
        });
    }
}
