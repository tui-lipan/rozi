use super::super::tests::{add_client, attach_client, test_pane};
use super::*;
use crate::control::{ControlCommand, ControlRequest};
use crate::session::protocol::DetectedAgentState;

/// A session with an agent in each of `panes`, every one running a real PTY that echoes back
/// whatever is typed into it.
struct Rig {
    server: SessionServer,
    typed: HashMap<PaneId, mpsc::Receiver<TerminalPtyEvent>>,
    /// Integration reports sent, for their sequence numbers.
    reports: u64,
}

impl Rig {
    fn new(panes: &[PaneId]) -> Self {
        let mut server = SessionServer::new_named("requests-test");
        server.agent_requests.quiet = Duration::ZERO;
        // The fake agents never draw, so a held Enter goes out on the next pump.
        server.submit_max_delay = Duration::ZERO;
        let mut typed = HashMap::new();
        for &id in panes {
            let mut attempt = 0;
            let (pty, received) = loop {
                let (events, received) = mpsc::channel();
                let result = TerminalPty::spawn(
                    TerminalPtyConfig::new("/bin/sh")
                        .arg("-c")
                        .arg("stty raw -echo; printf ready; cat"),
                    move |event| {
                        let _ = events.send(event);
                    },
                );
                match result {
                    Ok(pty) => break (pty, received),
                    Err(err)
                        if attempt < 5 && err.to_string().contains("Device not configured") =>
                    {
                        // macOS openpty intermittently returns ENXIO right after an earlier test's
                        // PTY closes while the kernel reclaims the slave device.
                        attempt += 1;
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    Err(err) => panic!("failed to spawn test PTY: {err:?}"),
                }
            };
            let mut pane = test_pane(1);
            pane.pty = Some(pty.into());
            pane.runtime.detected_agent = Some(protocol::DetectedAgent {
                blocker: None,
                agent: protocol::AgentIdentity::new("claude", "Claude Code").into(),
                state: DetectedAgentState::Idle,
            });
            pane.agent.sync_references(&pane.runtime);
            // As the server names an agent the first time its pane's runtime is published.
            pane.agent
                .assign_handles(&mut server.agent_handles, &mut None);
            server.panes.insert(id, pane);
            assert!(read_until(&received, "ready"));
            typed.insert(id, received);
        }
        Self {
            server,
            typed,
            reports: 0,
        }
    }

    fn agent(&self, pane: PaneId) -> protocol::AgentRef {
        self.server
            .resolve_agent_wait_target(AgentTarget::Pane(pane))
            .unwrap()
    }

    fn set_state(&mut self, pane: PaneId, state: DetectedAgentState) {
        let pane = self.server.panes.get_mut(&pane).unwrap();
        let before = pane.agent.agent_states(&pane.runtime);
        pane.runtime.detected_agent.as_mut().unwrap().state = state;
        pane.agent.observe(before, &pane.runtime);
        self.server.resolve_agent_waits();
    }

    fn show(&mut self, pane: PaneId, text: &str) {
        let pane = self.server.panes.get_mut(&pane).unwrap();
        pane.screen_mut().process_bytes(text.as_bytes());
        pane.content_generation += 1;
        self.server.pump_agent_requests();
    }

    /// Run pane `pane`'s agent through one turn: working, then idle.
    fn run_turn(&mut self, pane: PaneId) {
        self.set_state(pane, DetectedAgentState::Working);
        self.set_state(pane, DetectedAgentState::Idle);
        self.server.pump_agent_requests();
    }

    fn runs(&self, pane: PaneId) -> (u64, u64) {
        let agent = self
            .server
            .current_agent_runtime(&self.agent(pane))
            .unwrap();
        (agent.completions, agent.answered)
    }

    fn ask(&mut self, from: Option<PaneId>, to: PaneId, text: &str) -> AgentRequestInfo {
        let from = from.map(|pane| self.agent(pane));
        info(self.server.ask_agent(
            from,
            AgentTarget::Pane(to),
            text.into(),
            AskOptions {
                parent: None,
                follows: None,
                asker_label: None,
                asker_address: None,
                now: false,
                no_reply: false,
            },
        ))
    }

    fn ask_now(&mut self, to: PaneId, text: &str) -> ControlResponse {
        let now = AskOptions {
            now: true,
            ..AskOptions::default()
        };
        self.server
            .ask_agent(None, AgentTarget::Pane(to), text.into(), now)
    }

    /// Pane `pane`'s integration publishes `text` as the answer to a turn.
    fn publish(&mut self, pane: PaneId, text: &str) {
        self.publish_read(pane, text, &[]);
    }

    fn publish_read(&mut self, pane: PaneId, text: &str, ids: &[&str]) {
        self.server.store_agent_response(
            self.agent(pane),
            None,
            AgentResponsePayload {
                read_requests: ids.iter().map(|id| id.to_string()).collect(),
                text: text.into(),
                turn_id: None,
                source: AgentResponseSource::NativeHook,
                fidelity: AgentResponseFidelity::Semantic,
                complete: true,
                truncated: false,
            },
        );
    }

    fn try_ask(&mut self, from: PaneId, to: PaneId) -> ControlResponse {
        let from = self.agent(from);
        self.server.ask_agent(
            Some(from),
            AgentTarget::Pane(to),
            "another".into(),
            AskOptions {
                parent: None,
                follows: None,
                asker_label: None,
                asker_address: None,
                now: false,
                no_reply: false,
            },
        )
    }

    /// Pane `pane`'s agent reports that it is in native conversation `native_session` now, as
    /// after a `/clear`.
    fn move_to(&mut self, pane: PaneId, native_session: &str) {
        self.report(pane, protocol::AgentState::Idle, native_session);
    }

    /// Pane `pane`'s integration reports `state` in native conversation `native_session`.
    fn report(&mut self, pane: PaneId, state: protocol::AgentState, native_session: &str) {
        self.reports += 1;
        let update = super::super::runtime::AgentIntegrationUpdate {
            agent: Some("claude".into()),
            integration: "hooks".into(),
            state: Some(state),
            reason: None,
            native_session: Some(native_session.into()),
            unless_quiet: None,
            ended: false,
            seq: self.reports,
            response: None,
        };
        let generation = self.server.panes[&pane].generation;
        self.server
            .apply_agent_integration(None, pane, generation, update)
            .unwrap();
    }

    fn request(&self, id: &str) -> AgentRequestInfo {
        info(self.server.agent_request(id))
    }

    fn reply(&mut self, from: PaneId, id: &str, text: &str) -> ControlResponse {
        let from = self.agent(from);
        self.server.reply_to_request(Some(from), id, text.into())
    }

    /// Whether `text` reaches pane `pane`'s program within a few seconds.
    fn typed_into(&self, pane: PaneId, text: &str) -> bool {
        read_until(&self.typed[&pane], text)
    }
}

fn read_until(events: &mpsc::Receiver<TerminalPtyEvent>, text: &str) -> bool {
    typed_until(events, text).contains(text)
}

/// Everything typed into a pane up to and including `text`.
fn typed_until(events: &mpsc::Receiver<TerminalPtyEvent>, text: &str) -> String {
    let mut output = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && !String::from_utf8_lossy(&output).contains(text) {
        if let Ok(TerminalPtyEvent::Output(bytes)) = events.recv_timeout(Duration::from_millis(100))
        {
            output.extend_from_slice(&bytes);
        }
    }
    String::from_utf8_lossy(&output).into_owned()
}

fn info(response: ControlResponse) -> AgentRequestInfo {
    assert!(response.ok, "{response:?}");
    serde_json::from_value(response.data.unwrap()).unwrap()
}

fn code(response: ControlResponse) -> Option<ControlErrorCode> {
    assert!(!response.ok, "{response:?}");
    response.code
}

#[test]
fn a_request_follows_a_detected_agent_into_its_published_row() {
    // Each publishes the conversation on screen beside a background one; those marked `true`
    // keep the request, the rest are a replacement. A claim on the pane is in place before the
    // request, so the request knows the conversation by the id the claim reports.
    for (scenario, follows) in [
        ("handoff", true),
        ("program status", true),
        ("hook on the conversation", true),
        ("hook on a moved conversation", true),
        ("new conversation", true),
        ("hook on another conversation", false),
        ("nothing on screen", false),
        ("different agent", false),
        ("new launch", false),
    ] {
        let mut rig = Rig::new(&[3]);
        let (client, _stream) = super::super::tests::attach_client(&mut rig.server);
        let detected = rig.agent(3);
        let claim = |name: &str, native_session: Option<&str>| {
            Some(Box::new(protocol::AgentIntegrationReport {
                integration: name.into(),
                identity: protocol::AgentIdentity::new("claude", "Claude Code"),
                reference: detected.clone(),
                state: protocol::AgentState::Idle,
                reason: None,
                native_session: native_session.map(Into::into),
                unless_quiet: None,
                seq: 1,
                reported_at_unix_ms: 0,
            }))
        };
        let pane = rig.server.panes.get_mut(&3).unwrap();
        pane.runtime.integration = match scenario {
            "program status" => claim(super::super::runtime::PROGRAM_STATUS_INTEGRATION, None),
            "hook on the conversation" => claim("hook-1", Some("first-thread")),
            // A conversation moved to another process: its hooks report under the new process's
            // session, while the row keeps the one it resumes.
            "hook on a moved conversation" => claim("hook-1", Some("forked")),
            "hook on another conversation" => claim("hook-1", Some("background")),
            _ => None,
        };
        let request = rig.ask(None, 3, "What is 2+3?");
        assert_eq!(request.state, AgentRequestState::Active, "{scenario}");
        assert!(rig.typed_into(3, "What is 2+3?"));
        let set_claim_state = |rig: &mut Rig, state| {
            let pane = rig.server.panes.get_mut(&3).unwrap();
            if let Some(report) = pane.runtime.integration.as_mut() {
                report.state = state;
            }
        };
        set_claim_state(&mut rig, protocol::AgentState::Working);
        rig.set_state(3, DetectedAgentState::Working);

        let mut row = protocol::PublishedRow {
            publisher: String::new(),
            kind: protocol::PublisherKind::Agent,
            id: "first-thread".into(),
            title: "First question".into(),
            status: "working".into(),
            active: true,
            native_session: Some("first-thread".into()),
            live_session: None,
            reported: false,
            reason: None,
            work_started_at: None,
            cwd: None,
            project: None,
        };
        if scenario == "hook on a moved conversation" {
            row.live_session = Some("forked".into());
        }
        let publisher = || super::super::runtime::PanePublisher {
            id: "sessions".into(),
            kind: protocol::PublisherKind::Agent,
            epoch: 1,
            responses: Vec::new(),
        };
        let background = protocol::PublishedRow {
            id: "background".into(),
            active: false,
            native_session: Some("background".into()),
            live_session: None,
            ..row.clone()
        };
        let mut rows = vec![row.clone(), background.clone()];
        let pane = rig.server.panes.get_mut(&3).unwrap();
        match scenario {
            "nothing on screen" => rows[0].active = false,
            "different agent" => {
                pane.runtime.detected_agent.as_mut().unwrap().agent =
                    protocol::AgentIdentity::new("codex", "Codex").into();
            }
            "new launch" => pane.runtime.agent_launch += 1,
            _ => {}
        }
        rig.server
            .report_pane_rows(client, 3, 1, false, publisher(), rows)
            .unwrap();
        // A reference read before the row appeared, such as one a script saved from
        // `agents list`, names the row's agent only when it took the detected one over.
        let followed = rig
            .server
            .resolve_agent_wait_target(crate::control::AgentTarget::Ref(detected.clone()))
            .ok();
        if !follows {
            let left = rig.request(&request.id);
            if scenario == "hook on another conversation" {
                // The agent still reports the conversation it took the request in, so the
                // request waits for that one to come back on screen.
                assert_eq!(left.state, AgentRequestState::Active, "{scenario}");
                assert_eq!(left.reason.as_deref(), Some(WAITING_FOR_RESUME));
                assert!(!rig.reply(3, &request.id, "5").ok, "{scenario}");
            } else {
                assert_eq!(left.state, AgentRequestState::Failed, "{scenario}");
            }
            assert!(
                followed.is_none_or(|reference| reference.slot.is_none()),
                "{scenario}"
            );
            continue;
        }
        let published = rig.agent(3);
        assert!(published.slot.is_some());
        assert_eq!(published.incarnation, detected.incarnation);
        assert_eq!(followed.as_ref(), Some(&published), "{scenario}");
        let moved = rig.request(&request.id);
        assert_eq!(moved.state, AgentRequestState::Active, "{scenario}");
        assert_eq!(moved.to, published);

        if scenario == "new conversation" {
            // The same row now shows another conversation, which cannot answer this request.
            let next = protocol::PublishedRow {
                native_session: Some("second-thread".into()),
                ..row
            };
            rig.server
                .report_pane_rows(client, 3, 1, false, publisher(), vec![next, background])
                .unwrap();
            assert_eq!(
                code(rig.reply(3, &request.id, "5")),
                Some(ControlErrorCode::NotPermitted)
            );
            continue;
        }
        rig.server
            .panes
            .get_mut(&3)
            .unwrap()
            .screen_mut()
            .process_bytes(b"5");
        set_claim_state(&mut rig, protocol::AgentState::Idle);
        let idle = protocol::PublishedRow {
            status: "idle".into(),
            ..row
        };
        rig.server
            .report_pane_rows(client, 3, 1, false, publisher(), vec![idle, background])
            .unwrap();
        let answered = rig.request(&request.id);
        assert_eq!(answered.state, AgentRequestState::Answered, "{scenario}");
        assert!(answered.response.unwrap().content.text.contains('5'));
    }
}

/// A reference read while the agent was only screen-detected keeps naming it as rows speak for
/// it: one window's publisher takes it over, another window's copy takes over when the first
/// leaves, and the rows go away while the agent runs on. A request it is answering moves with it
/// and can still be answered. A new launch is another agent.
#[test]
fn a_detected_agents_reference_outlives_the_rows_that_speak_for_it() {
    let mut rig = Rig::new(&[3]);
    let (first, _first_stream) = super::super::tests::attach_client(&mut rig.server);
    let (second, _second_stream) = super::super::tests::attach_client(&mut rig.server);
    let detected = rig.agent(3);
    let resolve = |rig: &Rig, reference: &protocol::AgentRef| {
        rig.server
            .resolve_agent_wait_target(AgentTarget::Ref(reference.clone()))
            .ok()
    };
    let publisher = || super::super::runtime::PanePublisher {
        id: "sessions".into(),
        kind: protocol::PublisherKind::Agent,
        epoch: 1,
        responses: Vec::new(),
    };
    let row = protocol::PublishedRow {
        publisher: String::new(),
        kind: protocol::PublisherKind::Agent,
        id: "thread".into(),
        title: "Question".into(),
        status: "idle".into(),
        active: true,
        native_session: Some("thread".into()),
        live_session: None,
        reported: false,
        reason: None,
        work_started_at: None,
        cwd: None,
        project: None,
    };

    rig.server
        .report_pane_rows(first, 3, 1, false, publisher(), vec![row.clone()])
        .unwrap();
    let published = rig.agent(3);
    assert!(published.slot.is_some());
    assert_eq!(resolve(&rig, &detected), Some(published.clone()));

    let request = rig.ask(None, 3, "What is 2+3?");
    assert_eq!(request.state, AgentRequestState::Active);
    assert_eq!(request.to, published);
    let working = protocol::PublishedRow {
        status: "working".into(),
        ..row
    };
    rig.server
        .report_pane_rows(first, 3, 1, false, publisher(), vec![working.clone()])
        .unwrap();
    rig.set_state(3, DetectedAgentState::Working);
    let still_answering = |rig: &mut Rig, to: &protocol::AgentRef| {
        rig.server.pump_agent_requests();
        let request = rig.request(&request.id);
        assert_eq!(
            request.state,
            AgentRequestState::Active,
            "{:?}",
            request.reason
        );
        assert_eq!(request.to, *to);
    };

    // The second window's copy waits while the first speaks, and takes over when it leaves.
    rig.server
        .report_pane_rows(second, 3, 1, false, publisher(), vec![working])
        .unwrap();
    rig.server.withdraw_client_rows(first);
    let promoted = rig.agent(3);
    assert!(promoted.slot.is_some() && promoted.slot != published.slot);
    assert_eq!(resolve(&rig, &detected), Some(promoted.clone()));
    assert_eq!(resolve(&rig, &published), Some(promoted.clone()));
    still_answering(&mut rig, &promoted);

    // Its rows withdrawn, the detected agent speaks for the pane again.
    rig.server
        .report_pane_rows(second, 3, 1, false, publisher(), Vec::new())
        .unwrap();
    let again = rig.agent(3);
    assert_eq!(again, detected);
    assert_eq!(resolve(&rig, &promoted), Some(detected.clone()));
    still_answering(&mut rig, &detected);
    assert!(rig.reply(3, &request.id, "5").ok);
    assert_eq!(rig.request(&request.id).state, AgentRequestState::Answered);

    let pane = rig.server.panes.get_mut(&3).unwrap();
    pane.runtime.agent_launch += 1;
    pane.agent.sync_references(&pane.runtime);
    assert_ne!(rig.agent(3), detected);
    assert_eq!(resolve(&rig, &detected), None);
}

/// A run a request started answers another agent, which gets the answer; the user's own runs
/// are the ones a client asks them to look at. A request whose turn ends without the agent ever
/// working started no run, so the agent's next run is the user's.
#[test]
fn a_run_that_answers_a_request_counts_apart() {
    let mut rig = Rig::new(&[3]);
    let asked = rig.ask(None, 3, "What is 2+3?");
    assert_eq!(asked.state, AgentRequestState::Active);
    rig.run_turn(3);
    assert_eq!(rig.runs(3), (1, 1));

    rig.run_turn(3);
    assert_eq!(rig.runs(3), (2, 1));

    let early = rig.ask(None, 3, "Still there?");
    assert_eq!(early.state, AgentRequestState::Active);
    assert!(rig.reply(3, &early.id, "yes").ok);
    // The agent never left its prompt, so the turn ends once the server stops waiting for it.
    rig.server.agent_requests.undetected_turn = Duration::ZERO;
    rig.server.pump_agent_requests();
    assert!(rig.server.agent_requests.slots.is_empty());
    rig.run_turn(3);
    assert_eq!(rig.runs(3), (3, 1));
}

#[test]
fn a_claude_usage_limit_pause_requires_fresh_quiet_after_the_screen_clears() {
    for (observed_work, auto_resumes) in [(true, true), (false, true), (true, false)] {
        let mut rig = Rig::new(&[3]);
        rig.server.agent_requests.quiet = QUIET_WINDOW;
        rig.move_to(3, "conversation");
        let target = rig.agent(3);
        let pane = rig.server.panes.get_mut(&3).unwrap();
        pane.agent.identity = Some("claude".into());
        pane.screen_mut().resize(10, 100);
        let show = |rig: &mut Rig, state, footer: &str| {
            let pane = rig.server.panes.get_mut(&3).unwrap();
            pane.runtime.integration.as_mut().unwrap().state = state;
            pane.screen_mut().process_bytes(b"\x1b[2J\x1b[H");
            pane.screen_mut().process_bytes(footer.as_bytes());
            rig.server.pump_agent_requests();
        };
        let expire_quiet = |rig: &mut Rig| {
            let before_quiet = Instant::now() - QUIET_WINDOW;
            *rig.server
                .agent_requests
                .stopped_since
                .get_mut(&target)
                .unwrap() = before_quiet;
            if let Some(input) = rig.server.agent_requests.pane_input.get_mut(&3) {
                *input = before_quiet;
            }
            if let Some((_, since)) = rig.server.agent_requests.screens.get_mut(&3) {
                *since = before_quiet;
            }
            rig.server.pump_agent_requests();
        };
        let quota = "────────────────\r\n  ⚠ Usage limit reached · limit resets 2pm";
        let cleared =
            "● Usage limit reached · continuing automatically at 2pm · esc to cancel\r\n❯";
        show(&mut rig, protocol::AgentState::Error, quota);
        let request = rig.ask(None, 3, "Review the fix");
        assert_eq!(request.state, AgentRequestState::Queued);
        assert_eq!(
            request.reason.as_deref(),
            Some("the agent hit its usage limit (resets 2pm)")
        );
        assert!(
            !rig.server
                .agent_requests
                .stopped_since
                .contains_key(&target)
        );

        // A redraw can clear the warning while the integration still reports the old error.
        show(&mut rig, protocol::AgentState::Error, cleared);
        let queued = rig.request(&request.id);
        assert_eq!(queued.state, AgentRequestState::Queued);
        assert_eq!(
            queued.reason.as_deref(),
            Some("waiting for the agent's pane to settle")
        );
        show(&mut rig, protocol::AgentState::Working, "");
        assert_eq!(rig.request(&request.id).state, AgentRequestState::Queued);
        show(&mut rig, protocol::AgentState::Idle, cleared);
        expire_quiet(&mut rig);
        assert_eq!(rig.request(&request.id).state, AgentRequestState::Active);
        assert!(rig.typed_into(3, &format!("Request {}", request.id)));

        if observed_work {
            show(&mut rig, protocol::AgentState::Working, "");
        }
        show(&mut rig, protocol::AgentState::Error, quota);
        let followup = rig.ask(None, 3, "One more check");
        assert_eq!(followup.state, AgentRequestState::Queued);
        assert!(
            !rig.server
                .agent_requests
                .stopped_since
                .contains_key(&target)
        );
        // Even a pause that outlasts the delivery timeout has to wait for the agent to resume.
        rig.server
            .agent_requests
            .slots
            .get_mut(&target)
            .unwrap()
            .delivered = Instant::now() - UNDETECTED_TURN;
        show(&mut rig, protocol::AgentState::Error, cleared);
        let waiting = rig.request(&request.id);
        assert_eq!(waiting.state, AgentRequestState::Active);
        assert!(waiting.response.is_none());

        if auto_resumes {
            show(&mut rig, protocol::AgentState::Working, "");
            assert!(rig.reply(3, &request.id, "Reviewed").ok);
            assert_eq!(
                rig.request(&request.id).response.unwrap().content.source,
                AgentResponseSource::AgentCli
            );
        } else {
            // Cancelling the pause leaves the agent stopped. The terminal is available as a
            // fallback once the quiet window elapses.
            expire_quiet(&mut rig);
            assert_eq!(
                rig.request(&request.id).response.unwrap().content.source,
                AgentResponseSource::Terminal
            );
        }
    }
}

#[test]
fn a_request_that_leaves_no_trace_is_typed_once_more_then_fails() {
    let mut rig = Rig::new(&[3]);
    rig.server.agent_requests.delivery_check = Duration::ZERO;
    // The server's copy of the screen never shows what the fake agent echoes: as far as it can
    // tell, the program dropped the request without a trace, like one still starting up.
    let request = rig.ask(None, 3, "What is 2+3?");
    let typed = format!("Request {}", request.id);
    assert!(rig.typed_into(3, &typed));
    rig.server.pump_agent_requests();
    assert_eq!(rig.request(&request.id).state, AgentRequestState::Active);
    assert!(rig.typed_into(3, &typed), "typed again");

    rig.server.pump_agent_requests();
    let failed = rig.request(&request.id);
    assert_eq!(failed.state, AgentRequestState::Failed);
    assert_eq!(failed.reason.as_deref(), Some(NOT_TAKEN));
    assert!(rig.server.agent_requests.slots.is_empty());
}

#[test]
fn a_dropped_request_is_never_typed_over_fresh_input() {
    let mut rig = Rig::new(&[3]);
    let request = rig.ask(None, 3, "What is 2+3?");
    let typed = format!("Request {}", request.id);
    assert!(rig.typed_into(3, &typed));
    // The agent is seen stopped long enough to be ready for typing, before anyone types.
    rig.server.pump_agent_requests();
    let quiet = Duration::from_millis(150);
    rig.server.agent_requests.quiet = quiet;
    std::thread::sleep(quiet);

    // Someone starts a draft just as the dropped request is checked.
    rig.server.agent_requests.delivery_check = Duration::ZERO;
    rig.server
        .session_write_input(3, b"draft".to_vec())
        .unwrap();
    assert!(rig.typed_into(3, "draft"));
    rig.server.pump_agent_requests();
    assert_eq!(rig.server.agent_requests.slots[&rig.agent(3)].attempts, 1);

    std::thread::sleep(quiet);
    rig.server.pump_agent_requests();
    assert_eq!(rig.server.agent_requests.slots[&rig.agent(3)].attempts, 2);
    assert!(
        rig.typed_into(3, &typed),
        "typed again once the pane was quiet"
    );
    // Typing it again was the request's own input, not someone's draft.
    assert_eq!(
        info(rig.ask_now(3, "and the lexer")).state,
        AgentRequestState::Active
    );
}

/// A draft can sit in the prompt long after its last keystroke. Typed after it, a request would
/// send both as one prompt.
#[test]
fn a_request_waits_for_an_unsent_draft_to_leave_the_prompt() {
    let mut rig = Rig::new(&[2, 3]);
    let draw = |rig: &mut Rig, name: &str| {
        let frame = crate::agent_detection::fixtures::captured_screen("claude", name);
        let pane = rig.server.panes.get_mut(&3).unwrap();
        pane.agent.identity = Some("claude".into());
        pane.screen_mut().resize(24, 100);
        let frame = format!("\x1b[2J\x1b[H{}", frame.replace('\n', "\r\n"));
        pane.screen_mut().process_bytes(frame.as_bytes());
    };
    draw(&mut rig, "background-shell-under-a-draft");
    assert_eq!(
        code(rig.ask_now(3, "review")),
        Some(ControlErrorCode::Conflict)
    );
    let request = rig.ask(None, 3, "What is 2+3?");
    let message = rig.message(2, 3, "Tests pass.");
    rig.server.pump_agent_requests();
    let waiting = rig.request(&request.id);
    assert_eq!(waiting.state, AgentRequestState::Queued);
    assert_eq!(waiting.reason.as_deref(), Some(UNSENT_TEXT));

    // Neither a question nor a message that waited long enough goes in mid-turn.
    rig.server.agent_requests.digest_after = Duration::ZERO;
    rig.set_state(3, DetectedAgentState::Working);
    rig.server.pump_agent_requests();
    assert_eq!(rig.request(&message.id).state, AgentRequestState::Queued);
    assert_eq!(rig.request(&request.id).state, AgentRequestState::Queued);

    rig.set_state(3, DetectedAgentState::Idle);
    draw(&mut rig, "idle-with-background-shell");
    rig.server.pump_agent_requests();
    assert_eq!(rig.request(&request.id).state, AgentRequestState::Active);
    assert!(rig.typed_into(3, &format!("Request {}", request.id)));

    // Until the agent takes it, a request typed in is what its prompt shows.
    rig.server.agent_requests.quiet = QUIET_WINDOW;
    info(rig.ask_now(3, "and the parser"));
    draw(&mut rig, "background-shell-under-a-draft");
    assert_eq!(
        info(rig.ask_now(3, "and the lexer")).state,
        AgentRequestState::Active
    );
}

#[test]
fn only_a_pane_showing_the_request_counts_as_having_taken_it() {
    let mut rig = Rig::new(&[3, 4]);
    rig.server.agent_requests.delivery_check = Duration::ZERO;
    // Shown, here wrapped across two rows: it arrived, so it waits for its turn as before.
    let shown = rig.ask(None, 3, "What is 2+3?");
    let (head, tail) = shown.id.split_at(6);
    rig.show(3, &format!("Request {head}\r\n{tail}:\r\n"));
    rig.server.pump_agent_requests();
    assert_eq!(rig.request(&shown.id).state, AgentRequestState::Active);
    let slot = &rig.server.agent_requests.slots[&rig.agent(3)];
    assert_eq!(
        rig.request(&shown.id).delivery,
        Some(AgentRequestDelivery::Shown)
    );
    assert_eq!(slot.attempts, 1);

    // The pane moved on to something else without showing it: typing it again could land
    // anywhere, so it fails instead.
    let missing = rig.ask(None, 4, "What is 2+3?");
    rig.show(4, "Do you trust this folder?\r\n");
    rig.server.pump_agent_requests();
    let failed = rig.request(&missing.id);
    assert_eq!(failed.state, AgentRequestState::Failed);
    assert_eq!(failed.reason.as_deref(), Some(NOT_TAKEN));
}

#[test]
fn a_message_exits_the_queue_as_delivered_and_keeps_no_answer() {
    let mut rig = Rig::new(&[2, 3]);
    rig.set_state(3, DetectedAgentState::Working);
    let sender = rig.agent(2);
    let queued = info(rig.server.ask_agent(
        Some(sender),
        AgentTarget::Pane(3),
        "The base branch moved.".into(),
        AskOptions {
            parent: None,
            follows: None,
            asker_label: None,
            asker_address: None,
            now: false,
            no_reply: true,
        },
    ));
    assert_eq!(queued.state, AgentRequestState::Queued);
    rig.set_state(3, DetectedAgentState::Idle);
    assert_eq!(rig.request(&queued.id).state, AgentRequestState::Active);
    rig.set_state(3, DetectedAgentState::Working);
    let delivered = rig.request(&queued.id);
    assert_eq!(delivered.state, AgentRequestState::Delivered);
    assert!(delivered.delivered_at_unix_ms.is_some());
    assert!(delivered.response.is_none());
    assert!(!rig.reply(3, &queued.id, "unsolicited answer").ok);
    rig.run_turn(3);
    assert_eq!(rig.request(&queued.id).state, AgentRequestState::Delivered);
    let protocol::ServerMessage::AgentRequestsChanged { requests, .. } =
        rig.server.agent_requests_message(false, false)
    else {
        panic!("expected requests");
    };
    assert!(
        requests.is_empty(),
        "old clients cannot decode the new state"
    );
}

#[test]
fn a_queued_message_names_its_sender_after_that_agent_leaves() {
    let mut rig = Rig::new(&[2, 3]);
    rig.set_state(3, DetectedAgentState::Working);
    let sender = rig.agent(2);
    let queued = info(rig.server.ask_agent(
        Some(sender.clone()),
        AgentTarget::Pane(3),
        "The base branch moved.".into(),
        AskOptions {
            parent: None,
            follows: None,
            asker_label: None,
            asker_address: None,
            now: false,
            no_reply: true,
        },
    ));
    assert_eq!(queued.state, AgentRequestState::Queued);
    assert_eq!(queued.from_label.as_deref(), Some("Claude Code"));
    rig.server.panes.get_mut(&2).unwrap().runtime.detected_agent = None;
    assert!(rig.server.current_agent_runtime(&sender).is_err());
    rig.set_state(3, DetectedAgentState::Idle);
    rig.show(3, &queued.id);
    assert_eq!(rig.request(&queued.id).state, AgentRequestState::Delivered);
    assert!(
        rig.typed_into(
            3,
            "Message for rozi:claude-2 from rozi:claude-1 (Claude Code in pane 2) (no reply needed)"
        ),
        "a departed sender is still named from the request"
    );
}

/// Codex 1 in pane 7 of session `t3`, as an agent there would give itself: by the session's
/// instance, not this one's.
const T3: &str = "a2b9c4d5e6f708192a3b4c5d6e7f8091";

fn t3_agent(instance: &str) -> protocol::AgentRef {
    protocol::AgentRef {
        pane: protocol::PaneRef {
            session_instance: protocol::SessionInstanceId::for_test(instance),
            pane_id: 7,
            generation: 2,
        },
        slot: Some(protocol::RowKey::new(
            "939/codex-rozi-sessions",
            "019b-codex",
        )),
        incarnation: 1,
    }
}

impl Rig {
    /// A message from an agent in another session, which names itself and says where it is.
    fn message_from_outside(
        &mut self,
        session: &str,
        handle: &str,
        agent: protocol::AgentRef,
        text: &str,
    ) -> AgentRequestInfo {
        info(self.server.ask_agent(
            None,
            AgentTarget::Pane(3),
            text.into(),
            AskOptions {
                asker_label: Some("Codex (7 · t3)".into()),
                asker_address: Some(crate::control::AskerAddress {
                    peer: None,
                    session: session.into(),
                    handle: handle.into(),
                    agent,
                }),
                no_reply: true,
                ..AskOptions::default()
            },
        ))
    }
}

/// What an agent is told to run to write back to Codex 1 in session `t3`.
const WRITE_BACK: &str = concat!(
    "To write back to codex-1, run `rozi --session t3 agents ask --no-reply --ref ",
    r#"'{"pane":{"session_instance":"a2b9c4d5e6f708192a3b4c5d6e7f8091","pane_id":7,"generation":2},"#,
    r#""incarnation":1}' -- <TEXT>`."#
);

#[test]
fn a_message_from_another_session_says_how_to_write_back_to_that_exact_agent() {
    let mut rig = Rig::new(&[2, 3]);
    rig.set_state(3, DetectedAgentState::Working);
    let message = rig.message_from_outside("t3", "rozi:codex-1", t3_agent(T3), "PR #617 is open.");
    assert_eq!(message.from_label.as_deref(), Some("Codex (7 · t3)"));
    let address = message.from_address.expect("a reachable asker");
    assert_eq!(
        (address.session.as_str(), address.handle.as_str()),
        ("t3", "codex-1")
    );
    // The row it was listed in is the publisher's text, and does not say who the agent is.
    assert_eq!(address.agent.slot, None);
    rig.set_state(3, DetectedAgentState::Idle);
    let typed = typed_until(&rig.typed[&3], "-- <TEXT>`.").replace('\r', "\n");
    assert!(
        typed.contains(&format!(
            "Message for rozi:claude-2 from \"Codex (7 · t3)\", outside this session \
             (no reply needed) {}\n\nPR #617 is open.\n\n{WRITE_BACK}",
            message.id
        )),
        "{typed}"
    );

    // Run against any other server, such as `t3` recreated under the same name with a new
    // `codex-1`, the reference is refused rather than reaching that agent.
    let reference = WRITE_BACK.split('\'').nth(1).unwrap();
    let reference: protocol::AgentRef = serde_json::from_str(reference).unwrap();
    assert_eq!(
        reference,
        protocol::AgentRef {
            slot: None,
            ..t3_agent(T3)
        }
    );
    let reply = rig.server.ask_agent(
        None,
        AgentTarget::Ref(reference),
        "Thanks".into(),
        AskOptions {
            no_reply: true,
            ..AskOptions::default()
        },
    );
    assert_eq!(code(reply), Some(ControlErrorCode::StaleReference));
}

#[test]
fn an_outside_address_is_kept_only_when_a_command_can_carry_it_as_it_is() {
    let mut rig = Rig::new(&[2, 3]);
    rig.set_state(3, DetectedAgentState::Working);
    let own_name = rig.server.session_name.clone();
    let own_instance = rig.server.instance_id.as_str().to_string();
    for (session, handle, instance) in [
        ("t3; rm -rf ~", "codex-1", T3),
        ("t3", "codex-1 --now", T3),
        ("alice/t3", "codex-1", T3),
        ("t3", "Codex", T3),
        ("t3", "codex-1", "a2b9' -- rm -rf ~"),
        ("t3", "codex-1", ""),
        (own_name.as_str(), "codex-1", T3),
        ("t3", "codex-1", own_instance.as_str()),
    ] {
        let message =
            rig.message_from_outside(session, handle, t3_agent(instance), "Lint is clean.");
        assert_eq!(message.from_address, None, "{session} {handle} {instance}");
    }
    // An agent of this session is reached here, never at an address it claims elsewhere.
    let from_agent = info(rig.server.ask_agent(
        Some(rig.agent(2)),
        AgentTarget::Pane(3),
        "Tests pass.".into(),
        AskOptions {
            asker_address: Some(crate::control::AskerAddress {
                peer: None,
                session: "t3".into(),
                handle: "codex-1".into(),
                agent: t3_agent(T3),
            }),
            no_reply: true,
            ..AskOptions::default()
        },
    ));
    assert_eq!(from_agent.from_address, None);
    let reachable = rig.message_from_outside("t3", "codex-1", t3_agent(T3), "PR #617 is open.");

    rig.set_state(3, DetectedAgentState::Idle);
    rig.server.pump_agent_requests();
    rig.show(3, &reachable.id);
    assert_eq!(
        rig.request(&reachable.id).state,
        AgentRequestState::Delivered
    );
    // Up to the end of the write-back line: what is typed after it, such as the key that submits
    // the digest, can arrive in the same read.
    let end = "-- <TEXT>`.";
    let digest = typed_until(&rig.typed[&3], end).replace('\r', "\n");
    let digest = &digest[..digest.find(end).expect("a write-back line") + end.len()];
    assert!(
        digest.starts_with("10 messages (no reply needed) rq_"),
        "{digest}"
    );
    assert!(
        digest.contains("From \"Codex (7 · t3)\", outside this session:\nLint is clean.\n\n"),
        "{digest}"
    );
    assert!(
        digest.contains("From rozi:claude-1 (Claude Code in pane 2):\nTests pass.\n\n"),
        "{digest}"
    );
    assert_eq!(digest.matches("To write back").count(), 1, "{digest}");
    assert!(
        digest.ends_with(&format!(
            "From \"Codex (7 · t3)\", outside this session:\nPR #617 is open.\n{WRITE_BACK}"
        )),
        "{digest}"
    );
}

#[test]
fn a_remote_peer_address_is_kept_only_when_the_peer_is_trusted_or_bridged() {
    let mut rig = Rig::new(&[2, 3]);
    rig.server.settings.remote_identity = Some("workstation".into());
    rig.server.settings.remote_peers.insert(
        "laptop".into(),
        crate::config::RemotePeerConfig {
            remote: "laptop-ssh".into(),
            bridge: true,
        },
    );
    rig.set_state(3, DetectedAgentState::Working);

    let ask_from_peer = |rig: &mut Rig, peer: &str, session: &str| {
        info(rig.server.ask_agent(
            None,
            AgentTarget::Pane(3),
            "Please review.".into(),
            AskOptions {
                asker_label: Some(format!("Codex (7 · {session}@{peer})")),
                asker_address: Some(crate::control::AskerAddress {
                    peer: Some(peer.into()),
                    session: session.into(),
                    handle: "codex-1".into(),
                    agent: t3_agent(T3),
                }),
                no_reply: true,
                ..AskOptions::default()
            },
        ))
    };

    // Untrusted peer, self-identity claim, and hostile peer token are all dropped.
    for bad_peer in ["stranger", "workstation", "laptop; rm -rf ~", "-flag"] {
        let dropped = ask_from_peer(&mut rig, bad_peer, "dev");
        assert_eq!(dropped.from_address, None, "should drop peer `{bad_peer}`");
    }

    // Trusted peer is kept even when its session happens to share this session's name.
    let own_name = rig.server.session_name.clone();
    let accepted = ask_from_peer(&mut rig, "laptop", &own_name);
    let address = accepted.from_address.expect("trusted peer kept");
    assert_eq!(address.peer.as_deref(), Some("laptop"));
    assert_eq!(address.session, own_name);

    // An unconfigured peer with a live reverse bridge is also accepted by `outside_asker_address`.
    let bridged = outside_asker_address(
        Some(crate::control::AskerAddress {
            peer: Some("macbook".into()),
            session: own_name.clone(),
            handle: "claude-1".into(),
            agent: t3_agent(T3),
        }),
        &own_name,
        &rig.server.instance_id,
        rig.server.settings.remote_identity.as_deref(),
        &rig.server.settings.remote_peers,
        |peer| peer == "macbook",
    )
    .expect("bridged peer accepted without local config entry");
    assert_eq!(bridged.peer.as_deref(), Some("macbook"));
    assert!(
        write_back(&bridged).starts_with(&format!(
            "To write back to claude-1, run `rozi --peer macbook --session {own_name} agents ask --no-reply --ref '"
        )),
        "{}",
        write_back(&bridged)
    );

    rig.set_state(3, DetectedAgentState::Idle);
    let typed = typed_until(&rig.typed[&3], "-- <TEXT>`.").replace('\r', "\n");
    assert!(
        typed.contains(&format!(
            "To write back to codex-1, run `rozi --peer laptop --session {own_name} agents ask --no-reply --ref "
        )),
        "{typed}"
    );
}

impl Rig {
    fn message(&mut self, from: PaneId, to: PaneId, text: &str) -> AgentRequestInfo {
        let from = self.agent(from);
        let no_reply = AskOptions {
            no_reply: true,
            ..AskOptions::default()
        };
        info(
            self.server
                .ask_agent(Some(from), AgentTarget::Pane(to), text.into(), no_reply),
        )
    }
}

#[test]
fn messages_waiting_on_an_agent_reach_it_together_in_one_turn() {
    let mut rig = Rig::new(&[2, 3]);
    rig.set_state(3, DetectedAgentState::Working);
    let moved = rig.message(2, 3, "The base branch moved.");
    let long = format!("Contract notes\n{}", "x".repeat(INLINE_PROMPT_BYTES));
    let notes = rig.message(2, 3, &long);
    let passed = rig.message(2, 3, "Tests pass.");

    let request = rig.ask(Some(2), 3, "Review the parser");
    let later = rig.message(2, 3, "Do not jump the question");
    rig.set_state(3, DetectedAgentState::Idle);
    rig.server.pump_agent_requests();
    for message in [&moved, &notes, &passed] {
        rig.show(3, &message.id);
        assert_eq!(rig.request(&message.id).state, AgentRequestState::Delivered);
    }
    let typed = typed_until(&rig.typed[&3], "Tests pass.");
    let digest = typed.replace('\r', "\n");
    assert!(
        digest.contains(&format!("3 messages (no reply needed) {} {} {}\n\nFrom rozi:claude-1 (Claude Code in pane 2):\nThe base branch moved.\n\n", moved.id, notes.id, passed.id)),
        "{digest}"
    );
    // Too long to type, so the agent is told how to read it; what follows still fits.
    assert!(
        digest.contains(&format!(
            "From rozi:claude-1 (Claude Code in pane 2):\nContract notes …\n(5 KiB in all: run `rozi agents request {}` to read it)\n\nFrom rozi:claude-1 (Claude Code in pane 2):\nTests pass.",
            notes.id
        )),
        "{digest}"
    );
    // Each is kept while the agent may still read it, not only the first.
    let agent = rig.agent(3);
    assert!(rig.server.agent_requests.in_run(&agent, &notes.id));
    // A digest stops at the next question.
    assert_eq!(rig.request(&later.id).state, AgentRequestState::Queued);
    assert_eq!(rig.request(&request.id).state, AgentRequestState::Queued);
    rig.run_turn(3);
    assert_eq!(rig.request(&request.id).state, AgentRequestState::Active);
    assert!(!rig.server.agent_requests.in_run(&agent, &notes.id));
    assert_eq!(rig.request(&later.id).state, AgentRequestState::Queued);
}

#[test]
fn a_digest_takes_only_the_messages_the_protected_budget_has_room_for() {
    let mut rig = Rig::new(&[2, 3]);
    rig.set_state(3, DetectedAgentState::Working);
    let first = rig.message(2, 3, "The base branch moved.");
    let second = rig.message(2, 3, "Tests pass.");
    let third = rig.message(2, 3, "Lint is clean.");
    // Room for the first message, which always goes, and one more.
    let bytes = request_bytes(&rig.request(&first.id));
    rig.server.agent_requests.protected_budget = 2 * bytes + bytes / 2;
    rig.set_state(3, DetectedAgentState::Idle);
    rig.server.pump_agent_requests();
    rig.show(3, &first.id);
    assert_eq!(rig.request(&first.id).state, AgentRequestState::Delivered);
    rig.show(3, &second.id);
    assert_eq!(rig.request(&second.id).state, AgentRequestState::Delivered);
    assert_eq!(rig.request(&third.id).state, AgentRequestState::Queued);
    rig.run_turn(3);
    rig.show(3, &third.id);
    assert_eq!(rig.request(&third.id).state, AgentRequestState::Delivered);
}

#[test]
fn a_message_that_waited_long_on_a_busy_agent_is_typed_in_mid_turn() {
    let mut rig = Rig::new(&[2, 3, 4]);
    // Pane 4's agent does not take follow-ups.
    let pane = rig.server.panes.get_mut(&4).unwrap();
    pane.runtime.detected_agent.as_mut().unwrap().agent =
        protocol::AgentIdentity::new("opencode", "OpenCode").into();
    pane.agent.sync_references(&pane.runtime);
    rig.set_state(3, DetectedAgentState::Working);
    rig.set_state(4, DetectedAgentState::Working);
    let early = rig.message(2, 3, "The base branch moved.");
    let held = rig.message(2, 4, "The base branch moved.");
    // The agent names its conversation only after the first message was queued.
    rig.report(3, protocol::AgentState::Working, "s1");
    let late = rig.message(2, 3, "Tests pass.");
    assert_eq!(late.to_native_session.as_deref(), Some("s1"));
    rig.server.pump_agent_requests();
    assert_eq!(rig.request(&early.id).state, AgentRequestState::Queued);

    rig.server.agent_requests.digest_after = Duration::ZERO;
    rig.server.pump_agent_requests();
    for message in [&early, &late] {
        rig.show(3, &message.id);
        let delivered = rig.request(&message.id);
        assert_eq!(delivered.state, AgentRequestState::Delivered);
        assert_eq!(delivered.to_native_session.as_deref(), Some("s1"));
    }
    assert!(rig.typed_into(3, "2 messages (no reply needed)"));
    assert_eq!(rig.request(&held.id).state, AgentRequestState::Queued);
}

#[test]
fn mid_turn_digests_do_not_consume_rider_slots_or_block_reply_later() {
    let mut rig = Rig::new(&[2, 3]);
    rig.server.agent_requests.digest_after = Duration::ZERO;
    let active = rig.ask(Some(2), 3, "Long task");
    assert_eq!(active.state, AgentRequestState::Active);
    rig.set_state(3, DetectedAgentState::Working);

    // More than MAX_RIDERS separate mid-turn digests must all deliver without filling unanswered
    // request rider capacity.
    for round in 0..=MAX_RIDERS + 1 {
        let note = rig.message(2, 3, &format!("Progress note {round}"));
        rig.show(3, &note.id);
        assert_eq!(
            rig.request(&note.id).state,
            AgentRequestState::Delivered,
            "mid-turn digest {round} must not be blocked by MAX_RIDERS"
        );
    }
    let agent = rig.agent(3);
    assert_eq!(
        rig.server.agent_requests.slots[&agent].request_rider_count(),
        0,
        "no-reply digests must not consume unanswered-request rider slots"
    );

    // Because no unanswered rider shares the slot, `--later` still releases the slot so the next
    // request can be taken.
    assert!(rig.server.reply_later(Some(agent.clone()), &active.id).ok);
    assert!(rig.server.agent_requests.answering(&agent).is_none());
}

#[test]
fn an_unseen_digest_must_not_give_its_ack_to_the_primary_question() {
    for ack in [false, true] {
        let mut rig = Rig::new(&[2, 3]);
        rig.server.agent_requests.digest_after = Duration::ZERO;
        let question = rig.ask(Some(2), 3, "Primary question");
        rig.set_state(3, DetectedAgentState::Working);
        let note = rig.message(2, 3, "Status update 0");
        rig.show(3, "[Pasted text #1]");
        rig.publish(3, "Answer to primary question");
        if ack {
            rig.publish(3, "Ack 0");
        }
        rig.set_state(3, DetectedAgentState::Idle);
        assert_eq!(rig.request(&note.id).reason.as_deref(), Some(NOT_TAKEN));
        let result = rig.request(&question.id);
        if ack {
            assert_eq!(
                result.state,
                AgentRequestState::Failed,
                "{:?}",
                result.response
            );
            assert_eq!(result.reason.as_deref(), Some(AMBIGUOUS_ANSWER));
            assert!(result.response.is_none());
            let reply = info(rig.reply(3, &question.id, "Explicit answer"));
            assert_eq!(reply.response.unwrap().content.text, "Explicit answer");
        } else {
            assert_eq!(
                result.response.unwrap().content.text,
                "Answer to primary question"
            );
        }
    }
}

#[test]
fn mid_turn_digests_preserve_response_attribution_across_many_turns() {
    let mut rig = Rig::new(&[2, 3]);
    rig.server.agent_requests.digest_after = Duration::ZERO;
    let request = rig.ask(Some(2), 3, "Primary question");
    assert_eq!(request.state, AgentRequestState::Active);
    rig.set_state(3, DetectedAgentState::Working);

    // Deliver the first mid-turn digest BEFORE publishing the primary answer so the slot is
    // mid-turn and keeps the primary request active across subsequent digest-triggered turns.
    let first_note = rig.message(2, 3, "Status update 0");
    rig.show(3, &first_note.id);
    assert_eq!(
        rig.request(&first_note.id).state,
        AgentRequestState::Delivered
    );
    rig.publish(3, "Answer to primary question");
    rig.server.pump_agent_requests();
    assert_eq!(
        rig.request(&request.id).state,
        AgentRequestState::Active,
        "mid-turn slot must hold the primary request open until the agent rests"
    );
    rig.publish(3, "Ack 0");
    rig.server.pump_agent_requests();

    // Deliver more than MAX_RIDERS additional mid-turn digests, each producing its own response,
    // and assert that retained response payloads stay bounded to MAX_RIDERS + 1.
    let agent = rig.agent(3);
    for round in 1..=MAX_RIDERS + 2 {
        let note = rig.message(2, 3, &format!("Status update {round}"));
        rig.show(3, &note.id);
        assert_eq!(rig.request(&note.id).state, AgentRequestState::Delivered);
        rig.publish(3, &format!("Ack {round}"));
        rig.server.pump_agent_requests();
        assert_eq!(rig.request(&request.id).state, AgentRequestState::Active);
        assert!(
            rig.server.agent_requests.slots[&agent].answers.len() <= MAX_RIDERS + 1,
            "retained run answers must stay bounded to MAX_RIDERS + 1"
        );
    }

    rig.set_state(3, DetectedAgentState::Idle);
    rig.server.pump_agent_requests();
    let answered = rig.request(&request.id);
    assert_eq!(answered.state, AgentRequestState::Answered);
    assert_eq!(
        answered.response.unwrap().content.text,
        "Answer to primary question",
        "digest-triggered follow-up turns must not overwrite or evict the primary request's answer"
    );
}

#[test]
fn already_working_agent_with_mid_turn_digests_attributes_the_primary_request_answer() {
    let mut rig = Rig::new(&[2, 3]);
    rig.server.agent_requests.digest_after = Duration::ZERO;
    // Agent is already working on a user-initiated task before Request A arrives via --now.
    rig.set_state(3, DetectedAgentState::Working);
    let from = rig.agent(2);
    let request = info(rig.server.ask_agent(
        Some(from),
        AgentTarget::Pane(3),
        "Primary request A".into(),
        AskOptions {
            now: true,
            ..AskOptions::default()
        },
    ));
    assert_eq!(request.state, AgentRequestState::Active);

    rig.show(3, &request.id);
    // Six separate mid-turn no-reply digests arrive while the run is in flight.
    for round in 0..6 {
        let note = rig.message(2, 3, &format!("Digest {round}"));
        rig.show(3, &note.id);
        assert_eq!(rig.request(&note.id).state, AgentRequestState::Delivered);
    }

    // The agent publishes its pre-existing user-task answer, Request A's answer, and five
    // digest acknowledgements before the sixth acknowledgement arrives.
    let agent = rig.agent(3);
    for text in [
        "User task answer",
        "Answer to A",
        "Ack 0",
        "Ack 1",
        "Ack 2",
        "Ack 3",
        "Ack 4",
    ] {
        rig.publish(3, text);
        rig.server.pump_agent_requests();
        assert_eq!(rig.request(&request.id).state, AgentRequestState::Active);
        assert!(rig.server.agent_requests.slots[&agent].answers.len() <= MAX_RIDERS + 1);
    }
    rig.publish(3, "Ack 5");
    rig.server.pump_agent_requests();

    rig.set_state(3, DetectedAgentState::Idle);
    rig.server.pump_agent_requests();
    let answered = rig.request(&request.id);
    assert_eq!(answered.state, AgentRequestState::Answered);
    assert_eq!(
        answered.response.unwrap().content.text,
        "Answer to A",
        "shifting attribution after an outstanding pre-request turn must still deliver A's answer"
    );
}

#[test]
fn evicted_attribution_fails_instead_of_assigning_an_unrelated_response() {
    let mut rig = Rig::new(&[2, 3]);
    rig.server.agent_requests.digest_after = Duration::ZERO;
    rig.set_state(3, DetectedAgentState::Working);
    let from = rig.agent(2);
    let request = info(rig.server.ask_agent(
        Some(from),
        AgentTarget::Pane(3),
        "Primary request A".into(),
        AskOptions {
            now: true,
            ..AskOptions::default()
        },
    ));
    assert_eq!(request.state, AgentRequestState::Active);

    rig.show(3, &request.id);
    // Six separate mid-turn digests arrive.
    for round in 0..6 {
        let note = rig.message(2, 3, &format!("Digest {round}"));
        rig.show(3, &note.id);
        assert_eq!(rig.request(&note.id).state, AgentRequestState::Delivered);
    }

    // Six pre-existing turns finish before A's answer, followed by the six digest acks: A's
    // answer sits at seq 6, outside the 5-payload window once provisional attribution shifts.
    // Rather than silently attributing an unrelated ack, finish_request_turn must fail A.
    for pre in 0..6 {
        rig.publish(3, &format!("Pre-existing turn {pre}"));
        rig.server.pump_agent_requests();
    }
    rig.publish(3, "Answer to A");
    rig.server.pump_agent_requests();
    for ack in 0..6 {
        rig.publish(3, &format!("Ack {ack}"));
        rig.server.pump_agent_requests();
    }

    rig.set_state(3, DetectedAgentState::Idle);
    rig.server.pump_agent_requests();
    let settled = rig.request(&request.id);
    assert_eq!(
        settled.state,
        AgentRequestState::Failed,
        "missing evicted answer must fail explicitly rather than return an unrelated ack"
    );
    assert!(settled.response.is_none());
}

#[test]
fn immediate_no_reply_messages_respect_the_protected_storage_budget() {
    let mut rig = Rig::new(&[2, 3]);
    rig.set_state(3, DetectedAgentState::Working);

    let now_no_reply = |rig: &mut Rig, text: &str| {
        let from = rig.agent(2);
        rig.server.ask_agent(
            Some(from),
            AgentTarget::Pane(3),
            text.into(),
            AskOptions {
                now: true,
                no_reply: true,
                ..AskOptions::default()
            },
        )
    };

    let first = info(now_no_reply(&mut rig, "First immediate note"));
    assert_eq!(first.state, AgentRequestState::Active);
    let one = request_bytes(&rig.request(&first.id));
    // Room for two messages total, not three.
    rig.server.agent_requests.protected_budget = 2 * one + one / 2;

    let second = info(now_no_reply(&mut rig, "Second immediate note"));
    assert_eq!(second.state, AgentRequestState::Active);
    assert!(rig.typed_into(3, "Second immediate note"));

    let third = now_no_reply(&mut rig, "Third immediate note");
    assert_eq!(
        code(third),
        Some(ControlErrorCode::Conflict),
        "explicit --now --no-reply must be refused once protected_budget is full"
    );
    let mut stray = Vec::new();
    while let Ok(TerminalPtyEvent::Output(bytes)) =
        rig.typed[&3].recv_timeout(Duration::from_millis(50))
    {
        stray.extend_from_slice(&bytes);
    }
    assert!(
        !String::from_utf8_lossy(&stray).contains("Third immediate note"),
        "refused immediate message must not be written to the PTY"
    );
    assert!(
        rig.server.agent_requests.protected_bytes() <= rig.server.agent_requests.protected_budget
    );
}

#[test]
fn repeated_mid_turn_digests_respect_the_protected_storage_budget() {
    let mut rig = Rig::new(&[2, 3]);
    rig.server.agent_requests.digest_after = Duration::ZERO;
    rig.set_state(3, DetectedAgentState::Working);

    let first = rig.message(2, 3, "First note");
    rig.show(3, &first.id);
    assert_eq!(rig.request(&first.id).state, AgentRequestState::Delivered);
    let one = request_bytes(&rig.request(&first.id));
    // Room for two messages total, not three.
    rig.server.agent_requests.protected_budget = 2 * one + one / 2;

    let second = rig.message(2, 3, "Second note");
    rig.show(3, &second.id);
    assert_eq!(rig.request(&second.id).state, AgentRequestState::Delivered);
    let third = rig.message(2, 3, "Third note");
    assert_eq!(
        rig.request(&third.id).state,
        AgentRequestState::Queued,
        "mid-turn digest must wait once the protected storage budget has no room for it"
    );
    assert!(
        rig.server.agent_requests.protected_bytes() <= rig.server.agent_requests.protected_budget
    );

    // Once the run finishes and frees protected bytes, the waiting message delivers.
    rig.set_state(3, DetectedAgentState::Idle);
    rig.server.pump_agent_requests();
    rig.show(3, &third.id);
    assert_eq!(rig.request(&third.id).state, AgentRequestState::Delivered);
}

#[test]
fn reply_later_keeps_pointer_digests_protected_from_pruning_until_the_agent_stops() {
    let mut rig = Rig::new(&[2, 3]);
    rig.server.agent_requests.digest_after = Duration::ZERO;
    let active = rig.ask(Some(2), 3, "Long task");
    assert_eq!(active.state, AgentRequestState::Active);
    rig.set_state(3, DetectedAgentState::Working);

    // A pointer-sized message arrives mid-turn; the agent defers the active request with `--later`
    // while continuing its run.
    let long = format!("Pointer digest\n{}", "x".repeat(INLINE_PROMPT_BYTES));
    let digest = rig.message(2, 3, &long);
    rig.show(3, &digest.id);
    assert_eq!(rig.request(&digest.id).state, AgentRequestState::Delivered);
    let agent = rig.agent(3);
    assert!(rig.server.reply_later(Some(agent.clone()), &active.id).ok);
    assert!(rig.server.agent_requests.answering(&agent).is_none());

    let push_filler = |server: &mut SessionServer, id: String| {
        server.agent_requests.requests.push(StoredRequest {
            info: AgentRequestInfo {
                id: id.clone(),
                root: id,
                parent: None,
                conversation: None,
                from: None,
                from_native_session: None,
                to: protocol::AgentRef::for_test(99, 1, None),
                to_native_session: None,
                from_label: None,
                to_label: None,
                from_handle: None,
                to_handle: None,
                from_address: None,
                prompt: String::new(),
                state: AgentRequestState::Delivered,
                reason: None,
                response: None,
                created_at_unix_ms: 0,
                updated_at_unix_ms: 0,
                delivery: None,
                delivered_at_unix_ms: Some(0),
                no_reply: true,
            },
            target_agent: "claude".into(),
            resumable_session: None,
            launch: 0,
            depth: 1,
            asked: Instant::now(),
            asker_unconfirmed_since: None,
            later: false,
            delivered_order: None,
        });
    };

    // Push resolved retention past MAX_RESOLVED while pane 3 is still working: the unread pointer
    // digest must survive pruning so the agent can still read it with `agents request`.
    for i in 0..=MAX_RESOLVED {
        push_filler(&mut rig.server, format!("rq_filler_{i}"));
    }
    rig.server.pump_agent_requests();
    assert!(
        rig.server.agent_request(&digest.id).ok,
        "pointer digest must stay protected while its receiving agent is still working"
    );

    // Once pane 3 stops and rests, retention protection lifts and subsequent pruning evicts it.
    rig.set_state(3, DetectedAgentState::Idle);
    push_filler(&mut rig.server, "rq_filler_after_stop".into());
    rig.server.pump_agent_requests();
    assert!(
        !rig.server.agent_request(&digest.id).ok,
        "pointer digest protection must lift once the receiving agent stops"
    );
}

#[test]
fn queued_requests_for_the_same_target_do_not_jump_an_earlier_waiting_request() {
    let mut rig = Rig::new(&[2, 3]);
    let (client, _stream) = super::super::tests::attach_client(&mut rig.server);
    rig.move_to(3, "original");
    publish_rows(&mut rig, client, vec![agent_row("original", true)]);

    // Hold pane 3 busy while queueing a session-bound request, then contradict the row's
    // conversation and queue an unbound request behind it.
    rig.report(3, protocol::AgentState::Working, "original");
    let first = rig.ask(Some(2), 3, "First request");
    assert_eq!(first.state, AgentRequestState::Queued);
    assert_eq!(first.to_native_session.as_deref(), Some("original"));
    rig.report(3, protocol::AgentState::Working, "switching");
    let second = rig.ask(Some(2), 3, "Second request");
    assert_eq!(second.to_native_session, None);

    // Pane 3 stops while still contradicted: `first` waits for the conversation switch, so
    // `second` must not jump ahead of it.
    rig.report(3, protocol::AgentState::Idle, "switching");
    rig.server.pump_agent_requests();
    assert_eq!(rig.request(&first.id).state, AgentRequestState::Queued);
    assert_eq!(
        rig.request(&second.id).state,
        AgentRequestState::Queued,
        "a later queued request must not overtake an earlier waiting request for the same target"
    );
}

#[test]
fn requests_reach_a_target_one_turn_at_a_time() {
    let mut rig = Rig::new(&[2, 3, 4]);

    // Input a headless command writes keeps the pane from settling, so nothing is typed over it;
    // the delivery itself counts as input.
    rig.server.agent_requests.quiet = Duration::from_millis(50);
    let quiet = rig.ask(None, 4, "settle first");
    std::thread::sleep(Duration::from_millis(60));
    rig.server
        .session_write_input(4, b"draft".to_vec())
        .unwrap();
    rig.server.pump_agent_requests();
    assert_eq!(rig.request(&quiet.id).state, AgentRequestState::Queued);
    std::thread::sleep(Duration::from_millis(60));
    rig.server.pump_agent_requests();
    assert_eq!(rig.request(&quiet.id).state, AgentRequestState::Active);
    assert!(
        !rig.server
            .agent_requests
            .stopped_since
            .contains_key(&rig.agent(4))
    );
    rig.server.agent_requests.quiet = Duration::ZERO;

    rig.set_state(3, DetectedAgentState::Working);
    let first = rig.ask(Some(2), 3, "review the parser");
    let second = rig.ask(Some(2), 3, "and the lexer");
    assert_eq!(first.state, AgentRequestState::Queued);
    assert_eq!(first.reason.as_deref(), Some("the agent is working"));
    // Both sides are named as they were when it was asked, so the request keeps naming them after
    // either agent is gone.
    assert_eq!(first.from_label.as_deref(), Some("Claude Code"));
    assert_eq!(first.to_label.as_deref(), Some("Claude Code"));

    rig.set_state(3, DetectedAgentState::Idle);
    assert_eq!(rig.request(&first.id).state, AgentRequestState::Active);
    let waiting = rig.request(&second.id);
    assert_eq!(waiting.state, AgentRequestState::Queued);
    assert_eq!(
        waiting.reason,
        Some(format!(
            "waiting for the agent to finish request `{}`",
            first.id
        ))
    );
    assert!(rig.typed_into(
        3,
        &format!("rozi agents reply {} --format text --stdin", first.id)
    ));

    // An approval dialog is not the end of the turn.
    rig.set_state(3, DetectedAgentState::Working);
    rig.set_state(3, DetectedAgentState::Blocked);
    assert_eq!(rig.request(&first.id).state, AgentRequestState::Active);
    assert_eq!(rig.request(&second.id).state, AgentRequestState::Queued);

    rig.server
        .panes
        .get_mut(&3)
        .unwrap()
        .screen_mut()
        .process_bytes(b"parser is fine");
    rig.set_state(3, DetectedAgentState::Idle);
    let answered = rig.request(&first.id);
    assert_eq!(answered.state, AgentRequestState::Answered);
    let response = answered.response.unwrap();
    assert_eq!(response.content.source, AgentResponseSource::Terminal);
    assert!(response.content.text.contains("parser is fine"));
    assert_eq!(rig.request(&second.id).state, AgentRequestState::Active);

    // An integration's answer published after delivery beats the screen, without the turn ending.
    rig.publish(3, "the lexer is fine");
    rig.server.pump_agent_requests();
    let answered = rig.request(&second.id);
    assert_eq!(answered.state, AgentRequestState::Answered);
    assert_eq!(answered.response.unwrap().content.text, "the lexer is fine");
}

#[test]
fn a_request_asked_now_is_typed_in_mid_turn_unless_that_is_unsafe() {
    let mut rig = Rig::new(&[3]);
    let ask_now = |rig: &mut Rig, text: &str| rig.ask_now(3, text);
    // A dialog, or a draft someone is typing, refuses it, and nothing is asked.
    rig.set_state(3, DetectedAgentState::Blocked);
    assert_eq!(
        code(ask_now(&mut rig, "review")),
        Some(ControlErrorCode::AgentBlocked)
    );
    rig.set_state(3, DetectedAgentState::Working);
    let quiet = Duration::from_millis(100);
    rig.server.agent_requests.quiet = quiet;
    rig.server
        .session_write_input(3, b"draft".to_vec())
        .unwrap();
    assert_eq!(
        code(ask_now(&mut rig, "review")),
        Some(ControlErrorCode::Conflict)
    );
    assert!(rig.server.agent_requests.requests.is_empty());
    std::thread::sleep(quiet);

    // Typed in while the agent works, and a second one joins the run the first is answered in:
    // a request's own typing is not someone else's draft.
    let first = info(ask_now(&mut rig, "review the parser"));
    assert_eq!(first.state, AgentRequestState::Active);
    assert_eq!(first.reason.as_deref(), Some(DELIVERED_MID_TURN));
    assert!(first.delivered_at_unix_ms.is_some());
    assert!(rig.typed_into(3, &format!("Request {}", first.id)));
    let second = info(ask_now(&mut rig, "and the lexer"));
    assert_eq!(second.state, AgentRequestState::Active);

    rig.show(3, &second.id);
    // The turn under way ends and the agent goes straight on to what was typed in, so nothing is
    // answered from the screen until it rests.
    rig.set_state(3, DetectedAgentState::Idle);
    rig.set_state(3, DetectedAgentState::Working);
    assert!(rig.reply(3, &first.id, "the parser is fine").ok);
    rig.server
        .panes
        .get_mut(&3)
        .unwrap()
        .screen_mut()
        .process_bytes(b"the lexer is fine");
    rig.set_state(3, DetectedAgentState::Idle);
    assert_eq!(rig.request(&second.id).state, AgentRequestState::Active);
    std::thread::sleep(quiet);
    rig.server.pump_agent_requests();
    let answered = rig.request(&second.id);
    assert_eq!(answered.state, AgentRequestState::Answered);
    assert!(
        answered
            .response
            .unwrap()
            .content
            .text
            .contains("the lexer is fine")
    );

    // Typed in within the quiet window a queued request waits out; cancelling it then says the
    // agent already has it.
    let third = info(ask_now(&mut rig, "and the docs"));
    assert_eq!(third.reason.as_deref(), Some(DELIVERED));
    let cancelled = info(rig.server.cancel_request(None, &third.id));
    assert!(
        cancelled
            .reason
            .unwrap()
            .contains("after it was typed into the agent")
    );
}

#[test]
fn antigravity_pro_quota_interrupts_a_pending_request_await() {
    let mut rig = Rig::new(&[3]);
    let (client, mut stream) = add_client(&mut rig.server);
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let agents = rig.server.settings.agents.clone();
    let pane = rig.server.panes.get_mut(&3).unwrap();
    pane.agent.identity = Some("antigravity".into());
    pane.runtime.detected_agent.as_mut().unwrap().agent =
        agents.by_id("antigravity").unwrap().identity.clone();
    pane.agent.sync_references(&pane.runtime);
    let request = rig.ask(None, 3, "Review this.");
    assert_eq!(request.state, AgentRequestState::Active);
    let reply = ReplyTo::Headless {
        capabilities: protocol::Capabilities::current(),
        effective_protocol: PROTOCOL_VERSION,
        permission: protocol::Permission::View,
    };
    assert!(
        rig.server
            .register_request_await(client, None, &request.id, None, reply.clone())
            .is_none()
    );

    // The program reports an error while the screen says when its quota resets.
    let screen = crate::agent_detection::fixtures::antigravity_pro_quota();
    let pane = rig.server.panes.get_mut(&3).unwrap();
    pane.screen_mut().resize(24, 80);
    pane.screen_mut().set_program_status_enabled(true);
    pane.screen_mut()
        .process_bytes(b"\x1b]7501;state=error:app=agy\x07");
    pane.screen_mut()
        .process_bytes(screen.replace('\n', "\r\n").as_bytes());
    pane.runtime.detected_agent =
        super::super::runtime::derive_detected_agent(pane, Some(&agents), None, None, false);
    rig.server.sync_pane_runtime(None, 3, 1);
    assert!(
        !rig.server.holds_agent_wait(client),
        "the quota must release the wait"
    );
    let runtime = rig.server.current_agent_runtime(&request.to).unwrap();
    assert_eq!(runtime.state, protocol::AgentState::Error);
    assert_eq!(
        runtime.usage_limit().unwrap().reset.as_deref(),
        Some("in 2h17m49s")
    );
    rig.server.flush_clients();
    let ServerMessage::SessionControlResult { response, .. } =
        protocol::read_frame(&mut stream).unwrap()
    else {
        panic!("expected an await result")
    };
    assert_eq!(response.code, Some(ControlErrorCode::AgentBlocked));
    assert!(response.error.unwrap().contains("resets in 2h17m49s"));
    assert_eq!(rig.request(&request.id).state, AgentRequestState::Active);

    // A second ask sees the limit immediately and keeps its place until the reset.
    let queued = rig.ask(None, 3, "And the tests?");
    assert_eq!(queued.state, AgentRequestState::Queued);
    let response = rig
        .server
        .register_request_await(client, None, &queued.id, None, reply)
        .expect("an existing quota warning must refuse the wait immediately");
    assert_eq!(response.code, Some(ControlErrorCode::AgentBlocked));
    assert!(response.error.unwrap().contains("resets in 2h17m49s"));
}

/// A usage limit is a notice, not a dialog: a request asked now still reaches the composer. But
/// nothing answers it before the reset, which can be hours away, so its await says so at once.
#[test]
fn an_agent_at_its_usage_limit_takes_a_request_now_and_its_await_says_why() {
    let mut rig = Rig::new(&[3]);
    let pane = rig.server.panes.get_mut(&3).unwrap();
    pane.runtime.detected_agent.as_mut().unwrap().blocker = Some(
        protocol::AgentBlocker {
            kind: protocol::AgentBlocker::USAGE_LIMIT.into(),
            reset: Some("2pm".into()),
        }
        .into(),
    );
    rig.set_state(3, DetectedAgentState::Blocked);

    let request = info(rig.ask_now(3, "review the parser"));
    assert_eq!(request.state, AgentRequestState::Active);
    let reply = ReplyTo::Headless {
        capabilities: protocol::Capabilities::current(),
        effective_protocol: PROTOCOL_VERSION,
        permission: crate::session::protocol::Permission::View,
    };
    let awaited = rig
        .server
        .register_request_await(7, None, &request.id, None, reply)
        .expect("answered at once");
    assert_eq!(awaited.code, Some(ControlErrorCode::AgentBlocked));
    assert!(awaited.error.unwrap().contains("resets 2pm"));
}

#[test]
fn a_submitted_agent_prompt_does_not_count_as_someone_typing() {
    let mut rig = Rig::new(&[3, 4]);
    rig.server.agent_requests.quiet = QUIET_WINDOW;
    let control = |rig: &mut Rig, command: ControlCommand| {
        let messages = rig.server.handle_session_control(
            0,
            "requests-test".into(),
            PROTOCOL_VERSION,
            protocol::MIN_SUPPORTED_PROTOCOL,
            Some(protocol::Capabilities::current()),
            ControlRequest {
                command,
                source_pane: None,
                source_session: None,
                extension: None,
                caller_context: None,
                credential: None,
            },
        );
        let Some((_, ServerMessage::SessionControlResult { response, .. })) =
            messages.into_iter().next()
        else {
            panic!("a control result")
        };
        response
    };
    let prompt_cmd = |pane: PaneId, text: &str, allow_working: bool| ControlCommand::AgentPrompt {
        target: AgentTarget::Pane(pane),
        prompt: text.into(),
        wait: None,
        timeout_ms: None,
        allow_working,
        capture: None,
        result: false,
    };

    // Repro: `agents prompt` submits text + Enter, agent starts working, then `ask --now`
    // within the quiet window must succeed instead of being refused as someone typing.
    assert!(control(&mut rig, prompt_cmd(3, "long task", false)).ok);
    rig.set_state(3, DetectedAgentState::Working);
    let pong = info(rig.ask_now(3, "PONG"));
    assert_eq!(pong.state, AgentRequestState::Active);
    assert!(rig.typed_into(3, "PONG"));

    // An attached UI forwarding `agents prompt` leaves no draft either.
    let (client, _stream) = attach_client(&mut rig.server);
    let attached_messages = rig.server.handle_attached_control(
        client,
        1,
        ControlRequest {
            command: prompt_cmd(3, "attached prompt", true),
            source_pane: None,
            source_session: None,
            extension: None,
            caller_context: None,
            credential: None,
        },
    );
    assert!(matches!(
        attached_messages.as_slice(),
        [(_, ServerMessage::AttachedControlResult { response, .. })] if response.ok
    ));
    let followup = info(rig.ask_now(3, "after attached prompt"));
    assert_eq!(followup.state, AgentRequestState::Active);

    // Real typing — keyboard input, `send-text`, and `send-keys` — still refuses `--now`.
    let generation = rig.server.panes[&3].generation;
    rig.server
        .accept_pane_input(client, 3, false, generation, b"draft", true);
    assert_eq!(
        code(rig.ask_now(3, "blocked by keyboard")),
        Some(ControlErrorCode::Conflict)
    );
    // Submitting a prompt clears any prior draft mark; subsequent `send-text` marks typing again.
    assert!(control(&mut rig, prompt_cmd(3, "submit over draft", true)).ok);
    assert_eq!(
        info(rig.ask_now(3, "after submit")).state,
        AgentRequestState::Active
    );
    assert!(
        control(
            &mut rig,
            ControlCommand::SendText {
                target: Some(3),
                text: "partial".into(),
                wait: None,
                capture: None,
                scale: None,
            }
        )
        .ok
    );
    assert_eq!(
        code(rig.ask_now(3, "blocked by send-text")),
        Some(ControlErrorCode::Conflict)
    );
    rig.set_state(4, DetectedAgentState::Working);
    assert!(
        control(
            &mut rig,
            ControlCommand::SendKeys {
                target: Some(4),
                keys: vec!["x".into()],
                literal: true,
                wait: None,
                capture: None,
                scale: None,
            }
        )
        .ok
    );
    assert_eq!(
        code(rig.ask_now(4, "blocked by send-keys")),
        Some(ControlErrorCode::Conflict)
    );

    // Ordinary queued delivery after an `agents prompt` is not delayed by a bogus `pane_input`
    // entry, while an idle pane that just received `agents prompt` resets its stopped timer so a
    // waiting queued request does not barge in before the agent reacts.
    rig.set_state(4, DetectedAgentState::Idle);
    assert!(control(&mut rig, prompt_cmd(4, "quick prompt", false)).ok);
    assert!(!rig.server.agent_requests.pane_input.contains_key(&4));
    let target4 = rig.agent(4);
    let queued = rig.ask(None, 4, "queued after prompt");
    assert_eq!(queued.state, AgentRequestState::Queued);
    let before_quiet = Instant::now() - QUIET_WINDOW;
    *rig.server
        .agent_requests
        .stopped_since
        .get_mut(&target4)
        .unwrap() = before_quiet;
    if let Some((_, since)) = rig.server.agent_requests.screens.get_mut(&4) {
        *since = before_quiet;
    }
    // Another `agents prompt` while idle clears `stopped_since`, so `queued` waits a fresh window.
    assert!(control(&mut rig, prompt_cmd(4, "second idle prompt", false)).ok);
    assert!(
        !rig.server
            .agent_requests
            .stopped_since
            .contains_key(&target4)
    );
    rig.server.pump_agent_requests();
    assert_eq!(rig.request(&queued.id).state, AgentRequestState::Queued);
    // Once the agent finishes and stays quiet, delivery proceeds without expiring `pane_input`.
    *rig.server
        .agent_requests
        .stopped_since
        .get_mut(&target4)
        .unwrap() = Instant::now() - QUIET_WINDOW;
    if let Some((_, since)) = rig.server.agent_requests.screens.get_mut(&4) {
        *since = Instant::now() - QUIET_WINDOW;
    }
    rig.server.pump_agent_requests();
    assert_eq!(rig.request(&queued.id).state, AgentRequestState::Active);
}

#[test]
fn requests_typed_into_one_run_keep_their_own_answers() {
    let mut rig = Rig::new(&[3]);
    let quiet = Duration::from_millis(100);
    rig.server.agent_requests.quiet = quiet;
    rig.set_state(3, DetectedAgentState::Working);
    let first = info(rig.ask_now(3, "review the parser"));
    let second = info(rig.ask_now(3, "start the benchmarks"));
    let third = info(rig.ask_now(3, "and the lexer"));

    rig.show(3, &first.id);
    rig.show(3, &third.id);
    // The agent answers each in a turn of its own, through its integration alone; the second
    // promises a later reply, and its turn's answer is still its own.
    let turn = |rig: &mut Rig, answer: &str| {
        rig.publish(3, answer);
        rig.set_state(3, DetectedAgentState::Idle);
        rig.set_state(3, DetectedAgentState::Working);
        rig.server.pump_agent_requests();
    };
    turn(&mut rig, "the parser is fine");
    let agent = rig.agent(3);
    assert!(rig.server.reply_later(Some(agent), &second.id).ok);
    turn(&mut rig, "started the benchmarks");
    rig.publish(3, "the lexer is fine");
    rig.set_state(3, DetectedAgentState::Idle);
    std::thread::sleep(quiet);
    rig.server.pump_agent_requests();
    let answer = |rig: &Rig, id: &str| {
        let request = rig.request(id);
        assert_eq!(request.state, AgentRequestState::Answered);
        request.response.unwrap().content.text
    };
    assert_eq!(answer(&rig, &first.id), "the parser is fine");
    assert_eq!(answer(&rig, &third.id), "the lexer is fine");
    let promised = rig.request(&second.id);
    assert_eq!(promised.state, AgentRequestState::Active);
    assert!(promised.response.is_none());

    // A run takes only so many requests typed in after its first.
    for index in 0..=MAX_RIDERS {
        let asked = info(rig.ask_now(3, &format!("question {index}")));
        assert_eq!(asked.state, AgentRequestState::Active);
    }
    assert_eq!(
        code(rig.ask_now(3, "one too many")),
        Some(ControlErrorCode::Conflict)
    );
}

#[test]
fn a_turn_is_answered_from_the_screen_only_once_the_screen_stops_changing() {
    let mut rig = Rig::new(&[3]);
    let request = rig.ask(None, 3, "summarize");
    let quiet = Duration::from_millis(100);
    rig.server.agent_requests.quiet = quiet;
    let write = |rig: &mut Rig, text: &[u8]| {
        rig.server
            .panes
            .get_mut(&3)
            .unwrap()
            .screen_mut()
            .process_bytes(text);
    };
    rig.set_state(3, DetectedAgentState::Working);
    write(&mut rig, b"the summary so far");
    // The agent reports the end of its turn while it is still writing its answer out.
    rig.set_state(3, DetectedAgentState::Idle);
    write(&mut rig, b" and the rest");
    rig.server.pump_agent_requests();
    assert_eq!(rig.request(&request.id).state, AgentRequestState::Active);
    std::thread::sleep(quiet);
    rig.server.pump_agent_requests();
    let answered = rig.request(&request.id);
    assert_eq!(answered.state, AgentRequestState::Answered);
    let text = answered.response.unwrap().content.text;
    assert!(text.ends_with("the rest"), "{text:?}");
}

#[test]
fn a_request_answered_later_outlives_its_turn_until_the_reply() {
    let mut rig = Rig::new(&[2, 3]);
    let first = rig.ask(Some(2), 3, "run the slow suite");
    let second = rig.ask(Some(2), 3, "and then this");
    assert!(rig.typed_into(
        3,
        &format!("rozi agents reply {} --format text --later", first.id)
    ));
    rig.set_state(3, DetectedAgentState::Working);

    // Only the agent the request went to can promise a later answer.
    let caller = rig.agent(2);
    assert_eq!(
        code(rig.server.reply_later(Some(caller), &first.id)),
        Some(ControlErrorCode::NotPermitted)
    );
    let target = rig.agent(3);
    let deferred = info(rig.server.reply_later(Some(target.clone()), &first.id));
    assert_eq!(deferred.state, AgentRequestState::Active);
    assert_eq!(
        code(rig.server.reply_later(Some(target), &second.id)),
        Some(ControlErrorCode::Conflict),
        "a queued request is not delivered yet"
    );
    // What the agent asks while it owes the answer belongs to the request it owes.
    let follow_up = rig.ask(Some(3), 2, "which tests are slow?");
    assert_eq!(follow_up.parent.as_deref(), Some(first.id.as_str()));

    // The turn ends on a background command: nothing is read from the screen, and the agent is
    // free to take the next request.
    rig.server
        .panes
        .get_mut(&3)
        .unwrap()
        .screen_mut()
        .process_bytes(b"started the suite in the background");
    rig.set_state(3, DetectedAgentState::Idle);
    assert_eq!(
        rig.runs(3),
        (1, 1),
        "the deferred request's run stays quiet"
    );
    let waiting = rig.request(&first.id);
    assert_eq!(waiting.state, AgentRequestState::Active);
    assert!(waiting.response.is_none());
    assert_eq!(rig.request(&second.id).state, AgentRequestState::Active);

    let answered = info(rig.reply(3, &first.id, "the suite passed"));
    assert_eq!(answered.state, AgentRequestState::Answered);
    assert_eq!(answered.response.unwrap().content.text, "the suite passed");

    // A promised answer in no known conversation fails once its agent exits.
    let target = rig.agent(3);
    rig.server.reply_later(Some(target), &second.id);
    let pane = rig.server.panes.get_mut(&3).unwrap();
    pane.runtime.detected_agent = None;
    pane.agent.sync_references(&pane.runtime);
    rig.server.pump_agent_requests();
    let failed = rig.request(&second.id);
    assert_eq!(failed.state, AgentRequestState::Failed);
    assert_eq!(failed.reason.as_deref(), Some("the agent exited"));
}

#[test]
fn an_agent_owing_several_requests_names_the_one_it_asks_for() {
    let mut rig = Rig::new(&[2, 3, 4]);
    let first = rig.ask(Some(2), 3, "run the slow suite");
    assert!(rig.typed_into(
        3,
        &format!("rozi agents reply {} --format text --later", first.id)
    ));
    info(rig.server.reply_later(Some(rig.agent(3)), &first.id));
    let second = rig.ask(Some(4), 3, "run the fuzzer");
    assert!(rig.typed_into(
        3,
        &format!("rozi agents reply {} --format text --later", second.id)
    ));
    info(rig.server.reply_later(Some(rig.agent(3)), &second.id));

    // Neither delivery was observed working. Deferring must not hide the next user run.
    rig.run_turn(3);
    assert_eq!(rig.runs(3), (1, 0));

    // Either promise could be the one asking, so the ask must say which.
    let from = rig.agent(3);
    let mut ask = |parent: Option<&str>| {
        rig.server.ask_agent(
            Some(from.clone()),
            AgentTarget::Pane(2),
            "which tests are slow?".into(),
            AskOptions {
                parent,
                follows: None,
                asker_label: None,
                asker_address: None,
                now: false,
                no_reply: false,
            },
        )
    };
    assert_eq!(code(ask(None)), Some(ControlErrorCode::InvalidArgument));
    assert_eq!(
        code(ask(Some("elsewhere"))),
        Some(ControlErrorCode::NotPermitted)
    );
    let follow_up = info(ask(Some(&first.id)));
    assert_eq!(follow_up.parent.as_deref(), Some(first.id.as_str()));
    // So the asker of the first request cannot wait for it while it blocks the answer.
    let asker = rig.agent(2);
    assert_eq!(
        rig.server
            .agent_requests
            .await_cycle(Some(&asker), &first.id)
            .map(|info| info.id.as_str()),
        Some(follow_up.id.as_str())
    );
}

/// An agent exits in its pane: its hooks, its screen detection, and the row a publisher lists it
/// under all go, the row before or after the agent. A request it owes, whether it promised to
/// reply later or not, waits for the agent to resume, and only the same conversation answers it.
#[test]
fn an_open_request_survives_an_agent_restart_only_in_its_original_conversation() {
    for deferred in [false, true] {
        for rows_first in [false, true] {
            for resumed_session in ["original", "different"] {
                let case = format!("deferred={deferred} rows_first={rows_first} {resumed_session}");
                let mut rig = Rig::new(&[3]);
                let (client, _stream) = super::super::tests::attach_client(&mut rig.server);
                let publish_row = |rig: &mut Rig, native_session: Option<&str>| {
                    let rows = native_session
                        .map_or_else(Vec::new, |session| vec![agent_row(session, true)]);
                    publish_rows(rig, client, rows);
                    rig.server.pump_agent_requests();
                };
                let set_agent = |rig: &mut Rig, detected: Option<protocol::DetectedAgent>| {
                    let pane = rig.server.panes.get_mut(&3).unwrap();
                    let before = pane.agent.agent_states(&pane.runtime);
                    pane.runtime.integration = None;
                    // An agent coming back is a new launch of it.
                    if detected.is_some() {
                        pane.runtime.agent_launch += 1;
                    }
                    pane.runtime.detected_agent = detected;
                    pane.agent.observe(before, &pane.runtime);
                    rig.server.pump_agent_requests();
                };
                rig.move_to(3, "original");
                publish_row(&mut rig, Some("original"));
                let first = rig.agent(3);
                let request = rig.ask(None, 3, "Wait for the long check and reply.");
                assert_eq!(request.state, AgentRequestState::Active, "{case}");
                assert!(rig.typed_into(3, "Wait for the long check and reply."));
                if deferred {
                    assert!(rig.server.reply_later(Some(first.clone()), &request.id).ok);
                }

                let detected = rig.server.panes[&3].runtime.detected_agent.clone();
                if rows_first {
                    rig.server.panes.get_mut(&3).unwrap().runtime.integration = None;
                    publish_row(&mut rig, None);
                }
                set_agent(&mut rig, None);
                publish_row(&mut rig, None);
                let waiting = rig.request(&request.id);
                assert_eq!(waiting.state, AgentRequestState::Active, "{case}");
                assert_eq!(
                    waiting.reason.as_deref(),
                    Some(WAITING_FOR_RESUME),
                    "{case}"
                );

                set_agent(&mut rig, detected);
                rig.move_to(3, resumed_session);
                publish_row(&mut rig, Some(resumed_session));
                assert_ne!(rig.agent(3), first);
                if resumed_session == "original" {
                    assert!(
                        !rig.server
                            .reply_to_request(Some(first), &request.id, "stale answer".into())
                            .ok
                    );
                    assert!(rig.reply(3, &request.id, "The check passed.").ok, "{case}");
                    assert_eq!(rig.request(&request.id).state, AgentRequestState::Answered);
                } else {
                    let failed = rig.request(&request.id);
                    assert_eq!(failed.state, AgentRequestState::Failed, "{case}");
                    assert_eq!(
                        failed.reason.as_deref(),
                        Some("the agent moved to another conversation"),
                        "{case}"
                    );
                    assert!(!rig.reply(3, &request.id, "wrong conversation").ok);
                }
            }
        }
    }
}

#[test]
fn replacing_the_pane_generation_fails_requests_even_for_the_same_conversation() {
    for deferred in [false, true] {
        let mut rig = Rig::new(&[3]);
        rig.move_to(3, "original");
        let target = rig.agent(3);
        let request = rig.ask(None, 3, "Wait for the check and reply.");
        assert_eq!(request.state, AgentRequestState::Active);
        if deferred {
            assert!(rig.server.reply_later(Some(target.clone()), &request.id).ok);
        }

        let pane = rig.server.panes.get_mut(&3).unwrap();
        pane.generation += 1;
        pane.runtime.integration = None;
        pane.agent.sync_references(&pane.runtime);
        rig.move_to(3, "original");
        let replacement = rig.agent(3);
        assert_ne!(replacement.pane.generation, target.pane.generation);

        rig.server.pump_agent_requests();
        let failed = rig.request(&request.id);
        assert_eq!(
            failed.state,
            AgentRequestState::Failed,
            "deferred={deferred}"
        );
        assert_eq!(failed.to, target);
        assert!(
            failed
                .reason
                .as_deref()
                .unwrap_or_default()
                .contains("pane 3 has been replaced")
        );
        assert!(
            !rig.reply(3, &request.id, "reply from the replacement pane")
                .ok
        );
    }
}

/// Within one launch, an agent that owes a promised answer can show another conversation and come
/// back. The request waits meanwhile and only the conversation it is bound to answers it.
#[test]
fn a_promised_answer_waits_while_its_agent_shows_another_conversation() {
    let mut rig = Rig::new(&[3]);
    let request = rig.ask(None, 3, "run the slow suite");
    assert!(rig.typed_into(
        3,
        &format!("rozi agents reply {} --format text --later", request.id)
    ));
    let target = rig.agent(3);
    info(rig.server.reply_later(Some(target.clone()), &request.id));

    // Delivered before the agent named its conversation, the request binds to the first one. Two
    // reports read in one server iteration still see it bound in between.
    rig.move_to(3, "conversation a");
    rig.move_to(3, "conversation b");
    rig.server.pump_agent_requests();
    let waiting = rig.request(&request.id);
    assert_eq!(waiting.state, AgentRequestState::Active);
    assert_eq!(waiting.to_native_session.as_deref(), Some("conversation a"));
    assert!(!rig.reply(3, &request.id, "From the wrong conversation.").ok);

    rig.move_to(3, "conversation a");
    rig.server.pump_agent_requests();
    assert!(rig.reply(3, &request.id, "The suite passed.").ok);
    assert_eq!(rig.request(&request.id).state, AgentRequestState::Answered);
}

/// A publisher and the agent's own report can each be first to say the agent switched
/// conversations. Switching away and back within one launch keeps a promised answer open.
#[test]
fn a_promised_answer_survives_a_switch_back_in_either_update_order() {
    for rows_first in [false, true] {
        let case = format!("rows_first={rows_first}");
        let mut rig = Rig::new(&[3]);
        let (client, _stream) = super::super::tests::attach_client(&mut rig.server);
        let switch = |rig: &mut Rig, to: &str, from: &str| {
            let rows = vec![agent_row(to, true), agent_row(from, false)];
            if rows_first {
                publish_rows(rig, client, rows);
                rig.server.pump_agent_requests();
                rig.move_to(3, to);
            } else {
                rig.move_to(3, to);
                rig.server.pump_agent_requests();
                publish_rows(rig, client, rows);
            }
            rig.server.pump_agent_requests();
        };
        rig.move_to(3, "a");
        publish_rows(
            &mut rig,
            client,
            vec![agent_row("a", true), agent_row("b", false)],
        );
        let request = rig.ask(None, 3, "Check and answer later.");
        assert_eq!(request.state, AgentRequestState::Active, "{case}");
        assert!(rig.server.reply_later(Some(rig.agent(3)), &request.id).ok);

        switch(&mut rig, "b", "a");
        assert_eq!(
            rig.request(&request.id).state,
            AgentRequestState::Active,
            "{case}"
        );
        switch(&mut rig, "a", "b");
        let open = rig.request(&request.id);
        assert_eq!(open.state, AgentRequestState::Active, "{case}: {open:?}");
        assert!(rig.reply(3, &request.id, "The check passed.").ok, "{case}");
        assert_eq!(
            rig.request(&request.id).state,
            AgentRequestState::Answered,
            "{case}"
        );
    }
}

#[test]
fn a_queued_question_survives_a_brief_disagreement_about_the_asker() {
    let mut rig = Rig::new(&[2, 3]);
    let (client, _stream) = attach_client(&mut rig.server);
    rig.report(3, protocol::AgentState::Working, "original");
    publish_rows(&mut rig, client, vec![agent_row("original", true)]);
    rig.set_state(2, DetectedAgentState::Working);
    let request = rig.ask(Some(3), 2, "Check this.");
    assert_eq!(request.state, AgentRequestState::Queued);
    assert_eq!(request.from_native_session.as_deref(), Some("original"));

    // The target becomes ready before the hook and published row agree again.
    rig.report(3, protocol::AgentState::Working, "other");
    rig.set_state(2, DetectedAgentState::Idle);
    rig.server.pump_agent_requests();
    let queued = rig.request(&request.id);
    assert_eq!(
        queued.state,
        AgentRequestState::Queued,
        "{:?}",
        queued.reason
    );
    assert_eq!(queued.from_native_session, request.from_native_session);

    rig.report(3, protocol::AgentState::Working, "original");
    rig.server.pump_agent_requests();
    assert_eq!(rig.request(&request.id).state, AgentRequestState::Active);
    assert!(rig.typed_into(2, &request.id));
}

#[test]
fn a_queued_question_binds_to_the_askers_first_known_conversation_and_cancels_on_change() {
    let mut rig = Rig::new(&[2, 3]);
    rig.set_state(2, DetectedAgentState::Working);
    let request = rig.ask(Some(3), 2, "Check this.");
    assert_eq!(request.from_native_session, None);
    rig.move_to(3, "original");
    rig.server.pump_agent_requests();
    assert_eq!(
        rig.request(&request.id).from_native_session.as_deref(),
        Some("original")
    );
    rig.move_to(3, "different");
    rig.set_state(2, DetectedAgentState::Idle);
    rig.server.pump_agent_requests();
    let cancelled = rig.request(&request.id);
    assert_eq!(cancelled.state, AgentRequestState::Cancelled);
    assert_eq!(
        cancelled.reason.as_deref(),
        Some("the asking agent moved to another conversation")
    );
    assert_eq!(cancelled.delivered_at_unix_ms, None);
}

#[test]
fn an_unconfirmed_asker_cannot_hold_up_the_queue_indefinitely() {
    let mut rig = Rig::new(&[2, 3]);
    let (client, _stream) = attach_client(&mut rig.server);
    publish_rows(&mut rig, client, vec![agent_row("original", true)]);
    rig.set_state(2, DetectedAgentState::Working);
    let request = rig.ask(Some(3), 2, "Check this.");
    let next = rig.ask(None, 2, "Next.");
    let mut row = agent_row("original", true);
    row.native_session = None;
    publish_rows(&mut rig, client, vec![row]);
    rig.set_state(2, DetectedAgentState::Idle);
    rig.server.pump_agent_requests();
    assert_eq!(rig.request(&request.id).state, AgentRequestState::Queued);
    assert_eq!(rig.request(&next.id).state, AgentRequestState::Queued);

    let stored = rig.server.agent_requests.get_mut(&request.id).unwrap();
    *stored.asker_unconfirmed_since.as_mut().unwrap() -= SWITCH_WINDOW;
    rig.server.pump_agent_requests();
    let cancelled = rig.request(&request.id);
    assert_eq!(cancelled.state, AgentRequestState::Cancelled);
    assert_eq!(
        cancelled.reason.as_deref(),
        Some("could not confirm the asking agent's conversation")
    );
    assert_eq!(rig.request(&next.id).state, AgentRequestState::Active);
}

/// While a publisher and the agent's own report disagree about the conversation on screen, a
/// request owed in the current turn stays tied to that turn instead of becoming a promised answer.
#[test]
fn a_brief_disagreement_about_the_conversation_leaves_a_turns_request_in_its_turn() {
    for rows_first in [false, true] {
        let case = format!("rows_first={rows_first}");
        let mut rig = Rig::new(&[3]);
        let (client, _stream) = super::super::tests::attach_client(&mut rig.server);
        rig.move_to(3, "a");
        let rows_on =
            |active: &str, other: &str| vec![agent_row(active, true), agent_row(other, false)];
        publish_rows(&mut rig, client, rows_on("a", "b"));
        let request = rig.ask(None, 3, "Check this.");
        assert_eq!(request.state, AgentRequestState::Active, "{case}");

        // Only one side has moved to `b` before the switch is undone.
        if rows_first {
            publish_rows(&mut rig, client, rows_on("b", "a"));
        } else {
            rig.move_to(3, "b");
        }
        rig.server.pump_agent_requests();
        if rows_first {
            publish_rows(&mut rig, client, rows_on("a", "b"));
        } else {
            rig.move_to(3, "a");
        }
        rig.server.pump_agent_requests();

        let stored = rig.server.agent_requests.get(&request.id).unwrap();
        assert!(!stored.later, "{case}: {:?}", stored.info);
        assert_eq!(stored.info.state, AgentRequestState::Active, "{case}");
        assert!(
            rig.server.agent_requests.slots.contains_key(&request.to),
            "{case}: the turn still owns the request"
        );
    }
}

/// A disagreement that never settles gives up on the turn's request and frees the agent for the
/// requests queued behind it.
#[test]
fn a_disagreement_that_never_settles_releases_the_turn() {
    let mut rig = Rig::new(&[3]);
    let (client, _stream) = super::super::tests::attach_client(&mut rig.server);
    rig.move_to(3, "a");
    publish_rows(&mut rig, client, vec![agent_row("a", true)]);
    let request = rig.ask(None, 3, "Check this.");
    assert_eq!(request.state, AgentRequestState::Active);
    let next = rig.ask(None, 3, "Then this.");
    assert_eq!(next.state, AgentRequestState::Queued);

    rig.move_to(3, "b");
    rig.server.pump_agent_requests();
    assert_eq!(rig.request(&request.id).state, AgentRequestState::Active);
    assert_eq!(rig.request(&next.id).state, AgentRequestState::Queued);

    rig.server.agent_requests.switch_window = Duration::ZERO;
    rig.server.pump_agent_requests();
    let failed = rig.request(&request.id);
    assert_eq!(failed.state, AgentRequestState::Failed);
    assert_eq!(failed.reason.as_deref(), Some(UNSETTLED_SWITCH));
    assert!(!rig.server.agent_requests.slots.contains_key(&request.to));
    // Bound to `a`, the next request waits for the switch to settle, not for the old turn.
    let queued = rig.request(&next.id);
    assert_eq!(queued.state, AgentRequestState::Queued);
    assert_eq!(
        queued.reason.as_deref(),
        Some("the agent is switching conversations")
    );
    rig.move_to(3, "a");
    rig.server.pump_agent_requests();
    assert_eq!(rig.request(&next.id).state, AgentRequestState::Active);
}

/// The request lists queued for `client` and not yet sent, in order.
fn request_lists(server: &SessionServer, client: ClientId) -> Vec<Vec<String>> {
    use super::super::tests::{DecodedOutboxFrame, decode_outbox_frames};
    decode_outbox_frames(server.client(client).expect("attached client"))
        .into_iter()
        .filter_map(|frame| match frame {
            DecodedOutboxFrame::Control(message) => match *message {
                protocol::ServerMessage::AgentRequestsChanged { requests, .. } => {
                    Some(requests.into_iter().map(|request| request.id).collect())
                }
                _ => None,
            },
            _ => None,
        })
        .collect()
}

#[test]
fn attached_clients_hear_of_each_change_and_a_new_one_gets_the_list() {
    let mut rig = Rig::new(&[2, 3]);
    let (first, _first_stream) = super::super::tests::attach_client(&mut rig.server);

    let asked = rig.ask(Some(2), 3, "review the parser");
    rig.server.broadcast_agent_request_changes();
    rig.server.broadcast_agent_request_changes();
    assert_eq!(
        request_lists(&rig.server, first),
        [vec![asked.id.clone()]],
        "one change is one message"
    );

    let (second, _second_stream) = super::super::tests::add_client(&mut rig.server);
    rig.server.handle_message(
        second,
        protocol::ClientMessage::Attach {
            capabilities: Some(protocol::Capabilities::current()),
            session: rig.server.session_name.clone(),
            protocol_version: protocol::PROTOCOL_VERSION,
            min_protocol_version: protocol::PROTOCOL_VERSION,
            label: "second".into(),
            read_only: false,
            shares_filesystem: true,
            expected_server_nonce: None,
            handoff_token: None,
            window: None,
        },
    );
    assert_eq!(request_lists(&rig.server, second), [vec![asked.id]]);
}

#[test]
fn a_locked_or_replaced_target_is_never_typed_into() {
    let mut rig = Rig::new(&[2, 3]);
    rig.server.input_locked = true;
    let first = rig.ask(None, 3, "first");
    assert_eq!(first.state, AgentRequestState::Queued);
    rig.server.input_locked = false;
    rig.server.pump_agent_requests();
    assert_eq!(rig.request(&first.id).state, AgentRequestState::Active);

    let second = rig.ask(None, 3, "second");
    rig.set_state(2, DetectedAgentState::Working);
    let third = rig.ask(None, 2, "third");
    rig.server
        .agent_requests
        .info_mut(&third.id)
        .unwrap()
        .to_native_session = Some("another conversation".into());
    // Asked by the agent about to be replaced, so nobody is left to receive the answer.
    let orphan = rig.ask(Some(3), 2, "orphan");
    assert_eq!(orphan.state, AgentRequestState::Queued);
    let pane = rig.server.panes.get_mut(&3).unwrap();
    pane.runtime.agent_launch += 1;
    pane.agent.sync_references(&pane.runtime);
    rig.server.pump_agent_requests();
    for id in [&first.id, &second.id, &third.id] {
        assert_eq!(rig.request(id).state, AgentRequestState::Failed, "{id}");
    }
    assert_eq!(rig.request(&orphan.id).state, AgentRequestState::Cancelled);
}

#[test]
fn only_the_target_answers_and_its_first_answer_stands() {
    let mut rig = Rig::new(&[2, 3]);
    rig.set_state(3, DetectedAgentState::Working);
    let request = rig.ask(Some(2), 3, "what changed?");

    assert_eq!(
        code(rig.reply(2, &request.id, "not mine to answer")),
        Some(ControlErrorCode::NotPermitted)
    );
    let answered = info(rig.reply(3, &request.id, "the parser"));
    assert_eq!(answered.state, AgentRequestState::Answered);
    assert!(
        info(rig.reply(3, &request.id, "the parser"))
            .response
            .is_some()
    );
    assert_eq!(
        code(rig.reply(3, &request.id, "something else")),
        Some(ControlErrorCode::Conflict)
    );

    // Answered while queued, so it is never typed into the agent.
    rig.set_state(3, DetectedAgentState::Idle);
    assert!(rig.server.agent_requests.answering(&rig.agent(3)).is_none());
    // The reply stays on the request: `agents response` also answers clients that predate
    // requests and cannot decode its source, and the list carries no prompt or answer text.
    assert!(
        rig.server
            .agent_responses
            .latest(&rig.agent(3), &[None])
            .is_none()
    );
    let list = rig
        .server
        .agent_request_list(None, None, false)
        .data
        .unwrap();
    assert_eq!(list[0]["id"], request.id.as_str());
    assert!(list[0].get("prompt").is_none() && list[0].get("response").is_none());
}

#[test]
fn lineage_follows_the_request_being_answered_and_is_bounded() {
    let mut rig = Rig::new(&[2, 3, 4]);
    let parent = rig.ask(Some(2), 3, "plan the release");
    assert_eq!(parent.state, AgentRequestState::Active);
    rig.set_state(4, DetectedAgentState::Working);
    let child = rig.ask(Some(3), 4, "check the changelog");
    assert_eq!(child.parent.as_deref(), Some(parent.id.as_str()));
    assert_eq!(child.root, parent.id);

    rig.server.agent_requests.requests[0].depth = MAX_DEPTH;
    assert_eq!(code(rig.try_ask(3, 4)), Some(ControlErrorCode::Conflict));
    rig.server.agent_requests.requests[0].depth = 1;

    for _ in 1..MAX_QUEUED_PER_TARGET {
        rig.try_ask(3, 4);
    }
    assert_eq!(code(rig.try_ask(3, 4)), Some(ControlErrorCode::Conflict));
}

#[test]
fn an_ask_keeps_its_uploads_only_when_the_request_is_created() {
    let mut rig = Rig::new(&[3]);
    let first = rig.server.upload_for_test(1, b"one");
    let second = rig.server.upload_for_test(2, b"two");
    let control = |rig: &mut Rig, command: ControlCommand| {
        let messages = rig.server.handle_session_control(
            0,
            "requests-test".into(),
            PROTOCOL_VERSION,
            protocol::MIN_SUPPORTED_PROTOCOL,
            Some(protocol::Capabilities::current()),
            ControlRequest {
                command,
                source_pane: None,
                source_session: None,
                extension: None,
                caller_context: None,
                credential: None,
            },
        );
        let Some((_, ServerMessage::SessionControlResult { response, .. })) =
            messages.into_iter().next()
        else {
            panic!("a control result")
        };
        response
    };
    let ask = |attachments: Vec<u64>| ControlCommand::AgentAsk {
        target: AgentTarget::Pane(3),
        prompt: "look at these".into(),
        parent: None,
        follows: None,
        asker_label: None,
        asker_address: None,
        attachments,
        now: false,
        no_reply: false,
    };

    // One missing upload refuses the whole ask, and the others stay unclaimed.
    let refused = control(&mut rig, ask(vec![1, 99]));
    assert_eq!(code(refused), Some(ControlErrorCode::InvalidArgument));
    assert_eq!(rig.server.attachment_counts(), (0, 2, 0));
    // An asker that gives up drops its uploads, and their files go at once.
    let cancel = ControlCommand::AgentAttachCancel { transfers: vec![2] };
    assert!(control(&mut rig, cancel).ok);
    assert!(!second.exists());
    assert_eq!(rig.server.attachment_counts(), (0, 1, 0));

    let asked = info(control(&mut rig, ask(vec![1])));
    assert!(
        asked
            .prompt
            .ends_with(&format!("\n\nAttached files:\n- {}", first.display())),
        "{}",
        asked.prompt
    );
    assert_eq!(rig.server.attachment_counts(), (0, 0, 1));
    assert!(first.exists());
}

#[test]
fn exchanges_between_the_same_two_agents_make_one_conversation() {
    let mut rig = Rig::new(&[2, 3, 4]);
    let first = rig.ask(Some(2), 3, "plan the release");
    assert_eq!(first.conversation.as_deref(), Some(first.id.as_str()));
    let cancelled = rig.ask(Some(2), 3, "skip this question");
    assert_eq!(cancelled.state, AgentRequestState::Queued);
    let asker = rig.agent(2);
    assert!(rig.server.cancel_request(Some(asker), &cancelled.id).ok);
    let again = rig.ask(Some(2), 3, "and the changelog?");
    assert_eq!(again.conversation, first.conversation);
    assert_eq!(again.parent, None);
    let header = |request: &AgentRequestInfo| {
        let frame = rig.server.request_frame(request);
        frame.lines().next().unwrap_or_default().to_string()
    };
    assert!(
        header(&again).ends_with(&format!(", following {}:", first.id)),
        "{}",
        header(&again)
    );
    // Both agents by handle, so the one answering can name itself and its asker to others.
    assert_eq!(
        header(&first),
        format!(
            "Request {} for rozi:claude-2 from rozi:claude-1 (Claude Code in pane 2):",
            first.id
        )
    );
    // What 3 asks while answering belongs to the request it answers, and cannot follow another.
    rig.set_state(4, DetectedAgentState::Working);
    let delegated = rig.ask(Some(3), 4, "check the changelog");
    assert_eq!(delegated.conversation, first.conversation);
    let owing = rig.agent(3);
    let follows_while_owing = rig.server.ask_agent(
        Some(owing),
        AgentTarget::Pane(4),
        "more".into(),
        AskOptions {
            parent: None,
            follows: Some(&delegated.id),
            asker_label: None,
            asker_address: None,
            now: false,
            no_reply: false,
        },
    );
    assert_eq!(
        code(follows_while_owing),
        Some(ControlErrorCode::InvalidArgument)
    );
    // Neither the delegated request nor a cancelled, undelivered exchange starts their thread.
    let cancelled = rig.ask(Some(4), 3, "skip this too");
    assert_eq!(cancelled.state, AgentRequestState::Queued);
    let asker = rig.agent(4);
    assert!(rig.server.cancel_request(Some(asker), &cancelled.id).ok);
    let other_pair = rig.ask(Some(4), 3, "status?");
    assert_eq!(
        other_pair.conversation.as_deref(),
        Some(other_pair.id.as_str())
    );

    // Askers outside the session all look alike, so only `follows` joins one of them.
    let outside = rig.ask(None, 3, "who are you?");
    assert_eq!(outside.conversation.as_deref(), Some(outside.id.as_str()));
    let follows = |rig: &mut Rig, to: PaneId| {
        rig.server.ask_agent(
            None,
            AgentTarget::Pane(to),
            "follow-up".into(),
            AskOptions {
                parent: None,
                follows: Some(&outside.id),
                asker_label: Some("Claude \"Code\"\u{1b}[31m on\nfar-host\u{202e}\u{e0041}".into()),
                asker_address: None,
                now: false,
                no_reply: false,
            },
        )
    };
    let follow_up = info(follows(&mut rig, 3));
    assert_eq!(follow_up.conversation.as_deref(), Some(outside.id.as_str()));
    assert_eq!(
        follow_up.from_label.as_deref(),
        Some("Claude 'Code' [31m on far-host")
    );
    assert_eq!(
        code(follows(&mut rig, 4)),
        Some(ControlErrorCode::InvalidArgument)
    );
    // Only whoever asked a request continues its conversation.
    let someone_elses = rig.server.ask_agent(
        None,
        AgentTarget::Pane(3),
        "me too".into(),
        AskOptions {
            parent: None,
            follows: Some(&first.id),
            asker_label: None,
            asker_address: None,
            now: false,
            no_reply: false,
        },
    );
    assert_eq!(code(someone_elses), Some(ControlErrorCode::InvalidArgument));
}

#[test]
fn a_new_native_conversation_ends_the_conversation_for_good() {
    let mut rig = Rig::new(&[2, 3]);
    let move_to = |rig: &mut Rig, native_session: &str| rig.move_to(3, native_session);
    let follows = |rig: &mut Rig, id: &str| {
        rig.server.ask_agent(
            None,
            AgentTarget::Pane(3),
            "and then?".into(),
            AskOptions {
                parent: None,
                follows: Some(id),
                asker_label: None,
                asker_address: None,
                now: false,
                no_reply: false,
            },
        )
    };
    // Asked before 3 named its native conversation, then again once it had.
    let first = rig.ask(Some(2), 3, "plan the release");
    let outside = rig.ask(None, 3, "who are you?");
    assert_eq!(first.to_native_session, None);
    assert_eq!(outside.to_native_session, None);
    move_to(&mut rig, "x");
    let second = rig.ask(Some(2), 3, "and the changelog?");
    assert_eq!(second.conversation, first.conversation);
    let followed = info(follows(&mut rig, &outside.id));
    assert_eq!(followed.conversation.as_deref(), Some(outside.id.as_str()));

    // A `/clear`: the unknown first exchange must not stand in for the conversation it left.
    move_to(&mut rig, "y");
    let after_clear = rig.ask(Some(2), 3, "start over");
    assert_eq!(
        after_clear.conversation.as_deref(),
        Some(after_clear.id.as_str())
    );
    // Following the request asked before "x" was known, not the later one held in "x".
    assert_eq!(
        code(follows(&mut rig, &outside.id)),
        Some(ControlErrorCode::InvalidArgument)
    );
}

#[test]
fn following_a_delegated_request_respects_a_new_native_conversation() {
    let mut rig = Rig::new(&[2, 3, 4]);
    rig.move_to(4, "x");
    // 3, answering 2, asks 4 on that request's behalf; then both finish.
    let request = rig.ask(Some(2), 3, "plan the release");
    let delegated = rig.ask(Some(3), 4, "check the changelog");
    assert_eq!(delegated.parent.as_deref(), Some(request.id.as_str()));
    assert!(rig.reply(4, &delegated.id, "fine").ok);
    assert!(rig.reply(3, &request.id, "done").ok);
    rig.run_turn(4);
    rig.run_turn(3);

    rig.move_to(4, "y");
    let asker = rig.agent(3);
    let follows = rig.server.ask_agent(
        Some(asker),
        AgentTarget::Pane(4),
        "and the release notes?".into(),
        AskOptions {
            parent: None,
            follows: Some(&delegated.id),
            asker_label: None,
            asker_address: None,
            now: false,
            no_reply: false,
        },
    );
    assert_eq!(code(follows), Some(ControlErrorCode::InvalidArgument));
}

#[test]
fn an_agent_task_changes_when_the_next_request_is_delivered() {
    let mut rig = Rig::new(&[2, 3]);
    let task = |rig: &Rig| {
        let agent = rig
            .server
            .agent_runtimes_for(3, &rig.server.panes[&3])
            .remove(0);
        (agent.task, agent.task_updated_at_unix_ms)
    };
    let first = rig.ask(Some(2), 3, "Plan the release\nCheck the changelog too.");
    assert_eq!(
        task(&rig),
        (Some("Plan the release".into()), first.delivered_at_unix_ms)
    );
    let second = rig.ask(Some(2), 3, "Review the version bump");
    assert_eq!(second.state, AgentRequestState::Queued);
    assert_eq!(task(&rig).0.as_deref(), Some("Plan the release"));

    assert!(rig.reply(3, &first.id, "planned").ok);
    rig.run_turn(3);
    let second = rig.request(&second.id);
    assert!(second.delivered_at_unix_ms.is_some());
    assert_eq!(
        task(&rig),
        (
            Some("Review the version bump".into()),
            second.delivered_at_unix_ms
        )
    );
}

#[test]
fn a_newer_published_row_title_supersedes_a_delivered_request_task() {
    let mut rig = Rig::new(&[2, 3]);
    let row = |title: &str, status: &str| protocol::PublishedRow {
        id: "conv-1".into(),
        publisher: "1/sessions".into(),
        kind: protocol::PublisherKind::Agent,
        title: title.into(),
        status: status.into(),
        reason: None,
        active: true,
        work_started_at: None,
        cwd: None,
        project: None,
        native_session: Some("session-x".into()),
        live_session: None,
        reported: false,
    };
    let task = |rig: &Rig| {
        let agent = rig
            .server
            .agent_runtimes_for(3, &rig.server.panes[&3])
            .remove(0);
        (agent.task, agent.task_updated_at_unix_ms)
    };
    super::super::runtime::publish_rows_for_test(
        rig.server.panes.get_mut(&3).unwrap(),
        vec![row("✳ Implement parser", "idle")],
    );
    assert_eq!(task(&rig).0.as_deref(), Some("✳ Implement parser"));

    let first = rig.ask(Some(2), 3, "Fix parser tests");
    assert_eq!(
        task(&rig),
        (Some("Fix parser tests".into()), first.delivered_at_unix_ms)
    );

    // Republishing the row with only status decoration changed keeps the delivered request label.
    super::super::runtime::replace_pane_rows(
        rig.server.panes.get_mut(&3).unwrap(),
        vec![row("⏺ Implement parser", "working")],
    );
    rig.server.pump_agent_requests();
    assert_eq!(
        task(&rig),
        (Some("Fix parser tests".into()), first.delivered_at_unix_ms)
    );

    // Updating the semantic row task reports a newer task from the publisher.
    assert!(rig.reply(3, &first.id, "done").ok);
    super::super::runtime::replace_pane_rows(
        rig.server.panes.get_mut(&3).unwrap(),
        vec![row("⏺ Review parser cleanup", "idle")],
    );
    rig.server.pump_agent_requests();
    let (label, updated_at) = task(&rig);
    assert_eq!(label.as_deref(), Some("⏺ Review parser cleanup"));
    assert!(updated_at >= first.delivered_at_unix_ms);

    // A subsequent delivered request supersedes the publisher title again.
    let second = rig.ask(Some(2), 3, "Verify edge cases");
    assert!(second.delivered_at_unix_ms.is_some());
    assert_eq!(
        task(&rig),
        (
            Some("Verify edge cases".into()),
            second.delivered_at_unix_ms
        )
    );
}

#[test]
fn withdrawing_a_published_row_carries_its_request_task_to_its_integration_claim() {
    let mut rig = Rig::new(&[2, 3]);
    let pane_ref = protocol::PaneRef {
        session_instance: rig.server.instance_id.clone(),
        pane_id: 3,
        generation: rig.server.panes[&3].generation,
    };
    let row = |title: &str| protocol::PublishedRow {
        id: "conv-1".into(),
        publisher: "1/sessions".into(),
        kind: protocol::PublisherKind::Agent,
        title: title.into(),
        status: "idle".into(),
        reason: None,
        active: true,
        work_started_at: None,
        cwd: None,
        project: None,
        native_session: Some("session-x".into()),
        live_session: None,
        reported: false,
    };
    {
        let pane = rig.server.panes.get_mut(&3).unwrap();
        pane.runtime.integration = Some(Box::new(protocol::AgentIntegrationReport {
            integration: "hook-x".into(),
            identity: protocol::AgentIdentity::new("claude", "Claude Code"),
            reference: protocol::AgentRef {
                pane: pane_ref.clone(),
                slot: None,
                incarnation: 50,
            },
            state: protocol::AgentState::Idle,
            reason: None,
            native_session: Some("session-x".into()),
            unless_quiet: None,
            seq: 1,
            reported_at_unix_ms: 10,
        }));
        super::super::runtime::publish_rows_for_test(pane, vec![row("Implement parser")]);
    }

    let request = rig.ask(Some(2), 3, "Fix parser tests");
    super::super::runtime::replace_pane_rows(rig.server.panes.get_mut(&3).unwrap(), Vec::new());

    let agent = rig
        .server
        .agent_runtimes_for(3, &rig.server.panes[&3])
        .remove(0);
    assert_eq!(agent.reference.slot, None);
    assert_eq!(agent.task.as_deref(), Some("Fix parser tests"));
    assert_eq!(agent.task_updated_at_unix_ms, request.delivered_at_unix_ms);

    // If a row later updates its title after the claim already held a request task, withdrawing
    // the row must not resurrect that older request task.
    {
        let pane = rig.server.panes.get_mut(&3).unwrap();
        super::super::runtime::replace_pane_rows(pane, vec![row("Implement parser")]);
        super::super::runtime::replace_pane_rows(pane, vec![row("Review parser cleanup")]);
        super::super::runtime::replace_pane_rows(pane, Vec::new());
    }
    let agent = rig
        .server
        .agent_runtimes_for(3, &rig.server.panes[&3])
        .remove(0);
    assert_eq!(agent.reference.slot, None);
    assert_eq!(agent.task, None);
    assert_eq!(agent.task_updated_at_unix_ms, None);
}

#[test]
fn an_await_answers_once_and_never_holds_up_its_request() {
    let mut rig = Rig::new(&[2, 3]);
    let (client, mut stream) = add_client(&mut rig.server);
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let request = rig.ask(Some(2), 3, "plan the release");
    rig.set_state(2, DetectedAgentState::Working);
    let reply = ReplyTo::Headless {
        capabilities: protocol::Capabilities::current(),
        effective_protocol: PROTOCOL_VERSION,
        permission: crate::session::protocol::Permission::View,
    };
    assert!(
        rig.server
            .register_request_await(client, Some(rig.agent(2)), &request.id, None, reply.clone())
            .is_none()
    );

    // The agent being awaited asks the awaiting one: waiting on would deadlock both.
    let inbound = rig.ask(Some(3), 2, "which version?");
    assert!(!rig.server.holds_agent_wait(client));
    rig.server.flush_clients();
    let ServerMessage::SessionControlResult { response, .. } =
        protocol::read_frame(&mut stream).unwrap()
    else {
        panic!("a control result")
    };
    assert_eq!(response.code, Some(ControlErrorCode::Conflict));
    assert!(response.error.unwrap().contains(&inbound.id));
    let incoming = &response.data.unwrap()["incoming"];
    assert_eq!(incoming["id"], inbound.id);
    assert_eq!(
        incoming["from"],
        serde_json::to_value(rig.agent(3)).unwrap()
    );
    assert_eq!(incoming["prompt"], "which version?");

    // A script's await ends with its connection; the request carries on.
    assert!(
        rig.server
            .register_request_await(7, None, &request.id, Some(60_000), reply.clone())
            .is_none()
    );
    rig.server.remove_agent_waits(7);
    assert!(!rig.server.holds_agent_wait(7));
    assert_eq!(rig.request(&request.id).state, AgentRequestState::Active);

    // Once the inbound request is typed into the awaiting agent, it is no less of a cycle.
    rig.set_state(2, DetectedAgentState::Idle);
    assert_eq!(rig.request(&inbound.id).state, AgentRequestState::Active);
    let refused = rig
        .server
        .register_request_await(client, Some(rig.agent(2)), &request.id, None, reply)
        .unwrap();
    assert_eq!(code(refused), Some(ControlErrorCode::Conflict));
}

/// An orchestrator that ends its turn to wait for its helpers has nothing for a person yet. Its
/// finish becomes news once the replies are in and it still rests, unless someone read it first.
#[test]
fn a_finish_is_held_while_the_agent_waits_for_replies_to_its_own_requests() {
    let mut rig = Rig::new(&[2, 3, 4]);
    let reply = ReplyTo::Headless {
        capabilities: protocol::Capabilities::current(),
        effective_protocol: PROTOCOL_VERSION,
        permission: crate::session::protocol::Permission::View,
    };
    let agent = |rig: &Rig, pane| {
        rig.server
            .current_agent_runtime(&rig.agent(pane))
            .unwrap()
            .clone()
    };
    let grace_over = |rig: &mut Rig| {
        let pane = rig.server.panes.get_mut(&2).unwrap();
        let later = Instant::now() + HELD_FINISH_GRACE;
        pane.agent
            .sync_awaiting(&pane.runtime, |_| 0, later, HELD_FINISH_GRACE)
    };

    rig.set_state(2, DetectedAgentState::Working);
    let asks = [
        rig.ask(Some(2), 3, "review the parser"),
        rig.ask(Some(2), 4, "review the lexer"),
    ];
    for (client, ask) in [(7, &asks[0]), (8, &asks[1]), (9, &asks[1])] {
        let caller = Some(rig.agent(2));
        let held = rig
            .server
            .register_request_await(client, caller, &ask.id, None, reply.clone());
        assert!(held.is_none());
    }
    // A script waiting on the same request says nothing about the agent that asked.
    let script = rig
        .server
        .register_request_await(10, None, &asks[0].id, None, reply.clone());
    assert!(script.is_none());
    rig.server.pump_agent_requests();
    rig.set_state(2, DetectedAgentState::Idle);
    let waiting = agent(&rig, 2);
    assert_eq!((waiting.completions, waiting.announced_runs()), (1, 0));
    assert_eq!(
        waiting.awaited_replies(),
        Some(2),
        "two awaits of one request wait for one reply"
    );
    assert!(!waiting.helper);

    rig.set_state(3, DetectedAgentState::Working);
    assert!(agent(&rig, 3).helper);
    assert!(rig.reply(3, &asks[0].id, "fine").ok);
    rig.set_state(3, DetectedAgentState::Idle);
    assert_eq!(agent(&rig, 2).awaited_replies(), Some(1));
    assert!(rig.reply(4, &asks[1].id, "fine too").ok);
    rig.server.pump_agent_requests();
    // The last reply is in, but the agent may not have been handed it yet.
    let waiting = agent(&rig, 2);
    assert_eq!((waiting.awaited_replies(), waiting.held), (Some(0), 1));
    assert!(rig.server.agent_requests.await_deadline().is_some());

    // Carrying on keeps the first finish quiet; the next one speaks for both.
    rig.set_state(2, DetectedAgentState::Working);
    assert_eq!(grace_over(&mut rig), (false, None));
    assert_eq!(agent(&rig, 2).announced_runs(), 0);
    let pane = rig.server.panes.get_mut(&2).unwrap();
    pane.agent.forget_awaited();
    rig.set_state(2, DetectedAgentState::Idle);
    assert_eq!(agent(&rig, 2).announced_runs(), 2);

    // One that rests on becomes news when the grace is over.
    let hold = |rig: &mut Rig| {
        let pane = rig.server.panes.get_mut(&2).unwrap();
        let now = Instant::now();
        pane.agent
            .sync_awaiting(&pane.runtime, |_| 1, now, HELD_FINISH_GRACE);
        rig.set_state(2, DetectedAgentState::Working);
        rig.set_state(2, DetectedAgentState::Idle);
        assert_eq!(agent(rig, 2).held, 1);
    };
    hold(&mut rig);
    assert_eq!(agent(&rig, 2).announced_runs(), 2);
    let pane = rig.server.panes.get_mut(&2).unwrap();
    pane.agent
        .sync_awaiting(&pane.runtime, |_| 0, Instant::now(), HELD_FINISH_GRACE);
    let changed_at = |rig: &Rig| rig.server.agent_summaries()[0].changed_at;
    let held_since = changed_at(&rig);
    assert_eq!(grace_over(&mut rig), (true, None));
    assert!(
        changed_at(&rig) > held_since,
        "a phone that sleeps until an agent changes would miss it"
    );
    assert_eq!(agent(&rig, 2).announced_runs(), 3);
    assert_eq!(agent(&rig, 2).awaited_replies(), None);

    // A turn that ends right after the last reply came during it is held too, and let go of.
    let request = rig.ask(Some(2), 3, "and the docs");
    let caller = Some(rig.agent(2));
    let held = rig
        .server
        .register_request_await(7, caller, &request.id, None, reply.clone());
    assert!(held.is_none());
    rig.server.pump_agent_requests();
    rig.set_state(2, DetectedAgentState::Working);
    assert!(rig.reply(3, &request.id, "fine").ok);
    rig.server.pump_agent_requests();
    rig.server.pump_agent_requests();
    rig.set_state(2, DetectedAgentState::Idle);
    rig.server.pump_agent_requests();
    assert_eq!(agent(&rig, 2).held, 1);
    assert!(rig.server.agent_requests.await_deadline().is_some());
    assert_eq!(grace_over(&mut rig), (true, None));
    assert_eq!(agent(&rig, 2).announced_runs(), 4);

    // Someone who looks meanwhile has read it.
    hold(&mut rig);
    let reference = rig.agent(2);
    let (seen, noticed, told) = rig.server.mark_agent_seen(&reference, None).unwrap();
    assert_eq!((seen, noticed, told.is_some()), (5, 5, true));
    assert_eq!(agent(&rig, 2).held, 0);
}

/// Work a person gives a helper makes it theirs again; a request typed into that work does not
/// take it back.
#[test]
fn an_agent_is_a_helper_only_for_the_run_a_request_started() {
    let mut rig = Rig::new(&[3]);
    let helper = |rig: &Rig| {
        rig.server
            .current_agent_runtime(&rig.agent(3))
            .unwrap()
            .helper
    };
    assert!(!helper(&rig));
    let request = rig.ask(None, 3, "review the parser");
    rig.set_state(3, DetectedAgentState::Working);
    assert!(helper(&rig));
    assert!(rig.reply(3, &request.id, "fine").ok);
    rig.set_state(3, DetectedAgentState::Idle);
    assert!(helper(&rig), "it stays one while it rests");
    rig.set_state(3, DetectedAgentState::Working);
    assert!(!helper(&rig));
    assert!(rig.ask_now(3, "and the lexer").ok);
    assert!(!helper(&rig));
}

/// The earlier delivery can carry the later wall-clock time: the clock stepped
/// backwards, or both deliveries shared one millisecond. The follow-up names
/// the one that was typed last.
#[test]
fn a_follow_up_names_the_later_delivery_when_the_clock_moves_backwards() {
    let mut rig = Rig::new(&[2, 3]);
    let first = rig.ask(Some(2), 3, "plan the release");
    assert!(first.delivered_at_unix_ms.is_some());
    let second = rig.ask(Some(2), 3, "and the changelog?");
    assert_eq!(second.state, AgentRequestState::Queued);
    assert!(rig.reply(3, &first.id, "planned").ok);
    rig.run_turn(3);
    let second = rig.request(&second.id);
    assert!(second.delivered_at_unix_ms.is_some());

    let first_id = first.id.clone();
    let later_than_second = second.delivered_at_unix_ms.unwrap().saturating_add(60_000);
    rig.server
        .agent_requests
        .requests
        .iter_mut()
        .find(|stored| stored.info.id == first_id)
        .unwrap()
        .info
        .delivered_at_unix_ms = Some(later_than_second);

    rig.set_state(3, DetectedAgentState::Working);
    let third = rig.ask(Some(2), 3, "and the notes?");
    assert_eq!(third.state, AgentRequestState::Queued);
    let header = rig
        .server
        .request_frame(&third)
        .lines()
        .next()
        .unwrap_or_default()
        .to_string();
    assert!(
        header.ends_with(&format!(", following {}:", second.id)),
        "{header}"
    );
}

#[test]
fn an_await_refuses_a_startup_prompt_until_someone_types_into_it() {
    let mut rig = Rig::new(&[3]);
    rig.server.agent_requests.quiet = QUIET_WINDOW;
    rig.server.agent_requests.note_pane_input(3);
    let detected = rig.server.panes.get_mut(&3).unwrap();
    let detected = detected.runtime.detected_agent.as_mut().unwrap();
    detected.blocker = Some(
        protocol::AgentBlocker {
            kind: "trust".into(),
            reset: None,
        }
        .into(),
    );
    rig.set_state(3, DetectedAgentState::Blocked);
    let request = rig.ask(None, 3, "plan the release");
    let reply = ReplyTo::Headless {
        capabilities: protocol::Capabilities::current(),
        effective_protocol: PROTOCOL_VERSION,
        permission: crate::session::protocol::Permission::View,
    };
    let refused = rig
        .server
        .register_request_await(7, None, &request.id, Some(60_000), reply.clone())
        .unwrap();
    assert_eq!(code(refused), Some(ControlErrorCode::AgentBlocked));

    rig.server.agent_requests.note_pane_input(3);
    assert!(
        rig.server
            .register_request_await(7, None, &request.id, Some(60_000), reply)
            .is_none()
    );
    assert_eq!(rig.request(&request.id).state, AgentRequestState::Queued);
    rig.server.agent_requests.quiet = Duration::ZERO;
    rig.set_state(3, DetectedAgentState::Idle);
    assert_eq!(rig.request(&request.id).state, AgentRequestState::Active);
    assert!(rig.server.holds_agent_wait(7));
}

/// The trust prompt is on screen, and the answer is typed, before the next
/// detection poll records the prompt. The wait still gives the agent the quiet
/// window instead of failing `agent-blocked`.
#[test]
fn input_into_a_startup_prompt_counts_before_detection_notices_it() {
    let mut rig = Rig::new(&[3]);
    rig.server.agent_requests.quiet = QUIET_WINDOW;
    let pane = rig.server.panes.get_mut(&3).unwrap();
    pane.agent.identity = Some("claude".into());
    // The trust dialog is part of the launch: detection has not recorded it yet,
    // and the launch is what says the screen is worth reading.
    pane.agent.launch = Some(Default::default());
    pane.screen_mut().resize(24, 80);
    pane.screen_mut().process_bytes(
        b"\x1b[2J\x1b[HYes, I trust this folder\r\nEnter to confirm \xc2\xb7 Esc to cancel\r\n",
    );
    rig.server
        .session_write_input(3, b"\r".to_vec())
        .expect("the answer is typed");

    let detected = rig.server.panes.get_mut(&3).unwrap();
    detected.runtime.detected_agent.as_mut().unwrap().blocker = Some(
        protocol::AgentBlocker {
            kind: "trust".into(),
            reset: None,
        }
        .into(),
    );
    rig.set_state(3, DetectedAgentState::Blocked);
    let request = rig.ask(None, 3, "plan the release");
    assert_eq!(request.state, AgentRequestState::Queued);
    let reply = ReplyTo::Headless {
        capabilities: protocol::Capabilities::current(),
        effective_protocol: PROTOCOL_VERSION,
        permission: crate::session::protocol::Permission::View,
    };
    assert!(
        rig.server
            .register_request_await(7, None, &request.id, Some(60_000), reply)
            .is_none()
    );
}

/// A running agent is past its launch, and detection has not recorded a startup
/// prompt. Typing does not read the trust wording still on screen: that read is
/// what would count the keystroke as an answer before the next poll.
#[test]
fn a_keystroke_into_a_running_agent_is_not_a_startup_answer() {
    let mut rig = Rig::new(&[3]);
    let pane = rig.server.panes.get_mut(&3).unwrap();
    pane.agent.identity = Some("claude".into());
    pane.screen_mut().resize(24, 80);
    pane.screen_mut().process_bytes(
        b"\x1b[2J\x1b[HYes, I trust this folder\r\nEnter to confirm \xc2\xb7 Esc to cancel\r\n",
    );
    rig.server
        .session_write_input(3, b"\r".to_vec())
        .expect("the answer is typed");
    assert!(rig.server.panes[&3].agent.pending_startup_answer.is_none());
}

/// An agent launched with an initial command-line prompt has `launch == None` because
/// its work counts as a run from the start, yet it can still open on a trust prompt.
/// Answering that prompt before detection polls it still grants the quiet window.
#[test]
fn input_into_a_prompted_launch_startup_prompt_counts_before_detection_notices_it() {
    let mut rig = Rig::new(&[3]);
    rig.server.agent_requests.quiet = QUIET_WINDOW;
    let agents = rig.server.settings.agents.clone();
    let job = crate::platform::process::ForegroundJob {
        process_group_id: 100,
        processes: vec![crate::platform::process::ForegroundProcess {
            pid: 100,
            started: None,
            name: "claude".into(),
            executable: None,
            argv: vec!["claude".into(), "fix the tests".into()],
            agent_hint: None,
        }],
    };
    let pane = rig.server.panes.get_mut(&3).unwrap();
    pane.screen_mut().resize(24, 80);
    pane.runtime.detected_agent = super::super::runtime::derive_detected_agent(
        pane,
        Some(&agents),
        None,
        Some(&crate::platform::process::AgentProcessSet::from_foreground_job(&job)),
        true,
    );
    pane.runtime.agent_launch = pane.agent.launches;
    pane.agent.sync_references(&pane.runtime);
    assert!(
        pane.agent.launch.is_none(),
        "a command-line prompt is a run from the start"
    );

    // The trust prompt renders and is answered before the next detection poll.
    pane.screen_mut().process_bytes(
        b"\x1b[2J\x1b[HYes, I trust this folder\r\nEnter to confirm \xc2\xb7 Esc to cancel\r\n",
    );
    rig.server
        .session_write_input(3, b"\r".to_vec())
        .expect("the answer is typed");

    let detected = rig.server.panes.get_mut(&3).unwrap();
    detected.runtime.detected_agent.as_mut().unwrap().blocker = Some(
        protocol::AgentBlocker {
            kind: "trust".into(),
            reset: None,
        }
        .into(),
    );
    rig.set_state(3, DetectedAgentState::Blocked);
    let request = rig.ask(None, 3, "plan the release");
    assert_eq!(request.state, AgentRequestState::Queued);
    let reply = ReplyTo::Headless {
        capabilities: protocol::Capabilities::current(),
        effective_protocol: PROTOCOL_VERSION,
        permission: crate::session::protocol::Permission::View,
    };
    assert!(
        rig.server
            .register_request_await(7, None, &request.id, Some(60_000), reply)
            .is_none()
    );
}

fn answered_requests_with_slots(count: usize) -> AgentRequestStore {
    let mut store = AgentRequestStore::default();
    for pane in 0..count {
        let to = protocol::AgentRef::for_test(pane as PaneId, 1, None);
        let id = format!("request-{pane}");
        store.requests.push(StoredRequest {
            info: AgentRequestInfo {
                id: id.clone(),
                root: id.clone(),
                parent: None,
                conversation: None,
                from: None,
                from_native_session: None,
                to: to.clone(),
                to_native_session: None,
                from_label: None,
                to_label: None,
                from_handle: None,
                to_handle: None,
                from_address: None,
                prompt: String::new(),
                state: AgentRequestState::Answered,
                reason: None,
                response: None,
                created_at_unix_ms: 0,
                updated_at_unix_ms: 0,
                delivery: None,
                delivered_at_unix_ms: Some(0),
                no_reply: false,
            },
            target_agent: "claude".into(),
            resumable_session: None,
            launch: 0,
            depth: 1,
            asked: Instant::now(),
            asker_unconfirmed_since: None,
            later: false,
            delivered_order: Some(pane as u64 + 1),
        });
        store.slots.insert(
            to,
            DeliverySlot {
                request: id,
                riders: Vec::new(),
                digested: Vec::new(),
                mid_turn: false,
                answers: Vec::new(),
                receipts: HashMap::new(),
                answers_seen: 0,
                last_answer_id: None,
                tracker: AgentTurnTracker::new(true, Some(protocol::AgentState::Idle), false, None),
                delivered: Instant::now(),
                departed: true,
                waiting_after_screen_block: false,
                initial_messages: 0,
                started_idle: true,
                attempts: 1,
                contradicted_since: None,
                before: 0,
            },
        );
    }
    store
}

#[test]
fn answered_requests_hold_admission_capacity_until_their_delivery_turn_ends() {
    let mut store = answered_requests_with_slots(MAX_LIVE);
    let target = protocol::AgentRef::for_test(MAX_LIVE as PaneId, 1, None);
    store.prune();
    assert_eq!(
        code(store.admit(&target, None).unwrap_err()),
        Some(ControlErrorCode::Conflict)
    );

    // A retained answer stops consuming live capacity only after its delivery slot is released.
    let first = store.requests[0].info.to.clone();
    store.slots.remove(&first);
    assert!(store.admit(&target, None).is_ok());
    // Unresolved requests consume the same capacity even without a delivery slot.
    store.requests[0].info.state = AgentRequestState::Queued;
    assert_eq!(
        code(store.admit(&target, None).unwrap_err()),
        Some(ControlErrorCode::Conflict)
    );
}

#[test]
fn protected_answers_cannot_exceed_the_session_storage_budget() {
    let mut store = answered_requests_with_slots(16);
    let response = AgentResponse {
        response_id: 1,
        content: AgentResponsePayload {
            read_requests: Vec::new(),
            text: "x".repeat(MAX_RESPONSE_BYTES),
            turn_id: None,
            source: AgentResponseSource::AgentCli,
            fidelity: AgentResponseFidelity::Semantic,
            complete: true,
            truncated: false,
        },
    };
    for stored in &mut store.requests[..15] {
        stored.info.response = Some(response.clone());
    }
    store.requests[15].info.state = AgentRequestState::Active;
    store.requests[15].info.prompt = "p".repeat(512);
    let request = store.requests[15].info.clone();
    // Fifteen 1 MiB answers, sixteen metadata allowances, and the 512-byte prompt leave this room.
    assert!(store.admit_reply(&request, &"x".repeat(1_039_872)).is_ok());
    assert_eq!(
        code(
            store
                .admit_reply(&request, &"x".repeat(1_039_873))
                .unwrap_err()
        ),
        Some(ControlErrorCode::Conflict)
    );

    // An answer without a delivery slot is evictable and needs no protected capacity.
    let slot = store.slots.remove(&request.to).unwrap();
    assert!(store.admit_reply(&request, &response.content.text).is_ok());
    store.slots.insert(request.to.clone(), slot);
    // Retaining an old answer after releasing its slot frees protected capacity.
    store.slots.remove(&store.requests[0].info.to);
    assert!(store.admit_reply(&request, &response.content.text).is_ok());
}

/// An agent row a publisher lists for conversation `id`.
fn agent_row(id: &str, active: bool) -> protocol::PublishedRow {
    protocol::PublishedRow {
        publisher: String::new(),
        kind: protocol::PublisherKind::Agent,
        id: id.into(),
        title: id.into(),
        status: "idle".into(),
        active,
        native_session: Some(id.into()),
        live_session: None,
        reported: false,
        reason: None,
        work_started_at: None,
        cwd: None,
        project: None,
    }
}

fn publish_rows(rig: &mut Rig, client: ClientId, rows: Vec<protocol::PublishedRow>) {
    rig.server
        .report_pane_rows(
            client,
            3,
            1,
            false,
            super::super::runtime::PanePublisher {
                id: "sessions".into(),
                kind: protocol::PublisherKind::Agent,
                epoch: 1,
                responses: Vec::new(),
            },
            rows,
        )
        .unwrap();
}

/// Another kind of agent taking the pane over ends a wait for a resume, even with no conversation on
/// screen.
#[test]
fn another_agent_in_the_pane_fails_a_request_waiting_for_a_resume() {
    let mut rig = Rig::new(&[3]);
    let (client, _stream) = super::super::tests::attach_client(&mut rig.server);
    rig.move_to(3, "original");
    let request = rig.ask(None, 3, "Check and answer later.");
    assert_eq!(request.state, AgentRequestState::Active);
    assert!(rig.server.reply_later(Some(rig.agent(3)), &request.id).ok);
    let pane = rig.server.panes.get_mut(&3).unwrap();
    pane.runtime.integration = None;
    pane.runtime.detected_agent = None;
    pane.agent.sync_references(&pane.runtime);
    rig.server.pump_agent_requests();
    assert_eq!(
        rig.request(&request.id).reason.as_deref(),
        Some(WAITING_FOR_RESUME)
    );

    let pane = rig.server.panes.get_mut(&3).unwrap();
    pane.runtime.agent_launch += 1;
    pane.runtime.detected_agent = Some(protocol::DetectedAgent {
        agent: protocol::AgentIdentity::new("codex", "Codex").into(),
        state: DetectedAgentState::Idle,
        blocker: None,
    });
    publish_rows(
        &mut rig,
        client,
        vec![agent_row("background-thread", false)],
    );
    assert_eq!(rig.request(&request.id).state, AgentRequestState::Failed);
}

/// A row the publisher still lists after its agent exits does not speak for the agent launched
/// next, which reports another conversation.
#[test]
fn a_row_left_from_before_an_exit_cannot_answer_for_a_new_conversation() {
    let mut rig = Rig::new(&[3]);
    let (client, _stream) = super::super::tests::attach_client(&mut rig.server);
    rig.move_to(3, "original");
    publish_rows(&mut rig, client, vec![agent_row("original", true)]);
    let request = rig.ask(None, 3, "Check and answer later.");
    assert_eq!(request.state, AgentRequestState::Active);
    assert!(rig.server.reply_later(Some(rig.agent(3)), &request.id).ok);

    let pane = rig.server.panes.get_mut(&3).unwrap();
    let detected = pane.runtime.detected_agent.take().unwrap();
    pane.runtime.integration = None;
    pane.agent.sync_references(&pane.runtime);
    rig.server.pump_agent_requests();

    let pane = rig.server.panes.get_mut(&3).unwrap();
    pane.runtime.agent_launch += 1;
    pane.runtime.detected_agent = Some(detected);
    pane.agent.sync_references(&pane.runtime);
    rig.move_to(3, "different");
    assert!(
        !rig.reply(3, &request.id, "Answer from the wrong conversation.")
            .ok
    );
}

/// A conversation sent to the background and then dropped from the list is still running, so the
/// conversation on screen does not decide its request.
#[test]
fn a_request_to_a_background_row_waits_while_its_agent_runs() {
    let mut rig = Rig::new(&[3]);
    let (client, _stream) = super::super::tests::attach_client(&mut rig.server);
    rig.move_to(3, "original");
    publish_rows(
        &mut rig,
        client,
        vec![agent_row("original", true), agent_row("other", false)],
    );
    let request = rig.ask(None, 3, "Check and answer later.");
    assert_eq!(request.state, AgentRequestState::Active);
    assert!(rig.server.reply_later(Some(rig.agent(3)), &request.id).ok);
    publish_rows(
        &mut rig,
        client,
        vec![agent_row("original", false), agent_row("other", true)],
    );
    assert_eq!(rig.request(&request.id).state, AgentRequestState::Active);
    publish_rows(&mut rig, client, vec![agent_row("other", true)]);
    assert_eq!(rig.request(&request.id).state, AgentRequestState::Active);
}

/// A launch can replace the process behind a published row without the row changing. Neither a
/// reply in its turn nor a promised one is taken from the new agent while it reports another
/// conversation.
#[test]
fn a_row_kept_across_a_relaunch_cannot_answer_for_another_conversation() {
    let accepted = [false, true].map(|deferred| {
        let mut rig = Rig::new(&[3]);
        let (client, _stream) = super::super::tests::attach_client(&mut rig.server);
        rig.move_to(3, "original");
        publish_rows(&mut rig, client, vec![agent_row("original", true)]);
        let request = rig.ask(None, 3, "Check and answer.");
        assert_eq!(request.state, AgentRequestState::Active);
        let original_ref = rig.agent(3);
        if deferred {
            assert!(
                rig.server
                    .reply_later(Some(original_ref.clone()), &request.id)
                    .ok
            );
        }

        // A real launch can replace the process behind a published row without an intermediate
        // sample of the shell. The published reference is intentionally retained.
        let pane = rig.server.panes.get_mut(&3).unwrap();
        pane.runtime.agent_launch += 1;
        pane.runtime.integration = None;
        pane.agent
            .row_resume
            .mark_stale(pane.agent.publisher_epochs.clone());
        pane.agent.sync_references(&pane.runtime);
        rig.move_to(3, "different");
        assert_eq!(rig.agent(3), original_ref);
        rig.reply(3, &request.id, "Reply from the wrong conversation.")
            .ok
    });
    assert_eq!(accepted, [false, false], "ordinary and deferred replies");
}

/// A request queued before a launch belongs to the launch that took it, so losing its row while
/// that launch runs is not a resume.
#[test]
fn a_request_belongs_to_the_launch_it_was_delivered_to() {
    let mut rig = Rig::new(&[3]);
    let (client, _stream) = super::super::tests::attach_client(&mut rig.server);
    rig.move_to(3, "original");
    publish_rows(
        &mut rig,
        client,
        vec![agent_row("original", true), agent_row("other", false)],
    );
    rig.server.agent_requests.quiet = Duration::from_secs(60);
    let request = rig.ask(None, 3, "Queue until the process is ready.");
    assert_eq!(request.state, AgentRequestState::Queued);

    let pane = rig.server.panes.get_mut(&3).unwrap();
    pane.runtime.agent_launch += 1;
    pane.agent.sync_references(&pane.runtime);
    rig.server.agent_requests.quiet = Duration::ZERO;
    rig.server.pump_agent_requests();
    assert_eq!(rig.request(&request.id).state, AgentRequestState::Active);
    assert!(rig.server.reply_later(Some(rig.agent(3)), &request.id).ok);

    publish_rows(
        &mut rig,
        client,
        vec![agent_row("original", false), agent_row("other", true)],
    );
    publish_rows(&mut rig, client, vec![agent_row("other", true)]);
    assert_eq!(rig.request(&request.id).state, AgentRequestState::Active);
}

/// A fresh request delivered to an agent running behind a stale or contradicted published row
/// must fence on `answering_session`, not the stale row's raw `response_native_session`.
#[test]
fn a_new_request_behind_a_stale_or_contradicted_row_does_not_inherit_the_old_session() {
    for contradicted in [false, true] {
        let mut rig = Rig::new(&[3]);
        let (client, _stream) = super::super::tests::attach_client(&mut rig.server);
        rig.move_to(3, "original");
        publish_rows(&mut rig, client, vec![agent_row("original", true)]);

        let pane = rig.server.panes.get_mut(&3).unwrap();
        pane.runtime.agent_launch += 1;
        pane.runtime.integration = None;
        pane.agent
            .row_resume
            .mark_stale(pane.agent.publisher_epochs.clone());
        pane.agent.sync_references(&pane.runtime);
        if contradicted {
            rig.move_to(3, "different");
        }

        let request = rig.ask(None, 3, "Fresh request after relaunch.");
        rig.server.pump_agent_requests();
        let after = rig.request(&request.id);
        assert_eq!(
            after.state,
            AgentRequestState::Active,
            "contradicted={contradicted}: {after:?}"
        );
        assert_eq!(after.to_native_session, None);
        assert!(rig.reply(3, &request.id, "Answered by the new agent.").ok);
        assert_eq!(rig.request(&request.id).state, AgentRequestState::Answered);
    }
}

/// A row that names no conversation holds its requests to none, even while the agent reports one,
/// so the answer its turn publishes still answers the request.
#[test]
fn a_row_without_a_conversation_is_answered_by_its_turn() {
    let mut rig = Rig::new(&[3]);
    let (client, _stream) = super::super::tests::attach_client(&mut rig.server);
    rig.move_to(3, "original");
    let row = |status: &str| protocol::PublishedRow {
        native_session: None,
        status: status.into(),
        ..agent_row("original", true)
    };
    publish_rows(&mut rig, client, vec![row("idle")]);
    let request = rig.ask(None, 3, "Check and answer.");
    assert!(rig.typed_into(3, "Check and answer."));
    publish_rows(&mut rig, client, vec![row("working")]);
    rig.server.pump_agent_requests();
    rig.publish(3, "Checked.");
    publish_rows(&mut rig, client, vec![row("idle")]);
    rig.server.pump_agent_requests();
    let answered = rig.request(&request.id);
    assert_eq!(answered.state, AgentRequestState::Answered, "{answered:?}");
    assert_eq!(answered.response.unwrap().content.text, "Checked.");
}

#[test]
fn sent_requests_follow_their_destination_without_becoming_local_requests() {
    let mut origin = Rig::new(&[2]);
    let mut other = Rig::new(&[2]);
    let sender = origin.agent(2);
    let (ui, _stream) = attach_client(&mut origin.server);
    let (older, _older_stream) = attach_client(&mut origin.server);
    origin.server.client_mut(older).unwrap().capabilities =
        protocol::Capabilities::current().without(protocol::Capability::AgentSent);
    let ask = other.ask(None, 2, "review the parser");
    let report = |server: &mut SessionServer, initial: bool, request: &AgentRequestInfo| {
        let messages = server.handle_session_control(
            0,
            server.session_name.clone(),
            PROTOCOL_VERSION,
            protocol::MIN_SUPPORTED_PROTOCOL,
            Some(protocol::Capabilities::current()),
            ControlRequest {
                command: ControlCommand::AgentSent {
                    session: "review".into(),
                    host: Some("peer".into()),
                    sender: initial.then(|| Box::new(sender.clone())),
                    request: Box::new(request.clone()),
                },
                source_pane: Some(2),
                source_session: Some(server.instance_id.clone()),
                extension: None,
                caller_context: None,
                credential: None,
            },
        );
        let (_, ServerMessage::SessionControlResult { response, .. }) = &messages[0] else {
            panic!("no control reply")
        };
        response.ok
    };
    // Reading someone else's request cannot make it appear as ours.
    assert!(!report(&mut origin.server, false, &ask));
    let mut invalid_thread = ask.clone();
    invalid_thread.conversation = Some("rq_bad/other".into());
    assert!(!report(&mut origin.server, true, &invalid_thread));
    let mut invalid_handle = ask.clone();
    invalid_handle.to_handle = Some("other/review:claude-1".into());
    assert!(report(&mut origin.server, true, &invalid_handle));
    origin.server.broadcast_agent_request_changes();
    let ids = request_lists(&origin.server, ui);
    let id = &ids[0][0];
    assert!(request_lists(&origin.server, older)[0].is_empty());
    assert!(!origin.server.agent_request(id).ok);
    // Only the asker can wait for its own copy, which tells its session that it does.
    let reply = ReplyTo::Headless {
        capabilities: protocol::Capabilities::current(),
        effective_protocol: PROTOCOL_VERSION,
        permission: crate::session::protocol::Permission::View,
    };
    let refused = origin
        .server
        .register_request_await(7, None, id, None, reply.clone());
    assert_eq!(
        refused.and_then(|refused| refused.code),
        Some(ControlErrorCode::StaleReference)
    );
    let caller = Some(sender.clone());
    let held = origin
        .server
        .register_request_await(7, caller, id, None, reply);
    assert!(held.is_none());
    origin.server.pump_agent_requests();
    let asker = origin.server.current_agent_runtime(&sender).unwrap();
    assert_eq!(asker.awaiting, 1);
    origin.server.remove_agent_waits(7);
    assert!(!origin.server.cancel_request(Some(sender.clone()), id).ok);
    let read = |server: &mut SessionServer, command| {
        let replies = server.handle_attached_control(
            ui,
            1,
            ControlRequest {
                command,
                source_pane: None,
                source_session: None,
                caller_context: None,
                credential: None,
                extension: None,
            },
        );
        let (_, ServerMessage::AttachedControlResult { response, .. }) = &replies[0] else {
            panic!("no attached reply")
        };
        response.clone()
    };
    let history = |server: &mut SessionServer| {
        let data = read(server, ControlCommand::AgentRequests { direction: None })
            .data
            .unwrap();
        serde_json::from_value::<AgentRequestList>(data).unwrap().0
    };
    let first = history(&mut origin.server).pop().unwrap();
    assert_eq!(first.from.as_ref(), Some(&sender));
    assert_eq!(first.to, other.agent(2));
    assert!(first.to_handle.is_none());
    assert_eq!(first.to_session.as_ref().unwrap().session, "review");
    assert!(first.sent_only());
    let answered = info(other.reply(2, &ask.id, "looks good"));
    // A restarted server can issue the same short id. Its answer cannot finish this request.
    let mut reused = answered.clone();
    reused.to.pane.session_instance = protocol::SessionInstanceId::generate();
    assert!(!report(&mut origin.server, false, &reused));
    assert!(report(&mut origin.server, true, &reused));
    assert!(report(&mut origin.server, false, &answered));
    assert!(!report(&mut origin.server, false, &ask));
    let retained = history(&mut origin.server);
    assert_eq!(retained.len(), 2);
    assert_ne!(retained[0].conversation(), retained[1].conversation());
    let copy = info(read(
        &mut origin.server,
        ControlCommand::AgentRequest { id: id.clone() },
    ));
    assert_eq!(copy.prompt, "review the parser");
    assert_eq!(copy.response.unwrap().content.text, "looks good");
}

/// The Agent conversations view reads each request's text through its UI's attachment. That must
/// work for the session's own UI and never hand the text to a guest only allowed to watch.
#[test]
fn an_attached_ui_reads_what_a_request_said_and_a_watching_guest_cannot() {
    let mut rig = Rig::new(&[2]);
    let asked = rig.ask(None, 2, "what is the plan");
    let (owner, _owner_stream) = attach_client(&mut rig.server);
    let (guest, _guest_stream) = attach_client(&mut rig.server);
    let guest_conn = rig.server.client_mut(guest).unwrap();
    guest_conn.guest = Some(crate::platform::user::UserAccount {
        id: crate::platform::user::UserId::from_raw(4242),
        name: "guest".into(),
    });
    guest_conn.access = protocol::ClientAccess::guest(protocol::SessionRole::Viewer, false);
    let mut read = |client| {
        let messages = rig.server.handle_attached_control(
            client,
            1,
            ControlRequest {
                command: ControlCommand::AgentRequest {
                    id: asked.id.clone(),
                },
                source_pane: None,
                source_session: None,
                extension: None,
                caller_context: None,
                credential: None,
            },
        );
        match messages.into_iter().next() {
            Some((_, ServerMessage::AttachedControlResult { response, .. })) => response,
            other => panic!("expected an attached result, got {other:?}"),
        }
    };
    let response = read(owner);
    assert!(response.ok, "{response:?}");
    let info: AgentRequestInfo = serde_json::from_value(response.data.unwrap()).unwrap();
    assert_eq!(info.prompt, "what is the plan");
    let refused = read(guest);
    assert!(!refused.ok);
    assert!(refused.data.is_none());
}

#[test]
fn summaries_keep_conversation_openers_and_eviction_marks_remaining_requests() {
    let mut rig = Rig::new(&[2, 3, 4]);
    let target = rig.agent(3);
    let other_target = rig.agent(4);

    let push_settled = |server: &mut SessionServer,
                        id: &str,
                        conversation: &str,
                        to: &protocol::AgentRef,
                        at: u64| {
        server.agent_requests.requests.push(StoredRequest {
            info: AgentRequestInfo {
                conversation: Some(conversation.into()),
                id: id.into(),
                root: id.into(),
                parent: None,
                from: Some(protocol::AgentRef::for_test(2, 1, None)),
                from_native_session: None,
                to: to.clone(),
                to_native_session: None,
                from_label: Some("Claude Code".into()),
                to_label: Some("Codex".into()),
                from_handle: Some("claude-1".into()),
                to_handle: Some("codex-1".into()),
                from_address: None,
                prompt: format!("prompt {id}"),
                no_reply: false,
                state: AgentRequestState::Answered,
                reason: None,
                response: None,
                created_at_unix_ms: at,
                updated_at_unix_ms: at,
                delivery: None,
                delivered_at_unix_ms: Some(at),
            },
            target_agent: "codex".into(),
            resumable_session: None,
            launch: 0,
            depth: 1,
            asked: Instant::now(),
            asker_unconfirmed_since: None,
            later: false,
            delivered_order: None,
        });
    };

    // Conversation `c0` has two settled requests (`c0` and `c1`), then more than SHOWN_SETTLED
    // other requests settle across the session, then `c2` arrives live in `c0`.
    push_settled(&mut rig.server, "c0", "c0", &target, 10);
    push_settled(&mut rig.server, "c1", "c0", &target, 20);
    for i in 0..(SHOWN_SETTLED + 2) {
        let id = format!("other_{i}");
        push_settled(&mut rig.server, &id, &id, &other_target, 100 + i as u64);
    }
    rig.server.agent_requests.requests.push(StoredRequest {
        info: AgentRequestInfo {
            conversation: Some("c0".into()),
            id: "c2".into(),
            root: "c2".into(),
            parent: None,
            from: Some(protocol::AgentRef::for_test(2, 1, None)),
            from_native_session: None,
            to: target.clone(),
            to_native_session: None,
            from_label: Some("Claude Code".into()),
            to_label: Some("Codex".into()),
            from_handle: Some("claude-1".into()),
            to_handle: Some("codex-1".into()),
            from_address: None,
            prompt: "live follow-up".into(),
            no_reply: false,
            state: AgentRequestState::Active,
            reason: None,
            response: None,
            created_at_unix_ms: 500,
            updated_at_unix_ms: 500,
            delivery: None,
            delivered_at_unix_ms: Some(500),
        },
        target_agent: "codex".into(),
        resumable_session: None,
        launch: 0,
        depth: 1,
        asked: Instant::now(),
        asker_unconfirmed_since: None,
        later: false,
        delivered_order: None,
    });

    // Broadcast summaries stay bounded while keeping `c0` (the opener) and `c2` (live);
    // `agent_request_list` returns all three retained requests of `c0`.
    let broadcast = rig.server.agent_requests.summaries();
    let broadcast_c0: Vec<&str> = broadcast
        .iter()
        .filter(|r| r.conversation() == "c0")
        .map(|r| r.id.as_str())
        .collect();
    assert_eq!(broadcast_c0, ["c0", "c2"]);
    assert!(broadcast.iter().all(|r| !r.earlier_evicted));

    let list: AgentRequestList = serde_json::from_value(
        rig.server
            .agent_request_list(None, None, false)
            .data
            .unwrap(),
    )
    .unwrap();
    let retained_c0: Vec<&str> = list
        .0
        .iter()
        .filter(|r| r.conversation() == "c0")
        .map(|r| r.id.as_str())
        .collect();
    assert_eq!(retained_c0, ["c0", "c1", "c2"]);
    assert!(list.0.iter().all(|r| !r.earlier_evicted));

    // Push resolved retention past MAX_RESOLVED so `c0` and `c1` are evicted while `c2` stays live.
    for i in 0..=MAX_RESOLVED {
        let id = format!("filler_{i}");
        push_settled(&mut rig.server, &id, &id, &other_target, 1_000 + i as u64);
    }
    rig.server.agent_requests.prune();

    let list: AgentRequestList = serde_json::from_value(
        rig.server
            .agent_request_list(None, None, false)
            .data
            .unwrap(),
    )
    .unwrap();
    let c2 = list
        .0
        .iter()
        .find(|r| r.id == "c2")
        .expect("live request stays retained");
    assert!(c2.earlier_evicted);
    assert!(
        !list.0.iter().any(|r| r.id == "c0" || r.id == "c1"),
        "evicted requests are gone"
    );
    let unrelated = list
        .0
        .iter()
        .find(|r| r.id == format!("filler_{MAX_RESOLVED}"))
        .expect("recent unrelated request stays retained");
    assert!(!unrelated.earlier_evicted);

    let broadcast = rig.server.agent_requests.summaries();
    let c2_broadcast = broadcast
        .iter()
        .find(|r| r.id == "c2")
        .expect("live request is broadcast");
    assert!(c2_broadcast.earlier_evicted);
}

#[test]
fn attached_control_lists_retained_requests_but_refuses_caller_relative_directions() {
    let mut rig = Rig::new(&[2, 3, 4]);
    let target = rig.agent(3);
    let other_target = rig.agent(4);
    let (owner, _owner_stream) = attach_client(&mut rig.server);
    let (guest, _guest_stream) = attach_client(&mut rig.server);
    let guest_conn = rig.server.client_mut(guest).unwrap();
    guest_conn.guest = Some(crate::platform::user::UserAccount {
        id: crate::platform::user::UserId::from_raw(4242),
        name: "guest".into(),
    });
    guest_conn.access = protocol::ClientAccess::guest(protocol::SessionRole::Viewer, false);

    let push_settled = |server: &mut SessionServer,
                        id: &str,
                        conversation: &str,
                        to: &protocol::AgentRef,
                        at: u64| {
        server.agent_requests.requests.push(StoredRequest {
            info: AgentRequestInfo {
                conversation: Some(conversation.into()),
                id: id.into(),
                root: id.into(),
                parent: None,
                from: Some(protocol::AgentRef::for_test(2, 1, None)),
                from_native_session: None,
                to: to.clone(),
                to_native_session: None,
                from_label: Some("Claude Code".into()),
                to_label: Some("Codex".into()),
                from_handle: Some("claude-1".into()),
                to_handle: Some("codex-1".into()),
                from_address: None,
                prompt: format!("prompt {id}"),
                no_reply: false,
                state: AgentRequestState::Answered,
                reason: None,
                response: None,
                created_at_unix_ms: at,
                updated_at_unix_ms: at,
                delivery: None,
                delivered_at_unix_ms: Some(at),
            },
            target_agent: "codex".into(),
            resumable_session: None,
            launch: 0,
            depth: 1,
            asked: Instant::now(),
            asker_unconfirmed_since: None,
            later: false,
            delivered_order: None,
        });
    };

    push_settled(&mut rig.server, "c0", "c0", &target, 10);
    push_settled(&mut rig.server, "c1", "c0", &target, 20);
    for i in 0..(SHOWN_SETTLED + 2) {
        let id = format!("other_{i}");
        push_settled(&mut rig.server, &id, &id, &other_target, 100 + i as u64);
    }
    push_settled(&mut rig.server, "c2", "c0", &target, 500);

    let mut send = |client, direction, source_pane| {
        let messages = rig.server.handle_attached_control(
            client,
            1,
            ControlRequest {
                command: ControlCommand::AgentRequests { direction },
                source_pane,
                source_session: None,
                extension: None,
                caller_context: None,
                credential: None,
            },
        );
        match messages.into_iter().next() {
            Some((_, ServerMessage::AttachedControlResult { response, .. })) => response,
            other => panic!("expected an attached result, got {other:?}"),
        }
    };

    // Both the owner and a watching viewer can fetch the full retained summary list over attached
    // control (beyond the 32-settled broadcast cap), with no prompt or answer text included.
    for client in [owner, guest] {
        let response = send(client, None, None);
        assert!(response.ok, "{response:?}");
        let list: AgentRequestList = serde_json::from_value(response.data.unwrap()).unwrap();
        let c0_ids: Vec<&str> = list
            .0
            .iter()
            .filter(|r| r.conversation() == "c0")
            .map(|r| r.id.as_str())
            .collect();
        assert_eq!(c0_ids, ["c0", "c1", "c2"]);
    }

    // Direction-filtered lists depend on the calling pane, which a UI cannot vouch for, so they
    // stay refused over attached control even for the owner with a supplied source pane.
    for direction in [
        AgentRequestDirection::Incoming,
        AgentRequestDirection::Outgoing,
    ] {
        let refused = send(owner, Some(direction), Some(2));
        assert!(!refused.ok, "{direction:?}: {refused:?}");
        assert_eq!(refused.code, Some(ControlErrorCode::Unsupported));
    }
}

/// Agents and people read request ids in panes as links, so every id the server hands out has to
/// be one the pane link scanner finds whole.
#[test]
fn a_new_request_id_reads_as_a_link() {
    let store = AgentRequestStore::default();
    for _ in 0..64 {
        let id = new_request_id(&store);
        let line = format!("Answer with `rozi agents reply {id} --stdin`.");
        let mut found = Vec::new();
        crate::ops::links::scan_agent_request_links(&line, &mut found);
        assert_eq!(
            found
                .iter()
                .map(|range| &line[range.clone()])
                .collect::<Vec<_>>(),
            [id.as_str()]
        );
    }
}

/// A monitored summary is numbered among the live agents, so once a same-kind partner it talked to
/// exits, an unattached view names it as an attached client's agent lists do: by its label alone.
#[test]
fn a_summary_drops_its_number_once_its_conversation_partner_exits() {
    let mut rig = Rig::new(&[1, 2]);
    let mut solo = test_pane(1);
    solo.runtime.detected_agent = Some(protocol::DetectedAgent {
        blocker: None,
        agent: protocol::AgentIdentity::new("codex", "Codex").into(),
        state: DetectedAgentState::Idle,
    });
    solo.agent.sync_references(&solo.runtime);
    solo.agent
        .assign_handles(&mut rig.server.agent_handles, &mut None);
    rig.server.panes.insert(3, solo);

    let asked = rig.ask(Some(1), 2, "Check the diff.");
    assert!(rig.reply(2, &asked.id, "Looks good.").ok);
    let numbered = |rig: &Rig| {
        rig.server
            .agent_summaries()
            .iter()
            .find(|summary| summary.pane() == 2)
            .expect("live claude summary")
            .numbered
    };
    assert!(numbered(&rig), "beside claude-1");

    rig.server.panes.get_mut(&1).unwrap().exited = Some(0);
    let summaries = rig.server.agent_summaries();
    let claude = summaries
        .iter()
        .find(|summary| summary.pane() == 2)
        .expect("live claude summary");
    assert_eq!(claude.handle.as_deref(), Some("claude-2"));
    assert!(!claude.numbered, "claude-1 has exited");

    let codex = summaries
        .iter()
        .find(|summary| summary.pane() == 3)
        .expect("solo codex summary");
    assert_eq!(codex.handle.as_deref(), Some("codex-1"));
    assert!(!codex.numbered);
}

#[test]
fn dropped_mid_turn_question_does_not_inherit_the_current_answer() {
    let mut rig = Rig::new(&[2, 3]);
    rig.set_state(3, DetectedAgentState::Working);
    let request = info(rig.ask_now(3, "Did the tests pass?"));
    rig.publish(3, "Unrelated answer to the user's task");
    rig.set_state(3, DetectedAgentState::Idle);
    rig.server.pump_agent_requests();
    let result = rig.request(&request.id);
    assert_eq!(
        result.state,
        AgentRequestState::Failed,
        "{:?}",
        result.response
    );
    assert_eq!(result.reason.as_deref(), Some(NOT_TAKEN));
    assert!(result.response.is_none());
}

#[test]
fn a_placeholder_cannot_answer_a_question_but_a_late_reply_can() {
    let mut rig = Rig::new(&[2, 3]);
    rig.set_state(3, DetectedAgentState::Working);
    let request = info(rig.ask_now(3, "Did the tests pass?"));
    rig.show(3, "[Pasted text #1]\r\nAll done.");
    rig.set_state(3, DetectedAgentState::Idle);
    let failed = rig.request(&request.id);
    assert_eq!(failed.reason.as_deref(), Some(NOT_TAKEN));
    assert_eq!(failed.delivery, Some(AgentRequestDelivery::Typed));
    assert!(failed.response.is_none());
    assert!(!rig.reply(2, &request.id, "yes").ok);
    let answer = info(rig.reply(3, &request.id, "yes"));
    assert_eq!(answer.state, AgentRequestState::Answered);
    assert_eq!(answer.delivery, Some(AgentRequestDelivery::Read));
    let mut json = serde_json::to_value(AgentRequestSummary::from(&answer)).unwrap();
    assert_eq!(json["delivery"], "read");
    json["delivery"] = "future".into();
    let future: AgentRequestSummary = serde_json::from_value(json.clone()).unwrap();
    assert_eq!(future.delivery, Some(AgentRequestDelivery::Unknown));
    json.as_object_mut().unwrap().remove("delivery");
    let old: AgentRequestSummary = serde_json::from_value(json).unwrap();
    assert_eq!(old.delivery, None);
    assert_eq!(answer.response.unwrap().content.text, "yes");
    assert!(!rig.reply(3, &request.id, "no").ok);
}

#[test]
fn only_confirmed_follow_ups_take_response_positions() {
    let mut rig = Rig::new(&[3]);
    rig.set_state(3, DetectedAgentState::Working);
    let first = info(rig.ask_now(3, "First"));
    let lost = info(rig.ask_now(3, "Lost"));
    let last = info(rig.ask_now(3, "Last"));
    rig.show(3, &format!("\x1b[?1049hRequest {}\r\n", first.id));
    for gap in [" ", "\r\n     "] {
        rig.show(
            3,
            &format!(
                "\x1b[2J\x1b[HRequest {}, following{gap}{}:",
                last.id, lost.id
            ),
        );
    }
    rig.show(3, "\x1b[2J\x1b[H");
    for answer in ["User task", "First answer", "Last answer"] {
        rig.publish(3, answer);
    }
    rig.set_state(3, DetectedAgentState::Idle);
    assert_eq!(rig.request(&lost.id).state, AgentRequestState::Failed);
    assert_eq!(rig.request(&lost.id).reason.as_deref(), Some(NOT_TAKEN));
    // The middle question can shift the first answer, but never the last.
    let first = rig.request(&first.id);
    assert_eq!(first.delivery, Some(AgentRequestDelivery::Shown));
    assert_eq!(first.reason.as_deref(), Some(AMBIGUOUS_ANSWER));
    let last = rig.request(&last.id);
    assert_eq!(last.delivery, Some(AgentRequestDelivery::Shown));
    assert_eq!(last.response.unwrap().content.text, "Last answer");
}

#[test]
fn an_idle_digest_retries_as_one_frame_and_fails_without_evidence() {
    let mut rig = Rig::new(&[2, 3]);
    rig.set_state(3, DetectedAgentState::Working);
    let first = rig.message(2, 3, "First");
    let last = rig.message(2, 3, "Last");
    rig.set_state(3, DetectedAgentState::Idle);
    rig.server.agent_requests.delivery_check = Duration::ZERO;
    for _ in 0..2 {
        let frame = typed_until(&rig.typed[&3], "Last");
        assert!(
            frame.contains(&first.id) && frame.contains(&last.id),
            "{frame}"
        );
        assert!(frame.contains("First") && frame.contains("Last"), "{frame}");
        rig.server.pump_agent_requests();
    }
    for id in [first.id, last.id] {
        let message = rig.request(&id);
        assert_eq!(message.state, AgentRequestState::Failed);
        assert_eq!(message.reason.as_deref(), Some(NOT_TAKEN));
        assert!(message.response.is_none());
    }
}

#[test]
fn mid_turn_digest_confirms_each_message_even_after_reply_later() {
    let mut rig = Rig::new(&[2, 3]);
    let question = rig.ask(Some(2), 3, "Run the tests");
    rig.set_state(3, DetectedAgentState::Working);
    let seen = rig.message(2, 3, "Seen");
    let lost = rig.message(2, 3, "Lost");
    rig.server.agent_requests.digest_after = Duration::ZERO;
    rig.server.pump_agent_requests();
    let agent = rig.agent(3);
    let deferred = info(rig.server.reply_later(Some(agent), &question.id));
    assert_eq!(deferred.delivery, Some(AgentRequestDelivery::Read));
    rig.show(3, &seen.id);
    assert_eq!(rig.request(&seen.id).state, AgentRequestState::Delivered);
    assert_eq!(rig.request(&lost.id).state, AgentRequestState::Active);
    rig.set_state(3, DetectedAgentState::Idle);
    assert_eq!(rig.request(&lost.id).reason.as_deref(), Some(NOT_TAKEN));
}

#[test]
fn queued_questions_follow_up_in_order_after_five_minutes() {
    let mut rig = Rig::new(&[2, 3]);
    rig.set_state(3, DetectedAgentState::Working);
    let questions: Vec<_> = (0..MAX_RIDERS + 2)
        .map(|i| rig.ask(Some(2), 3, &format!("Question {i}")))
        .collect();
    let message = rig.message(2, 3, "After the questions");
    rig.report(3, protocol::AgentState::Working, "s1");
    assert_eq!(
        rig.request(&questions[0].id).state,
        AgentRequestState::Queued
    );
    for stored in &mut rig.server.agent_requests.requests {
        stored.asked -= Duration::from_secs(300);
    }
    rig.server.pump_agent_requests();
    for question in &questions[..=MAX_RIDERS] {
        let sent = rig.request(&question.id);
        assert_eq!(sent.state, AgentRequestState::Active);
        assert_eq!(sent.reason.as_deref(), Some(DELIVERED_MID_TURN));
        assert_eq!(sent.to_native_session.as_deref(), Some("s1"));
    }
    let last = questions.last().unwrap();
    assert_eq!(rig.request(&last.id).state, AgentRequestState::Queued);
    assert_eq!(rig.request(&message.id).state, AgentRequestState::Queued);
    rig.report(3, protocol::AgentState::Idle, "s1");
    rig.server.pump_agent_requests();
    assert_eq!(rig.request(&last.id).state, AgentRequestState::Active);
    assert_eq!(rig.request(&message.id).state, AgentRequestState::Queued);
}

#[test]
fn waiting_for_message_delivery_never_counts_as_owing_a_reply() {
    let mut rig = Rig::new(&[2, 3]);
    rig.set_state(2, DetectedAgentState::Working);
    let note = rig.message(2, 3, "The build finished");
    assert_eq!(note.state, AgentRequestState::Active);
    assert!(!AgentRequestSummary::from(&note).waiting());
    let reply = ReplyTo::Headless {
        capabilities: protocol::Capabilities::current(),
        effective_protocol: PROTOCOL_VERSION,
        permission: crate::session::protocol::Permission::View,
    };
    let caller = Some(rig.agent(2));
    assert!(
        rig.server
            .register_request_await(7, caller, &note.id, None, reply)
            .is_none()
    );
    rig.server.pump_agent_requests();
    rig.set_state(2, DetectedAgentState::Idle);
    let sender = rig.server.current_agent_runtime(&rig.agent(2)).unwrap();
    assert_eq!(sender.awaited_replies(), None);
    assert_eq!(sender.announced_runs(), 1);
    assert!(
        rig.server
            .current_agent_runtime(&rig.agent(3))
            .unwrap()
            .helper
    );
    // Only the message that started the run is its parent, even while a rider is active.
    rig.set_state(3, DetectedAgentState::Working);
    rig.server.agent_requests.digest_after = Duration::ZERO;
    let rider = rig.message(2, 3, "One more thing");
    assert_eq!(rider.state, AgentRequestState::Active);
    assert_eq!(
        rig.ask(Some(3), 2, "What changed?").parent.as_ref(),
        Some(&note.id)
    );
    rig.set_state(3, DetectedAgentState::Idle);
    assert_eq!(rig.runs(3), (1, 1));
    assert_eq!(rig.request(&note.id).state, AgentRequestState::Delivered);
}

#[test]
fn hook_receipts_only_confirm_frames_typed_to_that_agent() {
    let mut rig = Rig::new(&[2, 3]);
    rig.set_state(3, DetectedAgentState::Working);
    let foreign = rig.ask(None, 2, "Other pane");
    let question = info(rig.ask_now(3, "Question"));
    let message = rig.message(2, 3, "Follow-up");
    rig.server.agent_requests.digest_after = Duration::ZERO;
    rig.server.pump_agent_requests();
    rig.server.agent_requests.digest_after = DIGEST_AFTER;
    let queued = rig.ask(None, 3, "Not typed yet");
    assert_eq!(rig.request(&message.id).state, AgentRequestState::Active);
    let response = AgentResponsePayload {
        read_requests: vec![
            foreign.id.clone(),
            question.id.clone(),
            message.id.clone(),
            queued.id.clone(),
            "unknown".into(),
        ],
        text: "Result".into(),
        turn_id: None,
        source: AgentResponseSource::NativeHook,
        fidelity: AgentResponseFidelity::Semantic,
        complete: true,
        truncated: false,
    };
    rig.server
        .store_hook_response(None, 3, "session", response)
        .unwrap();
    let active = rig.request(&question.id);
    assert_eq!(active.delivery, Some(AgentRequestDelivery::Read));
    assert_eq!(active.state, AgentRequestState::Active);
    assert!(active.response.is_none());
    assert_eq!(
        rig.request(&message.id).delivery,
        Some(AgentRequestDelivery::Read)
    );
    assert_eq!(rig.request(&message.id).state, AgentRequestState::Delivered);
    assert_eq!(
        rig.request(&foreign.id).delivery,
        Some(AgentRequestDelivery::Typed)
    );
    assert_eq!(rig.request(&queued.id).delivery, None);
    let reply = rig
        .server
        .agent_responses
        .latest(&rig.agent(3), &[Some("session".into())])
        .unwrap();
    let json = serde_json::to_value(reply).unwrap();
    assert_eq!(json["text"], "Result");
    assert!(json.get("read_requests").is_none());
}

#[test]
fn receipts_link_both_unseen_questions_to_the_same_turn() {
    let mut rig = Rig::new(&[3]);
    rig.set_state(3, DetectedAgentState::Working);
    let a = info(rig.ask_now(3, "A"));
    let b = info(rig.ask_now(3, "B"));
    rig.publish(3, "Unrelated");
    rig.publish_read(3, "AB", &[&a.id, &b.id]);
    rig.set_state(3, DetectedAgentState::Idle);
    for id in [a.id, b.id] {
        let result = rig.request(&id);
        assert_eq!(result.delivery, Some(AgentRequestDelivery::Read));
        assert_eq!(result.response.unwrap().content.text, "AB");
    }
}

#[test]
fn receipts_keep_the_last_named_answer_across_digest_acknowledgements() {
    let mut rig = Rig::new(&[2, 3]);
    rig.set_state(3, DetectedAgentState::Working);
    let question = info(rig.ask_now(3, "Question"));
    rig.publish_read(3, "First", &[&question.id]);
    let message = rig.message(2, 3, "Note");
    let other = rig.message(2, 3, "Another note");
    rig.server.agent_requests.digest_after = Duration::ZERO;
    rig.server.pump_agent_requests();
    rig.publish_read(3, "Together", &[&question.id, &message.id, &other.id]);
    for _ in 0..MAX_RIDERS + 2 {
        rig.publish(3, "Later");
        rig.server.pump_agent_requests();
    }
    rig.set_state(3, DetectedAgentState::Idle);
    assert_eq!(
        rig.request(&question.id).response.unwrap().content.text,
        "Together"
    );
    assert_eq!(rig.request(&message.id).state, AgentRequestState::Delivered);
}

#[test]
fn receipts_do_not_resolve_ambiguity_for_an_unnamed_question() {
    let mut rig = Rig::new(&[3]);
    rig.set_state(3, DetectedAgentState::Working);
    let unnamed = info(rig.ask_now(3, "Unnamed"));
    let named = info(rig.ask_now(3, "Named"));
    let lost = info(rig.ask_now(3, "Lost"));
    rig.show(3, &unnamed.id);
    rig.publish(3, "Unrelated");
    rig.publish(3, "Maybe");
    rig.publish_read(3, "Certain", &[&named.id]);
    rig.set_state(3, DetectedAgentState::Idle);
    assert_eq!(
        rig.request(&named.id).response.unwrap().content.text,
        "Certain"
    );
    assert_eq!(
        rig.request(&unnamed.id).reason.as_deref(),
        Some(AMBIGUOUS_ANSWER)
    );
    assert_eq!(rig.request(&lost.id).reason.as_deref(), Some(NOT_TAKEN));
}
