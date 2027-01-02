use super::*;

/// Reads spent recovering what a client sent before its connection broke. This covers a full socket
/// buffer, and the limit stops a peer that closed only its reading side from holding the server.
const FINAL_CLIENT_READS: usize = 64;

/// Give short-lived control strings and synchronized frames time to finish without
/// letting a stalled producer hold the entire attach barrier indefinitely.
const REPLAY_BOUNDARY_WAIT: Duration = Duration::from_millis(150);

#[derive(Clone, Copy, PartialEq, Eq)]
enum OutboxFlush {
    /// The connection can take more output, whether or not the outbox emptied.
    Open,
    /// The next frame's acquisition could not be prepared.
    Rejected,
    /// A write failed, so the peer is gone. It may have sent frames first.
    PeerGone,
}

impl SessionServer {
    pub(super) fn credit_server_stall(&mut self, stalled_for: Duration) {
        if stalled_for < HEARTBEAT_STALL_THRESHOLD {
            return;
        }
        let now = Instant::now();
        for client in &mut self.clients {
            client.last_pong = client
                .last_pong
                .checked_add(stalled_for)
                .unwrap_or(now)
                .min(now);
            client.last_ping = client
                .last_ping
                .checked_add(stalled_for)
                .unwrap_or(now)
                .min(now);
        }
    }

    pub(super) fn validate_shared_layout_against_panes(&self, layout: &SharedLayout) -> bool {
        let mut layout_ids = std::collections::HashSet::new();
        for ws in &layout.workspaces {
            for pane in &ws.panes {
                if pane.pane_id == crate::pane::id::POPUP_PANE_ID {
                    return false;
                }
                let Some(server_pane) = self.panes.get(&pane.pane_id) else {
                    return false;
                };
                if server_pane.generation != pane.generation {
                    return false;
                }
                layout_ids.insert(pane.pane_id);
            }
        }
        self.panes
            .iter()
            .all(|(id, pane)| pane.exited.is_some() || layout_ids.contains(id))
    }

    /// Validate the prospective pane set before starting a process. The event loop cannot expose
    /// the inserted pane until this call has also published its placement at one revision.
    pub(super) fn spawn_shared_pane(
        &mut self,
        request: SpawnRequest,
        placement: Option<protocol::SpawnPlacementCommit>,
        author: ClientId,
        messages: &mut Vec<(Target, ServerMessage)>,
    ) -> ServerMessage {
        let refused = |error: &str| ServerMessage::SpawnResult {
            pane_id: request.pane_id,
            local: false,
            generation: request.generation,
            pid: None,
            ok: false,
            error: Some(error.to_string()),
        };
        if !self.may_spawn_shared(author) || request.owner.is_some() {
            return refused("not controller or read-only");
        }
        let Some(mut placement) = placement else {
            return refused("shared spawn requires an atomic layout placement");
        };
        let writer = self.layout_writer(author);
        let stale = match writer {
            Some(writer) => {
                self.layout_commit_is_stale(author, writer, placement.base_rev, &placement.layout)
            }
            None => placement.base_rev != self.layout_rev,
        };
        if let (Some(writer), Some(current)) = (writer, self.layout.as_ref()) {
            placement.layout = self.merge_layout_commit(
                current,
                std::mem::replace(&mut placement.layout, current.clone()),
                writer,
            );
        }
        self.recover_legacy_places(author, &mut placement.layout);
        if stale
            || placement.layout.validate().is_err()
            || !self.validate_spawn_placement(&placement.layout, &request)
        {
            messages.push((
                Target::Sender,
                ServerMessage::LayoutRejected {
                    current_rev: self.layout_rev,
                    layout: self.layout.clone(),
                },
            ));
            return refused("stale or invalid shared spawn placement");
        }
        let id = request.pane_id;
        let command = request
            .launch
            .as_ref()
            .map(crate::pane::launch::PaneLaunch::display)
            .unwrap_or_default();
        let cwd = request.cwd.clone().unwrap_or_default();
        let workspace = placement
            .layout
            .workspaces
            .iter()
            .position(|ws| ws.panes.iter().any(|pane| pane.pane_id == id))
            .map(|idx| idx + 1)
            .unwrap_or(1);
        let result = self.spawn_pane(request);
        if matches!(result, ServerMessage::SpawnResult { ok: true, .. }) {
            let metadata = self
                .pane_metadata_message(None, id)
                .expect("successful spawn installs its pane");
            messages.push((Target::Broadcast, metadata));
            self.record_session_event(
                events::EventKind::PaneSpawned,
                vec![
                    ("pane", id.to_string()),
                    ("workspace", workspace.to_string()),
                    ("command", command),
                    ("cwd", cwd),
                ],
            );
            messages.extend(self.publish_shared_layout(placement.layout, author, false));
        }
        result
    }

    fn may_spawn_shared(&self, author: ClientId) -> bool {
        if author == 0 {
            self.controller.is_none()
        } else {
            self.layout_writer(author).is_some()
        }
    }

    fn validate_spawn_placement(&self, layout: &SharedLayout, request: &SpawnRequest) -> bool {
        let placements: std::collections::HashMap<_, _> = layout
            .workspaces
            .iter()
            .flat_map(|workspace| &workspace.panes)
            .map(|pane| (pane.pane_id, pane.generation))
            .collect();
        if placements.get(&request.pane_id) != Some(&request.generation) {
            return false;
        }
        let existing_match = placements.iter().all(|(id, generation)| {
            *id == request.pane_id
                || self
                    .panes
                    .get(id)
                    .is_some_and(|pane| pane.generation == *generation)
        });
        existing_match
            && self.panes.iter().all(|(id, pane)| {
                *id == request.pane_id
                    || pane.exited.is_some()
                    || placements.get(id) == Some(&pane.generation)
            })
    }

    pub(super) fn handle_commit_layout(
        &mut self,
        client_id: ClientId,
        base_rev: u64,
        layout: SharedLayout,
        live: bool,
    ) -> Vec<(Target, ServerMessage)> {
        // Commits from a client that arranges nothing are silently dropped (client-side gating
        // already blocks them; this is defense in depth). A follower resyncs its base rev from
        // ControllerChanged.
        let Some(writer) = self.layout_writer(client_id) else {
            return Vec::new();
        };
        let stale = self.layout_commit_is_stale(client_id, writer, base_rev, &layout);
        let mut layout = match self.layout.as_ref() {
            Some(current) => self.merge_layout_commit(current, layout, writer),
            None if writer == crate::layout::shared::LayoutWriter::Controller => layout,
            None => return Vec::new(),
        };
        self.recover_legacy_places(client_id, &mut layout);
        if stale
            || layout.validate().is_err()
            || !self.validate_shared_layout_against_panes(&layout)
        {
            return vec![(
                Target::Sender,
                ServerMessage::LayoutRejected {
                    current_rev: self.layout_rev,
                    layout: self.layout.clone(),
                },
            )];
        }
        // With desktop windows a commit lands only on its writer's workspaces, so one that leaves
        // them as they are changes nothing. Publishing it anyway would hand every other writer a
        // revision to answer, and writers that each answer the other's never stop. The writer
        // alone hears that its commit stands, at the revision it already is.
        let windowed = matches!(writer, crate::layout::shared::LayoutWriter::Window(_))
            || crate::layout::shared::has_window_workspaces(&layout);
        if windowed && self.layout.as_ref() == Some(&layout) {
            return vec![(
                Target::Sender,
                ServerMessage::LayoutCommitted {
                    rev: self.layout_rev,
                    author: client_id,
                    layout,
                    live,
                },
            )];
        }
        self.publish_shared_layout(layout, client_id, live)
    }

    fn recover_legacy_places(&self, author: ClientId, layout: &mut SharedLayout) {
        if let Some(current) = &self.layout
            && self.client(author).is_some_and(|client| {
                !client
                    .capabilities
                    .supports(protocol::Capability::SpatialLayout)
            })
        {
            layout.preserve_spatial(current);
        }
    }

    pub(super) fn publish_shared_layout(
        &mut self,
        layout: SharedLayout,
        author: ClientId,
        live: bool,
    ) -> Vec<(Target, ServerMessage)> {
        let status = self.program_status_for_new_layout_panes(&layout);
        self.layout_rev += 1;
        let previous = self.layout.take();
        self.record_layout_authorship(previous.as_ref(), &layout, author, self.layout_rev);
        self.layout = Some(layout.clone());
        self.mark_dirty();
        self.record_session_event(
            events::EventKind::LayoutChanged,
            vec![
                ("revision", self.layout_rev.to_string()),
                (
                    "author",
                    if author == 0 { "server" } else { "client" }.to_string(),
                ),
                ("author_client", author.to_string()),
            ],
        );
        let mut messages = vec![(
            Target::Broadcast,
            ServerMessage::LayoutCommitted {
                rev: self.layout_rev,
                author,
                layout,
                live,
            },
        )];
        messages.extend(status);
        messages
    }

    /// A request for the lease. Auto-grants when there is no controller (nobody to ask); otherwise
    /// takes immediately when takeover is enabled; otherwise flags the requester in the roster and
    /// notifies the controller, debounced per requester so a held key cannot spam with toasts.
    pub(super) fn handle_request_control(
        &mut self,
        client_id: ClientId,
    ) -> Vec<(Target, ServerMessage)> {
        // A parked client has nothing on screen to control; it takes the lease by unparking.
        if !self.client_may_hold_lease(client_id) || self.client_parked(client_id) {
            return Vec::new();
        }
        if self.controller == Some(client_id) {
            return Vec::new();
        }
        if self.controller.is_none() {
            return self.assign_controller(client_id, ControllerChangeReason::Granted);
        }
        if self.allow_takeover || (self.client_is_owner(client_id) && self.controller_is_guest()) {
            return self.assign_controller(client_id, ControllerChangeReason::Granted);
        }
        let controller = self.controller;
        let mut responses = Vec::new();
        let Some(client) = self.client_mut(client_id) else {
            return responses;
        };
        let already = client.requesting_control;
        client.requesting_control = true;
        let notify = client
            .last_request_notify
            .is_none_or(|last| last.elapsed() >= REQUEST_NOTIFY_COOLDOWN);
        if notify {
            client.last_request_notify = Some(Instant::now());
        }
        if !already {
            responses.push((Target::Broadcast, self.clients_changed()));
        }
        if notify && let Some(controller) = controller {
            responses.push((
                Target::Client(controller),
                ServerMessage::ControlRequested { from: client_id },
            ));
        }
        responses
    }

    /// A client declaring whether it is parked — attached, but keeping the session in the
    /// background rather than using it.
    ///
    /// Parking releases the layout-control lease. Holding it from the background is what made a
    /// second client attach as a follower of someone who was not even looking at the session; a
    /// parked client has no view to keep in sync, so it has no claim on control.
    ///
    /// The lease is left free rather than handed on. The parked client is still attached and
    /// usually comes back, and a client that never asked for control would otherwise take it
    /// without anyone choosing: every pane resizes to that client's window, and again when the
    /// parked client returns. A free lease goes to whoever wants it: a client attaching now, or
    /// any writable client that asks, without approval. Unparking reclaims it when it is still
    /// free, so a client that only looked at another session comes back in control.
    pub(super) fn handle_set_parked(
        &mut self,
        client_id: ClientId,
        parked: bool,
    ) -> Vec<(Target, ServerMessage)> {
        let Some(client) = self
            .client_mut(client_id)
            .filter(|client| client.parked != parked)
        else {
            return Vec::new();
        };
        client.parked = parked;
        if parked {
            if self.controller == Some(client_id) {
                return self.free_controller(client_id);
            }
        } else if self.controller.is_none() && self.client_may_hold_lease(client_id) {
            return self.assign_controller(client_id, ControllerChangeReason::Granted);
        }
        vec![(Target::Broadcast, self.clients_changed())]
    }

    pub(super) fn controller_changed_message(
        &mut self,
        controller: Option<ClientId>,
        reason: ControllerChangeReason,
    ) -> ServerMessage {
        let reason_id = match reason {
            ControllerChangeReason::Released => "released",
            ControllerChangeReason::Expired => "expired",
            ControllerChangeReason::Granted => "granted",
            ControllerChangeReason::Unknown => "unknown",
        };
        self.record_session_event(
            events::EventKind::ControllerChanged,
            vec![
                (
                    "controller",
                    controller.map(|id| id.to_string()).unwrap_or_default(),
                ),
                ("reason", reason_id.to_string()),
            ],
        );
        ServerMessage::ControllerChanged { controller, reason }
    }

    /// Hand the lease to the next client entitled to it, or leave the session uncontrolled when
    /// there is none. Used when the controller stays attached but may no longer hold it.
    pub(super) fn release_controller(&mut self) -> Vec<(Target, ServerMessage)> {
        self.controller = self.promotion_candidate();
        self.cancel_unauthorized_drags();
        if let Some(promoted) = self.controller
            && let Some(client) = self.client_mut(promoted)
        {
            client.requesting_control = false;
            client.last_request_notify = None;
        }
        let reason = if self.controller.is_some() {
            ControllerChangeReason::Granted
        } else {
            ControllerChangeReason::Released
        };
        vec![
            (
                Target::Broadcast,
                self.controller_changed_message(self.controller, reason),
            ),
            (Target::Broadcast, self.clients_changed()),
        ]
    }

    /// Release the lease of a controller that steps away but stays attached. A client already
    /// waiting on a control request gets it; otherwise it stays free for the parked client.
    fn free_controller(&mut self, parked: ClientId) -> Vec<(Target, ServerMessage)> {
        if let Some(requester) = self.pending_requester() {
            return self.assign_controller(requester, ControllerChangeReason::Granted);
        }
        self.controller = None;
        self.stepped_away = Some(parked);
        self.cancel_unauthorized_drags();
        vec![
            (
                Target::Broadcast,
                self.controller_changed_message(None, ControllerChangeReason::Released),
            ),
            (Target::Broadcast, self.clients_changed()),
        ]
    }

    /// The oldest client in front of the session still waiting on a control request.
    fn pending_requester(&self) -> Option<ClientId> {
        self.clients
            .iter()
            .filter(|client| client.requesting_control && !client.parked)
            .map(|client| client.id)
            .filter(|&id| self.client_may_hold_lease(id))
            .min()
    }

    /// `id` left for good. If it was the controller that left the lease free for its return, nobody
    /// is coming back for it: hand it to a client in front of the session, as when a controller
    /// disconnects.
    pub(super) fn forget_stepped_away(&mut self, id: ClientId) -> Vec<ServerMessage> {
        if self.stepped_away != Some(id) {
            return Vec::new();
        }
        self.stepped_away = None;
        if self.controller.is_some() || self.promotion_candidate().is_none() {
            return Vec::new();
        }
        self.release_departed_lease(ControllerChangeReason::Granted)
    }

    /// The client the lease falls to when the holder gives it up or disappears: the oldest attached
    /// writable client that is actually using the session. Parked clients are skipped — promoting
    /// one would hand control to a background connection and lock out the client in front of the
    /// user. Smallest id = earliest connect.
    fn promotion_candidate(&self) -> Option<ClientId> {
        self.clients
            .iter()
            .filter(|client| {
                client.attached
                    && client.access.allows(protocol::Permission::Layout)
                    && !client.parked
                    && client.window.is_none()
            })
            .map(|client| client.id)
            .min()
    }

    pub(super) fn handle_grant_control(
        &mut self,
        client_id: ClientId,
        to: ClientId,
    ) -> Vec<(Target, ServerMessage)> {
        if !self.is_controller(client_id)
            || !self.client_may_hold_lease(client_id)
            || !self.client_may_hold_lease(to)
            || self.client_parked(to)
        {
            return Vec::new();
        }
        self.assign_controller(to, ControllerChangeReason::Granted)
    }

    pub(super) fn handle_set_control_takeover(
        &mut self,
        client_id: ClientId,
        allowed: bool,
    ) -> Vec<(Target, ServerMessage)> {
        if !self.is_controller(client_id) || self.client_read_only(client_id) {
            return Vec::new();
        }
        self.allow_takeover = allowed;
        vec![(Target::Broadcast, self.clients_changed())]
    }

    /// Controller declines `to`'s pending request: clear its flag, refresh the roster, and tell it.
    pub(super) fn handle_decline_control(
        &mut self,
        client_id: ClientId,
        to: ClientId,
    ) -> Vec<(Target, ServerMessage)> {
        if !self.is_controller(client_id) {
            return Vec::new();
        }
        let Some(client) = self
            .client_mut(to)
            .filter(|client| client.requesting_control)
        else {
            return Vec::new();
        };
        client.requesting_control = false;
        client.last_request_notify = None;
        vec![
            (Target::Broadcast, self.clients_changed()),
            (Target::Client(to), ServerMessage::ControlDeclined),
        ]
    }

    /// Controller removes `target` from the session: tell it why, then close it once that reached
    /// the wire. The roster broadcast follows from the disconnect itself (see
    /// [`Self::flush_clients`]), and the target's own panes keep running — this ends one client's
    /// attachment, not the session.
    ///
    /// A read-only controller cannot evict: it holds the lease only because nobody else does, and
    /// nothing else it can do changes the session for other people either.
    pub(super) fn handle_evict_client(
        &mut self,
        client_id: ClientId,
        target: ClientId,
    ) -> Vec<(Target, ServerMessage)> {
        if target == client_id || !self.client_attached(target) {
            return Vec::new();
        }
        // The owner removes a guest whoever holds layout control: a guest given control must not
        // be able to keep its place by holding the lease.
        let owner_removes_guest = self.client_allows(client_id, protocol::Permission::Admin)
            && !self.client_is_owner(target);
        if !owner_removes_guest
            && (!self.is_controller(client_id)
                || self.client_read_only(client_id)
                || !self.client_may_hold_lease(client_id))
        {
            return Vec::new();
        }
        if !self.client_is_owner(client_id) && self.client_is_owner(target) {
            if self.client_supports_sharing(client_id) {
                return vec![(
                    Target::Sender,
                    ServerMessage::Error {
                        code: protocol::PERMISSION_DENIED_ERROR_CODE.to_string(),
                        message: "a guest cannot evict the session owner".to_string(),
                        peer: None,
                    },
                )];
            }
            return Vec::new();
        }
        let by = self
            .clients
            .iter()
            .find(|client| client.id == client_id)
            .and_then(|client| client.label.as_deref())
            .map(|label| format!("{label} #{client_id}"))
            .unwrap_or_else(|| format!("client #{client_id}"));
        // An evicted client does not come back through a relaunch either.
        self.handoffs.forget_client(target);
        self.set_close_after_flush(target);
        vec![(
            Target::Client(target),
            ServerMessage::Error {
                code: protocol::EVICTED_ERROR_CODE.to_string(),
                message: format!("removed from the session by {by}"),
                peer: None,
            },
        )]
    }

    /// Move the lease to `to`, clearing its pending request, and broadcast the controller change plus
    /// the refreshed roster (so any request badge on the new controller clears everywhere).
    pub(super) fn assign_controller(
        &mut self,
        to: ClientId,
        reason: ControllerChangeReason,
    ) -> Vec<(Target, ServerMessage)> {
        self.controller = Some(to);
        self.cancel_unauthorized_drags();
        if let Some(client) = self.client_mut(to) {
            client.requesting_control = false;
            client.last_request_notify = None;
        }
        vec![
            (
                Target::Broadcast,
                self.controller_changed_message(self.controller, reason),
            ),
            (Target::Broadcast, self.clients_changed()),
        ]
    }

    pub(super) fn is_controller(&self, client_id: ClientId) -> bool {
        self.controller == Some(client_id)
    }

    pub(super) fn client(&self, id: ClientId) -> Option<&ClientConn> {
        self.clients.iter().find(|client| client.id == id)
    }

    pub(super) fn client_mut(&mut self, id: ClientId) -> Option<&mut ClientConn> {
        self.clients.iter_mut().find(|client| client.id == id)
    }

    pub(super) fn client_attached(&self, id: ClientId) -> bool {
        self.clients
            .iter()
            .any(|client| client.id == id && client.attached)
    }

    /// Whether `id` is keeping the session in the background rather than using it.
    pub(super) fn client_parked(&self, id: ClientId) -> bool {
        self.clients
            .iter()
            .any(|client| client.id == id && client.attached && client.parked)
    }

    pub(super) fn client_allows(&self, id: ClientId, permission: protocol::Permission) -> bool {
        self.clients
            .iter()
            .find(|client| client.id == id && client.attached)
            .is_some_and(|client| client.access.allows(permission))
    }

    pub(super) fn client_may_hold_lease(&self, id: ClientId) -> bool {
        // A desktop window arranges its own workspaces; the main view's lease is not for it.
        self.client_allows(id, protocol::Permission::Layout)
            && self.client(id).is_none_or(|client| client.window.is_none())
    }

    pub(super) fn client_is_owner(&self, id: ClientId) -> bool {
        self.clients
            .iter()
            .find(|client| client.id == id && client.attached)
            .is_some_and(|client| !client.access.is_guest())
    }

    pub(super) fn client_supports_sharing(&self, id: ClientId) -> bool {
        self.clients
            .iter()
            .find(|client| client.id == id)
            .is_some_and(|client| {
                client
                    .capabilities
                    .supports(protocol::Capability::SessionSharing)
            })
    }

    fn controller_is_guest(&self) -> bool {
        let Some(controller) = self.controller else {
            return false;
        };
        if let Some(client) = self.client(controller) {
            client.access.is_guest()
        } else {
            self.handoff_is_guest(controller)
        }
    }

    pub(super) fn client_read_only(&self, id: ClientId) -> bool {
        !self.client_allows(id, protocol::Permission::Input)
    }

    pub(super) fn client_may_input(&self, id: ClientId) -> bool {
        self.client_attached(id)
            && !self.client_read_only(id)
            && (!self.input_locked || self.is_controller(id))
    }

    pub(super) fn client_roster(&self) -> Vec<ClientInfo> {
        self.clients
            .iter()
            .filter(|client| client.attached)
            .map(|client| ClientInfo {
                id: client.id,
                label: client.label.clone().unwrap_or_else(|| "client".to_string()),
                read_only: !client.access.allows(protocol::Permission::Input),
                requesting_control: client.requesting_control,
                parked: client.parked,
                role: Some(client.access.role),
                user: client.guest.as_ref().map(|guest| guest.name.clone()),
            })
            .collect()
    }

    pub(super) fn clients_changed(&self) -> ServerMessage {
        ServerMessage::ClientsChanged {
            clients: self.client_roster(),
            input_locked: self.input_locked,
            allow_takeover: self.allow_takeover,
        }
    }

    pub(super) fn attached_count(&self) -> u32 {
        self.clients.iter().filter(|client| client.attached).count() as u32
    }

    pub(super) fn set_close_after_flush(&mut self, id: ClientId) {
        if let Some(client) = self.client_mut(id) {
            client.close_after_flush = true;
        }
    }

    /// Remove a client, promoting the oldest surviving attached client to controller if the leaver
    /// held the lease, and broadcasting the resulting client/controller changes.
    pub(super) fn remove_client(&mut self, id: ClientId) {
        self.remove_client_with_reason(id, ControllerChangeReason::Granted);
    }

    fn remove_client_with_reason(
        &mut self,
        id: ClientId,
        promotion_reason: ControllerChangeReason,
    ) {
        if let Some(automation) = &mut self.automation {
            automation.forget_client(id);
        }
        self.forget_media_barriers(id);
        self.clear_browse_requests(id);
        self.remove_agent_waits(id);
        self.capture_waits.remove(&id);
        self.input_replies.remove(&id);
        self.controller_relays.forget_requester(id);
        self.cancel_client_attachments(id);
        self.drop_client_drags(id);
        self.release_recording_replies(id);
        self.session_subscribers.remove(&id);
        self.close_session_publisher(id);
        if self.origin_seed_client == Some(id) {
            self.origin_seed_client = None;
        }
        let Some(index) = self.clients.iter().position(|client| client.id == id) else {
            return;
        };
        let mut removed = self.clients.remove(index);
        self.retired_media
            .push_back(acquisition::RetiredMedia::take(&mut removed));
        self.departed_coalesced_frames += removed.coalesced_frames;
        self.departed_coalesced_bytes += removed.coalesced_bytes;
        self.resync_totals.departed_shed_bytes += removed.shed_bytes;
        self.resync_totals.departed_requeued_panes += removed.requeued_panes;
        if let Some(seed) = removed.seed.take() {
            self.finish_attach_seed(seed, true);
        }
        let local_ids: Vec<_> = self
            .local_panes
            .keys()
            .filter_map(|(owner, pane_id)| (*owner == id).then_some(*pane_id))
            .collect();
        for pane_id in local_ids {
            if let Some(pane) = self.local_panes.remove(&(id, pane_id))
                && let Some(pty) = pane.pty
            {
                let _ = pty.kill();
            }
        }
        if !removed.attached {
            return;
        }
        // The client that could not reach the filesystem may have just left, which puts naming a
        // file back on the table for the panes.
        self.sync_image_media_policy();
        // A client relaunching into a new process is in transit, not gone: its lease waits for the
        // replacement and nobody is told it left (see `handoff`).
        let in_transit = self.hold_departing_client(id, removed.parked);
        let mut messages: Vec<ServerMessage> = self.withdraw_client_rows(id);
        if !in_transit {
            let client_name = removed.label.unwrap_or_default();
            let count = self.client_roster().len().to_string();
            self.record_session_event(
                events::EventKind::ClientLeft,
                vec![
                    ("client_id", id.to_string()),
                    ("client_name", client_name),
                    ("count", count),
                ],
            );
            if self.controller == Some(id) {
                messages.extend(self.release_departed_lease(promotion_reason));
                for message in messages {
                    self.broadcast_control(&message);
                }
                return;
            }
            let promoted = self.forget_stepped_away(id);
            if !promoted.is_empty() {
                messages.extend(promoted);
                for message in messages {
                    self.broadcast_control(&message);
                }
                return;
            }
        }
        messages.push(self.clients_changed());
        for message in messages {
            self.broadcast_control(&message);
        }
    }

    /// Move the lease off a controller that is no longer attached, to the oldest client entitled to
    /// it, and return the controller change and the refreshed roster to broadcast.
    pub(super) fn release_departed_lease(
        &mut self,
        promotion_reason: ControllerChangeReason,
    ) -> Vec<ServerMessage> {
        self.controller = self.promotion_candidate();
        self.cancel_unauthorized_drags();
        // A promoted client no longer needs its own pending request.
        if let Some(new_controller) = self.controller
            && let Some(client) = self.client_mut(new_controller)
        {
            client.requesting_control = false;
            client.last_request_notify = None;
        }
        let reason = if promotion_reason == ControllerChangeReason::Expired {
            ControllerChangeReason::Expired
        } else if self.controller.is_some() {
            promotion_reason
        } else {
            ControllerChangeReason::Released
        };
        vec![
            self.controller_changed_message(self.controller, reason),
            self.clients_changed(),
        ]
    }

    fn clear_browse_requests(&mut self, client_id: ClientId) {
        self.browse_in_flight.retain(|key, state| {
            let belongs_to_client = match key {
                BrowseRequestKey::Directory {
                    client_id: key_client_id,
                    ..
                }
                | BrowseRequestKey::Changes {
                    client_id: key_client_id,
                    ..
                }
                | BrowseRequestKey::GitDiff {
                    client_id: key_client_id,
                    ..
                } => *key_client_id == client_id,
            };
            if !belongs_to_client {
                return true;
            }
            if state.submitted {
                state.rerun = None;
                true
            } else {
                false
            }
        });
    }

    fn finish_attach_seed(&mut self, seed: AttachSeedState, disconnected: bool) {
        if seed.kind == SeedKind::Resync {
            if !disconnected {
                self.resync_totals.completed += 1;
            }
            return;
        }
        let duration = crate::runtime_metrics::duration_micros(seed.started.elapsed());
        self.attach_seed_totals.last_duration_us = duration;
        self.attach_seed_totals.max_duration_us =
            self.attach_seed_totals.max_duration_us.max(duration);
        if disconnected {
            self.attach_seed_totals.disconnected += 1;
            self.attach_seed_totals.last_disconnect_reason = Some(
                seed.disconnect_reason
                    .unwrap_or("connection-closed")
                    .to_string(),
            );
        } else {
            self.attach_seed_totals.completed += 1;
        }
    }

    /// When the earliest attached client is due a ping or runs out of time to answer one. Clients
    /// still taking a replay have their clocks restarted each iteration and are polled anyway.
    pub(super) fn heartbeat_deadline(&self) -> Option<Instant> {
        self.clients
            .iter()
            .filter(|client| client.attached && !client.transport_closed && client.seed.is_none())
            .map(|client| {
                (client.last_ping + HEARTBEAT_INTERVAL)
                    .min(client.last_pong + self.settings.heartbeat_timeout)
            })
            .min()
    }

    pub(super) fn heartbeat(&mut self) {
        let now = Instant::now();
        let mut timed_out: Vec<ClientId> = Vec::new();
        let mut pings: Vec<(ClientId, u64)> = Vec::new();
        let mut resync_pings: Vec<(ClientId, u64)> = Vec::new();
        for client in &mut self.clients {
            if !client.attached {
                continue;
            }
            // A closed transport cannot answer pings while its decoded controls drain behind a
            // media fence. Releasing the fence removes the client.
            if client.transport_closed && self.media.client_fenced(client.id) {
                continue;
            }
            // A ping queued behind a replay cannot be answered yet. Start the heartbeat clock once
            // the baseline and its catch-up have reached the socket. A resync is different: a pane
            // that keeps flooding can hold one open indefinitely, so its pings skip the barrier
            // and a client that stops answering is still found out.
            let resyncing = client
                .seed
                .as_ref()
                .is_some_and(|seed| seed.kind == SeedKind::Resync);
            if client.seed.is_some() && !resyncing {
                if client
                    .history_pace_probes
                    .front()
                    .is_some_and(|&(_, _, sent_at)| {
                        now.duration_since(sent_at) >= self.settings.heartbeat_timeout
                    })
                {
                    timed_out.push(client.id);
                    continue;
                }
                client.last_pong = now;
                client.last_ping = now;
                continue;
            }
            if now.duration_since(client.last_pong) >= self.settings.heartbeat_timeout {
                timed_out.push(client.id);
                continue;
            }
            if now.duration_since(client.last_ping) >= HEARTBEAT_INTERVAL {
                client.last_ping = now;
                client.ping_seq += 1;
                if resyncing {
                    resync_pings.push((client.id, client.ping_seq));
                } else {
                    pings.push((client.id, client.ping_seq));
                }
            }
        }
        for (id, seq) in pings {
            self.enqueue(id, Target::Sender, ServerMessage::Ping { seq });
        }
        let max_backlog = self.max_backlog;
        for (id, seq) in resync_pings {
            if let (Some(bytes), Some(client)) = (
                encode_control(&ServerMessage::Ping { seq }),
                self.client_mut(id),
            ) {
                // A ping that does not fit is simply not sent; the missing pong expires the client.
                client.try_push_class(bytes, max_backlog, OutboxClass::Normal, None);
            }
        }
        for id in timed_out {
            self.remove_client_with_reason(id, ControllerChangeReason::Expired);
        }
        self.expire_shared_connections(now);
        self.expire_handoffs();
        self.expire_absent_windows();
    }

    pub(super) fn flush_clients(&mut self) -> bool {
        self.flush_session_events();
        let mut activity = self.reap_acquisitions();
        let mut dead: Vec<ClientId> = Vec::new();
        let mut completed_seeds = Vec::new();
        let mut final_frames = Vec::new();
        let now = Instant::now();
        for client in &mut self.clients {
            if client.transport_closed {
                continue;
            }
            let (client_activity, flushed) = Self::flush_client_outbox(client);
            activity |= client_activity;
            let mut disconnect = flushed != OutboxFlush::Open;
            // A client can send its last control and hang up before this write. Those bytes are
            // still in the socket and would be lost with it.
            if flushed == OutboxFlush::PeerGone {
                Self::read_client_frames(client, FINAL_CLIENT_READS, &mut final_frames);
            }
            if let Some(seed) = Self::take_completed_seed(client, now) {
                completed_seeds.push(seed);
            }
            if client.outbox.is_empty() && client.close_after_flush {
                disconnect = true;
            }
            if disconnect {
                dead.push(client.id);
            }
        }
        for seed in completed_seeds {
            self.finish_attach_seed(seed, false);
        }
        for (id, frame) in final_frames {
            self.process_client_frame(id, frame);
        }
        for id in dead {
            self.disconnect_after_controls(id);
        }
        activity
    }

    fn flush_client_outbox(client: &mut ClientConn) -> (bool, OutboxFlush) {
        let mut activity = false;
        while !client.outbox.is_empty() {
            if client.front_offset == 0 && !client.prepare_acquisition() {
                return (true, OutboxFlush::Rejected);
            }
            let front = client.outbox.front().expect("nonempty outbox");
            let class = front.class;
            let chunk = &front.bytes[client.front_offset..];
            match client.stream.write(chunk) {
                Ok(0) => {
                    if let Some(seed) = client.seed.as_mut() {
                        seed.disconnect_reason = Some("transport-closed");
                    }
                    return (true, OutboxFlush::PeerGone);
                }
                Ok(n) => {
                    activity = true;
                    client.front_offset += n;
                    client.outbox_bytes -= n;
                    match class {
                        OutboxClass::Normal => {}
                        OutboxClass::SeedReplay | OutboxClass::SeedHistory => {
                            client.seed_queued_bytes -= n
                        }
                        OutboxClass::SeedCatchUp => client.seed_catch_up_queued_bytes -= n,
                    }
                    if client.front_offset >= front.bytes.len() {
                        client.pop_outbox_front();
                        client.front_offset = 0;
                    }
                }
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) =>
                {
                    return (activity, OutboxFlush::Open);
                }
                Err(_) => {
                    if let Some(seed) = client.seed.as_mut() {
                        seed.disconnect_reason = Some("transport-write-failed");
                    }
                    return (true, OutboxFlush::PeerGone);
                }
            }
        }
        (activity, OutboxFlush::Open)
    }

    fn take_completed_seed(client: &mut ClientConn, now: Instant) -> Option<AttachSeedState> {
        let complete = client.seed.as_ref().is_some_and(|seed| {
            seed.baseline_queued
                && client.seed_queued_bytes == 0
                && client.seed_catch_up_queued_bytes == 0
        });
        if !complete {
            return None;
        }
        client.last_pong = now;
        client.last_ping = now;
        client.seed.take()
    }

    /// Queue `message` for `target`. The send gate drops a broadcast or a direct message for a
    /// client that did not negotiate what it needs; a reply to the sender's own request becomes an
    /// `unsupported-message` refusal instead, so the request does not go unanswered.
    pub(super) fn enqueue(&mut self, sender_id: ClientId, target: Target, message: ServerMessage) {
        let message = match (target, message.required_capability()) {
            (Target::Sender, Some(capability))
                if self
                    .client_mut(sender_id)
                    .is_some_and(|client| !client.capabilities.supports(capability)) =>
            {
                super::unsupported_reply(capability)
            }
            _ => message,
        };
        let delta = seed_delta_for_control(&message);
        let Some(bytes) = encode_control(&message) else {
            return;
        };
        let max_backlog = self.max_backlog;
        match target {
            Target::Sender => {
                let result = self
                    .client_mut(sender_id)
                    .map(|client| client.push_delta(bytes, delta, max_backlog, None));
                if matches!(result, Some(ClientFrameResult::Overflow)) {
                    self.remove_client(sender_id);
                }
            }
            Target::Client(id) => {
                let result = self
                    .client_mut(id)
                    .filter(|client| client.attached)
                    .map(|client| client.push_delta(bytes, delta, max_backlog, None));
                if matches!(result, Some(ClientFrameResult::Overflow)) {
                    self.remove_client(id);
                }
            }
            Target::Broadcast => {
                self.push_delta_to_attached(bytes, delta);
            }
        }
        self.note_attach_seed_high_water();
        self.note_outbox_high_water();
    }

    /// Queue one shared encoded frame on every attached client. Each client retains its own write
    /// offset, while the immutable payload allocation is shared.
    #[cfg(all(test, unix))]
    pub(super) fn push_to_attached(&mut self, bytes: Arc<EncodedOutput>) {
        self.push_delta_to_attached(bytes, SeedDelta::Control);
    }

    fn push_delta_to_attached(&mut self, bytes: Arc<EncodedOutput>, delta: SeedDelta) {
        let mut slow = Vec::new();
        for client in &mut self.clients {
            if !client.attached {
                continue;
            }
            if client.push_delta(Arc::clone(&bytes), delta, self.max_backlog, None)
                == ClientFrameResult::Overflow
            {
                slow.push(client.id);
            }
        }
        self.note_attach_seed_high_water();
        self.note_outbox_high_water();
        for id in slow {
            self.remove_client(id);
        }
    }

    pub(super) fn broadcast_control(&mut self, message: &ServerMessage) {
        let Some(bytes) = encode_control(message) else {
            return;
        };
        self.push_delta_to_attached(bytes, seed_delta_for_control(message));
    }

    pub(super) fn broadcast_outbound(&mut self, outbound: &ServerOutbound) {
        match outbound {
            ServerOutbound::Control(message) => self.broadcast_control(message),
            ServerOutbound::PaneOutput {
                media,
                metadata,
                pane_id,
                local,
                generation,
                bytes,
            } => {
                let Some(frame) = acquisition::encode_output(
                    *pane_id,
                    *generation,
                    *local,
                    *metadata,
                    bytes,
                    media,
                ) else {
                    return;
                };
                let delta = if *local {
                    SeedDelta::Control
                } else {
                    SeedDelta::PaneOutput(PaneSeedKey {
                        pane_id: *pane_id,
                        generation: *generation,
                    })
                };
                let mut slow = Vec::new();
                for client in &mut self.clients {
                    if client.attached
                        && client.push_delta(
                            Arc::clone(&frame),
                            delta,
                            self.max_backlog,
                            metadata.replacement_key(*pane_id, *local, *generation),
                        ) == ClientFrameResult::Overflow
                    {
                        slow.push(client.id);
                    }
                }
                self.note_attach_seed_high_water();
                self.note_outbox_high_water();
                for id in slow {
                    self.remove_client(id);
                }
            }
        }
    }

    pub(super) fn enqueue_outbound(&mut self, id: ClientId, outbound: &ServerOutbound) {
        let replacement = match outbound {
            ServerOutbound::PaneOutput {
                metadata,
                pane_id,
                local,
                generation,
                ..
            } => metadata.replacement_key(*pane_id, *local, *generation),
            ServerOutbound::Control(_) => None,
        };
        let (bytes, delta) = match outbound {
            ServerOutbound::Control(message) => {
                (encode_control(message), seed_delta_for_control(message))
            }
            ServerOutbound::PaneOutput {
                media,
                metadata,
                pane_id,
                local,
                generation,
                bytes,
                ..
            } => (
                acquisition::encode_output(*pane_id, *generation, *local, *metadata, bytes, media),
                if *local {
                    SeedDelta::Control
                } else {
                    SeedDelta::PaneOutput(PaneSeedKey {
                        pane_id: *pane_id,
                        generation: *generation,
                    })
                },
            ),
        };
        let Some(bytes) = bytes else { return };
        let max_backlog = self.max_backlog;
        let result = self
            .client_mut(id)
            .filter(|client| client.attached)
            .map(|client| client.push_delta(bytes, delta, max_backlog, replacement));
        if matches!(result, Some(ClientFrameResult::Overflow) | None) {
            self.remove_client(id);
        }
        self.note_attach_seed_high_water();
        self.note_outbox_high_water();
    }

    /// Order live panes deterministically for an attaching client, putting the lowest-index
    /// workspace for the client's window ahead of other workspaces so the default visible panes
    /// paint first.
    ///
    /// [`SharedLayout`] does not track per-client active workspace state, so a client restoring a
    /// non-default workspace from its local profile falls back to workspace-index order.
    fn ordered_attach_seed_panes(&self, id: ClientId) -> Vec<PaneSeedKey> {
        let mut ordered = Vec::with_capacity(self.panes.len());
        let mut seen = std::collections::HashSet::with_capacity(self.panes.len());
        let mut push_live = |pane_id: PaneId| {
            let Some(pane) = self.panes.get(&pane_id) else {
                return;
            };
            if pane.exited.is_some() || !seen.insert(pane_id) {
                return;
            }
            ordered.push(PaneSeedKey {
                pane_id,
                generation: pane.generation,
            });
        };

        if let Some(layout) = self.layout.as_ref() {
            let client_window = self.client(id).and_then(|client| client.window);
            let mut workspaces: Vec<_> = layout.workspaces.iter().collect();
            workspaces.sort_by_key(|ws| ws.index);

            let primary_index = workspaces
                .iter()
                .find(|ws| ws.window == client_window)
                .or_else(|| workspaces.iter().find(|ws| ws.window.is_none()))
                .or_else(|| workspaces.first())
                .map(|ws| ws.index);

            // 1. Client's initial visible workspace in layout order.
            if let Some(primary) = primary_index {
                for ws in workspaces.iter().filter(|ws| ws.index == primary) {
                    for pane in &ws.panes {
                        push_live(pane.pane_id);
                    }
                }
            }
            // 2. Remaining workspaces belonging to this client's window, then other windows.
            for same_window in [true, false] {
                for ws in &workspaces {
                    if Some(ws.index) == primary_index {
                        continue;
                    }
                    if (ws.window == client_window) != same_window {
                        continue;
                    }
                    for pane in &ws.panes {
                        push_live(pane.pane_id);
                    }
                }
            }
        }

        // 3. Any live panes not placed in the layout (or when no layout is committed yet).
        let mut rest: Vec<_> = self
            .panes
            .iter()
            .filter(|(pane_id, pane)| pane.exited.is_none() && !seen.contains(pane_id))
            .map(|(pane_id, pane)| PaneSeedKey {
                pane_id: *pane_id,
                generation: pane.generation,
            })
            .collect();
        rest.sort_unstable();
        ordered.extend(rest);
        ordered
    }

    /// Establish the pane manifest for a freshly attached client.
    ///
    /// No replay bytes are exported here. [`Self::pump_attach_seeds`] exports at most one pane per
    /// server iteration and keeps only [`SEED_SEND_WINDOW`] encoded bytes queued. Output for a pane
    /// still pending export is already represented by that future snapshot and is suppressed;
    /// output after export is retained behind the complete baseline.
    pub(super) fn enqueue_attach_seeds(&mut self, id: ClientId) {
        let panes = self.ordered_attach_seed_panes(id);
        let mut statuses: Vec<_> = self
            .panes
            .iter()
            .filter(|(_, pane)| pane.screen().program_status_snapshot().revision > 0)
            .map(|(&pane_id, pane)| PaneSeedKey {
                pane_id,
                generation: pane.generation,
            })
            .collect();
        statuses.sort_unstable();
        if let Some(client) = self.client_mut(id) {
            let mut seed = AttachSeedState::new(panes);
            seed.binary_history = client
                .capabilities
                .supports(protocol::Capability::NativePaneSnapshot1);
            seed.pending_program_status = statuses.into();
            client.seed = Some(seed);
        }
        self.note_attach_seed_high_water();
    }

    /// Schedule a single-pane full VT resync for `client_id` without disconnecting it (used when a
    /// client fails to reassemble, decode, or apply a binary history snapshot).
    pub(super) fn request_client_pane_replay(
        &mut self,
        id: ClientId,
        pane_id: PaneId,
        generation: u64,
    ) {
        let live = self
            .panes
            .get(&pane_id)
            .is_some_and(|pane| pane.exited.is_none() && pane.generation == generation);
        if !live {
            return;
        }
        let key = PaneSeedKey {
            pane_id,
            generation,
        };
        let Some(client) = self.client_mut(id).filter(|c| c.attached) else {
            return;
        };
        client.force_full_vt_resync.insert(key);
        if let Some(seed) = client.seed.as_mut().filter(|seed| !seed.baseline_queued) {
            // Defer to post-baseline full VT resync and drop any remaining binary history entry.
            seed.pending_history.retain(|(k, _)| *k != key);
            if seed.history_snapshot.as_ref().is_some_and(|h| h.key == key)
                && let Some(hist) = seed.history_snapshot.take()
                && hist.mark_catching_up_on_finish
            {
                seed.manifest.insert(key, PaneSeedState::CatchingUp);
            }
            if seed.outdated.insert(key) {
                client.requeued_panes += 1;
            }
        } else {
            client.resync_pending.insert(key);
        }
    }

    /// Whether any attached client has attach-seed or resync work that can advance immediately on
    /// the next server iteration without waiting for socket writability or in-flight media.
    ///
    /// Keeps the server pumping multi-pane and multi-chunk seeds back to back instead of sleeping
    /// [`SERVER_ACTIVE_WAIT`] between ticks while still sleeping normally under backpressure.
    pub(super) fn has_runnable_seed_work(&self) -> bool {
        for client in &self.clients {
            if !client.attached || client.transport_closed || client.revoked_at.is_some() {
                continue;
            }
            if client.seed.is_none() {
                if !client.resync_pending.is_empty()
                    && client.outbox_bytes <= RESYNC_START_BACKLOG
                    && client.resync_pending.iter().any(|key| {
                        !client
                            .input_marks
                            .contains_key(&PresentationKey::from(*key))
                            && self.panes.get(&key.pane_id).is_some_and(|pane| {
                                pane.exited.is_none() && pane.generation == key.generation
                            })
                    })
                {
                    return true;
                }
                continue;
            }
            let Some(seed) = client.seed.as_ref() else {
                continue;
            };
            if seed.baseline_queued {
                continue;
            }
            let available = SEED_SEND_WINDOW.saturating_sub(client.outbox_bytes);
            let runnable = match self.next_attach_seed_work(client.id) {
                AttachSeedWork::Done => false,
                AttachSeedWork::Complete
                | AttachSeedWork::FinishReplay
                | AttachSeedWork::FinishHistory => true,
                AttachSeedWork::BeginPane(key) => !self.media.blocks_replay(key),
                AttachSeedWork::BeginHistory(key) => !self.media.blocks_replay(key),
                AttachSeedWork::ProgramStatus(_) => seed
                    .program_status_frame
                    .as_ref()
                    .is_none_or(|frame| frame.len() <= available),
                AttachSeedWork::ReplayReset => seed
                    .replay
                    .as_ref()
                    .and_then(|replay| replay.reset_frame.as_ref())
                    .is_some_and(|frame| {
                        frame.len() <= available && frame.len() <= SEED_PUMP_BYTES_PER_TICK
                    }),
                AttachSeedWork::ReplayChunk => seed.replay.as_ref().is_some_and(|replay| {
                    let min_payload =
                        SEED_CHUNK.min(usize::try_from(replay.remaining).unwrap_or(usize::MAX));
                    available >= min_payload.saturating_add(protocol::PANE_OUTPUT_FRAME_OVERHEAD)
                }),
                AttachSeedWork::HistoryChunk => {
                    seed.history_snapshot.as_ref().is_some_and(|hist| {
                        let paced = client.paces_history();
                        let chunk_cap = if paced {
                            HISTORY_PACE_CHUNK
                        } else {
                            SEED_CHUNK
                        };
                        let min_payload =
                            chunk_cap.min(usize::try_from(hist.remaining).unwrap_or(usize::MAX));
                        let extra = protocol::PANE_HISTORY_SNAPSHOT_OVERHEAD
                            + usize::from(paced) * HISTORY_PACE_PING_RESERVE;
                        available >= min_payload.saturating_add(extra)
                            && client.history_pace_available() >= min_payload
                    })
                }
                AttachSeedWork::CatchUp => seed.catch_up.front().is_some_and(|frame| {
                    frame.bytes.len() <= available && frame.bytes.len() <= SEED_PUMP_BYTES_PER_TICK
                }),
            };
            if runnable {
                return true;
            }
        }
        false
    }

    /// Advance all active attach streams under one byte budget and one export budget.
    pub(super) fn pump_attach_seeds(&mut self) -> bool {
        self.start_client_resyncs();
        let ids: Vec<_> = self
            .clients
            .iter()
            .filter(|client| {
                client
                    .seed
                    .as_ref()
                    .is_some_and(|seed| !seed.baseline_queued)
            })
            .map(|client| client.id)
            .collect();
        if ids.is_empty() {
            return false;
        }

        let start = self.attach_seed_cursor % ids.len();
        self.attach_seed_cursor = self.attach_seed_cursor.wrapping_add(1);
        let mut remaining = SEED_PUMP_BYTES_PER_TICK;
        let mut export_available = true;
        let mut activity = false;
        for offset in 0..ids.len() {
            if remaining <= protocol::PANE_OUTPUT_FRAME_OVERHEAD {
                break;
            }
            let id = ids[(start + offset) % ids.len()];
            activity |= self.pump_client_attach_seed(id, &mut remaining, &mut export_available);
        }
        self.note_attach_seed_high_water();
        self.note_outbox_high_water();
        activity
    }

    /// Put a replay barrier up for every client whose shed panes can now be replayed.
    fn start_client_resyncs(&mut self) {
        // Keep idle, incomplete strings out of the runnable resync queue. A PTY read wakes the
        // server and the next pump checks whether we can replace the provisional snapshot.
        for client in &mut self.clients {
            if client.deferred_replays.is_empty() || client.seed.is_some() {
                continue;
            }
            client.deferred_replays.retain(|key| {
                let Some(pane) = self
                    .panes
                    .get(&key.pane_id)
                    .filter(|pane| pane.generation == key.generation && pane.exited.is_none())
                else {
                    return false;
                };
                if pane.screen().replay_pending() {
                    return true;
                }
                client.resync_pending.insert(*key);
                false
            });
        }
        if self
            .clients
            .iter()
            .all(|client| client.resync_pending.is_empty())
        {
            return;
        }
        let live: Vec<_> = self
            .panes
            .iter()
            .filter(|(_, pane)| pane.exited.is_none())
            .map(|(pane_id, pane)| PaneSeedKey {
                pane_id: *pane_id,
                generation: pane.generation,
            })
            .collect();
        for client in &mut self.clients {
            if !client.attached
                || client.seed.is_some()
                || client.resync_pending.is_empty()
                || client.outbox_bytes > RESYNC_START_BACKLOG
            {
                continue;
            }
            // A pane that exited or respawned since it was shed has nothing left to replay.
            let mut stale = Vec::new();
            client.resync_pending.retain(|key| {
                if !live.contains(key) {
                    return false;
                }
                if client
                    .input_marks
                    .contains_key(&PresentationKey::from(*key))
                {
                    return true;
                }
                stale.push(*key);
                false
            });
            if stale.is_empty() {
                client
                    .force_full_vt_resync
                    .retain(|key| client.resync_pending.contains(key));
                continue;
            }
            self.resync_totals.started += 1;
            let mut seed = AttachSeedState::resync(&live, stale.clone());
            // Shed panes on Native clients reuse the compact two-phase TLNH path instead of
            // blasting full VT; panes explicitly requested via `RequestPaneReplay` stay forced to
            // full VT so a decode or width fallback can never loop.
            seed.binary_history = client
                .capabilities
                .supports(protocol::Capability::NativePaneSnapshot1);
            seed.force_full_vt = stale
                .iter()
                .copied()
                .filter(|key| client.force_full_vt_resync.remove(key))
                .collect();
            client.seed = Some(seed);
        }
    }

    fn pump_client_attach_seed(
        &mut self,
        id: ClientId,
        remaining: &mut usize,
        export_available: &mut bool,
    ) -> bool {
        let mut activity = false;
        loop {
            let progressed = match self.next_attach_seed_work(id) {
                AttachSeedWork::Complete => {
                    self.complete_attach_baseline(id);
                    return true;
                }
                AttachSeedWork::Done => return activity,
                work => self.pump_attach_seed_work(id, work, remaining, export_available),
            };
            if !progressed {
                return activity;
            }
            activity = true;
        }
    }

    /// Advance one nonterminal replay task within the shared export and byte budgets.
    fn pump_attach_seed_work(
        &mut self,
        id: ClientId,
        work: AttachSeedWork,
        remaining: &mut usize,
        export_available: &mut bool,
    ) -> bool {
        match work {
            AttachSeedWork::ProgramStatus(key) => {
                if !*export_available {
                    return false;
                }
                let progressed = self.pump_program_status_baseline(id, key, remaining);
                *export_available = false;
                progressed
            }
            AttachSeedWork::ReplayReset => self.pump_replay_reset(id, remaining),
            AttachSeedWork::FinishReplay => {
                self.finish_pane_replay(id);
                true
            }
            AttachSeedWork::ReplayChunk => self.pump_replay_chunk(id, remaining),
            AttachSeedWork::BeginPane(key) => {
                // The retained screen already includes the complete prepared image. Wait for its
                // live emission to finish, so a fresh baseline cannot be followed by orphaned
                // continuation chunks from a transmission that started before that baseline.
                if self.media.blocks_replay(key) {
                    return false;
                }
                if !*export_available || !self.replay_boundary_ready(id, key) {
                    return false;
                }
                self.begin_pane_replay(id, key);
                *export_available = false;
                true
            }
            AttachSeedWork::FinishHistory => {
                self.finish_pane_history(id);
                true
            }
            AttachSeedWork::HistoryChunk => self.pump_history_chunk(id, remaining),
            AttachSeedWork::BeginHistory(key) => {
                if self.media.blocks_replay(key) {
                    return false;
                }
                if !*export_available {
                    return false;
                }
                self.begin_pane_history(id);
                *export_available = false;
                true
            }
            AttachSeedWork::CatchUp => self.pump_seed_catch_up(id, remaining),
            AttachSeedWork::Complete | AttachSeedWork::Done => false,
        }
    }

    fn replay_boundary_ready(&mut self, id: ClientId, key: PaneSeedKey) -> bool {
        let Some(pane) = self
            .panes
            .get_mut(&key.pane_id)
            .filter(|pane| pane.generation == key.generation && pane.exited.is_none())
        else {
            return true;
        };
        if !pane.screen().replay_pending() {
            return true;
        }
        let Some(seed) = self
            .clients
            .iter_mut()
            .find(|client| client.id == id)
            .and_then(|client| client.seed.as_mut())
        else {
            return false;
        };
        if seed
            .boundary_wait
            .get_or_insert_with(Instant::now)
            .elapsed()
            < REPLAY_BOUNDARY_WAIT
        {
            return false;
        }
        if pane.screen().synchronized_update_pending() {
            // A commit would invalidate a worker's prepared input for this pane.
            if self.media.active_for(key) {
                return false;
            }
            pane.screen_mut().commit_synchronized_update();
            // The attaching client's pane is still Pending, so only existing viewers receive
            // the released transactions. The new viewer gets their effects in its snapshot.
            self.finish_pane_output(None, key.pane_id, key.generation, &[], None);
        }
        let pending = self
            .panes
            .get(&key.pane_id)
            .is_some_and(|pane| pane.screen().replay_pending());
        let Some(client) = self.client_mut(id).filter(|client| client.seed.is_some()) else {
            return false;
        };
        if pending {
            // Never fabricate a terminator. Show the visible grid now and replace it once
            // the live stream can resume without feeding the client an orphaned suffix.
            client.deferred_replays.insert(key);
        }
        true
    }

    fn next_attach_seed_work(&self, id: ClientId) -> AttachSeedWork {
        let Some(seed) = self
            .clients
            .iter()
            .find(|client| client.id == id)
            .and_then(|client| client.seed.as_ref())
        else {
            return AttachSeedWork::Done;
        };
        if seed.baseline_queued {
            return AttachSeedWork::Done;
        }
        if let Some(key) = seed.pending_program_status.front() {
            return AttachSeedWork::ProgramStatus(*key);
        }
        if let Some(replay) = seed.replay.as_ref() {
            if replay.reset_frame.is_some() {
                return AttachSeedWork::ReplayReset;
            }
            if replay.remaining == 0 {
                return AttachSeedWork::FinishReplay;
            }
            return AttachSeedWork::ReplayChunk;
        }
        if let Some(key) = seed.pending.front() {
            return AttachSeedWork::BeginPane(*key);
        }
        if let Some(hist) = seed.history_snapshot.as_ref() {
            if hist.remaining == 0 {
                return AttachSeedWork::FinishHistory;
            }
            return AttachSeedWork::HistoryChunk;
        }
        if let Some((key, _)) = seed.pending_history.front() {
            return AttachSeedWork::BeginHistory(*key);
        }
        if seed.catch_up.is_empty() {
            AttachSeedWork::Complete
        } else {
            AttachSeedWork::CatchUp
        }
    }

    fn seeding_client(&self, id: ClientId) -> Option<&ClientConn> {
        self.clients.iter().find(|client| client.id == id)
    }

    fn pump_replay_reset(&mut self, id: ClientId, remaining: &mut usize) -> bool {
        let Some((frame, available)) = self.seeding_client(id).and_then(|client| {
            let replay = client.seed.as_ref()?.replay.as_ref()?;
            Some((
                Arc::clone(replay.reset_frame.as_ref()?),
                SEED_SEND_WINDOW.saturating_sub(client.outbox_bytes),
            ))
        }) else {
            return true;
        };
        if frame.len() > available || frame.len() > *remaining {
            return false;
        }
        let frame_len = frame.len();
        if !self.queue_attach_frame(
            id,
            frame,
            OutboxClass::SeedReplay,
            None,
            "attach-seed-outbox-overflow",
        ) {
            return true;
        }
        self.client_mut(id)
            .and_then(|client| client.seed.as_mut())
            .and_then(|seed| seed.replay.as_mut())
            .expect("replay reset was present")
            .reset_frame = None;
        *remaining -= frame_len;
        true
    }

    fn finish_pane_replay(&mut self, id: ClientId) {
        let seed = self
            .client_mut(id)
            .and_then(|client| client.seed.as_mut())
            .expect("active seed");
        let replay = seed.replay.take().expect("replay was present");
        if let Some(hist) = replay.atomic_history {
            seed.history_snapshot = Some(hist);
        } else {
            seed.manifest.insert(replay.key, PaneSeedState::CatchingUp);
        }
    }

    fn finish_pane_history(&mut self, id: ClientId) {
        let seed = self
            .client_mut(id)
            .and_then(|client| client.seed.as_mut())
            .expect("active seed");
        if let Some(hist) = seed.history_snapshot.take()
            && hist.mark_catching_up_on_finish
        {
            seed.manifest.insert(hist.key, PaneSeedState::CatchingUp);
        }
    }

    fn pump_history_chunk(&mut self, id: ClientId, remaining: &mut usize) -> bool {
        let Some((
            key,
            payload_len,
            available,
            paced,
            started,
            is_last,
            mark_catching_up,
            anchor_epoch,
            anchor_cols,
            anchor_rows,
        )) = self.seeding_client(id).and_then(|client| {
            let hist = client.seed.as_ref()?.history_snapshot.as_ref()?;
            let paced = client.paces_history();
            let chunk_cap = if paced {
                HISTORY_PACE_CHUNK
            } else {
                SEED_CHUNK
            };
            let overhead = protocol::PANE_HISTORY_SNAPSHOT_OVERHEAD
                + usize::from(paced) * HISTORY_PACE_PING_RESERVE;
            let available = SEED_SEND_WINDOW.saturating_sub(client.outbox_bytes);
            let payload_budget = available.min(*remaining).saturating_sub(overhead);
            let rem_usize = usize::try_from(hist.remaining).unwrap_or(usize::MAX);
            let min_payload = chunk_cap.min(rem_usize);
            let pace_budget = client.history_pace_available();
            let payload_len = if paced {
                if pace_budget < min_payload || payload_budget < min_payload {
                    0
                } else {
                    min_payload
                }
            } else {
                chunk_cap.min(payload_budget).min(rem_usize)
            };
            Some((
                hist.key,
                payload_len,
                available,
                paced,
                hist.started,
                payload_len as u64 == hist.remaining,
                hist.mark_catching_up_on_finish,
                hist.anchor_epoch,
                hist.anchor_cols,
                hist.anchor_rows,
            ))
        })
        else {
            return true;
        };
        // If live output cleared scrollback (`CSI 3 J` / `RIS`), resized columns or rows, or
        // exited the pane while a direct Phase 2 stream was in flight, abort the stale TLNH stream
        // without sending END and schedule a clean post-baseline resync if the pane is still live.
        if !mark_catching_up {
            let (diverged, still_live) = match self.panes.get_mut(&key.pane_id) {
                Some(pane) if pane.exited.is_none() && pane.generation == key.generation => {
                    let changed = pane.cols != anchor_cols
                        || pane.rows != anchor_rows
                        || pane.screen_without_change().history_clear_epoch() != anchor_epoch;
                    (changed, true)
                }
                _ => (true, false),
            };
            if diverged {
                let unsent = self
                    .client_mut(id)
                    .and_then(|client| client.seed.as_mut())
                    .and_then(|seed| seed.history_snapshot.take())
                    .map_or(0, |hist| hist.remaining);
                self.attach_seed_totals.replay_bytes =
                    self.attach_seed_totals.replay_bytes.saturating_sub(unsent);
                if still_live
                    && let Some(client) = self.client_mut(id)
                    && let Some(seed) = client.seed.as_mut()
                    && seed.outdated.insert(key)
                {
                    client.requeued_panes += 1;
                }
                return true;
            }
        }
        if available <= protocol::PANE_HISTORY_SNAPSHOT_OVERHEAD || payload_len == 0 {
            return false;
        }
        let mut payload = vec![0; payload_len];
        let read = self
            .client_mut(id)
            .and_then(|client| client.seed.as_mut())
            .and_then(|seed| seed.history_snapshot.as_mut())
            .expect("history snapshot was present")
            .spool
            .read_exact(&mut payload);
        if read.is_err() {
            if let Some(seed) = self.client_mut(id).and_then(|client| client.seed.as_mut()) {
                seed.disconnect_reason = Some("attach-seed-history-spool-read-failed");
            }
            self.remove_client(id);
            return true;
        }
        let mut flags = 0u8;
        if !started {
            flags |= protocol::PANE_HISTORY_SNAPSHOT_FLAG_START;
        }
        if is_last {
            flags |= protocol::PANE_HISTORY_SNAPSHOT_FLAG_END;
        }
        let Some(frame) =
            encode_pane_history_snapshot(key.pane_id, key.generation, flags, &payload)
        else {
            if let Some(seed) = self.client_mut(id).and_then(|client| client.seed.as_mut()) {
                seed.disconnect_reason = Some("attach-seed-history-frame-encode-failed");
            }
            self.remove_client(id);
            return true;
        };
        let frame_len = frame.len();
        let outbox_class = if mark_catching_up {
            OutboxClass::SeedReplay
        } else {
            OutboxClass::SeedHistory
        };
        if !self.queue_attach_frame(
            id,
            frame,
            outbox_class,
            Some(key),
            "attach-seed-outbox-overflow",
        ) {
            return true;
        }
        let mut ping_len = 0usize;
        if paced
            && let Some(seq) = self.client_mut(id).map(ClientConn::next_history_pace_seq)
            && let Some(ping) = encode_control(&ServerMessage::Ping { seq })
        {
            ping_len = ping.len();
            if !self.queue_attach_frame(id, ping, outbox_class, None, "attach-seed-outbox-overflow")
            {
                return true;
            }
            if let Some(client) = self.client_mut(id) {
                client.history_in_flight_bytes += payload_len;
                client
                    .history_pace_probes
                    .push_back((seq, payload_len, Instant::now()));
            }
        }
        let hist = self
            .client_mut(id)
            .and_then(|client| client.seed.as_mut())
            .and_then(|seed| seed.history_snapshot.as_mut())
            .expect("history snapshot was present");
        hist.started = true;
        hist.remaining -= payload_len as u64;
        *remaining = remaining.saturating_sub(frame_len + ping_len);
        true
    }

    fn pump_replay_chunk(&mut self, id: ClientId, remaining: &mut usize) -> bool {
        let Some((key, payload_len, available)) = self.seeding_client(id).and_then(|client| {
            let replay = client.seed.as_ref()?.replay.as_ref()?;
            let available = SEED_SEND_WINDOW.saturating_sub(client.outbox_bytes);
            let payload_budget = available
                .min(*remaining)
                .saturating_sub(protocol::PANE_OUTPUT_FRAME_OVERHEAD);
            let payload_len = SEED_CHUNK
                .min(payload_budget)
                .min(usize::try_from(replay.remaining).unwrap_or(usize::MAX));
            Some((replay.key, payload_len, available))
        }) else {
            return true;
        };
        if available <= protocol::PANE_OUTPUT_FRAME_OVERHEAD || payload_len == 0 {
            return false;
        }
        let mut payload = vec![0; payload_len];
        let read = self
            .client_mut(id)
            .and_then(|client| client.seed.as_mut())
            .and_then(|seed| seed.replay.as_mut())
            .expect("replay was present")
            .spool
            .read_exact(&mut payload);
        if read.is_err() {
            if let Some(seed) = self.client_mut(id).and_then(|client| client.seed.as_mut()) {
                seed.disconnect_reason = Some("attach-seed-spool-read-failed");
            }
            self.remove_client(id);
            return true;
        }
        let Some(frame) = encode_pane_output(
            key.pane_id,
            key.generation,
            false,
            protocol::OutputMetadata::default(),
            payload.as_slice(),
        ) else {
            if let Some(seed) = self.client_mut(id).and_then(|client| client.seed.as_mut()) {
                seed.disconnect_reason = Some("attach-seed-frame-encode-failed");
            }
            self.remove_client(id);
            return true;
        };
        let frame_len = frame.len();
        if !self.queue_attach_frame(
            id,
            frame,
            OutboxClass::SeedReplay,
            Some(key),
            "attach-seed-outbox-overflow",
        ) {
            return true;
        }
        self.client_mut(id)
            .and_then(|client| client.seed.as_mut())
            .and_then(|seed| seed.replay.as_mut())
            .expect("replay was present")
            .remaining -= payload_len as u64;
        *remaining = remaining.saturating_sub(frame_len);
        true
    }

    pub(super) fn begin_pane_replay(&mut self, id: ClientId, key: PaneSeedKey) {
        let binary_history = {
            let seed = self
                .client_mut(id)
                .and_then(|client| client.seed.as_mut())
                .expect("active seed");
            seed.pending.pop_front();
            seed.binary_history && !seed.force_full_vt.contains(&key)
        };
        let export_started = Instant::now();
        let snapshot = self
            .panes
            .get_mut(&key.pane_id)
            .filter(|pane| pane.generation == key.generation && pane.exited.is_none())
            .map(|pane| {
                let cols = pane.cols;
                let rows = pane.rows;
                let cell = pane.cell;
                let screen = pane.screen_without_change();
                let mut writer = ReplaySpoolWriter::new();
                if binary_history {
                    if let Ok(true) = screen.write_viewport_replay_bytes(&mut writer)
                        && let Ok((spool, len)) = writer.finish()
                    {
                        let lineage = screen.scrollback_lineage();
                        let clear_epoch = screen.history_clear_epoch();
                        let scrollback_rows = screen.total_scrollback_rows();
                        let alt_screen = screen.is_alternate_screen();
                        let pending_anchor =
                            (scrollback_rows > 0 || alt_screen).then_some(ViewportSeedAnchor {
                                total_lines_scrolled: lineage
                                    .evicted_lines
                                    .saturating_add(scrollback_rows as u64),
                                history_epoch: clear_epoch,
                                cols,
                                rows,
                                alt_screen,
                            });
                        return (spool, len, cols, rows, cell, pending_anchor);
                    }
                    // Pane retains Kitty graphics (or viewport export failed): fall back cleanly
                    // to full VT replay for this pane alone.
                    writer = ReplaySpoolWriter::new();
                }
                let replay = screen
                    .write_replay_bytes(&mut writer)
                    .and_then(|()| writer.finish())
                    .unwrap_or_else(|_| {
                        let bytes = screen.export_replay_bytes();
                        let len = bytes.len() as u64;
                        (PaneReplayStorage::Memory(Cursor::new(bytes)), len)
                    });
                (replay.0, replay.1, cols, rows, cell, None)
            });
        let replay_len = snapshot.as_ref().map_or(0, |(_, len, ..)| *len);
        if snapshot.is_some() {
            let export_us = crate::runtime_metrics::duration_micros(export_started.elapsed());
            self.resync_totals.last_export_us = export_us;
            self.resync_totals.max_export_us = self.resync_totals.max_export_us.max(export_us);
        }
        let seed = self
            .client_mut(id)
            .and_then(|client| client.seed.as_mut())
            .expect("active seed");
        let resync_export = snapshot.is_some() && seed.kind == SeedKind::Resync;
        if let Some((spool, remaining, cols, rows, cell, pending_anchor)) = snapshot {
            seed.manifest.insert(key, PaneSeedState::Replaying);
            let history_pending = pending_anchor.is_some();
            if let Some(anchor) = pending_anchor {
                seed.pending_history.push_back((key, anchor));
            }
            seed.replay = Some(PaneSeedReplay {
                key,
                reset_frame: encode_control(&ServerMessage::PaneReset {
                    pane_id: key.pane_id,
                    generation: key.generation,
                    cols,
                    rows,
                    cell_width: cell.width,
                    cell_height: cell.height,
                    history_pending,
                }),
                spool,
                remaining,
                atomic_history: None,
            });
        } else {
            seed.manifest.insert(key, PaneSeedState::CatchingUp);
        }
        if resync_export {
            self.resync_totals.exports += 1;
        }
        self.attach_seed_totals.replay_bytes += replay_len;
    }

    /// Export Phase 2 binary scrollback history (`TLNH` v1) for the next queued pane.
    ///
    /// If the pane scrolled, cleared, resized, or acquired Kitty graphics between Phase 1 and
    /// Phase 2, falls back atomically to a matched `PaneReset + Viewport + TLNH` (or full VT if
    /// images are present) captured in this single server tick.
    fn begin_pane_history(&mut self, id: ClientId) {
        let Some((key, anchor)) = self
            .client_mut(id)
            .and_then(|client| client.seed.as_mut())
            .and_then(|seed| seed.pending_history.pop_front())
        else {
            return;
        };
        if self
            .client(id)
            .and_then(|client| client.seed.as_ref())
            .is_some_and(|seed| seed.outdated.contains(&key))
        {
            return;
        }

        enum HistoryPlan {
            Direct {
                spool: PaneReplayStorage,
                len: u64,
                epoch: u64,
                cols: u16,
                rows: u16,
            },
            AtomicViewportAndHistory {
                cols: u16,
                rows: u16,
                cell: tui_lipan::TerminalCellSize,
                vp_spool: PaneReplayStorage,
                vp_len: u64,
                epoch: u64,
                hist: Option<(PaneReplayStorage, u64)>,
            },
            AtomicFullVt {
                cols: u16,
                rows: u16,
                cell: tui_lipan::TerminalCellSize,
                spool: PaneReplayStorage,
                len: u64,
            },
        }

        let plan = self
            .panes
            .get_mut(&key.pane_id)
            .filter(|pane| pane.generation == key.generation && pane.exited.is_none())
            .map(|pane| {
                let cols = pane.cols;
                let rows = pane.rows;
                let cell = pane.cell;
                let screen = pane.screen_without_change();
                let lineage = screen.scrollback_lineage();
                let clear_epoch = screen.history_clear_epoch();
                let scrollback_rows = screen.total_scrollback_rows();
                let alt_screen = screen.is_alternate_screen();
                let now_anchor = ViewportSeedAnchor {
                    total_lines_scrolled: lineage
                        .evicted_lines
                        .saturating_add(scrollback_rows as u64),
                    history_epoch: clear_epoch,
                    cols,
                    rows,
                    alt_screen,
                };
                if now_anchor == anchor {
                    let mut writer = ReplaySpoolWriter::new();
                    if let Ok(true) = screen.write_history_snapshot(&mut writer)
                        && let Ok((spool, len)) = writer.finish()
                        && len > 0
                    {
                        return HistoryPlan::Direct {
                            spool,
                            len,
                            epoch: clear_epoch,
                            cols,
                            rows,
                        };
                    }
                }
                // Lineage, geometry, or image state changed between Phase 1 and Phase 2: capture a
                // matched atomic reset + viewport + history (or full VT when images are present).
                let mut vp_writer = ReplaySpoolWriter::new();
                if let Ok(true) = screen.write_viewport_replay_bytes(&mut vp_writer)
                    && let Ok((vp_spool, vp_len)) = vp_writer.finish()
                {
                    if scrollback_rows == 0 && !alt_screen {
                        return HistoryPlan::AtomicViewportAndHistory {
                            cols,
                            rows,
                            cell,
                            vp_spool,
                            vp_len,
                            epoch: clear_epoch,
                            hist: None,
                        };
                    }
                    let mut hist_writer = ReplaySpoolWriter::new();
                    if let Ok(true) = screen.write_history_snapshot(&mut hist_writer)
                        && let Ok((hist_spool, hist_len)) = hist_writer.finish()
                        && hist_len > 0
                    {
                        return HistoryPlan::AtomicViewportAndHistory {
                            cols,
                            rows,
                            cell,
                            vp_spool,
                            vp_len,
                            epoch: clear_epoch,
                            hist: Some((hist_spool, hist_len)),
                        };
                    }
                }
                let mut full_writer = ReplaySpoolWriter::new();
                let (spool, len) = screen
                    .write_replay_bytes(&mut full_writer)
                    .and_then(|()| full_writer.finish())
                    .unwrap_or_else(|_| {
                        let bytes = screen.export_replay_bytes();
                        let len = bytes.len() as u64;
                        (PaneReplayStorage::Memory(Cursor::new(bytes)), len)
                    });
                HistoryPlan::AtomicFullVt {
                    cols,
                    rows,
                    cell,
                    spool,
                    len,
                }
            });

        let Some(plan) = plan else {
            return;
        };
        let mut added_bytes = 0u64;
        if let Some(client) = self.client_mut(id) {
            match plan {
                HistoryPlan::Direct {
                    spool,
                    len,
                    epoch,
                    cols,
                    rows,
                } => {
                    added_bytes = len;
                    if let Some(seed) = client.seed.as_mut() {
                        seed.history_snapshot = Some(PaneHistoryReplay {
                            key,
                            spool,
                            remaining: len,
                            started: false,
                            mark_catching_up_on_finish: false,
                            anchor_epoch: epoch,
                            anchor_cols: cols,
                            anchor_rows: rows,
                        });
                    }
                }
                HistoryPlan::AtomicViewportAndHistory {
                    cols,
                    rows,
                    cell,
                    vp_spool,
                    vp_len,
                    epoch,
                    hist,
                } => {
                    let hist_len = hist.as_ref().map_or(0, |(_, l)| *l);
                    let history_pending = hist.is_some();
                    added_bytes = vp_len + hist_len;
                    let _ = client.purge_outbox_pane(key);
                    if let Some(seed) = client.seed.as_mut() {
                        let _ = seed.drop_catch_up_pane(key);
                        seed.manifest.insert(key, PaneSeedState::Replaying);
                        seed.replay = Some(PaneSeedReplay {
                            key,
                            reset_frame: encode_control(&ServerMessage::PaneReset {
                                pane_id: key.pane_id,
                                generation: key.generation,
                                cols,
                                rows,
                                cell_width: cell.width,
                                cell_height: cell.height,
                                history_pending,
                            }),
                            spool: vp_spool,
                            remaining: vp_len,
                            atomic_history: hist.map(|(spool, remaining)| PaneHistoryReplay {
                                key,
                                spool,
                                remaining,
                                started: false,
                                mark_catching_up_on_finish: true,
                                anchor_epoch: epoch,
                                anchor_cols: cols,
                                anchor_rows: rows,
                            }),
                        });
                    }
                }
                HistoryPlan::AtomicFullVt {
                    cols,
                    rows,
                    cell,
                    spool,
                    len,
                } => {
                    added_bytes = len;
                    let _ = client.purge_outbox_pane(key);
                    if let Some(seed) = client.seed.as_mut() {
                        let _ = seed.drop_catch_up_pane(key);
                        seed.manifest.insert(key, PaneSeedState::Replaying);
                        seed.replay = Some(PaneSeedReplay {
                            key,
                            reset_frame: encode_control(&ServerMessage::PaneReset {
                                pane_id: key.pane_id,
                                generation: key.generation,
                                cols,
                                rows,
                                cell_width: cell.width,
                                cell_height: cell.height,
                                history_pending: false,
                            }),
                            spool,
                            remaining: len,
                            atomic_history: None,
                        });
                    }
                }
            }
        }
        self.attach_seed_totals.replay_bytes += added_bytes;
    }

    fn pump_seed_catch_up(&mut self, id: ClientId, remaining: &mut usize) -> bool {
        let Some((frame, delta, replacement, available)) =
            self.seeding_client(id).and_then(|client| {
                let front = client.seed.as_ref()?.catch_up.front()?;
                Some((
                    Arc::clone(&front.bytes),
                    front.delta,
                    front.replacement,
                    SEED_SEND_WINDOW.saturating_sub(client.outbox_bytes),
                ))
            })
        else {
            return true;
        };
        if frame.len() > available || frame.len() > *remaining {
            return false;
        }
        let frame_len = frame.len();
        if !self.queue_attach_frame(
            id,
            frame,
            OutboxClass::SeedCatchUp,
            delta.output_pane(),
            "attach-catch-up-outbox-overflow",
        ) {
            return true;
        }
        if let Some(client) = self.client_mut(id) {
            client.index_outbox_back(replacement);
        }
        let seed = self
            .client_mut(id)
            .and_then(|client| client.seed.as_mut())
            .expect("active seed");
        if let Some(frame) = seed.catch_up.pop_front() {
            if let Some(key) = frame.replacement
                && seed.catch_up_replacements.get(&key) == Some(&seed.catch_up_base)
            {
                seed.catch_up_replacements.remove(&key);
            }
            seed.catch_up_base += 1;
        }
        seed.catch_up_bytes -= frame_len;
        *remaining -= frame_len;
        true
    }

    fn queue_attach_frame(
        &mut self,
        id: ClientId,
        frame: Arc<EncodedOutput>,
        class: OutboxClass,
        pane: Option<PaneSeedKey>,
        overflow_reason: &'static str,
    ) -> bool {
        let max_backlog = self.max_backlog;
        let Some(client) = self.client_mut(id) else {
            return false;
        };
        if client.try_push_class(frame, max_backlog, class, pane) {
            return true;
        }
        if let Some(seed) = client.seed.as_mut() {
            seed.disconnect_reason = Some(overflow_reason);
        }
        self.remove_client(id);
        false
    }

    fn complete_attach_baseline(&mut self, id: ClientId) {
        let client = self.client_mut(id).expect("seeding client");
        let seed = client.seed.as_mut().expect("active seed");
        for state in seed.manifest.values_mut() {
            *state = PaneSeedState::Live;
        }
        seed.baseline_queued = true;
        client.resync_pending.extend(seed.outdated.drain());
    }

    fn note_attach_seed_high_water(&mut self) {
        let queued = self
            .clients
            .iter()
            .map(|client| client.seed_queued_bytes)
            .sum::<usize>();
        let catch_up = self
            .clients
            .iter()
            .map(|client| {
                client.seed_catch_up_queued_bytes
                    + client.seed.as_ref().map_or(0, |seed| seed.catch_up_bytes)
            })
            .sum::<usize>();
        self.attach_seed_totals.peak_queued_bytes =
            self.attach_seed_totals.peak_queued_bytes.max(queued);
        self.attach_seed_totals.peak_catch_up_bytes =
            self.attach_seed_totals.peak_catch_up_bytes.max(catch_up);
    }
}

fn seed_delta_for_control(message: &ServerMessage) -> SeedDelta {
    match message {
        ServerMessage::Resized {
            pane_id,
            local: false,
            generation,
            ..
        } => SeedDelta::PaneResize(PaneSeedKey {
            pane_id: *pane_id,
            generation: *generation,
        }),
        _ => SeedDelta::Control,
    }
}
