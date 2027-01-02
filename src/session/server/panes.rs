use super::pane_log::LogHeader;
use super::*;
use tui_lipan::GraphicsMediaPolicy;

/// Return a terminal to shell-safe input state without clearing its primary screen or scrollback.
/// Shell integrations emit the same bytes after a foreground command completes; this copy covers
/// command-runner PTYs that exit and are replaced by an interactive shell.
/// How soon after a resume starts a failure still counts as the agent refusing it. A conversation
/// that ran for a while and then exited non-zero is not retried as an attach.
const ATTACH_FALLBACK_WINDOW: Duration = Duration::from_secs(10);
/// Leaves the alternate screen. Sent only from it: on the primary screen `DECRST 1049` still
/// restores the saved cursor in xterm and Ghostty, which would move the next line up over earlier
/// output.
const LEAVE_ALTERNATE_SCREEN: &[u8] = b"\x1b[?1049l";

const SHELL_MODE_RECOVERY: &[u8] = b"\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1004l\x1b[?1005l\x1b[?1006l\x1b[?2004l\x1b[?1l\x1b[?7h\x1b[?25h\x1b[=0u\x1b>\x1b[0 q\x1b[0m";
use std::path::Path;

impl SessionServer {
    /// Rename this session in place: start listening on the new name's endpoint so the same server
    /// (and its live panes) becomes discoverable under `name` with zero pane movement. Rejects
    /// invalid names and collisions with an already-running session.
    ///
    /// The new endpoint is *bound before* the old listener is retired, so the session is never
    /// momentarily discoverable under neither name; the accept loop swaps the listener in on its
    /// next pass (see [`SessionServer::run_listener`]) and drops the old one then. Already-accepted
    /// clients are untouched by either step and stay attached across the rename.
    pub(super) fn rename_session(&mut self, name: String) -> ServerMessage {
        if !crate::session::discovery::valid_session_name(&name) {
            return ServerMessage::Error {
                code: "invalid-name".to_string(),
                message: format!("invalid session name {name:?}"),
                peer: None,
            };
        }
        if name == self.session_name {
            return ServerMessage::Renamed { session: name };
        }
        self.drain_deployment_results();
        if self
            .deployment_worker
            .as_ref()
            .is_some_and(|worker| worker.pending != 0)
        {
            return ServerMessage::Error {
                code: "rename-failed".into(),
                message: "a deployment request is in progress; retry the rename".into(),
                peer: None,
            };
        }
        let new_endpoint = match session_endpoint(&name) {
            Ok(endpoint) => endpoint,
            Err(err) => {
                return ServerMessage::Error {
                    code: "rename-failed".to_string(),
                    message: err.to_string(),
                    peer: None,
                };
            }
        };
        if new_endpoint.is_live() {
            return ServerMessage::Error {
                code: "name-in-use".to_string(),
                message: format!("session `{name}` already exists"),
                peer: None,
            };
        }
        let bound = match new_endpoint.bind() {
            Ok(bound) => bound,
            Err(err) => {
                return ServerMessage::Error {
                    code: "rename-failed".to_string(),
                    message: err.to_string(),
                    peer: None,
                };
            }
        };
        let listener = bound.into_listener();
        if let Err(err) = listener.set_nonblocking(true) {
            new_endpoint.remove_stale();
            return ServerMessage::Error {
                code: "rename-failed".to_string(),
                message: err.to_string(),
                peer: None,
            };
        }
        let pending_shared = match self.shares.prepare_rebind(&name) {
            Ok(pending) => pending,
            Err(err) => {
                new_endpoint.remove_stale();
                return ServerMessage::Error {
                    code: "rename-failed".to_string(),
                    message: err.to_string(),
                    peer: None,
                };
            }
        };
        // Session services run from the store being moved and were started with the old name, so
        // none may run across the move, and Windows cannot move a directory one is using. They come
        // back like after a restart, which also retires what they held.
        self.deployment_worker.take();
        self.stop_automation();
        if let Err(error) = self.deployments.rename(&name) {
            new_endpoint.remove_stale();
            if let Some((_, shared_endpoint)) = pending_shared {
                shared_endpoint.remove_stale();
            }
            self.restart_deployments();
            return ServerMessage::Error {
                code: "rename-failed".into(),
                message: error.to_string(),
                peer: None,
            };
        }
        self.shares.commit_rebind(pending_shared);
        let retired = self.endpoint.replace(new_endpoint);
        self.pending_listener = Some((listener, retired));
        let previous = std::mem::replace(&mut self.session_name, name.clone());
        self.record_session_event(
            events::EventKind::SessionRenamed,
            vec![("session", name.clone()), ("previous", previous)],
        );
        self.restart_deployments();
        ServerMessage::Renamed { session: name }
    }

    pub(super) fn spawn_pane(&mut self, request: SpawnRequest) -> ServerMessage {
        self.spawn_pane_inner(request, None, false, None)
    }

    pub(super) fn spawn_pane_inner(
        &mut self,
        request: SpawnRequest,
        seed: Option<&[u8]>,
        retain_on_failure: bool,
        restored_scrollback: Option<usize>,
    ) -> ServerMessage {
        self.spawning_pane = Some(request.pane_id);
        let result = self.install_pane(request, seed, retain_on_failure, restored_scrollback);
        self.spawning_pane = None;
        result
    }

    fn install_pane(
        &mut self,
        mut request: SpawnRequest,
        seed: Option<&[u8]>,
        retain_on_failure: bool,
        restored_scrollback: Option<usize>,
    ) -> ServerMessage {
        let id = request.pane_id;
        let owner = request.owner;
        if let Some(launch) = &request.launch
            && let Err(error) = launch.validate()
        {
            return ServerMessage::SpawnResult {
                pane_id: id,
                local: wire_local(owner),
                generation: request.generation,
                pid: None,
                ok: false,
                error: Some(error),
            };
        }
        // A new command must never run in a different project if its directory vanished.
        // Leave the recovery policy for restored panes and plain shells intact.
        let effective_cwd = match request.cwd.as_deref() {
            Some(cwd) if request.launch.is_some() && !retain_on_failure => {
                if !Path::new(cwd).is_dir() {
                    return ServerMessage::SpawnResult {
                        pane_id: id,
                        local: wire_local(owner),
                        generation: request.generation,
                        pid: None,
                        ok: false,
                        error: Some(format!("Launch directory unavailable: {cwd}")),
                    };
                }
                Some(cwd.to_owned())
            }
            cwd => effective_spawn_cwd(cwd),
        };
        // A live pane with this id already exists; refuse. An *exited* pane is replaced in place
        // so keep-open respawn (client re-sends `SpawnPane` with a fresh generation) works.
        if self
            .pane(owner, id)
            .is_some_and(|pane| pane.exited.is_none())
        {
            return ServerMessage::SpawnResult {
                pane_id: id,
                local: wire_local(owner),
                generation: request.generation,
                pid: None,
                ok: false,
                error: Some(format!("pane {id} already exists")),
            };
        }
        // A replaced pane's log handle dies with it; tell every client so no stale
        // `[log]` badge survives a respawn.
        if let Some(old) = self.remove_owned_pane(owner, id)
            && old.log.is_some()
        {
            self.send_outbound(
                owner,
                &ServerOutbound::control(ServerMessage::PaneLoggingChanged {
                    pane_id: id,
                    local: wire_local(owner),
                    generation: old.generation,
                    enabled: false,
                    path: None,
                    error: None,
                }),
            );
        }
        let cols = if request.cols == 0 {
            DEFAULT_COLS
        } else {
            request.cols
        };
        let rows = if request.rows == 0 {
            DEFAULT_ROWS
        } else {
            request.rows
        };
        let generation = request.generation;
        self.next_generation = self.next_generation.max(generation.saturating_add(1));
        // Pre-17 clients report no cell size; the PTY's own default stands in until one resizes.
        let cell = request.cell.unwrap_or_default();
        let scrollback = restored_scrollback.unwrap_or(self.settings.scrollback);
        let mut screen = crate::pane::new_terminal_screen(rows, cols, scrollback);
        screen.set_program_status_enabled(true);
        // The server answers the program's drag-and-drop query and keeps its registration; the
        // drag itself is the client's (see `drag_and_drop`).
        screen.set_drag_and_drop_enabled(true);
        screen.set_cell_size(cell);
        // The server exports this screen to seed later attachments, so it retains the same bounded
        // Kitty image state as a client parser even though it never renders those pixels itself.
        screen.set_image_storage_enabled(true);
        screen.set_image_budget(crate::pane::PANE_IMAGE_BUDGET_BYTES);
        self.image_media().apply(&mut screen);
        // Seed the palette before the PTY spawns so the child's startup OSC 4/10/11 color queries
        // are answered against the theme palette instead of the screen default.
        screen.set_palette(request.palette.into());
        if let Some(seed) = seed {
            recover_restored_screen(&mut screen, seed);
        }
        screen.set_output_transaction_recording(true);
        let (launch_id, launch_route) = launch_id::stamp(
            &mut request.env,
            owner.is_none().then_some(&self.instance_id),
            id,
            generation,
        );
        stamp_session_instance(
            &mut request.env,
            owner.is_none().then_some(&self.instance_id),
        );
        crate::platform::environment::fill_host_desktop_environment(&mut request.env);
        // A program in a pane runs `rozi` through `ROZI_BIN`. A UI on this machine names its own;
        // a pane with none - a guest's, a restored or headless one, one on a remote session - gets
        // this server's, the owner's own binary on this host. `ROZI_SOCKET` stays unset there: the
        // pane has no UI, and `rozi` reaches its session by `ROZI_SESSION_INSTANCE` instead.
        if !request.env.iter().any(|(key, _)| key == "ROZI_BIN")
            && let Some(path) = crate::platform::paths::current_binary()
        {
            request
                .env
                .push(("ROZI_BIN".to_string(), path.display().to_string()));
        }
        crate::platform::environment::fill_default_locale(&mut request.env);
        // Built per attempt rather than once, because a native agent resume that cannot start gets
        // a second one - the interactive shell - from the same directory and environment.
        let login_shell = self.settings.login_shell;
        let runtime_marker = crate::platform::process::new_pane_marker();
        // One token per process tree. An attempt that failed to start ran nothing, so the fallback
        // below may reuse it.
        let resume_token = self
            .offers_program_resume(owner)
            .then(|| tui_lipan::program_resume::ProgramResumeToken::generate().ok())
            .flatten();
        // A terminal-only client can start a session that Desktop attaches to later. Name
        // the socket at spawn, without storing it in the request or trusting client input.
        request
            .env
            .retain(|(key, _)| key != crate::pane::NATIVE_PANE_ENV);
        #[cfg(unix)]
        let presentation = owner
            .is_none()
            .then(|| {
                crate::platform::native_pane::endpoint(self.instance_id.as_str(), id, generation)
                    .ok()
            })
            .flatten();
        let build_config = |launch: Option<&crate::pane::launch::PaneLaunch>| {
            let mut config =
                pty_config(launch, &request.shell, &request.command_shell, login_shell)
                    .size(cols.max(1), rows.max(1))
                    .cell_size(cell);
            if let Some(token) = &resume_token {
                config = config.program_resume_token(token);
            }
            if let Some(cwd) = effective_cwd.as_ref() {
                config = config.cwd(cwd.clone());
            }
            for (key, value) in &request.env {
                config = config.env(key.clone(), value.clone());
            }
            config = config.env_remove(crate::pane::NATIVE_PANE_ENV);
            #[cfg(unix)]
            if let Some(path) = presentation
                .as_ref()
                .and_then(|endpoint| endpoint.path().to_str())
            {
                config = config.env(crate::pane::NATIVE_PANE_ENV, path);
            }
            with_runtime_marker(config, runtime_marker.as_deref())
        };
        let queue = Arc::clone(&self.events);
        let start = |config| {
            let events = Arc::clone(&queue);
            ServerPty::spawn(config, events, owner, id, generation)
        };

        // A native agent resume runs in place of the pane's launch intent without becoming it, so
        // the pane still remembers - and still snapshots - how it was originally created.
        let resume = request.agent_resume.take();
        let mut agent_resume = resume.as_ref().map(|resume| PaneResume {
            label: resume.label.clone(),
            conversation: resume.conversation.clone(),
            attach: resume.attach.clone(),
            attached: false,
            started: Instant::now(),
            handle: resume.handle.clone(),
        });
        let program = request.program_resume.take();
        let mut resumed_program = program.as_ref().map(|program| program.label.clone());
        let mut spawned = start(build_config(
            resume
                .as_ref()
                .map(|resume| &resume.launch)
                .or(program.as_ref().map(|program| &program.launch))
                .or(request.launch.as_ref()),
        ));
        if let (Err(error), Some(program)) = (&spawned, program.as_ref()) {
            // The command is gone or moved since it was reported. The pane comes back as a shell
            // with the failure above it, as a failed agent resume does, and for the same reason:
            // starting what the pane was created to run could open a fresh conversation in place of
            // the one the command would have resumed. The record is not tried again.
            let banner = format!(
                "\r\n\x1b[2m[rozi] {} resume failed · {error}\x1b[0m\r\n",
                program.label
            );
            screen.process_bytes(banner.as_bytes());
            resumed_program = None;
            spawned = start(build_config(None));
            if spawned.is_ok() {
                request.launch = None;
            }
        }
        if let (Err(error), Some(resume)) = (&spawned, resume.as_ref()) {
            // A resume command that cannot start at all is the ordinary shape of an outdated
            // snapshot: the agent was renamed, uninstalled, or moved since it was written. The
            // pane still has to come back as a working terminal with the failure above it. An
            // exited husk would read as a restore that silently did nothing, and falling back to
            // the pane's *launch* intent would open a fresh conversation in place of the one that
            // could not be reopened - the one outcome this must never produce.
            let banner = format!(
                "\r\n\x1b[2m[rozi] {} resume failed · {error}\x1b[0m\r\n",
                resume.label
            );
            screen.process_bytes(banner.as_bytes());
            agent_resume = None;
            spawned = start(build_config(None));
            // The pane is a shell now, and resurrection has to agree. Keeping the launch intent
            // would leave `claude` in the next snapshot with no conversation beside it, and the
            // restore after that would fall through to it and open a *fresh* conversation - the
            // same substitution this whole path exists to prevent, one server lifetime later.
            if spawned.is_ok() {
                request.launch = None;
            }
        }
        let event_watch = events::PaneEventWatch::new(
            screen.bell_count(),
            screen
                .title()
                .and_then(crate::pane::sanitize_terminal_title)
                .or_else(|| request.title.clone()),
        );
        match spawned {
            Ok(pty) => {
                let pid = pty.pid();
                screen.resize(rows.max(1), cols.max(1));
                // After any replayed history: what a restore fed this screen can never report.
                screen.set_program_resume_token(resume_token);
                let mut program_resume = program_resume::PaneProgramResume::default();
                if let (Some(_), Some(program), Some(pid)) = (&resumed_program, program, pid)
                    && let Some(member) = crate::platform::process::pane_member(pid, pid)
                {
                    program_resume.adopt(program.record, member);
                }
                self.insert_owned_pane(
                    owner,
                    id,
                    ServerPane {
                        launch_id,
                        launch_route,
                        scrollback,
                        generation,
                        title: request.title,
                        event_watch,
                        cwd: effective_cwd,
                        launch: request.launch,
                        agent_resume,
                        keep_open: request.keep_open,
                        command_completed: false,
                        palette: request.palette,
                        pty: Some(pty),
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
                        cols: cols.max(1),
                        rows: rows.max(1),
                        cell,
                        exited: None,
                        log: None,
                        shell: request.shell,
                        env: request.env,
                        runtime: protocol::PaneRuntimeState::default(),
                        program_status_sync: Default::default(),
                        command: Default::default(),
                        drag_and_drop: Default::default(),
                        agent: AgentScratch::default(),
                        program_on_path: None,
                        foreground_launch_cwd: None,
                        borrowed_program_name: None,
                        last_git_read: None,
                        runtime_marker,
                        program_resume,
                        resumed_program,
                    },
                );
                if owner.is_none() {
                    self.mark_dirty();
                }
                self.sync_pane_runtime(owner, id, generation);
                ServerMessage::SpawnResult {
                    pane_id: id,
                    local: wire_local(owner),
                    generation,
                    pid,
                    ok: true,
                    error: None,
                }
            }
            Err(err) => {
                if retain_on_failure {
                    self.insert_owned_pane(
                        owner,
                        id,
                        ServerPane {
                            launch_id,
                            launch_route: None,
                            scrollback,
                            generation,
                            title: request.title,
                            event_watch,
                            cwd: request.cwd,
                            launch: request.launch,
                            // Reached only when the interactive shell could not start either, so
                            // there is nothing left to hold the pane open for.
                            agent_resume: None,
                            keep_open: request.keep_open,
                            command_completed: false,
                            palette: request.palette,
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
                            cols: cols.max(1),
                            rows: rows.max(1),
                            cell,
                            exited: Some(127),
                            log: None,
                            shell: request.shell,
                            env: request.env,
                            runtime: protocol::PaneRuntimeState::default(),
                            program_status_sync: Default::default(),
                            command: Default::default(),
                            drag_and_drop: Default::default(),
                            agent: AgentScratch::default(),
                            program_on_path: None,
                            foreground_launch_cwd: None,
                            borrowed_program_name: None,
                            last_git_read: None,
                            runtime_marker: None,
                            program_resume: Default::default(),
                            resumed_program: None,
                        },
                    );
                }
                ServerMessage::SpawnResult {
                    pane_id: id,
                    local: wire_local(owner),
                    generation,
                    pid: None,
                    ok: false,
                    error: Some(err.to_string()),
                }
            }
        }
    }

    /// Queue a pane input in arrival order. Return whether the caller can
    /// answer now. Waiting for the PTY here would block the whole session.
    pub(super) fn submit_input(
        &mut self,
        owner: Option<ClientId>,
        pane_id: PaneId,
        generation: u64,
        bytes: &[u8],
        latency_sensitive: bool,
        reply: Option<InputReply>,
    ) -> std::result::Result<bool, control::ControlResponse> {
        if owner.is_none() && self.queue_behind_held_submit(pane_id, generation, bytes, reply)? {
            return Ok(false);
        }
        let agents = self.settings.agents.clone();
        let events = Arc::clone(&self.events);
        let Some(pane) = self
            .pane_mut(owner, pane_id)
            .filter(|pane| pane.generation == generation)
        else {
            return Err(control::ControlResponse::error_with(
                control::ControlErrorCode::PaneNotFound,
                format!("pane {pane_id} not found"),
            ));
        };
        let Some(pty) = pane.pty.as_ref().filter(|_| pane.exited.is_none()) else {
            return Err(control::ControlResponse::error_with(
                control::ControlErrorCode::PaneNotRunning,
                format!("pane {pane_id} PTY is not running"),
            ));
        };
        if latency_sensitive {
            pane.graphics_pacer.input(Instant::now());
            if !pane.graphics_pacer.transport_held() {
                pty.apply_policy(super::graphics_pacer::ReadPolicy::Open);
            }
        }
        let inline = pty
            .write_with(bytes, move |result| {
                let Some(reply) = reply else { return };
                if matches!(reply, InputReply::Typing(_))
                    && result
                        .as_ref()
                        .err()
                        .is_none_or(|error| error.kind() == io::ErrorKind::ConnectionAborted)
                {
                    return;
                }
                // A completion adds no payload. Even a full output queue accepts it.
                let _ = events.try_push(
                    ServerEvent::InputWritten {
                        owner,
                        pane_id,
                        generation,
                        reply,
                        result,
                    },
                    0,
                );
            })
            .map_err(|error| Self::write_error(pane_id, error))?;
        super::runtime::note_pane_input(pane, &agents, bytes);
        Ok(inline)
    }

    fn write_error(pane_id: PaneId, error: io::Error) -> control::ControlResponse {
        let code = if error.kind() == io::ErrorKind::WouldBlock {
            control::ControlErrorCode::Conflict
        } else {
            control::ControlErrorCode::PaneNotRunning
        };
        control::ControlResponse::error_with(
            code,
            format!("pane {pane_id} PTY write failed: {error}"),
        )
    }

    pub(super) fn finish_input(
        &mut self,
        owner: Option<ClientId>,
        pane_id: PaneId,
        generation: u64,
        reply: InputReply,
        error: Option<control::ControlResponse>,
    ) {
        let key = PresentationKey {
            pane_id,
            generation,
            local: owner.is_some(),
        };
        match reply {
            InputReply::Headless(client) => {
                if let Some(reply) = self.input_replies.remove(&client) {
                    if let Some(error) = error {
                        self.capture_waits.remove(&client);
                        self.answer_held(client, &reply, error);
                    } else if let Some(wait) = self.capture_waits.get_mut(&client) {
                        wait.confirm_delivery();
                    } else {
                        self.answer_held(client, &reply, control::ControlResponse::empty());
                    }
                }
            }
            InputReply::Marked { client, token } => {
                let message = error.map_or(ServerMessage::InputMarked { token }, Self::input_error);
                self.finish_mark(client, key, reply, message);
            }
            InputReply::Mouse {
                client,
                request_id,
                mark,
            } => {
                let message = ServerMessage::SendMouseResult {
                    request_id,
                    response: error.unwrap_or_else(control::ControlResponse::empty),
                };
                if mark {
                    self.finish_mark(client, key, reply, message);
                } else {
                    self.enqueue(client, Target::Sender, message);
                }
            }
            InputReply::Typing(client) => {
                if let Some(response) = error {
                    self.enqueue(client, Target::Sender, Self::input_error(response));
                }
            }
            InputReply::Prompt => self.finish_prompt_paste(pane_id, generation, error),
        }
    }

    pub(super) fn input_error(response: control::ControlResponse) -> ServerMessage {
        ServerMessage::Error {
            code: "conflict".into(),
            message: response.error.unwrap_or_default(),
            peer: None,
        }
    }

    fn finish_mark(
        &mut self,
        client: ClientId,
        key: PresentationKey,
        reply: InputReply,
        message: ServerMessage,
    ) {
        let cap = self.max_backlog;
        let Some(conn) = self.client_mut(client) else {
            return;
        };
        let Some(queue) = conn.input_marks.get_mut(&key) else {
            return;
        };
        let Some(mark) = queue
            .iter_mut()
            .find(|mark| mark.reply == reply && mark.ready.is_none())
        else {
            return;
        };
        mark.ready = encode_control(&message);
        while let Some(mark) = conn
            .input_marks
            .get_mut(&key)
            .and_then(|queue| queue.pop_front_if(|m| m.ready.is_some()))
        {
            conn.marked_bytes -= size_of::<InputMark>();
            if conn.push_delta_inner(mark.ready.unwrap(), SeedDelta::Control, cap, None)
                == ClientFrameResult::Overflow
            {
                self.remove_client(client);
                return;
            }
            for frame in mark.frames {
                conn.marked_bytes -= frame.bytes.len();
                if conn.push_after_mark(frame.bytes, frame.delta, cap, frame.replacement)
                    == ClientFrameResult::Overflow
                {
                    self.remove_client(client);
                    return;
                }
            }
        }
        if conn.input_marks[&key].is_empty() {
            conn.input_marks.remove(&key);
        }
    }

    /// Deliver parser effects for a PTY read or a synchronized frame released at attach
    /// timeout. In the latter case the screen has the recorded bytes already.
    pub(super) fn finish_pane_output(
        &mut self,
        owner: Option<ClientId>,
        id: PaneId,
        generation: u64,
        bytes: &[u8],
        logging_error: Option<String>,
    ) {
        let Some(pane) = self.pane_mut(owner, id) else {
            return;
        };
        let semantic_events = pane.screen_without_change().drain_semantic_events();
        pane.command.observe(&semantic_events);
        // Clipboard policy belongs to each attached client. The server parser exists
        // for replay/runtime metadata, so never retain or apply its duplicate events.
        pane.screen_without_change().drain_clipboard_events();
        let responses = pane.screen_without_change().drain_responses();
        if let Some(pty) = &pane.pty {
            for response in responses {
                let _ = pty.write(&response);
            }
        }
        let bell_rang = owner.is_none() && pane.watch_output();
        if owner.is_none() {
            self.mark_dirty();
        }
        self.send_parsed_output(owner, id, generation, bytes);
        if bell_rang {
            self.record_session_event(events::EventKind::Bell, vec![("pane", id.to_string())]);
        }
        if let Some(error) = logging_error {
            self.send_outbound(
                owner,
                &ServerOutbound::control(ServerMessage::PaneLoggingChanged {
                    pane_id: id,
                    local: wire_local(owner),
                    generation,
                    enabled: false,
                    path: None,
                    error: Some(error),
                }),
            );
        }
        self.sync_program_status(owner, id, generation, false);
        self.apply_program_resume_reports(owner, id, generation);
        self.route_drag_and_drop(owner, id, generation);
        let registration_changed = self.pane(owner, id).is_some_and(|pane| {
            protocol::PaneDragAndDrop::from(pane.screen().drag_and_drop_registration())
                != pane.runtime.drag_and_drop
        });
        if !semantic_events.is_empty() || registration_changed {
            self.sync_pane_runtime(owner, id, generation);
        }
    }

    pub(super) fn handle_event(&mut self, event: ServerEvent) -> Option<ServerOutbound> {
        match event {
            ServerEvent::InputWritten {
                owner,
                pane_id,
                generation,
                reply,
                result,
            } => {
                let error = result.err().map(|error| Self::write_error(pane_id, error));
                self.finish_input(owner, pane_id, generation, reply, error);
                None
            }
            ServerEvent::DirectoryListing {
                client_id,
                path,
                show_hidden: _,
                entries,
                error,
            } => {
                let key = BrowseRequestKey::Directory {
                    client_id,
                    path: path.clone(),
                };
                let state = self.browse_in_flight.remove(&key);
                if self.client_attached(client_id) {
                    if let Some(request) = state.and_then(|state| state.rerun) {
                        self.browse_in_flight.insert(
                            key,
                            BrowseState {
                                request,
                                rerun: None,
                                submitted: false,
                            },
                        );
                    } else {
                        self.enqueue_browse_response(
                            client_id,
                            ServerMessage::DirectoryListing {
                                path,
                                entries,
                                error,
                            },
                        );
                    }
                }
                self.retry_browse_requests();
                None
            }
            ServerEvent::ChangeListing {
                client_id,
                root,
                changes,
                error,
            } => {
                let key = BrowseRequestKey::Changes {
                    client_id,
                    root: root.clone(),
                };
                let state = self.browse_in_flight.remove(&key);
                if self.client_attached(client_id) {
                    if let Some(request) = state.and_then(|state| state.rerun) {
                        self.browse_in_flight.insert(
                            key,
                            BrowseState {
                                request,
                                rerun: None,
                                submitted: false,
                            },
                        );
                    } else {
                        self.enqueue_browse_response(
                            client_id,
                            ServerMessage::ChangeListing {
                                root,
                                changes,
                                error,
                            },
                        );
                    }
                }
                self.retry_browse_requests();
                None
            }
            ServerEvent::GitDiff {
                client_id,
                request_id,
                result,
            } => {
                let key = BrowseRequestKey::GitDiff {
                    client_id,
                    request_id,
                };
                if self.browse_in_flight.remove(&key).is_some() {
                    self.enqueue_browse_response(client_id, git_diff_reply(request_id, result));
                }
                self.retry_browse_requests();
                None
            }
            ServerEvent::MediaBarrier { client_id, message } => {
                if self.client_attached(client_id) {
                    self.process_client_control_now(client_id, *message);
                }
                self.release_media_barrier(client_id);
                None
            }
            ServerEvent::Pty(owner, id, generation, event) => {
                if owner.is_none() && matches!(&event, TerminalPtyEvent::Output(_)) {
                    self.note_history_output(id, generation);
                }
                let prepared = self.media.take_ready((owner, id, generation));
                let pane = self.pane_mut(owner, id)?;
                if pane.generation != generation {
                    return None;
                }
                match event {
                    TerminalPtyEvent::Output(bytes) => {
                        let logging_error =
                            pane.log.as_mut().and_then(|log| log.write(&bytes).err());
                        if logging_error.is_some() {
                            pane.log = None;
                        }
                        if let Some(prepared) = prepared {
                            if pane
                                .screen_mut()
                                .process_prepared_media_input(prepared)
                                .is_err()
                            {
                                self.media.discard_completed((owner, id, generation));
                                return None;
                            }
                        } else {
                            pane.screen_mut().process_bytes(&bytes);
                        }
                        self.finish_pane_output(owner, id, generation, &bytes, logging_error);
                        None
                    }
                    TerminalPtyEvent::Exited(code) => {
                        pane.screen_without_change()
                            .flush_output_transaction_boundary();
                        pane.output_coalesce_epoch = pane.output_coalesce_epoch.saturating_add(1);
                        pane.screen_without_change().program_status_process_exited();
                        pane.command.finish(Some(code));
                        Self::forget_pane_drag_and_drop(pane);
                        pane.pty = None;
                        pane.launch_route = None;
                        pane.pty_resize_pending = false;
                        // A launch intent is what divides this from the client's
                        // `[pane] hold_on_exit`: a pane launched with a command is held here, as a
                        // live shell with the command's output above it, while a plain shell pane
                        // has nothing to hold open and falls through to the client, which decides
                        // whether to retain the exited husk. The two never both apply.
                        //
                        // A pane relaunched into a native agent conversation is held whatever its
                        // own setting says: a resume that failed must leave its error on screen
                        // above a usable shell, not close the pane as though the restore had
                        // nothing to do.
                        let keep_open = !pane.command_completed
                            && (pane.agent_resume.is_some()
                                || pane.resumed_program.is_some()
                                || (pane.keep_open && pane.launch.is_some()));
                        if !keep_open {
                            if owner.is_none() {
                                self.retire_session_publishers(id);
                            }
                            if let Some(pane) = self.pane_mut(owner, id) {
                                pane.exited = Some(code);
                            }
                        }
                        self.send_outbound(
                            owner,
                            &ServerOutbound::PaneOutput {
                                media: Vec::new(),
                                metadata: protocol::OutputMetadata::default(),
                                pane_id: id,
                                local: wire_local(owner),
                                generation,
                                bytes: Vec::new(),
                            },
                        );
                        self.sync_program_status(owner, id, generation, true);
                        if keep_open {
                            let outbound = if id == crate::pane::id::POPUP_PANE_ID {
                                self.retain_completed_popup(owner, id, generation, code)
                            } else {
                                self.replace_with_keep_open_shell(owner, id, generation, code)
                            };
                            if let (Some(owner), Some(outbound)) = (owner, outbound.as_ref()) {
                                self.send_outbound(Some(owner), outbound);
                                return None;
                            }
                            return outbound;
                        }
                        if owner.is_none() {
                            self.mark_dirty();
                        }
                        self.sync_pane_runtime(owner, id, generation);
                        // After the sync: an exit is the last thing said about a pane, and what the
                        // sync finds changed went with it.
                        if owner.is_none() {
                            self.record_pane_exited(id, code);
                        }
                        self.resolve_agent_waits();
                        let outbound = ServerOutbound::control(ServerMessage::Exited {
                            pane_id: id,
                            local: wire_local(owner),
                            generation,
                            code,
                        });
                        if let Some(owner) = owner {
                            self.enqueue_outbound(owner, &outbound);
                            None
                        } else {
                            Some(outbound)
                        }
                    }
                    TerminalPtyEvent::Error(message) => {
                        let outbound = ServerOutbound::control(ServerMessage::SpawnResult {
                            pane_id: id,
                            local: wire_local(owner),
                            generation,
                            pid: None,
                            ok: false,
                            error: Some(message.to_string()),
                        });
                        if let Some(owner) = owner {
                            self.enqueue_outbound(owner, &outbound);
                            None
                        } else {
                            Some(outbound)
                        }
                    }
                }
            }
        }
    }

    /// Preserve a popup's final screen after its command exits without turning the transient
    /// result into an interactive shell.
    fn retain_completed_popup(
        &mut self,
        owner: Option<ClientId>,
        id: PaneId,
        generation: u64,
        code: i32,
    ) -> Option<ServerOutbound> {
        let outcome = if code == 0 {
            "done".to_string()
        } else {
            format!("exit {code}")
        };
        let banner = format!("\r\n\x1b[2m[{outcome}]  Enter/Esc/Space: close\x1b[0m\r\n");
        let bytes = banner.into_bytes();
        let pane = self.pane_mut(owner, id)?;
        pane.screen_mut().process_bytes(&bytes);
        if let Some(log) = pane.log.as_mut() {
            let _ = log.write(&bytes);
        }
        pane.exited = Some(code);

        if owner.is_none() {
            self.mark_dirty();
        }
        self.sync_pane_runtime(owner, id, generation);
        self.resolve_agent_waits();
        self.send_outbound(
            owner,
            &ServerOutbound::PaneOutput {
                media: Vec::new(),
                metadata: protocol::OutputMetadata::default(),
                pane_id: id,
                local: wire_local(owner),
                generation,
                bytes,
            },
        );
        Some(ServerOutbound::control(ServerMessage::Exited {
            pane_id: id,
            local: wire_local(owner),
            generation,
            code,
        }))
    }

    /// A `keep_open` pane's command has exited: report its status into the pane's own output, then
    /// replace the dead PTY with the interactive shell so the pane stays usable (cross-platform plan
    /// Phase 4, "server-driven PTY replacement").
    ///
    /// Doing this server-side, rather than by appending `; exec <shell>` to the command line, is
    /// what makes three things true at once:
    ///
    /// - The exit status is *observed* here, so it can be shown. A shell that `exec`s over itself
    ///   has already discarded it.
    /// - **Scrollback survives.** The pane id and generation are unchanged and the `TerminalScreen`
    ///   is never recreated, so every client simply keeps appending to the buffer it already has -
    ///   the command's output is still there above the new shell's first prompt. The replacement is
    ///   invisible to a client; it just sees more bytes on the same pane.
    /// - It is shell-agnostic, and so works on Windows, where neither `exec` nor `;` means anything.
    ///
    /// If the replacement shell cannot be spawned, the pane exits for real with the command's
    /// status - the same outcome as a pane that was never `keep_open`.
    fn replace_with_keep_open_shell(
        &mut self,
        owner: Option<ClientId>,
        id: PaneId,
        generation: u64,
        code: i32,
    ) -> Option<ServerOutbound> {
        // Taken, not read: the resume attempt is over either way, and the pane below is an ordinary
        // shell from here on.
        let resume = self
            .pane_mut(owner, id)
            .and_then(|pane| pane.agent_resume.take());
        // The same for a command a program reported, which a restore ran in place of the launch.
        let resumed_program = self
            .pane_mut(owner, id)
            .and_then(|pane| pane.resumed_program.take());
        // A resume the agent refused within moments is the ordinary shape of a conversation that
        // is still running elsewhere, and the agent names the command that reaches it.
        let attach = resume
            .as_ref()
            .filter(|resume| code != 0 && resume.started.elapsed() <= ATTACH_FALLBACK_WINDOW)
            .and_then(|resume| resume.attach.clone())
            .and_then(|argv| crate::pane::launch::PaneLaunch::direct(argv).ok());
        // Dim, bracketed, and prefixed so it cannot be mistaken for output of the command itself.
        // A failed native resume says so plainly rather than reading as a command that happened to
        // exit, because the pane it leaves behind looks like a restore that quietly did nothing.
        let banner = match &resume {
            Some(resume) if attach.is_some() => format!(
                "\r\n\x1b[2m[rozi] {} is still running · attaching\x1b[0m\r\n",
                resume.label
            ),
            Some(resume) if code != 0 => format!(
                "\r\n\x1b[2m[rozi] {} resume failed · exited {code}\x1b[0m\r\n",
                resume.label
            ),
            None if code != 0 && resumed_program.is_some() => format!(
                "\r\n\x1b[2m[rozi] {} resume failed · exited {code}\x1b[0m\r\n",
                resumed_program.as_deref().unwrap_or_default()
            ),
            _ => format!("\r\n\x1b[2m[rozi] command exited with status {code}\x1b[0m\r\n"),
        };
        let pane = self.pane_mut(owner, id)?;
        let mut bytes = shell_mode_recovery(pane.screen());
        bytes.extend_from_slice(banner.as_bytes());

        pane.screen_mut().process_bytes(&bytes);
        if let Some(log) = pane.log.as_mut() {
            let _ = log.write(&bytes);
        }

        // `spawnable_cwd` prefers the pane's live tracked cwd (where the command actually left it)
        // over its launch directory, and never returns a remote one.
        let cwd = pane.spawnable_cwd();
        let (cols, rows) = (pane.cols, pane.rows);
        let cwd = cwd.filter(|cwd| Path::new(cwd).is_dir());
        let (shell, mut env, cell) = (pane.shell.clone(), pane.env.clone(), pane.cell);
        let (launch_id, launch_route) = launch_id::stamp(
            &mut env,
            owner.is_none().then_some(&self.instance_id),
            id,
            generation,
        );
        let login_shell = self.settings.login_shell;
        let events = Arc::clone(&self.events);
        let runtime_marker = crate::platform::process::new_pane_marker();
        let resume_token = self
            .offers_program_resume(owner)
            .then(|| tui_lipan::program_resume::ProgramResumeToken::generate().ok())
            .flatten();
        let start = |launch: Option<&crate::pane::launch::PaneLaunch>| {
            let mut config = pty_config(launch, &shell, &[], login_shell)
                .size(cols.max(1), rows.max(1))
                .cell_size(cell);
            if let Some(token) = &resume_token {
                config = config.program_resume_token(token);
            }
            if let Some(cwd) = cwd.clone() {
                config = config.cwd(cwd);
            }
            for (key, value) in &env {
                config = config.env(key.clone(), value.clone());
            }
            let config = with_runtime_marker(config, runtime_marker.as_deref());
            let events = Arc::clone(&events);
            ServerPty::spawn(config, events, owner, id, generation)
        };
        let attached = match attach.as_ref().map(|launch| start(Some(launch))) {
            Some(Ok(pty)) => Some(pty),
            Some(Err(error)) => {
                // The banner above promised an attach, so the shell that replaces it has to say
                // why that did not happen.
                let label = resume
                    .as_ref()
                    .map_or("agent", |resume| resume.label.as_str());
                let notice = format!("\x1b[2m[rozi] {label} attach failed · {error}\x1b[0m\r\n");
                bytes.extend_from_slice(notice.as_bytes());
                let pane = self.pane_mut(owner, id)?;
                pane.screen_mut().process_bytes(notice.as_bytes());
                if let Some(log) = pane.log.as_mut() {
                    let _ = log.write(notice.as_bytes());
                }
                None
            }
            None => None,
        };
        let attaching = attached.is_some();
        let spawned = match attached {
            Some(pty) => Ok(pty),
            None => start(None),
        };

        let pane = self.pane_mut(owner, id)?;
        if spawned.is_ok() {
            pane.launch_id = launch_id;
            pane.launch_route = launch_route;
            pane.env = env;
            pane.screen_without_change()
                .set_program_resume_token(resume_token);
            // What the old process tree reported, and its probation, went with it. A record kept
            // through its exit grace would otherwise let a snapshot taken now retry a command that
            // just failed.
            pane.program_resume = Default::default();
        }
        match spawned {
            Ok(pty) if attaching => {
                // The conversation, not a shell: it keeps the identity and the retained session,
                // and the pane stays held so a failed attach is named like a failed resume.
                pane.pty = Some(pty);
                pane.pty_resize_pending = false;
                pane.exited = None;
                pane.runtime_marker = runtime_marker;
                pane.agent_resume = resume.map(|resume| PaneResume {
                    attach: None,
                    attached: true,
                    started: Instant::now(),
                    ..resume
                });
            }
            Ok(pty) => {
                pane.pty = Some(pty);
                pane.pty_resize_pending = false;
                pane.command_completed = true;
                pane.exited = None;
                pane.runtime_marker = runtime_marker;
                // The pane id and generation survive this swap, so nothing else clears what was
                // learned about the command that just exited. A held agent state, a cached
                // detection fingerprint, or a stale `detected_agent` would otherwise be attributed
                // to the shell now sitting in its place - which is a different program.
                pane.agent.clear_runtime_identity();
                pane.agent.reset_detection();
                pane.agent.retained_resume = None;
                pane.runtime.detected_agent = None;
                if let Some(integration) = pane.runtime.integration.take()
                    && !super::runtime::is_program_report(&integration)
                {
                    pane.agent.retire_integration(integration.integration);
                }
                pane.agent.clear_row_reports();
                pane.runtime.work_started_at = None;
                // A resume that started and then failed leaves the same pane a resume that never
                // started does: a shell. Its launch intent has to go with it, or the next snapshot
                // records the agent with no conversation beside it and the restore after that
                // opens a fresh one. A command that merely exited keeps its intent, which is the
                // ordinary keep-open contract - only a *failed conversation resume* is special.
                //
                // An attach that ended in this shell counts however it ended: it exits 0 when
                // the user detaches from a conversation that carries on elsewhere, and it may
                // never have spawned at all. Neither leaves a launch that may stand in for it.
                if resume
                    .as_ref()
                    .is_some_and(|resume| resume.attached || code != 0)
                    || (resumed_program.is_some() && code != 0)
                {
                    pane.launch = None;
                }
            }
            Err(_) => pane.exited = Some(code),
        }
        let died = pane.exited;
        if died.is_none() {
            // The screen survives, but a link to the old command must stop accepting input.
            pane.runtime.link_launch = None;
        }

        if owner.is_none() {
            self.mark_dirty();
        }
        self.sync_pane_runtime(owner, id, generation);
        if died.is_some() {
            if owner.is_none() {
                self.record_pane_exited(id, code);
            }
            self.send_outbound(
                owner,
                &ServerOutbound::PaneOutput {
                    media: Vec::new(),
                    metadata: protocol::OutputMetadata::default(),
                    pane_id: id,
                    local: wire_local(owner),
                    generation,
                    bytes,
                },
            );
            return Some(ServerOutbound::control(ServerMessage::Exited {
                pane_id: id,
                local: wire_local(owner),
                generation,
                code,
            }));
        }
        Some(ServerOutbound::PaneOutput {
            media: Vec::new(),
            metadata: protocol::OutputMetadata::default(),
            pane_id: id,
            local: wire_local(owner),
            generation,
            bytes,
        })
    }

    pub(super) fn live_pane_mut(
        &mut self,
        owner: Option<ClientId>,
        id: PaneId,
        generation: u64,
    ) -> Option<&mut ServerPane> {
        self.pane_mut(owner, id)
            .filter(|pane| pane.generation == generation && pane.exited.is_none())
    }

    /// How this session's panes take out-of-band graphics from their children.
    ///
    /// A frame named in a file costs a hundred bytes on the wire instead of a compressed and
    /// base64-ed copy of every pixel. While every attached client shares this machine's
    /// filesystem, reusable file names are forwarded and each client opens the file itself.
    /// Consuming sources (`t=t`, `t=s`) are acquired once here into an immutable snapshot the
    /// server owns, and clients are sent that snapshot's name instead. Clients and later replays
    /// therefore never reopen a source the server has already removed; replays carry pixels.
    ///
    /// A client attached over SSH cannot open a path on this machine. The server then reads the
    /// file itself and forwards the pixels inline, so a child that chose files before that client
    /// arrived keeps drawing for everyone.
    ///
    /// Inline relay sends a replaced image as edits of what changed only while every attached
    /// client can apply them. Pane output is encoded once for all clients, so one older client
    /// returns everyone to whole frames.
    pub(super) fn image_media(&self) -> ImageMedia {
        let mut attached = self.clients.iter().filter(|client| client.attached);
        let reachable = attached.clone().all(|client| client.shares_filesystem);
        let edits = attached.all(|client| {
            client
                .capabilities
                .supports(protocol::Capability::GraphicsRootFrameEdits)
        });
        ImageMedia {
            policy: GraphicsMediaPolicy::default(),
            relay: match (reachable, edits) {
                (true, _) => tui_lipan::GraphicsRelayPolicy::NamedAsFiles,
                (false, true) => tui_lipan::GraphicsRelayPolicy::AllWithEdits,
                (false, false) => tui_lipan::GraphicsRelayPolicy::All,
            },
        }
    }

    /// Re-answer the capability question for every live pane after the set of clients changed.
    pub(super) fn sync_image_media_policy(&mut self) {
        let media = self.image_media();
        for pane in self.panes.values_mut() {
            media.apply(pane.screen_without_change());
        }
        for pane in self.local_panes.values_mut() {
            media.apply(pane.screen_without_change());
        }
    }

    pub(super) fn pane_mut(
        &mut self,
        owner: Option<ClientId>,
        id: PaneId,
    ) -> Option<&mut ServerPane> {
        match owner {
            Some(owner) => self.local_panes.get_mut(&(owner, id)),
            None => self.panes.get_mut(&id),
        }
    }

    pub(super) fn pane(&self, owner: Option<ClientId>, id: PaneId) -> Option<&ServerPane> {
        match owner {
            Some(owner) => self.local_panes.get(&(owner, id)),
            None => self.panes.get(&id),
        }
    }

    fn remove_owned_pane(&mut self, owner: Option<ClientId>, id: PaneId) -> Option<ServerPane> {
        match owner {
            Some(owner) => self.local_panes.remove(&(owner, id)),
            None => self.panes.remove(&id),
        }
    }

    pub(super) fn insert_owned_pane(
        &mut self,
        owner: Option<ClientId>,
        id: PaneId,
        pane: ServerPane,
    ) {
        match owner {
            Some(owner) => {
                self.local_panes.insert((owner, id), pane);
            }
            None => {
                self.recent_pane_exits.forget_replaced(id, pane.generation);
                self.panes.insert(id, pane);
            }
        }
    }

    pub(super) fn send_outbound(&mut self, owner: Option<ClientId>, outbound: &ServerOutbound) {
        if let ServerOutbound::PaneOutput {
            pane_id,
            generation,
            metadata,
            bytes,
            ..
        } = outbound
            && metadata.sequence == 0
        {
            self.send_parsed_output(owner, *pane_id, *generation, bytes);
            return;
        }
        if let Some(owner) = owner {
            self.enqueue_outbound(owner, outbound);
        } else {
            self.broadcast_outbound(outbound);
        }
    }

    pub(super) fn pane_metadata_message(
        &self,
        owner: Option<ClientId>,
        id: PaneId,
    ) -> Option<ServerMessage> {
        let pane = self.pane(owner, id)?;
        Some(ServerMessage::PaneMetadata {
            local: wire_local(owner),
            meta: self.pane_metadata(owner, id)?,
            cell_width: pane.cell.width,
            cell_height: pane.cell.height,
        })
    }

    pub(super) fn pane_meta(&self) -> Vec<PaneMeta> {
        self.panes
            .keys()
            .filter_map(|id| self.pane_metadata(None, *id))
            .collect()
    }

    pub(super) fn pane_metadata(&self, owner: Option<ClientId>, id: PaneId) -> Option<PaneMeta> {
        let pane = self.pane(owner, id)?;
        Some(PaneMeta {
            pane_id: id,
            generation: pane.generation,
            scrollback: pane.scrollback,
            agents: self.agent_records(owner, id),
            cols: pane.cols,
            rows: pane.rows,
            fit: pane.wire_fit(),
            pid: pane.pty.as_ref().and_then(ServerPty::pid),
            title: pane.effective_title(),
            program_title: pane.program_title(),
            original_user: Some(crate::platform::user::current_user_label()),
            exited: pane.exited,
            logging: pane.log.is_some(),
            runtime: pane.runtime.clone(),
        })
    }

    pub(super) fn set_pane_logging(
        &mut self,
        owner: Option<ClientId>,
        id: PaneId,
        generation: u64,
        enabled: bool,
    ) -> ServerMessage {
        let local = wire_local(owner);
        let session_name = self.session_name.clone();
        let settings = self.settings.clone();
        let Some(pane) = self
            .pane_mut(owner, id)
            .filter(|pane| pane.generation == generation)
        else {
            return ServerMessage::PaneLoggingChanged {
                pane_id: id,
                local,
                generation,
                enabled: false,
                path: None,
                error: Some("pane not found".to_string()),
            };
        };
        if !enabled {
            pane.log = None;
            return ServerMessage::PaneLoggingChanged {
                pane_id: id,
                local,
                generation,
                enabled: false,
                path: None,
                error: None,
            };
        }
        let (cols, rows) = (pane.cols, pane.rows);
        let header = LogHeader {
            session: &session_name,
            pane_id: id,
            generation,
            cols,
            rows,
        };
        let limit = settings.log_max_bytes;
        let result = session_log_dir(&settings, &session_name)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "state directory unavailable"))
            .and_then(|(root, dir)| {
                crate::platform::fs_security::ensure_private_dir(&root)?;
                crate::platform::fs_security::ensure_private_dir(&dir)?;
                let path = dir.join(format!("{id}-{generation}.log"));
                PaneLog::open(&path, limit, &header)
            });
        match result {
            Ok(log) => {
                let path = log.path().to_string_lossy().into_owned();
                pane.log = Some(log);
                ServerMessage::PaneLoggingChanged {
                    pane_id: id,
                    local,
                    generation,
                    enabled: true,
                    path: Some(path),
                    error: None,
                }
            }
            Err(error) => ServerMessage::PaneLoggingChanged {
                pane_id: id,
                local,
                generation,
                enabled: false,
                path: None,
                error: Some(error.to_string()),
            },
        }
    }

    /// Delete an ephemeral session's log directory as the server exits.
    ///
    /// An `eph-*` session is disposable by definition, so the logs it wrote are too - and unlike a
    /// named session there is no later attach that could want them. Without this they accumulate
    /// one orphaned directory per rozi run, forever, holding whatever those panes printed.
    /// Named sessions are left alone: their logs are the point.
    pub(super) fn discard_ephemeral_logs(&mut self) {
        if !crate::session::naming::is_ephemeral_session_name(&self.session_name) {
            return;
        }
        // Close every handle first: Windows refuses to delete a file that is still open.
        for pane in self.panes.values_mut() {
            pane.log = None;
        }
        let Some((_, dir)) = session_log_dir(&self.settings, &self.session_name) else {
            return;
        };
        if let Err(error) = fs::remove_dir_all(&dir)
            && error.kind() != io::ErrorKind::NotFound
        {
            eprintln!("rozi: could not remove session log directory: {error}");
        }
    }
}

/// Replay a dead process's retained screen as history, then leave a clean cursor and input mode for
/// the replacement process.
///
/// A replay deliberately preserves alternate-screen state and every input mode for a live process.
/// Resurrection is different: the process that owned those modes is gone. If it died on the
/// alternate screen, copy that visible grid into the primary screen as styled transcript text before
/// placing the replacement on a fresh row beneath it. The old UI remains readable without
/// masquerading as the still-running foreground application.
pub(super) fn recover_restored_screen(screen: &mut TerminalScreen, seed: &[u8]) {
    screen.process_bytes(seed);
    let restored_view = screen.render_snapshot().text.clone();
    let restored_frame = screen.capture_frame();

    let recovery = shell_mode_recovery(screen);
    screen.process_bytes(&recovery);
    // Equal text can still hide different colors or modifiers on the alternate screen.
    // Compare cells only: recovery deliberately changes cursor and input modes.
    if restored_frame.cells != screen.capture_frame().cells {
        append_styled_transcript(screen, &restored_view, &restored_frame.to_ansi_text());
    }

    place_replacement_cursor(screen);
    screen.drain_responses();
    screen.drain_clipboard_events();
}

/// Bytes that return a pane to plain shell modes after its program ended.
fn shell_mode_recovery(screen: &TerminalScreen) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(LEAVE_ALTERNATE_SCREEN.len() + SHELL_MODE_RECOVERY.len());
    if screen.is_alternate_screen() {
        bytes.extend_from_slice(LEAVE_ALTERNATE_SCREEN);
    }
    bytes.extend_from_slice(SHELL_MODE_RECOVERY);
    bytes
}

fn append_styled_transcript(screen: &mut TerminalScreen, text: &str, ansi: &str) {
    let lines: Vec<_> = text.lines().collect();
    let Some(last) = lines.iter().rposition(|line| !line.trim().is_empty()) else {
        return;
    };

    screen.process_bytes(b"\x1b[999;1H\r\n");
    // The capture emits only cell text and SGR, so replaying it cannot restore the dead
    // application's input modes. Each row ends with an SGR reset for the replacement shell.
    for (index, line) in ansi.lines().take(last + 1).enumerate() {
        screen.process_bytes(line.as_bytes());
        if index != last {
            screen.process_bytes(b"\r\n");
        }
    }
}

fn place_replacement_cursor(screen: &mut TerminalScreen) {
    let text = screen.render_snapshot().text.clone();
    let lines: Vec<_> = text.split('\n').collect();
    let rows = lines.len().max(1);
    match lines.iter().rposition(|line| !line.trim().is_empty()) {
        Some(last) if last + 1 < rows => {
            screen.process_bytes(format!("\x1b[{};1H", last + 2).as_bytes());
        }
        Some(_) => {
            screen.process_bytes(format!("\x1b[{rows};1H\r\n").as_bytes());
        }
        None => {
            screen.process_bytes(b"\x1b[1;1H");
        }
    }
}

/// The log root and one session's directory beneath it, or `None` when no state directory can be
/// resolved at all. Takes the two fields it needs rather than `&self` so it stays callable while a
/// pane is mutably borrowed out of `self.panes`.
fn session_log_dir(settings: &ServerSettings, session_name: &str) -> Option<(PathBuf, PathBuf)> {
    let root = settings.log_dir.clone().or_else(default_log_dir)?;
    let dir = root.join(session_name);
    Some((root, dir))
}

fn default_log_dir() -> Option<PathBuf> {
    crate::platform::paths::state_dir_if_available(
        &crate::platform::paths::PlatformEnv::from_process(),
    )
    .map(|dir| dir.join("logs"))
}

/// Set [`protocol::SESSION_INSTANCE_ENV`] to this server for a shared pane, and blank for a local
/// one, replacing whatever the client sent. A local pane shares numeric ids with the shared
/// namespace, so naming this server beside its `ROZI_PANE` would point at someone else's pane.
fn stamp_session_instance(
    env: &mut Vec<(String, String)>,
    shared: Option<&protocol::SessionInstanceId>,
) {
    env.retain(|(key, _)| key != protocol::SESSION_INSTANCE_ENV);
    env.push((
        protocol::SESSION_INSTANCE_ENV.to_string(),
        shared.map(|id| id.as_str().to_string()).unwrap_or_default(),
    ));
}

/// The directory a pane's child actually starts in, set explicitly so it is *known* (and can be
/// reported) rather than inherited: the requested cwd when it exists, else the user's home, else the
/// server's own working directory.
///
/// A pane the client supplies no directory for — a `--remote` pane, whose local launch cwd is
/// meaningless on the server — otherwise has no cwd to display, since a remote pane has no shell
/// integration or process inspection to discover a live one (notably on Windows). Home is preferred
/// over `current_dir` because a detached Windows server can land on a working directory that
/// `current_dir` cannot even read.
fn effective_spawn_cwd(request_cwd: Option<&str>) -> Option<String> {
    request_cwd
        .filter(|cwd| Path::new(cwd).is_dir())
        .map(str::to_string)
        .or_else(crate::platform::paths::home_directory)
        .or_else(|| {
            std::env::current_dir()
                .ok()
                .map(|path| path.to_string_lossy().into_owned())
        })
}

#[cfg(test)]
mod tests {
    use super::effective_spawn_cwd;

    /// A directory-less spawn (a `--remote` pane) must still resolve *some* real directory so the
    /// pane reports where it started instead of showing no location — the bug this fixes on Windows.
    #[test]
    fn a_directoryless_spawn_still_resolves_a_cwd() {
        let resolved = effective_spawn_cwd(None).expect("home or current_dir resolves");
        assert!(
            std::path::Path::new(&resolved).is_dir(),
            "the fallback cwd must be a real directory, got {resolved:?}"
        );
    }

    #[test]
    fn a_valid_requested_cwd_is_used_verbatim() {
        let tmp = std::env::temp_dir();
        let tmp = tmp.to_string_lossy();
        assert_eq!(effective_spawn_cwd(Some(&tmp)), Some(tmp.into_owned()));
    }

    #[test]
    fn a_nonexistent_requested_cwd_falls_back_to_a_real_directory() {
        // A local launch path a different-OS server cannot use (e.g. a Linux path on Windows) must
        // not be passed through; it falls back to a directory that exists on the server.
        let resolved =
            effective_spawn_cwd(Some("/no/such/path/rozi-should-not-exist")).expect("fallback");
        assert!(std::path::Path::new(&resolved).is_dir());
        assert_ne!(resolved, "/no/such/path/rozi-should-not-exist");
    }
}

/// What a pane screen reads out of band, and whether its forwarded output carries the pixels
/// in place of the source's name. See [`SessionServer::image_media`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ImageMedia {
    pub(super) policy: GraphicsMediaPolicy,
    pub(super) relay: tui_lipan::GraphicsRelayPolicy,
}

impl ImageMedia {
    pub(super) fn apply(self, screen: &mut TerminalScreen) {
        screen.set_image_media_policy(self.policy);
        screen.set_image_relay_policy(self.relay);
    }
}

/// Mark a pane spawn with its runtime marker, after its own environment so nothing it carries
/// stands in for the marker.
fn with_runtime_marker(config: TerminalPtyConfig, marker: Option<&str>) -> TerminalPtyConfig {
    match marker {
        Some(marker) => config.env(crate::platform::process::PANE_RUNTIME_ID_ENV, marker),
        None => config,
    }
}
