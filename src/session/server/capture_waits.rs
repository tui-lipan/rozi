//! Pane waits on a session server: `capture-pane`, `send-text`, and `send-keys` holding their
//! reply until the pane's screen shows some text or settles.
//!
//! Like an agent wait, a pane wait is registered against the headless connection that asked for it
//! and answered from the pump, never by blocking it. Each iteration looks again at the panes whose
//! screen changed since the last look, then at every wait's clock.

use super::headless::{ReplyTo, session_control_unsupported};
use super::*;
use crate::control::{ControlCommand, ControlErrorCode, ControlResponse, PaneCapture};
use crate::pane::capture_wait::{ScreenWait, WaitEnd, WaitPlan, WaitReply, WaitStatus};

pub(super) struct PendingCaptureWait {
    pane_id: PaneId,
    generation: u64,
    /// The pane's `content_generation` when the wait last looked at its screen.
    seen: u64,
    screen: ScreenWait,
    plan: WaitPlan,
    reply: ReplyTo,
    delivery_deadline: Option<Instant>,
}

impl PendingCaptureWait {
    pub(super) fn confirm_delivery(&mut self) {
        self.delivery_deadline = None;
        self.screen.confirm_input(Instant::now());
    }
}

impl SessionServer {
    /// Keep a headless sender's connection open until its write completes.
    /// Take the baseline before draining output again. Echo can reach the
    /// server before the writer reports success, even on the child's last read.
    pub(super) fn register_send_or_wait(
        &mut self,
        client_id: ClientId,
        command: &ControlCommand,
        reply: ReplyTo,
    ) -> Option<ControlResponse> {
        let plan = match WaitPlan::for_command(command) {
            Ok(plan) => plan,
            Err(response) => return Some(response),
        };
        if let Some(reason) = session_control_unsupported(command) {
            return Some(ControlResponse::error_with(
                ControlErrorCode::Unsupported,
                reason,
            ));
        }
        let target = match command {
            ControlCommand::SendText { target, .. }
            | ControlCommand::SendKeys { target, .. }
            | ControlCommand::SendMouse { target, .. }
            | ControlCommand::CapturePane { target, .. } => *target,
            _ => unreachable!("only input and capture can wait on a pane"),
        };
        let pane_id = match self.session_target_pane(target) {
            Ok(id) => id,
            Err(response) => return Some(response),
        };
        let ack = InputReply::Headless(client_id);
        let sent = match command {
            ControlCommand::SendText { text, .. } => {
                self.write_human_input(pane_id, text.as_bytes(), Some(ack))
            }
            ControlCommand::SendKeys { keys, literal, .. } => self
                .session_key_bytes(pane_id, keys, *literal)
                .and_then(|bytes| self.write_human_input(pane_id, &bytes, Some(ack))),
            ControlCommand::SendMouse { action, .. } => self
                .ensure_headless_input_unlocked()
                .and_then(|()| self.deliver_mouse_checked(None, pane_id, None, action, ack)),
            _ => Ok(true),
        };
        let inline = match sent {
            Ok(inline) => inline,
            Err(response) => return Some(response),
        };
        if !inline {
            self.input_replies.insert(client_id, reply.clone());
        }
        let Some(plan) = plan else {
            return inline.then(ControlResponse::empty);
        };
        let Some(pane) = self.panes.get_mut(&pane_id) else {
            return Some(ControlResponse::error_with(
                ControlErrorCode::PaneNotFound,
                format!("pane {pane_id} not found"),
            ));
        };
        let now = Instant::now();
        let screen = ScreenWait::start(
            &plan.wait,
            pane.screen_without_change(),
            plan.after_input,
            now,
            now,
        );
        if inline && screen.status(now) == WaitStatus::Ready {
            return Some(self.capture_wait_response(pane_id, &plan, WaitEnd::Ready));
        }
        let (generation, seen) = (pane.generation, pane.content_generation);
        self.capture_waits.insert(
            client_id,
            PendingCaptureWait {
                pane_id,
                generation,
                seen,
                delivery_deadline: (!inline)
                    .then(|| now + Duration::from_millis(plan.wait.timeout_ms)),
                screen,
                plan,
                reply,
            },
        );
        None
    }

    /// When the earliest pane wait resolves or times out with no further change on screen.
    pub(super) fn capture_wait_deadline(&self) -> Option<Instant> {
        self.capture_waits
            .values()
            .map(|wait| {
                wait.delivery_deadline
                    .unwrap_or_else(|| wait.screen.next_check())
            })
            .min()
    }

    /// Look again at every pane wait: at the screens that changed, and at every clock.
    ///
    /// A pane whose program has exited is still looked at first, since its last output can be the
    /// very text the wait was for; only a wait that is still unsatisfied after that fails.
    pub(super) fn resolve_capture_waits(&mut self) {
        if self.capture_waits.is_empty() {
            return;
        }
        let now = Instant::now();
        let mut ended = Vec::new();
        for (&client_id, wait) in &mut self.capture_waits {
            let pane = self
                .panes
                .get_mut(&wait.pane_id)
                .filter(|pane| pane.generation == wait.generation);
            let Some(pane) = pane else {
                ended.push((client_id, WaitEnd::Closed));
                continue;
            };
            if pane.content_generation != wait.seen {
                wait.seen = pane.content_generation;
                wait.screen.observe(pane.screen_without_change(), now);
            }
            if let Some(deadline) = wait.delivery_deadline {
                if now >= deadline {
                    ended.push((client_id, WaitEnd::TimedOut));
                }
                continue;
            }
            match wait.screen.status(now) {
                WaitStatus::Ready => ended.push((client_id, WaitEnd::Ready)),
                WaitStatus::TimedOut => ended.push((client_id, WaitEnd::TimedOut)),
                WaitStatus::Pending if pane.exited.is_some() => {
                    ended.push((client_id, WaitEnd::Exited));
                }
                WaitStatus::Pending => {}
            }
        }
        for (client_id, end) in ended {
            let Some(wait) = self.capture_waits.remove(&client_id) else {
                continue;
            };
            self.input_replies.remove(&client_id);
            let response = self.capture_wait_response(wait.pane_id, &wait.plan, end);
            self.answer_held(client_id, &wait.reply, response);
        }
    }

    fn capture_wait_response(
        &mut self,
        pane_id: PaneId,
        plan: &WaitPlan,
        end: WaitEnd,
    ) -> ControlResponse {
        plan.reply.respond(pane_id, &plan.wait, end, |reply| {
            self.wait_capture(pane_id, reply)
        })
    }

    fn wait_capture(
        &mut self,
        pane_id: PaneId,
        reply: &WaitReply,
    ) -> std::result::Result<PaneCapture, ControlResponse> {
        let pane = self.panes.get_mut(&pane_id).ok_or_else(|| {
            ControlResponse::error_with(
                ControlErrorCode::PaneNotFound,
                format!("pane {pane_id} not found"),
            )
        })?;
        let content = crate::pane::capture_screen(
            pane.screen_without_change(),
            reply.scrollback.clone(),
            reply.render,
            reply.scale,
            reply.image_pixels,
        )?;
        Ok(PaneCapture {
            id: pane_id,
            title: pane.screen().title(),
            content,
        })
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::control::{CaptureContent, CaptureRender, ControlRequest, PaneWait};
    use crate::session::server::tests::{add_client, decode_outbox_controls, test_pane};

    fn server() -> SessionServer {
        let mut server = SessionServer::new_named("dev");
        server.panes.insert(3, test_pane(1));
        server
    }

    fn capture_wait(text: Option<&str>, settle_ms: Option<u64>, timeout_ms: u64) -> ControlRequest {
        ControlRequest {
            command: ControlCommand::CapturePane {
                target: Some(3),
                scrollback: None,
                render: CaptureRender::Text,
                scale: None,
                image_pixels: false,
                wait: Some(PaneWait {
                    text: text.map(str::to_string),
                    settle_ms,
                    timeout_ms,
                }),
            },
            source_pane: None,
            source_session: None,
            extension: None,
            caller_context: None,
            credential: None,
        }
    }

    fn ask(
        server: &mut SessionServer,
        client: ClientId,
        request: ControlRequest,
    ) -> Vec<ControlResponse> {
        server
            .handle_session_control(
                client,
                "dev".to_string(),
                PROTOCOL_VERSION,
                PROTOCOL_VERSION,
                None,
                request,
            )
            .into_iter()
            .filter_map(|(_, message)| match message {
                ServerMessage::SessionControlResult { response, .. } => Some(response),
                _ => None,
            })
            .collect()
    }

    /// The replies a resolved wait queued for `client`.
    fn answered(server: &SessionServer, client: ClientId) -> Vec<ControlResponse> {
        let conn = server
            .clients
            .iter()
            .find(|conn| conn.id == client)
            .unwrap();
        decode_outbox_controls(conn)
            .into_iter()
            .filter_map(|message| match message {
                ServerMessage::SessionControlResult { response, .. } => Some(response),
                _ => None,
            })
            .collect()
    }

    fn captured_text(response: &ControlResponse) -> String {
        let capture: PaneCapture =
            serde_json::from_value(response.data.clone().expect("a capture")).unwrap();
        match capture.content {
            CaptureContent::Text { text } => text,
            other => panic!("expected text, got {other:?}"),
        }
    }

    fn print(server: &mut SessionServer, bytes: &[u8]) {
        server
            .panes
            .get_mut(&3)
            .unwrap()
            .screen_mut()
            .process_bytes(bytes);
    }

    #[test]
    fn a_stalled_reader_does_not_hold_other_panes_or_acknowledge_a_partial_paste() {
        let dir = tempfile::tempdir().unwrap();
        let gate = dir.path().join("gate");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&gate)
                .status()
                .unwrap()
                .success()
        );
        let mut release = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&gate)
            .unwrap();
        let mut server = server();
        use crate::session::server::tests::{
            DecodedOutboxFrame, attach_client, clear_outboxes, decode_outbox_frames,
        };
        let (ui, _ui) = attach_client(&mut server);
        let (sender, _sender) = add_client(&mut server);
        let (observer, _observer) = add_client(&mut server);
        print(&mut server, b"ready");
        let pty = ServerPty::spawn(
            TerminalPtyConfig::new("/bin/sh").arg("-c")
                .arg(r#"stty raw -echo; printf R; read go < "$1"; IFS= read -r line; IFS= read -r gesture; test -n "$gesture" || exit 1; printf '%s:%s' "${#line}" "${line##*x}""#)
                .arg("reader").arg(gate.to_str().unwrap()),
            Arc::clone(&server.events), None, 4, 1
        ).unwrap();
        let mut pane = test_pane(1);
        pane.pty = Some(pty);
        pane.screen_mut().process_bytes(b"\x1b[?1000h\x1b[?1006h");
        server.panes.insert(4, pane);
        let wait = Duration::from_secs(5);
        assert!(server.events.wait_for_item_or_wake(0, wait));
        server.drain_pty_events();
        clear_outboxes(&mut server, &[ui]);
        // Keep the child off stdin until the unrelated capture returns. The
        // watchdog releases it even if a regression blocks the server here.
        let (tx, rx) = mpsc::channel();
        let watchdog = std::thread::spawn(move || {
            let progress = rx.recv_timeout(wait);
            release.write_all(b"go\n").unwrap();
            progress.unwrap();
        });
        let mut paste = capture_wait(None, None, 1000);
        paste.command = ControlCommand::SendText {
            target: Some(4),
            text: "x".repeat(65_536),
            wait: Some(PaneWait {
                text: Some("65540:tail".into()),
                settle_ms: None,
                timeout_ms: 5000,
            }),
            capture: Some(CaptureRender::Text),
            scale: None,
        };
        let sent = ask(&mut server, sender, paste);
        for (token, bytes) in [(9, b"ta".as_slice()), (10, b"il\n")] {
            server.process_client_control_now(
                ui,
                ClientMessage::MarkedInput {
                    pane_id: 4,
                    local: false,
                    generation: 1,
                    bytes: bytes.to_vec(),
                    token,
                },
            );
        }
        assert!(decode_outbox_frames(server.client(ui).unwrap()).is_empty());
        // Queue a marked mouse gesture on the same blocked terminal. Neither
        // reply may overtake the actual write, even if output wins the race.
        let mouse = server.handle_message(
            ui,
            ClientMessage::SendMouse {
                request_id: 17,
                pane_id: 4,
                local: false,
                generation: 1,
                mark: true,
                action: crate::control::MouseAction::Click {
                    position: crate::control::MousePoint { x: 4, y: 2 },
                    button: crate::control::MouseButton::Left,
                    count: 1,
                    modifiers: crate::control::MouseModifiers::default(),
                },
            },
        );
        assert!(mouse.is_empty());
        server.session_write_input(4, b"\n".to_vec()).unwrap();
        let capture = ask(
            &mut server,
            observer,
            capture_wait(Some("ready"), None, 1000),
        );
        tx.send(()).unwrap();
        watchdog.join().unwrap();
        assert!(sent.is_empty());
        assert!(captured_text(&capture[0]).contains("ready"));
        // A fast child can emit its answer and exit before the completion
        // arrives. Exercise that ordering regardless of OS scheduling.
        let mut completions = Vec::new();
        let deadline = Instant::now() + wait;
        while completions.len() < 4 || server.panes[&4].exited.is_none() {
            assert!(server.events.wait_for_item_or_wake(
                server.events.wakes(),
                deadline.saturating_duration_since(Instant::now())
            ));
            let event = server.events.try_pop().unwrap();
            if matches!(event, ServerEvent::InputWritten { .. }) {
                completions.push(event);
            } else if let Some(output) = server.handle_event(event) {
                server.broadcast_outbound(&output);
            }
        }
        server.resolve_capture_waits();
        assert!(answered(&server, sender).is_empty());
        for completion in completions {
            server.handle_event(completion);
        }
        let frames = decode_outbox_frames(server.client(ui).unwrap());
        let mark = frames.iter().position(|f| matches!(f, DecodedOutboxFrame::Control(msg)
            if matches!(&**msg, ServerMessage::SendMouseResult {request_id:17, response} if response.ok))).unwrap();
        let echo = frames
            .iter()
            .position(
                |f| matches!(f, DecodedOutboxFrame::Pane{pane_id:4, bytes,..} if !bytes.is_empty()),
            )
            .unwrap();
        let keyboard = frames
            .iter()
            .take(mark)
            .filter_map(|frame| match frame {
                DecodedOutboxFrame::Control(msg) => match **msg {
                    ServerMessage::InputMarked { token } => Some(token),
                    _ => None,
                },
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(keyboard, [9, 10], "{frames:?}");
        assert!(mark < echo);
        assert_eq!(server.client(ui).unwrap().marked_bytes, 0);
        server.resolve_capture_waits();
        let replies = answered(&server, sender);
        assert_eq!(replies.len(), 1);
        assert!(replies[0].ok);
        assert!(captured_text(&replies[0]).contains("65540:tail"));
    }

    #[test]
    fn a_wait_holds_the_reply_until_the_text_is_drawn() {
        let mut server = server();
        let (client, _stream) = add_client(&mut server);
        assert!(ask(&mut server, client, capture_wait(Some("done"), None, 5_000)).is_empty());
        assert!(server.capture_waits.contains_key(&client));

        print(&mut server, b"working\r\n");
        server.resolve_capture_waits();
        assert!(answered(&server, client).is_empty());

        print(&mut server, b"done\r\n");
        server.resolve_capture_waits();
        let replies = answered(&server, client);
        assert_eq!(replies.len(), 1);
        assert!(replies[0].ok);
        assert!(captured_text(&replies[0]).contains("done"));
        assert!(server.capture_waits.is_empty());
    }

    #[test]
    fn a_wait_already_satisfied_answers_at_once() {
        let mut server = server();
        let (client, _stream) = add_client(&mut server);
        print(&mut server, b"ready");
        let replies = ask(
            &mut server,
            client,
            capture_wait(Some("ready"), None, 5_000),
        );
        assert_eq!(replies.len(), 1);
        assert!(replies[0].ok);
        assert!(server.capture_waits.is_empty());
    }

    #[test]
    fn a_timed_out_wait_carries_the_screen_at_its_deadline() {
        let mut server = server();
        let (client, _stream) = add_client(&mut server);
        print(&mut server, b"still working");
        assert!(ask(&mut server, client, capture_wait(Some("done"), None, 20)).is_empty());
        std::thread::sleep(Duration::from_millis(30));
        server.resolve_capture_waits();

        let replies = answered(&server, client);
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0].code, Some(ControlErrorCode::Timeout));
        assert!(captured_text(&replies[0]).contains("still working"));
    }

    #[test]
    fn a_settle_wait_resolves_once_the_screen_is_quiet() {
        let mut server = server();
        let (client, _stream) = add_client(&mut server);
        assert!(ask(&mut server, client, capture_wait(None, Some(20), 5_000)).is_empty());
        server.resolve_capture_waits();
        assert!(answered(&server, client).is_empty());
        std::thread::sleep(Duration::from_millis(30));
        server.resolve_capture_waits();
        assert!(answered(&server, client)[0].ok);
    }

    #[test]
    fn an_exit_ends_the_wait_but_its_last_output_still_counts() {
        let mut server = server();
        let (client, _stream) = add_client(&mut server);
        let (other, _other_stream) = add_client(&mut server);
        assert!(ask(&mut server, client, capture_wait(Some("done"), None, 5_000)).is_empty());
        assert!(ask(&mut server, other, capture_wait(Some("never"), None, 5_000)).is_empty());

        // The program prints its last line and exits before the pump looks again.
        print(&mut server, b"done\r\n");
        server.panes.get_mut(&3).unwrap().exited = Some(0);
        server.resolve_capture_waits();

        assert!(answered(&server, client)[0].ok);
        let failed = &answered(&server, other)[0];
        assert_eq!(failed.code, Some(ControlErrorCode::PaneNotRunning));
        assert!(captured_text(failed).contains("done"));
    }

    #[test]
    fn a_closed_pane_ends_the_wait() {
        let mut server = server();
        let (client, _stream) = add_client(&mut server);
        assert!(ask(&mut server, client, capture_wait(Some("done"), None, 5_000)).is_empty());
        server.panes.remove(&3);
        server.resolve_capture_waits();
        let failed = &answered(&server, client)[0];
        assert_eq!(failed.code, Some(ControlErrorCode::PaneNotRunning));
        assert!(failed.data.is_none());
    }

    #[test]
    fn a_disconnected_caller_takes_its_wait_with_it() {
        let mut server = server();
        let (client, _stream) = add_client(&mut server);
        assert!(ask(&mut server, client, capture_wait(Some("done"), None, 5_000)).is_empty());
        server.remove_client(client);
        assert!(server.capture_waits.is_empty());
    }

    #[test]
    fn a_malformed_wait_is_refused_before_anything_waits() {
        let mut server = server();
        let (client, _stream) = add_client(&mut server);
        for request in [
            capture_wait(None, None, 5_000),
            capture_wait(Some(""), None, 5_000),
            capture_wait(Some("a\nb"), None, 5_000),
            capture_wait(Some("x"), None, 0),
            capture_wait(Some("x"), None, crate::control::MAX_PANE_WAIT_MS + 1),
            capture_wait(None, Some(5_000), 5_000),
        ] {
            let replies = ask(&mut server, client, request);
            assert_eq!(replies[0].code, Some(ControlErrorCode::InvalidArgument));
        }
        assert!(server.capture_waits.is_empty());
    }
}
