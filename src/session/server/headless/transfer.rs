//! A local transfer changes two server-owned layouts. Both servers validate their
//! replacement documents before the relay switches the PTY's event sink. Until
//! then the source still owns a fully usable pane. The control reply reports the
//! result, but losing that reply cannot undo an accepted relay.
//!
//! The source holds its event loop at the replay boundary. A nonblocking lock
//! excludes crossed moves, so two servers never wait for each other's control
//! replies. Ordinary layout commits queued behind the transfer are checked
//! against the new revision and pane generations as usual.

use super::*;
use crate::control::TransferResult;
use crate::platform::{fs_security, persist};
use crate::session::headless::SessionControlConnection;
use crate::session::server::pty_transport::RelayOffer;

type Attempt<T> = std::result::Result<T, ControlResponse>;

fn failed(error: impl std::fmt::Display) -> ControlResponse {
    ControlResponse::error(format!("could not move pane: {error}"))
}

fn conflict(message: impl Into<String>) -> ControlResponse {
    ControlResponse::error_with(ControlErrorCode::Conflict, message)
}

impl SessionServer {
    /// An owner at the private control socket can arrange a session with an
    /// owner controller. An attached caller must itself own the affected view.
    fn transfer_authority(&self) -> Attempt<()> {
        self.ensure_headless_input_unlocked()?;
        for client in &self.clients {
            if !client.attached || self.layout_writer(client.id).is_none() {
                continue;
            }
            if !client.access.allows(protocol::Permission::Admin) {
                return Err(ControlResponse::error_with(
                    ControlErrorCode::NotController,
                    "take back layout control from the guest before moving panes",
                ));
            }
            if !client
                .capabilities
                .supports(protocol::Capability::PaneTransfer)
            {
                return Err(ControlResponse::error_with(
                    ControlErrorCode::Unsupported,
                    "update the controlling client before moving panes between sessions",
                ));
            }
        }
        if self
            .layout
            .as_ref()
            .map_or(!self.panes.is_empty(), |layout| {
                !self.validate_shared_layout_against_panes(layout)
            })
        {
            return Err(conflict(
                "cannot move a pane while its session layout is incomplete",
            ));
        }
        Ok(())
    }

    fn transfer_source(
        &self,
        id: PaneId,
        reference: Option<control::LinkedPaneRef>,
    ) -> Attempt<SharedLayout> {
        let Some(pane) = self.panes.get(&id) else {
            return Err(ControlResponse::missing_pane(id, None));
        };
        if reference.is_some_and(|link| {
            link.session_instance != self.instance_id
                || link.pane_id != id
                || link.generation != pane.generation
                || Some(link.launch) != pane.runtime.link_launch
        }) {
            return Err(ControlResponse::error_with(
                ControlErrorCode::StaleReference,
                "the requested pane has been replaced",
            ));
        }
        if pane.exited.is_some() || pane.pty.is_none() {
            return Err(ControlResponse::error_with(
                ControlErrorCode::PaneNotRunning,
                "only a running pane can be moved to another session",
            ));
        }
        // A history read holds input until it has restored the original viewport.
        // Moving the PTY first would strand that input on this server.
        if self.agent_history.contains_key(&id) {
            return Err(conflict(
                "wait for the agent history read to finish before moving this pane",
            ));
        }
        // OSC 7577 reports are tied to the source terminal's verifier. A new
        // terminal cannot authenticate a later update or clear of these records.
        if !pane.program_resume.is_empty() {
            return Err(conflict(
                "wait for the program to clear its registered resume command or exit before moving the pane",
            ));
        }
        if !launch_id::valid(&pane.launch_id) {
            return Err(ControlResponse::error_with(
                ControlErrorCode::Unsupported,
                "this pane was launched without a transferable identity",
            ));
        }
        if self.restoring_foreground(id, pane.generation) {
            return Err(conflict(
                "wait for the pane to finish restoring before moving it",
            ));
        }
        // A replay cannot reconstruct the head of a half-read escape
        // sequence. Feeding its tail to a fresh parser could print garbage.
        if pane.screen().replay_pending() {
            return Err(conflict(
                "retry the move once the terminal finishes its current update",
            ));
        }
        if self.media.active_for(PaneSeedKey {
            pane_id: id,
            generation: pane.generation,
        }) {
            return Err(conflict(
                "wait for the pane's pending image before moving it",
            ));
        }
        if pane.fit.is_some() {
            return Err(conflict(
                "release the pane's borrowed size before moving it",
            ));
        }
        if pane.runtime.recording || pane.log.is_some() {
            return Err(conflict(
                "stop pane logging and recording before moving the pane",
            ));
        }
        if !pane.runtime.rows.is_empty() || self.session_publishers.publishes_for(id) {
            return Err(conflict("close active publishers before moving this pane"));
        }
        if self.agent_answers.contains_key(&id)
            || self.held_submits.contains_key(&id)
            || self.agent_requests.involves_pane(&protocol::PaneRef {
                session_instance: self.instance_id.clone(),
                pane_id: id,
                generation: pane.generation,
            })
        {
            return Err(conflict(
                "finish pending agent requests before moving this pane",
            ));
        }
        let Some(mut layout) = self.layout.clone() else {
            return Err(conflict("pane has no shared layout"));
        };
        if layout.remove_pane(id).is_none() || layout.validate().is_err() {
            return Err(conflict("could not remove the pane from its source layout"));
        }
        Ok(layout)
    }

    pub(super) fn transfer_pane(
        &mut self,
        client: ClientId,
        target: PaneId,
        reference: Option<control::LinkedPaneRef>,
        session: &str,
        workspace: usize,
        broadcasts: &mut Vec<(Target, ServerMessage)>,
    ) -> Attempt<ControlResponse> {
        control::validate_layout_workspace(Some(workspace))?;
        if session == self.session_name || !crate::session::discovery::valid_session_name(session) {
            return Err(ControlResponse::error_with(
                ControlErrorCode::InvalidArgument,
                "choose another named session on this host",
            ));
        }
        if self.client_attached(client) && !self.may_drive_shared_pane(client, target) {
            return Err(ControlResponse::error_with(
                ControlErrorCode::NotController,
                "only the controller of this pane can move it to another session",
            ));
        }
        self.transfer_authority()?;
        let layout = self.transfer_source(target, reference)?;
        let directory = directory().map_err(failed)?;
        let lock = persist::open_private_lock(&directory.join(".lock")).map_err(failed)?;
        lock.try_lock()
            .map_err(|_| conflict("another pane transfer is in progress"))?;
        let mut destination = SessionControlConnection::new(session).map_err(failed)?;
        destination
            .require_capability(protocol::Capability::PaneTransfer)
            .map_err(|error| {
                ControlResponse::error_with(ControlErrorCode::Unsupported, error.to_string())
            })?;
        let instance = destination
            .instance
            .clone()
            .ok_or_else(|| conflict("the destination did not identify itself"))?;

        let title = self.layout_pane_names().remove(&target).flatten();
        let pane = self.panes.get_mut(&target).expect("validated pane");
        let pty = pane.pty.as_ref().expect("validated live PTY");
        let pending = pty.offer().map_err(failed)?;
        let document = Document::from_pane(
            pane,
            pending.offer().clone(),
            instance.clone(),
            workspace,
            title,
        );
        let ticket =
            Ticket::write(&directory, &document, pane.screen_without_change()).map_err(failed)?;
        let response = destination.run(ControlRequest {
            command: ControlCommand::AdoptPane {
                ticket: ticket.id.clone(),
                workspace,
            },
            source_pane: None,
            source_session: Some(instance.clone()),
            caller_context: None,
            extension: None,
            credential: None,
        });
        if !pending.accepted() {
            return match response {
                Ok(refused) if !refused.ok => Err(refused),
                Ok(_) => Err(conflict("the destination did not take the pane")),
                Err(error) => Err(failed(error)),
            };
        }

        pending.commit(pane.pty.take().expect("source still owns the live PTY"));
        let mut removed = self.panes.remove(&target).expect("transferred pane");
        if response.as_ref().is_ok_and(|reply| reply.ok)
            && let Some(mut route) = removed.launch_route.take()
        {
            route.release();
        }
        self.retire_session_publishers(target);
        self.resolve_agent_waits();
        self.commit_server_layout(layout, broadcasts);

        // A transport failure can hide an accepted reply. The receiver's
        // committed launch route names the pane in this case too.
        match response {
            Ok(reply) => Ok(reply),
            Err(_) => match launch_id::lookup(&removed.launch_id) {
                Ok(Some(pane)) if pane.session_instance == instance => {
                    Ok(ControlResponse::ok(TransferResult { pane, workspace }))
                }
                _ => Err(ControlResponse::error(format!(
                    "pane moved to {session} but its new address could not be confirmed"
                ))),
            },
        }
    }

    pub(super) fn adopt_pane(
        &mut self,
        ticket: &str,
        workspace: usize,
        broadcasts: &mut Vec<(Target, ServerMessage)>,
    ) -> Attempt<ControlResponse> {
        control::validate_layout_workspace(Some(workspace))?;
        self.transfer_authority()?;
        let (doc, mut replay) = Ticket::read(ticket).map_err(failed)?;
        if doc.destination != self.instance_id || doc.workspace != workspace {
            return Err(conflict(
                "the pane transfer belongs to a different destination",
            ));
        }
        if self
            .panes
            .values()
            .any(|pane| pane.launch_id == doc.launch_id)
        {
            return Err(conflict("this session already holds the transferred pane"));
        }
        let id = self
            .next_headless_pane_id()
            .ok_or_else(|| conflict("no free pane id in the destination"))?;
        let generation = self.next_generation;
        let reference = protocol::PaneRef {
            session_instance: self.instance_id.clone(),
            pane_id: id,
            generation,
        };
        let layout = self
            .headless_layout_with_pane(
                id,
                generation,
                workspace - 1,
                &Default::default(),
                None,
                Some(control::PaneSize {
                    cols: doc.cols,
                    rows: doc.rows,
                }),
                doc.launch.clone(),
                doc.cwd.clone(),
                doc.title.clone(),
                doc.keep_open,
            )
            .ok_or_else(|| conflict("could not place the pane in the destination workspace"))?;
        let route = launch_id::prepare(&doc.launch_id, &self.instance_id, id, generation)
            .map_err(failed)?;
        let relay = doc.relay.clone();
        let mut pane = doc
            .into_pane(self, &reference, &mut replay)
            .map_err(failed)?;

        // This is the commit point. Nothing after connecting can refuse the
        // pane, even if publishing the new lookup address or replying fails.
        pane.pty = Some(
            relay
                .connect(Arc::clone(&self.events), id, generation)
                .map_err(failed)?,
        );
        let route_error = match route.commit() {
            Ok(route) => {
                pane.launch_route = Some(route);
                None
            }
            Err(error) => Some(error),
        };
        self.next_generation = generation.saturating_add(1);
        self.insert_owned_pane(None, id, pane);
        self.sync_pane_runtime(None, id, generation);
        let metadata = self
            .pane_metadata_message(None, id)
            .expect("installed pane");
        broadcasts.push((Target::Broadcast, metadata));
        self.commit_server_layout(layout, broadcasts);
        // Existing clients already have their initial history. The normal
        // resync path fences live output until this pane's replay is complete.
        let clients = self
            .clients
            .iter()
            .filter(|client| client.attached)
            .map(|client| client.id)
            .collect::<Vec<_>>();
        for client in clients {
            self.request_client_pane_replay(client, id, generation);
        }
        if let Some(error) = route_error {
            return Err(ControlResponse::error(format!(
                "pane moved as {id} but its command routing could not be updated: {error}"
            )));
        }
        Ok(ControlResponse::ok(TransferResult {
            pane: reference,
            workspace,
        }))
    }
}

/// Only this short-lived document crosses between server processes. In
/// particular do not persist a pane's environment. A keep-open replacement
/// uses the destination's normal headless shell environment.
#[derive(serde::Serialize, serde::Deserialize)]
struct Document {
    version: u8,
    destination: protocol::SessionInstanceId,
    workspace: usize,
    relay: RelayOffer,
    launch_id: String,
    title: Option<String>,
    cwd: Option<String>,
    launch: Option<crate::pane::launch::PaneLaunch>,
    keep_open: bool,
    command_completed: bool,
    runtime_marker: Option<String>,
    runtime: protocol::PaneRuntimeState,
    retired_integrations: HashSet<String>,
    retained_resume: Option<RetainedResume>,
    agent_resume: Option<(String, RetainedResume, bool)>,
    resumed_program: Option<String>,
    palette: WirePalette,
    scrollback: usize,
    cols: u16,
    rows: u16,
    cell_width: u16,
    cell_height: u16,
}

impl Document {
    fn from_pane(
        pane: &ServerPane,
        relay: RelayOffer,
        destination: protocol::SessionInstanceId,
        workspace: usize,
        title: Option<String>,
    ) -> Self {
        Self {
            version: 1,
            destination,
            workspace,
            relay,
            launch_id: pane.launch_id.clone(),
            title,
            cwd: pane.cwd.clone(),
            launch: pane.launch.clone(),
            keep_open: pane.keep_open,
            command_completed: pane.command_completed,
            runtime_marker: pane.runtime_marker.clone(),
            runtime: pane.runtime.clone(),
            retired_integrations: pane.agent.retired_integrations.clone(),
            retained_resume: pane.agent.retained_resume.clone(),
            agent_resume: pane.agent_resume.as_ref().map(|resume| {
                (
                    resume.label.clone(),
                    resume.conversation.clone(),
                    resume.attached,
                )
            }),
            resumed_program: pane.resumed_program.clone(),
            palette: pane.palette,
            scrollback: pane.scrollback,
            cols: pane.cols,
            rows: pane.rows,
            cell_width: pane.cell.width,
            cell_height: pane.cell.height,
        }
    }

    fn into_pane(
        mut self,
        server: &SessionServer,
        reference: &protocol::PaneRef,
        replay: &mut fs::File,
    ) -> io::Result<ServerPane> {
        let cell = protocol::wire_cell(self.cell_width, self.cell_height).unwrap_or_default();
        let mut screen = crate::pane::new_terminal_screen(self.rows, self.cols, self.scrollback);
        screen.set_program_status_enabled(true);
        screen.set_drag_and_drop_enabled(true);
        screen.set_cell_size(cell);
        screen.set_image_storage_enabled(true);
        screen.set_image_budget(crate::pane::PANE_IMAGE_BUDGET_BYTES);
        screen.set_palette(self.palette.into());
        // Restore the live grid, alternate screen and input modes. Resurrection
        // deliberately resets these to give a new shell a clean prompt.
        let mut buffer = vec![0; 64 * 1024];
        loop {
            let count = replay.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            screen.process_bytes(&buffer[..count]);
        }
        screen.drain_responses();
        screen.drain_clipboard_events();
        server.image_media().apply(&mut screen);
        screen.set_output_transaction_recording(true);
        let event_watch = events::PaneEventWatch::new(
            screen.bell_count(),
            screen
                .title()
                .and_then(crate::pane::sanitize_terminal_title)
                .or_else(|| self.title.clone()),
        );
        let (shell, integration_env) = server.owner_interactive_shell();
        let mut env = crate::pane::spawn_policy::spawn_environment(
            crate::pane::spawn_policy::SpawnOrigin::Headless,
            reference.pane_id,
            &integration_env,
        );
        env.push((
            protocol::SESSION_INSTANCE_ENV.into(),
            server.instance_id.as_str().into(),
        ));
        crate::platform::environment::fill_host_desktop_environment(&mut env);
        crate::platform::environment::fill_default_locale(&mut env);
        if let Some(binary) = crate::platform::paths::current_binary() {
            env.push(("ROZI_BIN".into(), binary.display().to_string()));
        }
        // Launch numbers are unique within a single server instance.
        self.runtime.link_launch = None;
        if let Some(integration) = &mut self.runtime.integration {
            integration.reference.pane = reference.clone();
        }
        let mut agent = AgentScratch {
            retired_integrations: self.retired_integrations,
            retained_resume: self.retained_resume,
            ..Default::default()
        };
        agent.sync_references(&self.runtime);
        Ok(ServerPane {
            launch_id: self.launch_id,
            launch_route: None,
            scrollback: self.scrollback,
            generation: reference.generation,
            title: self.title,
            event_watch,
            cwd: self.cwd,
            launch: self.launch,
            agent_resume: self
                .agent_resume
                .map(|(label, conversation, attached)| PaneResume {
                    label,
                    conversation,
                    attached,
                    attach: None,
                    started: Instant::now(),
                    handle: None,
                }),
            keep_open: self.keep_open,
            command_completed: self.command_completed,
            palette: self.palette,
            pty: None,
            pty_resize_pending: false,
            fit: None,
            terminal: screen,
            content_generation: 0,
            output_sequence: 0,
            output_coalesce_epoch: 0,
            output_times: VecDeque::new(),
            output_ledger: VecDeque::new(),
            output_bytes_sent: 0,
            graphics_pacer: Default::default(),
            cols: self.cols,
            rows: self.rows,
            cell,
            exited: None,
            log: None,
            shell,
            env,
            runtime: self.runtime,
            program_status_sync: Default::default(),
            command: Default::default(),
            drag_and_drop: Default::default(),
            agent,
            program_on_path: None,
            foreground_launch_cwd: None,
            borrowed_program_name: None,
            last_git_read: None,
            runtime_marker: self.runtime_marker,
            program_resume: Default::default(),
            resumed_program: self.resumed_program,
        })
    }
}

/// A full VT replay may be much larger than a control frame. Give the
/// destination a one-time random name in a private runtime directory and keep
/// the binary tail out of JSON. The source cleans up even on refusal.
struct Ticket {
    id: String,
    path: PathBuf,
}

fn directory() -> io::Result<PathBuf> {
    let dir = control::runtime_dir()?.join("pane-transfers");
    fs_security::ensure_private_dir(&dir)?;
    Ok(dir)
}

impl Ticket {
    fn write(
        directory: &std::path::Path,
        document: &Document,
        screen: &mut TerminalScreen,
    ) -> io::Result<Self> {
        let id = protocol::SessionInstanceId::generate().as_str().to_owned();
        let path = directory.join(&id);
        let file = persist::create_private_file(&path, false)?;
        let ticket = Ticket { id, path };
        let mut writer = BufWriter::new(file);
        let header = serde_json::to_vec(document)?;
        if header.len() > MAX_FRAME_SIZE {
            return Err(io::Error::other("pane transfer metadata is too large"));
        }
        writer.write_all(&(header.len() as u32).to_be_bytes())?;
        writer.write_all(&header)?;
        screen.write_replay_bytes(&mut writer)?;
        writer.flush()?;
        Ok(ticket)
    }

    fn read(ticket: &str) -> io::Result<(Document, fs::File)> {
        if ticket.len() != 32 || !ticket.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(io::Error::other("invalid pane transfer ticket"));
        }
        let path = directory()?.join(ticket);
        let mut file = persist::open_private_read(&path)?;
        fs::remove_file(path)?;
        let mut length = [0; 4];
        file.read_exact(&mut length)?;
        let length = u32::from_be_bytes(length) as usize;
        if length > MAX_FRAME_SIZE {
            return Err(io::Error::other("pane transfer metadata is too large"));
        }
        let mut header = vec![0; length];
        file.read_exact(&mut header)?;
        let doc: Document = serde_json::from_slice(&header)?;
        if doc.version != 1 || doc.cols == 0 || doc.rows == 0 || !launch_id::valid(&doc.launch_id) {
            return Err(io::Error::other("invalid pane transfer document"));
        }
        Ok((doc, file))
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}
