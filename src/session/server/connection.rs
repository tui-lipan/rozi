use super::*;

const CLIENT_READS_PER_TICK: usize = 16;

/// What a client says about itself when it attaches.
pub(super) struct AttachRequest {
    pub capabilities: Option<protocol::Capabilities>,
    pub session: String,
    pub protocol_version: u32,
    pub min_protocol_version: u32,
    pub label: String,
    pub read_only: bool,
    pub shares_filesystem: bool,
    pub expected_server_nonce: Option<String>,
    pub handoff_token: Option<String>,
    pub window: Option<crate::layout::shared::WindowToken>,
}

fn valid_origin(origin: &SessionOrigin) -> bool {
    !origin.is_empty()
        && origin
            .profile
            .as_deref()
            .is_none_or(crate::session::discovery::valid_session_name)
        && origin.worktree.as_ref().is_none_or(|worktree| {
            worktree.path.len() <= MAX_BROWSE_PATH_BYTES
                && std::path::Path::new(&worktree.path).is_absolute()
        })
}

/// Canonical pane geometry reported by a client.
#[derive(Clone, Copy)]
pub(super) struct PaneResizeRequest {
    pub pane_id: PaneId,
    pub local: bool,
    pub generation: u64,
    pub cols: u16,
    pub rows: u16,
    pub cell_width: u16,
    pub cell_height: u16,
}

/// A pane's grid and the pixels of one of its cells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PaneGrid<Cell = tui_lipan::TerminalCellSize> {
    pub cols: u16,
    pub rows: u16,
    pub cell: Cell,
}

impl SessionServer {
    pub(super) fn accept_new(&mut self, listener: &IpcListener) -> io::Result<bool> {
        let mut accepted = false;
        loop {
            match listener.accept() {
                Ok(stream) => {
                    accepted = true;
                    if stream.set_nonblocking(true).is_err() {
                        continue;
                    }
                    let id = self.next_client_id;
                    self.next_client_id += 1;
                    self.clients.push(ClientConn::new(id, stream));
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => return Ok(accepted),
                Err(err) => return Err(err),
            }
        }
    }

    #[cfg(all(test, unix))]
    pub(super) fn add_client_for_peer(
        &mut self,
        stream: IpcConnection,
        peer_uid: crate::platform::user::UserId,
    ) -> ClientId {
        let id = self.next_client_id;
        self.next_client_id += 1;
        let conn = self.client_conn_from_shared(id, stream, peer_uid);
        self.clients.push(conn);
        id
    }

    pub(super) fn pump_clients(&mut self) -> bool {
        let mut activity = self.poll_attachment_work();
        let mut inbound: Vec<(ClientId, Frame<ClientMessage>)> = Vec::new();
        let mut dead: Vec<ClientId> = Vec::new();
        for client in &mut self.clients {
            if client.transport_closed {
                continue;
            }
            let (client_activity, closed) =
                Self::read_client_frames(client, CLIENT_READS_PER_TICK, &mut inbound);
            activity |= client_activity;
            if closed {
                dead.push(client.id);
            }
        }

        for (id, frame) in inbound {
            self.process_client_frame(id, frame);
        }
        for id in dead {
            self.disconnect_after_controls(id);
        }
        activity
    }

    /// Read up to `max_reads` chunks from a client and decode every complete frame. Returns whether
    /// anything happened and whether the connection has ended or broken the protocol.
    pub(super) fn read_client_frames(
        client: &mut ClientConn,
        max_reads: usize,
        inbound: &mut Vec<(ClientId, Frame<ClientMessage>)>,
    ) -> (bool, bool) {
        let mut activity = false;
        let mut closed = false;
        for _ in 0..max_reads {
            match client.decoder.read_from_status(&mut client.stream) {
                Ok(protocol::FrameReadStatus::Read(_)) => activity = true,
                Ok(protocol::FrameReadStatus::WouldBlock) => break,
                Ok(protocol::FrameReadStatus::Eof) | Err(_) => {
                    activity = true;
                    closed = true;
                    break;
                }
            }
        }
        loop {
            match client.decoder.next_frame::<ClientMessage>() {
                Ok(Some(frame)) => {
                    activity = true;
                    inbound.push((client.id, frame));
                }
                Ok(None) => break,
                Err(_) => {
                    activity = true;
                    closed = true;
                    break;
                }
            }
        }
        (activity, closed)
    }

    pub(super) fn disconnect_after_controls(&mut self, id: ClientId) {
        // EOF can arrive in the same read as a final layout commit and Detach. Keep the
        // attached identity until its already-decoded control stream has drained.
        if self.media.client_fenced(id) {
            if let Some(client) = self.client_mut(id) {
                client.transport_closed = true;
            }
        } else {
            self.remove_client(id);
        }
    }

    /// Encode and deliver a synthetic mouse gesture from an attached client against the server's
    /// live parser state, acknowledging a queued write only when it finishes.
    #[allow(clippy::too_many_arguments)]
    fn handle_send_mouse(
        &mut self,
        client_id: ClientId,
        request_id: u64,
        pane_id: PaneId,
        local: bool,
        generation: u64,
        action: &control::MouseAction,
        mark: bool,
    ) -> Vec<(Target, ServerMessage)> {
        let reply = |response| {
            vec![(
                Target::Sender,
                ServerMessage::SendMouseResult {
                    request_id,
                    response,
                },
            )]
        };
        if !self.client_attached(client_id) {
            return reply(control::ControlResponse::error_with(
                control::ControlErrorCode::SessionNotAttached,
                "client is not attached",
            ));
        }
        if self.client_read_only(client_id) {
            return reply(control::ControlResponse::error_with(
                control::ControlErrorCode::ReadOnly,
                "read-only client",
            ));
        }
        if !local && !self.client_may_input(client_id) {
            return reply(control::ControlResponse::error_with(
                control::ControlErrorCode::InputLocked,
                format!(
                    "session `{}` has input locked; only the controller can send input",
                    self.session_name
                ),
            ));
        }
        let owner = local.then_some(client_id);
        let key = PresentationKey {
            pane_id,
            generation,
            local,
        };
        if mark && let Some(error) = self.mark_refusal(client_id) {
            return reply(error);
        }
        let ack = InputReply::Mouse {
            client: client_id,
            request_id,
            mark,
        };
        match self.deliver_mouse_checked(owner, pane_id, Some(generation), action, ack) {
            Ok(inline) if mark && self.hold_mark(client_id, key, ack, inline) => Vec::new(),
            Ok(true) => reply(control::ControlResponse::empty()),
            Ok(false) => Vec::new(),
            Err(response) => reply(response),
        }
    }

    fn mark_refusal(&self, id: ClientId) -> Option<control::ControlResponse> {
        let client = self.client(id)?;
        (client.marked_bytes.saturating_add(size_of::<InputMark>()) > self.max_backlog).then(|| {
            control::ControlResponse::error_with(
                control::ControlErrorCode::Conflict,
                "pane has a full input queue; retry after pending input finishes",
            )
        })
    }

    /// The mark divides the sender's output. No later independent frame
    /// can replace one before it, including while the PTY write is pending.
    fn hold_mark(
        &mut self,
        client: ClientId,
        key: PresentationKey,
        reply: InputReply,
        inline: bool,
    ) -> bool {
        let owner = key.local.then_some(client);
        if let Some(pane) = self
            .pane_mut(owner, key.pane_id)
            .filter(|p| p.generation == key.generation)
        {
            pane.output_coalesce_epoch = pane.output_coalesce_epoch.saturating_add(1);
        }
        let Some(conn) = self.client_mut(client) else {
            return false;
        };
        if inline && !conn.input_marks.contains_key(&key) {
            return false;
        }
        conn.marked_bytes += size_of::<InputMark>();
        conn.input_marks
            .entry(key)
            .or_default()
            .push_back(InputMark {
                reply,
                ready: None,
                frames: VecDeque::new(),
            });
        if inline {
            self.finish_input(owner, key.pane_id, key.generation, reply, None);
        }
        true
    }

    /// Write a client's pane input, if that client may type into the pane.
    pub(super) fn accept_pane_input(
        &mut self,
        id: ClientId,
        pane_id: PaneId,
        local: bool,
        generation: u64,
        bytes: &[u8],
        latency_sensitive: bool,
    ) {
        self.client_input(
            id,
            PresentationKey {
                pane_id,
                local,
                generation,
            },
            bytes,
            latency_sensitive,
            None,
        );
    }

    fn client_input(
        &mut self,
        id: ClientId,
        key: PresentationKey,
        bytes: &[u8],
        latency_sensitive: bool,
        token: Option<u64>,
    ) -> bool {
        let PresentationKey {
            pane_id,
            local,
            generation,
        } = key;
        let owner = local.then_some(id);
        let may_operate = if local {
            self.client_attached(id) && !self.client_read_only(id)
        } else {
            self.client_may_input(id)
        };
        if !may_operate {
            return false;
        }
        if token.is_some()
            && let Some(error) = self.mark_refusal(id)
        {
            self.enqueue(id, Target::Sender, Self::input_error(error));
            return false;
        }
        if !local {
            self.note_human_pane_input(pane_id);
            if !super::pane_fit::only_presence_reports(bytes) {
                self.yield_answer_to_typing(pane_id);
            }
            self.end_fit_on_input(id, pane_id, generation, bytes);
        }
        if self.defer_history_input(id, pane_id, local, generation, bytes, latency_sensitive) {
            return false;
        }
        let reply = token.map_or(InputReply::Typing(id), |token| InputReply::Marked {
            client: id,
            token,
        });
        match self.submit_input(
            owner,
            pane_id,
            generation,
            bytes,
            latency_sensitive,
            Some(reply),
        ) {
            Ok(inline) => token.is_some() && !self.hold_mark(id, key, reply, inline),
            Err(response) => {
                // In-flight keystrokes for a pane already gone are harmless.
                if token.is_some()
                    || response.code == Some(control::ControlErrorCode::Conflict)
                    || self
                        .live_pane_mut(owner, pane_id, generation)
                        .is_some_and(|p| p.pty.is_some())
                {
                    self.enqueue(id, Target::Sender, Self::input_error(response));
                }
                false
            }
        }
    }

    fn accept_presentation_acks(&mut self, id: ClientId, acks: Vec<protocol::PresentationAck>) {
        if !self.client_attached(id) {
            self.set_close_after_flush(id);
            return;
        }
        for ack in acks {
            let key = PresentationKey {
                local: ack.local,
                pane_id: ack.pane_id,
                generation: ack.generation,
            };
            if !self
                .pane(ack.local.then_some(id), ack.pane_id)
                .is_some_and(|pane| {
                    pane.generation == ack.generation && ack.sequence <= pane.output_sequence
                })
            {
                continue;
            }
            let latency = self
                .pane(ack.local.then_some(id), ack.pane_id)
                .and_then(|pane| {
                    pane.output_times
                        .iter()
                        .rev()
                        .find(|(sequence, _)| *sequence == ack.sequence)
                        .map(|(_, time)| crate::runtime_metrics::duration_micros(time.elapsed()))
                });
            let advanced = self.client_mut(id).is_some_and(|client| {
                let presented = client.presented_sequences.entry(key).or_default();
                if ack.sequence <= *presented {
                    return false;
                }
                *presented = ack.sequence;
                client.presented_at.insert(key, Instant::now());
                true
            });
            if advanced {
                self.graphics_metrics.presentation_acks += 1;
                if let Some(latency) = latency {
                    self.graphics_metrics.presentation_ack_latency_samples += 1;
                    self.graphics_metrics.presentation_ack_latency_us += latency;
                    self.graphics_metrics.presentation_ack_latency_max_us = self
                        .graphics_metrics
                        .presentation_ack_latency_max_us
                        .max(latency);
                }
            }
        }
        self.prune_presentation_state(id);
    }

    /// Forget a client's presentation state for pane generations that no longer exist, so its
    /// maps stay bounded by the panes it can still see.
    fn prune_presentation_state(&mut self, id: ClientId) {
        let Some(client) = self.clients.iter_mut().find(|client| client.id == id) else {
            return;
        };
        // Most acknowledgements change no generations. Check the existing
        // maps directly instead of building a temporary set for every frame.
        let live = |key: &PresentationKey| {
            let pane = if key.local {
                self.local_panes.get(&(id, key.pane_id))
            } else {
                self.panes.get(&key.pane_id)
            };
            pane.is_some_and(|pane| pane.generation == key.generation)
        };
        client.presentation_interest.retain(|key, _| live(key));
        client.presented_sequences.retain(|key, _| live(key));
        client.presented_at.retain(|key, _| {
            client.presented_sequences.contains_key(key)
                || client.presentation_interest.contains_key(key)
        });
    }

    fn accept_presentation_interest(
        &mut self,
        id: ClientId,
        interest: Vec<protocol::PanePresentationInterest>,
    ) {
        if !self.client_attached(id) {
            self.set_close_after_flush(id);
            return;
        }
        for pane in interest {
            if self
                .pane(pane.local.then_some(id), pane.pane_id)
                .is_none_or(|current| current.generation != pane.generation)
            {
                continue;
            }
            if let Some(client) = self.client_mut(id) {
                client.presentation_interest.insert(
                    PresentationKey {
                        local: pane.local,
                        pane_id: pane.pane_id,
                        generation: pane.generation,
                    },
                    pane,
                );
            }
        }
        self.prune_presentation_state(id);
    }

    pub(super) fn process_client_frame(&mut self, id: ClientId, frame: Frame<ClientMessage>) {
        // Only a request that opens a conversation ends the handshake window; anything else from a
        // client that has not made one would otherwise keep a shared slot forever.
        if let Frame::Control(
            ClientMessage::Attach { .. }
            | ClientMessage::Query { .. }
            | ClientMessage::SessionControl { .. },
        ) = &frame
            && let Some(client) = self.client_mut(id)
        {
            client.handshake_deadline = None;
        }
        match frame {
            Frame::PaneOutput { .. } | Frame::PaneHistorySnapshot { .. } => {
                self.set_close_after_flush(id)
            }
            Frame::AcquisitionAcks(acks) => {
                if self
                    .client_mut(id)
                    .is_some_and(|c| !c.acquisitions.acknowledge(&acks))
                {
                    self.disconnect_after_controls(id);
                }
            }
            Frame::PresentationAcks(acks) => self.accept_presentation_acks(id, acks),
            Frame::PresentationInterest(interest) => {
                self.accept_presentation_interest(id, interest)
            }
            Frame::PaneBytes {
                latency_sensitive,
                pane_id,
                local,
                generation,
                bytes,
            } => self.accept_pane_input(id, pane_id, local, generation, &bytes, latency_sensitive),
            Frame::Control(message) => {
                let message = match self.defer_media_barrier(id, message) {
                    Ok(message) => message,
                    Err(responses) => {
                        for (target, message) in responses {
                            self.enqueue(id, target, message);
                        }
                        return;
                    }
                };
                self.process_client_control_now(id, message);
            }
        }
    }

    /// Execute a control only after its client stream fence has released it. Lifecycle effects
    /// such as Detach must run here too, not when the deferred frame was first received.
    pub(super) fn process_client_control_now(&mut self, id: ClientId, message: ClientMessage) {
        let is_attach = matches!(message, ClientMessage::Attach { .. });
        if is_attach {
            self.flush_session_events();
        }
        // Both answer one question and hang up: neither ever becomes a client, so both
        // skip the attach requirement below and close once the reply has flushed.
        let is_query = matches!(
            message,
            ClientMessage::Query { .. } | ClientMessage::SessionControl { .. }
        );
        if !self.accepts_client_control(id, &message) {
            return;
        }
        let detach = matches!(message, ClientMessage::Detach);
        let responses = self.handle_message(id, message);
        for (target, msg) in responses {
            self.enqueue(id, target, msg);
        }
        if is_attach {
            if self.client_attached(id) {
                self.enqueue_attach_seeds(id);
            } else {
                // A failed attach (protocol/session mismatch) sent an error; close it.
                self.set_close_after_flush(id);
            }
        }
        if is_query
            && !self.holds_agent_wait(id)
            && !self.capture_waits.contains_key(&id)
            && !self.input_replies.contains_key(&id)
            && !self.controller_relays.holds(id)
            && !self.holds_recording_reply(id)
            && !self.holds_deployment_reply(id)
            && !self.holds_agents_available_reply(id)
            && !self.holds_invocation_reply(id)
            && !self.holds_attachment_reply(id)
            && !self.is_session_subscriber(id)
            && !self.session_publishers.holds(id)
        {
            self.set_close_after_flush(id);
        }
        if detach {
            // A client that says it is leaving is leaving, whatever it reserved: only a connection
            // that ends after a commit is a client in transit.
            self.handoffs.forget_client(id);
            let window = self.client(id).and_then(|client| client.window);
            self.remove_client(id);
            if let Some(window) = window {
                self.window_detached(window);
            }
        }
    }

    fn accepts_client_control(&mut self, id: ClientId, message: &ClientMessage) -> bool {
        // A headless socket carries one request. A second one cannot replace
        // the reply to its outstanding write.
        if self.input_replies.contains_key(&id) {
            return false;
        }
        if self
            .clients
            .iter()
            .any(|client| client.id == id && client.close_after_flush)
        {
            return false;
        }
        if let Some(guest_id) = self
            .client(id)
            .and_then(|client| client.guest.as_ref().map(|g| g.id))
        {
            if let Some(grant) = self.shares.grant_for(guest_id).cloned() {
                if let Some(client) = self.client_mut(id)
                    && !client.attached
                {
                    client.access = protocol::ClientAccess::guest(grant.role, false);
                    client.guest = Some(crate::platform::user::UserAccount {
                        id: guest_id,
                        name: grant.user,
                    });
                }
            } else {
                self.enqueue(
                    id,
                    Target::Sender,
                    ServerMessage::Error {
                        code: protocol::NOT_SHARED_ERROR_CODE.to_string(),
                        message: "this session is not shared with your account".to_string(),
                        peer: None,
                    },
                );
                self.set_close_after_flush(id);
                return false;
            }
        }

        if matches!(
            message,
            ClientMessage::Attach { .. }
                | ClientMessage::Query { .. }
                | ClientMessage::SessionControl { .. }
        ) {
            return true;
        }

        // A session `publish` stream is a headless connection that keeps talking after its request.
        let publishing = matches!(message, ClientMessage::PublishRows { .. })
            && self.session_publishers.holds(id);
        if !self.client_attached(id) && !publishing {
            self.enqueue(
                id,
                Target::Sender,
                ServerMessage::Error {
                    code: "attach-required".to_string(),
                    message: "first client message must be attach".to_string(),
                    peer: None,
                },
            );
            self.set_close_after_flush(id);
            return false;
        }

        let Some(client) = self.client(id) else {
            return false;
        };
        if client.access.allows(message.required_permission()) || refused_by_its_handler(message) {
            return true;
        }

        let supports_sharing = client
            .capabilities
            .supports(protocol::Capability::SessionSharing);
        let role = client.access.role;
        if let Some(refusal) = permission_refusal_for_request_message(message) {
            self.enqueue(id, Target::Sender, refusal);
        } else if supports_sharing {
            self.enqueue(
                id,
                Target::Sender,
                ServerMessage::Error {
                    code: protocol::PERMISSION_DENIED_ERROR_CODE.to_string(),
                    message: format!("permission denied: {role} role cannot perform this action"),
                    peer: None,
                },
            );
        }
        false
    }

    /// Spawn policy describes the *next* pane and `[recording]` the next recording, so a request
    /// that opens one re-reads its part of the config rather than using whatever this server
    /// started with - which for a session nobody has attached to in a week is config from a week
    /// ago. Only those requests pay the read; a polling `list-panes` must not stat the config file
    /// every few seconds. See [`SessionServer::reload_spawn_policy`].
    fn reload_config_for(&mut self, command: &control::ControlCommand) {
        match command {
            control::ControlCommand::NewPane { .. } => self.reload_spawn_policy(),
            control::ControlCommand::RecordStart { .. } => self.reload_recording_defaults(),
            control::ControlCommand::AgentAsk {
                asker_address: Some(address),
                ..
            } if address.peer.is_some() => self.reload_remote_peers(),
            _ => {}
        }
    }

    // Keep the fallible PTY operation injectable so retry behavior can be tested without
    // depending on an OS producing a transient ioctl/ConPTY failure.
    pub(super) fn handle_resize_with(
        &mut self,
        client_id: ClientId,
        request: PaneResizeRequest,
        resize_pty: impl FnOnce(&ServerPane) -> io::Result<()>,
    ) -> Vec<(Target, ServerMessage)> {
        let PaneResizeRequest {
            pane_id,
            local,
            generation,
            cols,
            rows,
            cell_width,
            cell_height,
        } = request;
        let owner = local.then_some(client_id);
        if owner.is_none() && !self.may_drive_shared_pane(client_id, pane_id) {
            return Vec::new();
        }
        if self.defer_history_resize(client_id, request) {
            return Vec::new();
        }
        let reported = PaneGrid {
            cols: cols.max(1),
            rows: rows.max(1),
            cell: protocol::wire_cell(cell_width, cell_height),
        };
        if owner.is_none() && self.note_base_grid(pane_id, generation, reported) {
            return Vec::new();
        }
        if self.live_pane_mut(owner, pane_id, generation).is_none() {
            return Vec::new();
        }
        self.apply_pane_grid(owner, pane_id, generation, reported, resize_pty)
    }

    /// Give a pane's screen and PTY `grid`, telling every client that shows it. A `grid` without a
    /// cell keeps the pane's.
    pub(super) fn apply_pane_grid(
        &mut self,
        owner: Option<ClientId>,
        pane_id: PaneId,
        generation: u64,
        grid: PaneGrid<Option<tui_lipan::TerminalCellSize>>,
        resize_pty: impl FnOnce(&ServerPane) -> io::Result<()>,
    ) -> Vec<(Target, ServerMessage)> {
        let local = wire_local(owner);
        let PaneGrid {
            cols,
            rows,
            cell: reported_cell,
        } = grid;
        let boundary = self.pane(owner, pane_id).is_some_and(|pane| {
            pane.generation == generation
                && (pane.cols != cols
                    || pane.rows != rows
                    || reported_cell.is_some_and(|cell| cell != pane.cell))
        });
        if boundary {
            if let Some(pane) = self.pane_mut(owner, pane_id) {
                pane.graphics_pacer.reset();
                if let Some(pty) = &pane.pty {
                    pty.apply_policy(super::graphics_pacer::ReadPolicy::Open);
                }
                pane.screen_without_change()
                    .flush_output_transaction_boundary();
                pane.output_coalesce_epoch = pane.output_coalesce_epoch.saturating_add(1);
            }
            self.send_outbound(
                owner,
                &ServerOutbound::PaneOutput {
                    media: Vec::new(),
                    metadata: protocol::OutputMetadata::default(),
                    pane_id,
                    local,
                    generation,
                    bytes: Vec::new(),
                },
            );
        }
        if let Some(pane) = self
            .pane_mut(owner, pane_id)
            .filter(|pane| pane.generation == generation)
        {
            let dimensions_changed = cols != pane.cols || rows != pane.rows;
            let cell_changed = reported_cell.is_some_and(|cell| cell != pane.cell);
            if !dimensions_changed && !cell_changed {
                if pane.pty_resize_pending {
                    pane.pty_resize_pending = resize_pty(pane).is_err();
                }
                return Vec::new();
            }
            pane.cols = cols;
            pane.rows = rows;
            // The controller's cell size is canonical alongside its pane size: the child
            // reads it out of the PTY to decide how many cells a picture needs, and the
            // pane that renders that picture is measuring against the same value.
            if let Some(cell) = reported_cell {
                pane.cell = cell;
            }
            if dimensions_changed {
                pane.screen_mut().resize(rows, cols);
            }
            if cell_changed {
                let cell = pane.cell;
                pane.screen_mut().set_cell_size(cell);
            }
            pane.pty_resize_pending = resize_pty(pane).is_err();
            // Broadcast so every client's parser reshapes at the same byte position.
            return vec![(
                owner.map_or(Target::Broadcast, Target::Client),
                ServerMessage::Resized {
                    pane_id,
                    local,
                    generation,
                    cols: pane.cols,
                    rows: pane.rows,
                    cell_width: pane.cell.width,
                    cell_height: pane.cell.height,
                },
            )];
        }
        Vec::new()
    }

    pub(super) fn handle_message(
        &mut self,
        client_id: ClientId,
        message: ClientMessage,
    ) -> Vec<(Target, ServerMessage)> {
        match message {
            ClientMessage::Attach {
                capabilities,
                session,
                protocol_version,
                min_protocol_version,
                label,
                read_only,
                shares_filesystem,
                expected_server_nonce,
                handoff_token,
                window,
            } => self.handle_attach(
                client_id,
                AttachRequest {
                    capabilities,
                    session,
                    protocol_version,
                    min_protocol_version,
                    label,
                    read_only,
                    shares_filesystem,
                    expected_server_nonce,
                    handoff_token,
                    window,
                },
            ),
            ClientMessage::PrepareHandoff {
                request_id,
                hold_ms,
            } => self.handle_prepare_handoff(client_id, request_id, hold_ms),
            ClientMessage::SetSessionOrigin { origin } => {
                if self.origin.is_empty()
                    && self.origin_seed_client == Some(client_id)
                    && !self.panes.is_empty()
                    && valid_origin(&origin)
                    && !self.client_read_only(client_id)
                {
                    self.origin = origin;
                    self.origin_seed_client = None;
                    self.mark_dirty();
                    return vec![(
                        Target::Broadcast,
                        ServerMessage::SessionOriginSet {
                            origin: self.origin.clone(),
                        },
                    )];
                }
                Vec::new()
            }
            ClientMessage::Query {
                capabilities,
                session,
                protocol_version,
                min_protocol_version,
            } => {
                self.record_capabilities(client_id, capabilities.as_ref());
                self.handle_query_for_client(
                    client_id,
                    session,
                    protocol_version,
                    min_protocol_version,
                    capabilities,
                )
            }
            ClientMessage::SessionControl {
                capabilities,
                session,
                protocol_version,
                min_protocol_version,
                request,
            } => {
                self.record_capabilities(client_id, capabilities.as_ref());
                self.reload_config_for(&request.command);
                self.handle_session_control(
                    client_id,
                    session,
                    protocol_version,
                    min_protocol_version,
                    capabilities,
                    request,
                )
            }
            ClientMessage::AttachedControl {
                request_id,
                request,
            } => {
                self.reload_config_for(&request.command);
                self.handle_attached_control(client_id, request_id, request)
            }
            ClientMessage::RelayedControlResult { relay_id, response } => {
                self.finish_controller_relay(client_id, relay_id, response);
                Vec::new()
            }
            ClientMessage::CancelAttachedControl { request_id } => {
                if let Some(automation) = &self.automation {
                    automation
                        .invocations()
                        .cancel_attached(client_id, request_id);
                }
                Vec::new()
            }
            ClientMessage::SetPaneLogging {
                pane_id,
                local,
                generation,
                enabled,
            } => {
                if !self.client_allows(client_id, protocol::Permission::Admin) {
                    vec![(
                        Target::Sender,
                        ServerMessage::PaneLoggingChanged {
                            pane_id,
                            local,
                            generation,
                            enabled: false,
                            path: None,
                            error: Some("read-only client".to_string()),
                        },
                    )]
                } else {
                    let owner = local.then_some(client_id);
                    let message = self.set_pane_logging(owner, pane_id, generation, enabled);
                    vec![(owner.map_or(Target::Broadcast, Target::Client), message)]
                }
            }
            ClientMessage::SetPaneStatus {
                pane_id,
                local,
                generation,
                status,
                reason,
            } => {
                match self.set_pane_status(client_id, pane_id, generation, local, status, reason) {
                    Ok(Some(message)) => vec![(
                        if local {
                            Target::Client(client_id)
                        } else {
                            Target::Broadcast
                        },
                        message,
                    )],
                    Ok(None) => Vec::new(),
                    Err((code, message)) => vec![(
                        Target::Sender,
                        ServerMessage::Error {
                            code: code.to_string(),
                            message,
                            peer: None,
                        },
                    )],
                }
            }
            ClientMessage::ReportAgentSession {
                request_id,
                pane_id,
                local,
                generation,
                agent,
                native_session,
            } => {
                let response = if self.client_read_only(client_id) {
                    control::ControlResponse::error_with(
                        control::ControlErrorCode::ReadOnly,
                        "read-only client",
                    )
                } else {
                    let owner = local.then_some(client_id);
                    match self.apply_agent_session(
                        owner,
                        pane_id,
                        generation,
                        &agent,
                        native_session,
                        None,
                    ) {
                        Ok(()) => control::ControlResponse::empty(),
                        Err((code, message)) => control::ControlResponse::error_with(
                            runtime::integration_error_code(code),
                            message,
                        ),
                    }
                };
                vec![(
                    Target::Sender,
                    ServerMessage::AgentReportResult {
                        request_id,
                        response,
                    },
                )]
            }
            ClientMessage::ReportAgent {
                response,
                request_id,
                pane_id,
                local,
                generation,
                agent,
                integration,
                state,
                reason,
                native_session,
                unless_quiet,
                ended,
                seq,
            } => {
                if self.client_read_only(client_id) {
                    return vec![(
                        Target::Sender,
                        ServerMessage::AgentReportResult {
                            request_id,
                            response: control::ControlResponse::error_with(
                                control::ControlErrorCode::ReadOnly,
                                "read-only client",
                            ),
                        },
                    )];
                }
                let owner = local.then_some(client_id);
                match self.apply_agent_integration(
                    owner,
                    pane_id,
                    generation,
                    runtime::AgentIntegrationUpdate {
                        response,
                        agent,
                        integration,
                        state,
                        reason,
                        native_session,
                        unless_quiet,
                        ended,
                        seq,
                    },
                ) {
                    Ok(Some(message)) => vec![
                        (owner.map_or(Target::Broadcast, Target::Client), message),
                        (
                            Target::Sender,
                            ServerMessage::AgentReportResult {
                                request_id,
                                response: control::ControlResponse::empty(),
                            },
                        ),
                    ],
                    Ok(None) => vec![(
                        Target::Sender,
                        ServerMessage::AgentReportResult {
                            request_id,
                            response: control::ControlResponse::empty(),
                        },
                    )],
                    Err((code, message)) => vec![(
                        Target::Sender,
                        ServerMessage::AgentReportResult {
                            request_id,
                            response: control::ControlResponse::error_with(
                                runtime::integration_error_code(code),
                                message,
                            ),
                        },
                    )],
                }
            }
            ClientMessage::ReloadSleepPolicy => {
                if self.is_controller(client_id) && !self.client_read_only(client_id) {
                    self.reload_sleep_policy();
                }
                Vec::new()
            }
            ClientMessage::ReloadSpawnPolicy => {
                if self.is_controller(client_id) && !self.client_read_only(client_id) {
                    self.reload_spawn_policy();
                }
                Vec::new()
            }
            ClientMessage::ReloadAgents => {
                if self.is_controller(client_id) && !self.client_read_only(client_id) {
                    self.reload_agent_definitions();
                }
                Vec::new()
            }
            ClientMessage::PublishRows { rows, responses } => {
                self.session_publisher_rows(client_id, rows, responses)
            }
            ClientMessage::ActivatePublishedRow {
                pane_id,
                generation,
                row,
            } => {
                self.activate_published_row(client_id, pane_id, generation, row);
                Vec::new()
            }
            ClientMessage::MarkAgentSeen { reference, runs } => {
                match self.mark_agent_seen(&reference, runs) {
                    Some((_, _, Some(message))) => vec![(Target::Broadcast, message)],
                    _ => Vec::new(),
                }
            }
            ClientMessage::ReportPaneRows {
                epoch,
                responses,
                pane_id,
                local,
                generation,
                publisher,
                kind,
                rows,
            } => match self.report_pane_rows(
                client_id,
                pane_id,
                generation,
                local,
                runtime::PanePublisher {
                    epoch,
                    responses,
                    id: publisher,
                    kind,
                },
                rows,
            ) {
                Ok(Some(message)) => vec![(
                    if local {
                        Target::Client(client_id)
                    } else {
                        Target::Broadcast
                    },
                    message,
                )],
                Ok(None) => Vec::new(),
                Err((code, message)) => vec![(
                    Target::Sender,
                    ServerMessage::Error {
                        code: code.to_string(),
                        message,
                        peer: None,
                    },
                )],
            },
            ClientMessage::SpawnPane {
                placement,
                pane_id,
                local,
                generation,
                launch,
                cwd,
                cols,
                rows,
                keep_open,
                env,
                title,
                palette,
                shell,
                command_shell,
                cell_width,
                cell_height,
                spawn_env,
                agent_resume,
            } => {
                if local && self.client_read_only(client_id) {
                    return vec![(
                        Target::Sender,
                        ServerMessage::SpawnResult {
                            pane_id,
                            local,
                            generation,
                            pid: None,
                            ok: false,
                            error: Some("read-only client".to_string()),
                        },
                    )];
                }
                let initial_seed = !local
                    && self.origin.is_empty()
                    && self.origin_seed_client.is_none()
                    && self.panes.is_empty()
                    && self.layout.is_none();
                // A guest's pane runs as the owner and outlives the guest's visit, so how it runs
                // is the owner's: the guest asks for what to run, where, and with which values of
                // its own, but its shell, environment, and rozi integration are not carried over.
                let (env, shell, command_shell) = if self
                    .client(client_id)
                    .is_some_and(|client| client.access.is_guest())
                {
                    self.reload_spawn_policy();
                    let (shell, integration_env) = self.owner_interactive_shell();
                    // Integration first, so a value the pane asked for still wins, as it does for
                    // the owner's own panes.
                    let per_spawn: Vec<_> = integration_env
                        .into_iter()
                        .chain(crate::pane::spawn_policy::guest_spawn_values(
                            spawn_env.unwrap_or_default(),
                        ))
                        .collect();
                    (
                        crate::pane::spawn_policy::spawn_environment(
                            crate::pane::spawn_policy::SpawnOrigin::Headless,
                            pane_id,
                            &per_spawn,
                        ),
                        shell,
                        self.settings.command_shell.clone(),
                    )
                } else {
                    (env, shell, command_shell)
                };
                // A conversation the agent definitions cannot reopen fails the spawn: a plain shell
                // in its place would look like the conversation opened and was empty.
                // Two panes in one conversation would both write into its history.
                let agent_resume = match agent_resume {
                    None => None,
                    Some(resume) => {
                        let launch = if self.conversation_is_open(&resume.agent, &resume.session) {
                            Err("this conversation is already open in a pane".to_string())
                        } else {
                            self.agent_resume_launch(&resume.agent, &resume.session, false)
                                .ok_or_else(|| {
                                    format!(
                                        "agent `{}` cannot reopen this conversation",
                                        resume.agent
                                    )
                                })
                        };
                        match launch {
                            Ok(launch) => Some(launch),
                            Err(error) => {
                                return vec![(
                                    Target::Sender,
                                    ServerMessage::SpawnResult {
                                        pane_id,
                                        local,
                                        generation,
                                        pid: None,
                                        ok: false,
                                        error: Some(error),
                                    },
                                )];
                            }
                        }
                    }
                };
                let request = SpawnRequest {
                    pane_id,
                    owner: local.then_some(client_id),
                    generation,
                    launch,
                    agent_resume,
                    program_resume: None,
                    cwd,
                    title,
                    cols,
                    rows,
                    keep_open,
                    env,
                    palette,
                    shell,
                    command_shell,
                    cell: protocol::wire_cell(cell_width, cell_height),
                };
                let mut messages = Vec::new();
                let message = if local {
                    if placement.is_some() {
                        return Vec::new();
                    }
                    self.spawn_pane(request)
                } else {
                    self.spawn_shared_pane(request, placement, client_id, &mut messages)
                };
                if initial_seed
                    && matches!(message, ServerMessage::SpawnResult { ok: true, .. })
                    && self.client_allows(client_id, protocol::Permission::Admin)
                {
                    self.origin_seed_client = Some(client_id);
                }
                if local
                    && matches!(message, ServerMessage::SpawnResult { ok: true, .. })
                    && let Some(metadata) = self.pane_metadata_message(Some(client_id), pane_id)
                {
                    messages.push((Target::Sender, metadata));
                }
                if !local
                    && matches!(message, ServerMessage::SpawnResult { ok: false, .. })
                    && !messages
                        .iter()
                        .any(|(_, message)| matches!(message, ServerMessage::LayoutRejected { .. }))
                {
                    messages.push((
                        Target::Sender,
                        ServerMessage::LayoutRejected {
                            current_rev: self.layout_rev,
                            layout: self.layout.clone(),
                        },
                    ));
                }
                messages.insert(0, (Target::Sender, message));
                messages
            }
            ClientMessage::Resize {
                pane_id,
                local,
                generation,
                cols,
                rows,
                cell_width,
                cell_height,
            } => self.handle_resize_with(
                client_id,
                PaneResizeRequest {
                    pane_id,
                    local,
                    generation,
                    cols,
                    rows,
                    cell_width,
                    cell_height,
                },
                |pane| {
                    pane.pty.as_ref().map_or(Ok(()), |pty| {
                        pty.resize_with_cell_size(pane.cols, pane.rows, pane.cell)
                    })
                },
            ),
            ClientMessage::FitPane {
                pane_id,
                generation,
                cols,
                rows,
                cell_width,
                cell_height,
            } => self.handle_fit_pane(
                client_id,
                pane_id,
                generation,
                PaneGrid {
                    cols,
                    rows,
                    cell: protocol::wire_cell(cell_width, cell_height),
                },
            ),
            ClientMessage::ReleasePaneFit {
                pane_id,
                generation,
            } => {
                self.handle_release_pane_fit(client_id, pane_id, generation);
                Vec::new()
            }
            ClientMessage::Kill {
                pane_id,
                local,
                generation,
            } => {
                let owner = local.then_some(client_id);
                if owner.is_none() && !self.may_drive_shared_pane(client_id, pane_id) {
                    return Vec::new();
                }
                if self
                    .pane(owner, pane_id)
                    .is_some_and(|pane| pane.generation == generation)
                    && let Some(pane) = match owner {
                        Some(owner) => self.local_panes.remove(&(owner, pane_id)),
                        None => self.panes.remove(&pane_id),
                    }
                {
                    if let Some(pty) = &pane.pty {
                        let _ = pty.kill();
                    }
                    if owner.is_none() {
                        self.retire_session_publishers(pane_id);
                        self.mark_dirty();
                    }
                }
                self.resolve_agent_waits();
                Vec::new()
            }
            ClientMessage::SetPalette {
                pane_id,
                local,
                generation,
                palette,
            } => {
                let owner = local.then_some(client_id);
                if owner.is_none() && !self.may_drive_shared_pane(client_id, pane_id) {
                    return Vec::new();
                }
                if let Some(pane) = self.live_pane_mut(owner, pane_id, generation) {
                    pane.screen_mut().set_palette(palette.into());
                }
                Vec::new()
            }
            ClientMessage::ConfigurePane {
                pane_id,
                local,
                generation,
                palette,
                title,
                cwd,
            } => {
                let owner = local.then_some(client_id);
                if owner.is_none() && !self.may_drive_shared_pane(client_id, pane_id) {
                    return Vec::new();
                }
                if let Some(pane) = self.live_pane_mut(owner, pane_id, generation) {
                    if let Some(title) = title {
                        pane.title = Some(title);
                        if owner.is_none() {
                            let title = pane.effective_title();
                            pane.event_watch.title.observe(title, Instant::now());
                        }
                    }
                    if let Some(cwd) = cwd {
                        pane.cwd = Some(cwd);
                    }
                    if let Some(palette) = palette {
                        pane.screen_mut().set_palette(palette.into());
                    }
                }
                Vec::new()
            }
            ClientMessage::CommitLayout {
                base_rev,
                layout,
                live,
            } => {
                let responses = self.handle_commit_layout(client_id, base_rev, layout, live);
                if self.origin.is_empty()
                    && responses.iter().any(|(_, message)| {
                        matches!(message, ServerMessage::LayoutCommitted { .. })
                    })
                {
                    self.origin_seed_client = None;
                }
                responses
            }
            ClientMessage::ClaimWorkspace { index, from } => {
                self.claim_workspace(client_id, index, from)
            }
            // Pure relay: a drag is presence, not state. Keeping none of it here is what makes a
            // controller that vanishes mid-gesture self-healing - there is no stale lift for a new
            // controller to inherit, and the `ControllerChanged` every disconnect already
            // broadcasts is what tells followers to stop lifting.
            ClientMessage::DragUpdate { pane_id, rect } => {
                if self.layout_writer(client_id).is_none() {
                    return Vec::new();
                }
                vec![(
                    Target::Broadcast,
                    ServerMessage::DragChanged {
                        author: client_id,
                        drag: Some(crate::layout::shared::RemoteDrag { pane_id, rect }),
                    },
                )]
            }
            ClientMessage::DragEnd => {
                if self.layout_writer(client_id).is_none() {
                    return Vec::new();
                }
                vec![(
                    Target::Broadcast,
                    ServerMessage::DragChanged {
                        author: client_id,
                        drag: None,
                    },
                )]
            }
            ClientMessage::RequestControl => self.handle_request_control(client_id),
            ClientMessage::SetControlTakeover { allowed } => {
                if !self.clients.iter().any(|client| client.id == client_id) {
                    return Vec::new();
                }
                self.handle_set_control_takeover(client_id, allowed)
            }
            ClientMessage::SetParked { parked } => self.handle_set_parked(client_id, parked),
            ClientMessage::ReportPresence {
                focused,
                idle_ms,
                looked_at,
            } => {
                self.note_presence(client_id, focused, idle_ms, looked_at);
                Vec::new()
            }
            ClientMessage::GrantControl { to } => self.handle_grant_control(client_id, to),
            ClientMessage::DeclineControl { to } => self.handle_decline_control(client_id, to),
            ClientMessage::EvictClient { target } => self.handle_evict_client(client_id, target),
            ClientMessage::SetInputLock { locked } => {
                if !self.is_controller(client_id) || self.client_read_only(client_id) {
                    return Vec::new();
                }
                self.input_locked = locked;
                self.cancel_unauthorized_drags();
                self.pump_agent_requests();
                vec![(Target::Broadcast, self.clients_changed())]
            }
            ClientMessage::LinkedInput {
                pane_id,
                generation,
                launch,
                bytes,
                latency_sensitive,
            } => {
                if self.client(client_id).is_some_and(|client| {
                    client
                        .capabilities
                        .supports(protocol::Capability::LinkedWorkspaces)
                }) && self.panes.get(&pane_id).is_some_and(|pane| {
                    pane.generation == generation && pane.runtime.link_launch == Some(launch)
                }) {
                    if self.agent_history.contains_key(&pane_id)
                        && self.defer_history_marked_input(
                            client_id,
                            &ClientMessage::LinkedInput {
                                pane_id,
                                generation,
                                launch,
                                bytes: bytes.clone(),
                                latency_sensitive,
                            },
                        )
                    {
                        return Vec::new();
                    }
                    self.accept_pane_input(
                        client_id,
                        pane_id,
                        false,
                        generation,
                        &bytes,
                        latency_sensitive,
                    );
                }
                Vec::new()
            }
            ClientMessage::MarkedInput {
                pane_id,
                local,
                generation,
                bytes,
                token,
            } => {
                if self.agent_history.contains_key(&pane_id)
                    && self.defer_history_marked_input(
                        client_id,
                        &ClientMessage::MarkedInput {
                            pane_id,
                            local,
                            generation,
                            bytes: bytes.clone(),
                            token,
                        },
                    )
                {
                    return Vec::new();
                }
                if self.client_input(
                    client_id,
                    PresentationKey {
                        pane_id,
                        local,
                        generation,
                    },
                    &bytes,
                    true,
                    Some(token),
                ) {
                    vec![(Target::Sender, ServerMessage::InputMarked { token })]
                } else {
                    Vec::new()
                }
            }
            ClientMessage::SendMouse {
                request_id,
                pane_id,
                local,
                generation,
                action,
                mark,
            } => self.handle_send_mouse(
                client_id, request_id, pane_id, local, generation, &action, mark,
            ),
            ClientMessage::Pong { seq } => {
                if let Some(client) = self.client_mut(client_id) {
                    client.last_pong = Instant::now();
                    client.acknowledge_history_pace(seq);
                }
                Vec::new()
            }
            ClientMessage::Attachment {
                transfer_id,
                operation,
            } => self.attachment_step(client_id, transfer_id, operation),
            ClientMessage::DragAndDrop {
                pane_id,
                local,
                generation,
                escape_codes,
            } => {
                self.accept_drag_and_drop(client_id, pane_id, local, generation, escape_codes);
                Vec::new()
            }
            ClientMessage::Rename { name } => {
                if !self.is_controller(client_id) {
                    return Vec::new();
                }
                vec![(Target::Broadcast, self.rename_session(name))]
            }
            // Read-only filesystem queries: allowed from any client, including read-only ones and
            // followers, since browsing changes nothing and is per-client view state.
            ClientMessage::ListDirectory { path, show_hidden } => self
                .request_browse(BrowseRequest::Directory {
                    client_id,
                    path,
                    show_hidden,
                })
                .map(|message| vec![(Target::Client(client_id), message)])
                .unwrap_or_default(),
            ClientMessage::ListChanges { root } => self
                .request_browse(BrowseRequest::Changes { client_id, root })
                .map(|message| vec![(Target::Client(client_id), message)])
                .unwrap_or_default(),
            ClientMessage::ReadGitDiff {
                request_id,
                root,
                path,
                context,
            } => self
                .request_browse(BrowseRequest::GitDiff {
                    client_id,
                    request_id,
                    root,
                    path,
                    context,
                })
                .map(|message| vec![(Target::Client(client_id), message)])
                .unwrap_or_default(),
            ClientMessage::Worktree {
                request_id,
                request,
            } => self
                .request_worktree(client_id, request_id, request)
                .map(|message| vec![(Target::Client(client_id), message)])
                .unwrap_or_default(),
            // The send gate refuses the reply to a client that did not negotiate metrics.
            ClientMessage::RequestRuntimeMetrics => vec![(
                Target::Sender,
                ServerMessage::RuntimeMetrics {
                    metrics: Box::new(self.runtime_metrics()),
                },
            )],
            ClientMessage::RequestPaneReplay {
                pane_id,
                generation,
            } => {
                self.request_client_pane_replay(client_id, pane_id, generation);
                Vec::new()
            }
            ClientMessage::Detach => Vec::new(),
            ClientMessage::CommitHandoff { request_id, token } => {
                self.handle_commit_handoff(client_id, request_id, &token)
            }
            ClientMessage::DepartForHandoff { token } => {
                self.arm_handoff(client_id, &token);
                Vec::new()
            }
            ClientMessage::AbortHandoff { request_id, token } => {
                self.handle_abort_handoff(request_id, &token)
            }
            // A newer client's request that skipped its send gate. Refuse that one request and keep
            // the connection: everything else the client does still works.
            ClientMessage::Unknown => vec![(
                Target::Sender,
                ServerMessage::Error {
                    code: protocol::UNSUPPORTED_MESSAGE_ERROR_CODE.to_string(),
                    message: format!(
                        "this session runs rozi {}, which does not support that request",
                        env!("CARGO_PKG_VERSION")
                    ),
                    peer: None,
                },
            )],
            ClientMessage::ShutdownForUpgrade => {
                if self.client_attached(client_id) && !self.client_read_only(client_id) {
                    // The loop takes its final snapshot before it stops the PTYs.
                    self.shutdown_disposition = ShutdownDisposition::Stop;
                    self.shutdown = true;
                }
                Vec::new()
            }
            message @ (ClientMessage::Shutdown | ClientMessage::ShutdownForRestart) => {
                if !self.client_attached(client_id) || self.client_read_only(client_id) {
                    return Vec::new();
                }
                self.shutdown = true;
                self.shutdown_disposition = if matches!(message, ClientMessage::Shutdown) {
                    ShutdownDisposition::Delete
                } else {
                    ShutdownDisposition::Restart
                };
                for pane in self.panes.values() {
                    if let Some(pty) = &pane.pty {
                        let _ = pty.kill();
                    }
                }
                Vec::new()
            }
        }
    }

    fn request_worktree(
        &mut self,
        client_id: ClientId,
        request_id: u64,
        request: protocol::WorktreeRequest,
    ) -> Option<ServerMessage> {
        let failed = |message: &str| ServerMessage::WorktreeResult {
            request_id,
            result: protocol::WorktreeResult::Failed {
                message: message.to_string(),
            },
        };
        if !self.client_attached(client_id) {
            return Some(failed("client is not attached"));
        }
        if !matches!(
            &request,
            protocol::WorktreeRequest::Branches { .. }
                | protocol::WorktreeRequest::List { .. }
                | protocol::WorktreeRequest::CheckRemove { .. }
                | protocol::WorktreeRequest::Preview { .. }
                | protocol::WorktreeRequest::Status { .. }
        ) && self.client_read_only(client_id)
        {
            return Some(failed("worktree mutation requires a writable client"));
        }
        let job = WorktreeJob {
            client_id,
            request_id,
            request,
        };
        if worktree::request_too_large(&job) {
            return Some(failed("worktree request exceeds the server limit"));
        }
        if self.worktree_worker.is_none() {
            self.worktree_worker = Some(WorktreeWorker::new(
                self.settings.worktree_directory.clone(),
                self.loop_wake(),
            ));
        }
        match self.worktree_worker.as_ref()?.try_submit(job) {
            Ok(()) => None,
            Err(mpsc::TrySendError::Full(_)) => {
                Some(failed("too many worktree requests are pending"))
            }
            Err(mpsc::TrySendError::Disconnected(_)) => Some(failed("worktree worker unavailable")),
        }
    }

    pub(super) fn drain_worktree_results(&mut self) {
        let Some(worker) = self.worktree_worker.as_ref() else {
            return;
        };
        for done in worker.drain() {
            if !self.client_attached(done.client_id) {
                continue;
            }
            let mut response = ServerMessage::WorktreeResult {
                request_id: done.request_id,
                result: done.result,
            };
            if encode_control(&response).is_none() {
                response = ServerMessage::WorktreeResult {
                    request_id: done.request_id,
                    result: protocol::WorktreeResult::Failed {
                        message: "worktree result exceeds the protocol limit".to_string(),
                    },
                };
            }
            self.enqueue(done.client_id, Target::Client(done.client_id), response);
        }
    }

    fn request_browse(&mut self, request: BrowseRequest) -> Option<ServerMessage> {
        if request.path_len() > MAX_BROWSE_PATH_BYTES {
            if matches!(request, BrowseRequest::GitDiff { .. }) {
                return Some(request.error_response("Git diff path exceeds the server limit"));
            }
            return Some(ServerMessage::Error {
                code: "browse-path-too-long".to_string(),
                message: "browse path exceeds the server limit".to_string(),
                peer: None,
            });
        }

        let key = request.key();
        if let Some(state) = self.browse_in_flight.get_mut(&key) {
            if state.submitted {
                state.rerun = Some(request);
            } else {
                state.request = request;
            }
            return None;
        }
        if self.browse_in_flight.len() >= MAX_BROWSE_PENDING {
            return Some(request.error_response("too many browse requests are pending"));
        }
        let client_id = request.client_id();
        if self
            .browse_in_flight
            .values()
            .filter(|state| state.request.client_id() == client_id)
            .count()
            >= MAX_BROWSE_PENDING_PER_CLIENT
        {
            return Some(request.error_response("too many client browse requests are pending"));
        }

        if self.browse_worker.is_none() {
            self.browse_worker = Some(BrowseWorker::new(Arc::clone(&self.events)));
        }
        let Some(worker) = self.browse_worker.as_ref() else {
            return Some(request.error_response("browse worker unavailable"));
        };
        match worker.try_submit(request.clone()) {
            Ok(()) => {
                self.browse_in_flight.insert(
                    key,
                    BrowseState {
                        request,
                        rerun: None,
                        submitted: true,
                    },
                );
                None
            }
            Err(mpsc::TrySendError::Full(request)) => {
                self.browse_in_flight.insert(
                    key,
                    BrowseState {
                        request,
                        rerun: None,
                        submitted: false,
                    },
                );
                None
            }
            Err(mpsc::TrySendError::Disconnected(request)) => {
                Some(request.error_response("browse worker unavailable"))
            }
        }
    }

    pub(super) fn retry_browse_requests(&mut self) {
        let pending: Vec<_> = self
            .browse_in_flight
            .iter()
            .filter_map(|(key, state)| (!state.submitted).then_some(key.clone()))
            .collect();
        for key in pending {
            let Some(state) = self.browse_in_flight.get(&key) else {
                continue;
            };
            let client_id = state.request.client_id();
            if !self.client_attached(client_id) {
                self.browse_in_flight.remove(&key);
                continue;
            }
            let request = state.request.clone();
            let submitted = if let Some(worker) = self.browse_worker.as_ref() {
                worker.try_submit(request)
            } else {
                Err(mpsc::TrySendError::Disconnected(request))
            };
            match submitted {
                Ok(()) => {
                    if let Some(state) = self.browse_in_flight.get_mut(&key) {
                        state.submitted = true;
                    }
                }
                Err(mpsc::TrySendError::Full(request)) => {
                    if let Some(state) = self.browse_in_flight.get_mut(&key) {
                        state.request = request;
                    }
                    break;
                }
                Err(mpsc::TrySendError::Disconnected(request)) => {
                    self.browse_in_flight.remove(&key);
                    self.enqueue_browse_response(
                        client_id,
                        request.error_response("browse worker unavailable"),
                    );
                }
            }
        }
    }

    pub(super) fn enqueue_browse_response(&mut self, client_id: ClientId, message: ServerMessage) {
        if !self.client_attached(client_id) {
            return;
        }
        if encode_control(&message).is_some() {
            self.enqueue(client_id, Target::Client(client_id), message);
            return;
        }

        let fallback = match message {
            ServerMessage::DirectoryListing { path, .. } => ServerMessage::DirectoryListing {
                path,
                entries: Vec::new(),
                error: Some("browse result was too large for the protocol".to_string()),
            },
            ServerMessage::ChangeListing { root, .. } => ServerMessage::ChangeListing {
                root,
                changes: Vec::new(),
                error: Some("browse result was too large for the protocol".to_string()),
            },
            ServerMessage::GitDiff { request_id, .. } => git_diff_reply(
                request_id,
                Err("Git diff was too large for the protocol".into()),
            ),
            _ => ServerMessage::Error {
                code: "browse-result-encode-failed".to_string(),
                message: "browse result could not be encoded".to_string(),
                peer: None,
            },
        };
        if encode_control(&fallback).is_some() {
            self.enqueue(client_id, Target::Client(client_id), fallback);
        } else {
            self.enqueue(
                client_id,
                Target::Client(client_id),
                ServerMessage::Error {
                    code: "browse-result-encode-failed".to_string(),
                    message: "browse result could not be encoded".to_string(),
                    peer: None,
                },
            );
        }
    }

    pub(super) fn handle_attach(
        &mut self,
        client_id: ClientId,
        request: AttachRequest,
    ) -> Vec<(Target, ServerMessage)> {
        let AttachRequest {
            capabilities,
            session,
            protocol_version,
            min_protocol_version,
            label,
            read_only,
            shares_filesystem,
            expected_server_nonce,
            handoff_token,
            window,
        } = request;
        let effective = match protocol::negotiate_protocol(
            protocol_version,
            min_protocol_version,
            PROTOCOL_VERSION,
            protocol::MIN_SUPPORTED_PROTOCOL,
        ) {
            Ok(effective) => effective,
            Err(mismatch) => {
                return vec![(
                    Target::Sender,
                    ServerMessage::Error {
                        code: crate::session::protocol::PROTOCOL_MISMATCH_ERROR_CODE.to_string(),
                        message: mismatch.message(),
                        peer: Some(protocol::PeerRelease::current()),
                    },
                )];
            }
        };
        let guest_id = self
            .client(client_id)
            .and_then(|client| client.guest.as_ref().map(|g| g.id));
        let session_matches = if guest_id.is_some() {
            crate::session::naming::SessionAddress::parse(&session)
                .is_some_and(|address| address.name == self.session_name)
        } else {
            session == self.session_name
        };
        if !session_matches {
            return vec![(
                Target::Sender,
                ServerMessage::Error {
                    code: "session-mismatch".to_string(),
                    message: format!(
                        "client requested session {session:?}, but this server owns {:?}",
                        self.session_name
                    ),
                    peer: None,
                },
            )];
        }
        let guest_grant = if let Some(uid) = guest_id {
            let Some(grant) = self.shares.grant_for(uid).cloned() else {
                return vec![(
                    Target::Sender,
                    ServerMessage::Error {
                        code: protocol::NOT_SHARED_ERROR_CODE.to_string(),
                        message: "this session is not shared with your account".to_string(),
                        peer: None,
                    },
                )];
            };
            Some((uid, grant))
        } else {
            None
        };
        if let Some(expected) = expected_server_nonce
            && self.settings.startup_nonce.as_deref() != Some(expected.as_str())
        {
            return vec![(
                Target::Sender,
                ServerMessage::Error {
                    code: "server-identity-mismatch".to_string(),
                    message: "the session endpoint belongs to a different server".to_string(),
                    peer: None,
                },
            )];
        }
        // Complete output encoded for the existing recipients, named files or frame edits, before
        // this reader joins the common representation. The new reader's baseline replay carries
        // pixels. This does not wait for the existing readers to have room: only the server loop
        // this attach is running inside can drain them. The output goes to their outboxes, which
        // shed and replay what does not fit, so a slow reader cannot block here.
        while self.media.has_reader_specific_output() {
            self.emit_media_batch();
        }
        let capabilities = protocol::Capabilities::negotiated_for_panes(capabilities.as_ref());
        let mut joined_label = None;
        if let Some(client) = self.client_mut(client_id) {
            let was_attached = client.attached;
            client.capabilities = capabilities.clone();
            client.attached = true;
            client.requested_read_only = read_only;
            if let Some((uid, grant)) = guest_grant {
                client.access = protocol::ClientAccess::guest(grant.role, read_only);
                client.guest = Some(crate::platform::user::UserAccount {
                    id: uid,
                    name: grant.user.clone(),
                });
                client.label = Some(grant.user);
                client.shares_filesystem = false;
            } else {
                client.access = protocol::ClientAccess::owner(read_only);
                client.label = Some(label);
                client.shares_filesystem = shares_filesystem;
            }
            client.last_pong = Instant::now();
            client.effective_protocol = effective;
            client.window =
                window.filter(|_| capabilities.supports(protocol::Capability::WindowWorkspaces));
            if !was_attached {
                joined_label = client.label.clone();
            }
        }
        self.sync_image_media_policy();
        // A relaunched client takes over the slot its previous process reserved: the lease, if that
        // process held it, and its parked state. A token that claims nothing is an ordinary attach.
        let mut claimed = handoff_token
            .as_deref()
            .filter(|_| capabilities.supports(protocol::Capability::ClientHandoff))
            .and_then(|token| self.claim_handoff(client_id, token));
        let handoff_claimed = handoff_token.as_ref().map(|_| claimed.is_some());
        let mut lease_passed = false;
        let mut handoff_lease_released = Vec::new();
        if let Some(claimed) = &mut claimed {
            if let Some(client) = self.client_mut(client_id) {
                client.parked = claimed.parked;
            }
            lease_passed = claimed.held_lease && self.controller == Some(client_id);
            handoff_lease_released = std::mem::take(&mut claimed.lease_released);
            // The new process is the same client: nobody saw it leave, so nobody sees it join.
            joined_label = None;
        }
        // First attacher is auto-granted the layout-control lease.
        let granted = if lease_passed {
            true
        } else if self.controller.is_none()
            && self.client_may_hold_lease(client_id)
            && claimed.as_ref().is_none_or(|claimed| !claimed.parked)
        {
            self.controller = Some(client_id);
            true
        } else {
            false
        };
        let clients = self.client_roster();
        let count = clients.len().to_string();
        let attached = ServerMessage::Attached {
            capabilities: Some(capabilities),
            session_instance: self.instance_id.clone(),
            protocol_version: PROTOCOL_VERSION,
            effective_protocol: effective,
            protocol_min: Some(protocol::MIN_SUPPORTED_PROTOCOL),
            session,
            client_id,
            panes: self.pane_meta(),
            layout_rev: self.layout_rev,
            layout: self.layout.clone(),
            controller: self.controller,
            clients,
            input_locked: self.input_locked,
            allow_takeover: self.allow_takeover,
            origin: self.origin.clone(),
            rozi_version: Some(env!("CARGO_PKG_VERSION").to_string()),
            handoff_claimed,
        };
        self.enqueue(client_id, Target::Sender, attached);
        if !self.notifications.is_empty() {
            self.enqueue(
                client_id,
                Target::Sender,
                ServerMessage::SessionNotifications {
                    session_instance: self.instance_id.clone(),
                    session: self.session_name.clone(),
                    notifications: self.notifications.iter().cloned().collect(),
                },
            );
        }
        // Even when there are none: a reconnecting client may still hold a list from before.
        let actions = self
            .automation
            .as_ref()
            .map_or_else(Vec::new, |automation| automation.palette_actions());
        self.enqueue(
            client_id,
            Target::Sender,
            ServerMessage::SessionActions { actions },
        );
        // Always, so a reconnecting client drops requests that settled while it was away.
        let include_messages = self.client(client_id).is_some_and(|client| {
            client
                .capabilities
                .supports(protocol::Capability::AgentAskNoReply)
        });
        let include_sent = self.client(client_id).is_some_and(|client| {
            client
                .capabilities
                .supports(protocol::Capability::AgentSent)
        });
        let requests = self.agent_requests_message(include_messages, include_sent);
        self.enqueue(client_id, Target::Sender, requests);
        if let Some(client_name) = joined_label {
            self.record_session_event(
                events::EventKind::ClientJoined,
                vec![
                    ("client_id", client_id.to_string()),
                    ("client_name", client_name),
                    ("count", count),
                ],
            );
        }
        let mut responses = vec![(Target::Broadcast, self.clients_changed())];
        if granted {
            responses.push((
                Target::Broadcast,
                self.controller_changed_message(self.controller, ControllerChangeReason::Granted),
            ));
        } else {
            for message in handoff_lease_released {
                responses.push((Target::Broadcast, message));
            }
        }
        responses
    }

    /// Remember what a one-shot connection negotiated, so the send gate applies to its replies and
    /// to any stream it opens (`session subscribe`) as it does to an attached client.
    fn record_capabilities(
        &mut self,
        client_id: ClientId,
        offered: Option<&protocol::Capabilities>,
    ) {
        if let Some(client) = self.client_mut(client_id) {
            client.capabilities = protocol::Capabilities::negotiated(offered);
        }
    }

    pub(super) fn handle_query_for_client(
        &mut self,
        client_id: ClientId,
        session: String,
        protocol_version: u32,
        min_protocol_version: u32,
        capabilities: Option<protocol::Capabilities>,
    ) -> Vec<(Target, ServerMessage)> {
        let is_guest = self
            .client(client_id)
            .is_some_and(|client| client.guest.is_some());
        self.handle_query_inner(
            is_guest,
            session,
            protocol_version,
            min_protocol_version,
            capabilities,
        )
    }

    #[cfg(all(test, unix))]
    pub(super) fn handle_query(
        &mut self,
        session: String,
        protocol_version: u32,
        min_protocol_version: u32,
        capabilities: Option<protocol::Capabilities>,
    ) -> Vec<(Target, ServerMessage)> {
        self.handle_query_inner(
            false,
            session,
            protocol_version,
            min_protocol_version,
            capabilities,
        )
    }

    fn handle_query_inner(
        &mut self,
        is_guest: bool,
        session: String,
        protocol_version: u32,
        min_protocol_version: u32,
        capabilities: Option<protocol::Capabilities>,
    ) -> Vec<(Target, ServerMessage)> {
        let effective = match protocol::negotiate_protocol(
            protocol_version,
            min_protocol_version,
            PROTOCOL_VERSION,
            protocol::MIN_SUPPORTED_PROTOCOL,
        ) {
            Ok(effective) => effective,
            Err(mismatch) => {
                return vec![(
                    Target::Sender,
                    ServerMessage::Error {
                        code: crate::session::protocol::PROTOCOL_MISMATCH_ERROR_CODE.to_string(),
                        message: mismatch.message(),
                        peer: Some(protocol::PeerRelease::current()),
                    },
                )];
            }
        };
        let session_matches = if is_guest {
            crate::session::naming::SessionAddress::parse(&session)
                .is_some_and(|address| address.name == self.session_name)
        } else {
            session == self.session_name
        };
        if !session_matches {
            return vec![(
                Target::Sender,
                ServerMessage::Error {
                    code: "session-mismatch".to_string(),
                    message: format!(
                        "client requested session {session:?}, but this server owns {:?}",
                        self.session_name
                    ),
                    peer: None,
                },
            )];
        }
        let panes = self
            .panes
            .values()
            .filter(|pane| pane.exited.is_none())
            .count();
        let capabilities = protocol::Capabilities::negotiated_for_panes(capabilities.as_ref());
        let agents = if capabilities.supports(protocol::Capability::AgentSummaries) {
            self.agent_summaries()
        } else {
            Vec::new()
        };
        let projects = if capabilities.supports(protocol::Capability::ProjectSummaries) {
            self.project_summaries()
        } else {
            Vec::new()
        };
        let (person_idle_ms, looked_at) =
            if !is_guest && capabilities.supports(protocol::Capability::Presence) {
                (self.person_idle_ms(), self.looked_at())
            } else {
                (None, Vec::new())
            };
        vec![(
            Target::Sender,
            ServerMessage::SessionInfo {
                capabilities: Some(capabilities),
                person_idle_ms,
                looked_at,
                agents,
                projects,
                session,
                panes,
                clients: self.attached_count(),
                has_layout: self.layout.is_some(),
                effective_protocol: effective,
                origin: self.origin.clone(),
                instance: Some(self.instance_id.clone()),
                rozi_version: Some(env!("CARGO_PKG_VERSION").to_string()),
                terminal_engine: Some(crate::pane::TERMINAL_ENGINE.into()),
            },
        )]
    }
}

/// Requests whose handler answers a client that lacks the permission with a reply the sender is
/// waiting for. Refusing them here would leave that wait unanswered.
fn refused_by_its_handler(message: &ClientMessage) -> bool {
    matches!(
        message,
        ClientMessage::SetPaneLogging { .. }
            | ClientMessage::ReportAgent { .. }
            | ClientMessage::ReportAgentSession { .. }
            | ClientMessage::SpawnPane { .. }
            | ClientMessage::MarkedInput { .. }
            | ClientMessage::SendMouse { .. }
            | ClientMessage::FitPane { .. }
            | ClientMessage::Attachment { .. }
    )
}

fn permission_refusal_for_request_message(message: &ClientMessage) -> Option<ServerMessage> {
    match message {
        ClientMessage::Worktree { request_id, .. } => Some(ServerMessage::WorktreeResult {
            request_id: *request_id,
            result: protocol::WorktreeResult::Failed {
                message: "permission denied".to_string(),
            },
        }),
        ClientMessage::ListDirectory { path, .. } => Some(ServerMessage::DirectoryListing {
            path: path.clone(),
            entries: Vec::new(),
            error: Some("permission denied".to_string()),
        }),
        ClientMessage::ListChanges { root } => Some(ServerMessage::ChangeListing {
            root: root.clone(),
            changes: Vec::new(),
            error: Some("permission denied".to_string()),
        }),
        ClientMessage::ReadGitDiff { request_id, .. } => {
            Some(git_diff_reply(*request_id, Err("permission denied".into())))
        }
        _ => None,
    }
}
