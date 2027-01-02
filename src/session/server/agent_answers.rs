//! Answering the dialog an agent waits at: the caller names the question it read and the option it
//! wants, and the server moves the agent's own cursor there.
//!
//! A dialog can be replaced between reading it and answering it, and the next one may ask for
//! something else entirely. So nothing is typed ahead: each arrow waits for the agent to draw the
//! cursor where it was sent, and Enter goes out only while the screen shows the question the caller
//! named with the cursor on the option it chose. Anyone typing into the pane meanwhile takes over.

use sha2::{Digest, Sha256};

use super::headless::ReplyTo;
use super::*;
use crate::agent_detection::{Axis, ScreenBlock, ScreenOption, ScreenQuestion};
use crate::control::{
    AgentAnswered, AgentQuestion, AgentQuestionLookup, AgentQuestionOption, AgentTarget,
    ControlErrorCode, ControlResponse,
};

/// How long the agent may take to draw its cursor on the chosen option.
const MOVE_LIMIT: Duration = Duration::from_secs(5);
/// How long the question may stay on screen after Enter before the caller is told it did.
const CLOSE_LIMIT: Duration = Duration::from_secs(2);

/// An answer being given at a pane.
pub(super) struct PendingAnswer {
    client: ClientId,
    reply: ReplyTo,
    attached: bool,
    reference: protocol::AgentRef,
    digest: [u8; 32],
    /// The index of the chosen option.
    choice: usize,
    options: Vec<ScreenOption>,
    axis: Axis,
    stage: Stage,
    deadline: Instant,
    /// The pane's output when its screen was last read.
    output: u64,
}

enum Stage {
    /// An arrow was sent with the cursor at this option, and it has not moved yet.
    Moving(usize),
    /// Enter was sent.
    Entered,
}

fn refused(message: impl Into<String>) -> ControlResponse {
    ControlResponse::error_with(ControlErrorCode::Conflict, message.into())
}

fn changed() -> ControlResponse {
    refused("the agent no longer asks this question; read it again")
}

impl SessionServer {
    /// What the agent asks and its options, or nothing when its screen shows no question this
    /// can read.
    pub(super) fn agent_question(&mut self, target: AgentTarget) -> ControlResponse {
        let reference = match self.resolve_agent_wait_target(target) {
            Ok(reference) => reference,
            Err(response) => return response,
        };
        let question = self.asked(&reference).map(|question| AgentQuestion {
            id: self.question_id(&reference, &question.digest()),
            reference,
            text: question.text,
            complete: question.complete,
            options: question
                .options
                .into_iter()
                .enumerate()
                .map(|(index, option)| AgentQuestionOption {
                    number: index + 1,
                    label: option.label,
                    detail: (!option.detail.is_empty()).then_some(option.detail),
                    selected: index == question.selected,
                })
                .collect(),
        });
        ControlResponse::ok(AgentQuestionLookup(question))
    }

    /// Start answering `question` with option `number`, or refuse. `None` holds the reply.
    pub(super) fn answer_agent_question(
        &mut self,
        client: ClientId,
        target: AgentTarget,
        question: &str,
        number: usize,
        reply: ReplyTo,
    ) -> Option<ControlResponse> {
        self.start_answer(client, target, question, number, reply)
            .err()
    }

    fn start_answer(
        &mut self,
        client: ClientId,
        target: AgentTarget,
        id: &str,
        number: usize,
        reply: ReplyTo,
    ) -> std::result::Result<(), ControlResponse> {
        let attached = matches!(reply, ReplyTo::Attached { .. });
        self.validate_prompt_authority(client, attached)?;
        if !attached {
            self.ensure_headless_input_unlocked()?;
        }
        let reference = self.resolve_agent_wait_target(target)?;
        self.validate_agent_input_reference(&reference)?;
        let pane_id = reference.pane.pane_id;
        if self.agent_answers.contains_key(&pane_id)
            || self.has_live_held_submit(pane_id, reference.pane.generation)
        {
            return Err(refused("the agent is already being typed to; try again"));
        }
        let asked = self.asked(&reference).ok_or_else(changed)?;
        let digest = asked.digest();
        if self.question_id(&reference, &digest) != id {
            return Err(changed());
        }
        let choice = number.wrapping_sub(1);
        if choice >= asked.options.len() {
            return Err(ControlResponse::error_with(
                ControlErrorCode::InvalidArgument,
                format!("the question has options 1 to {}", asked.options.len()),
            ));
        }
        let mut answer = PendingAnswer {
            client,
            reply,
            attached,
            reference,
            digest,
            choice,
            options: asked.options,
            axis: asked.axis,
            stage: Stage::Moving(asked.selected),
            deadline: Instant::now() + MOVE_LIMIT,
            output: self.panes[&pane_id].output_sequence,
        };
        self.press_toward(&mut answer, asked.selected)?;
        self.agent_answers.insert(pane_id, answer);
        Ok(())
    }

    /// Send the one key that brings the cursor from option `at` closer to the choice, or Enter
    /// once it is there.
    fn press_toward(
        &mut self,
        answer: &mut PendingAnswer,
        at: usize,
    ) -> std::result::Result<(), ControlResponse> {
        let (back, on) = match answer.axis {
            Axis::Down => ("Up", "Down"),
            Axis::Across => ("Left", "Right"),
        };
        let key = match answer.choice.cmp(&at) {
            std::cmp::Ordering::Less => back,
            std::cmp::Ordering::Equal => "Enter",
            std::cmp::Ordering::Greater => on,
        };
        let pane_id = answer.reference.pane.pane_id;
        let bytes = self.session_key_bytes(pane_id, &[key.into()], false)?;
        self.write_running_pane(pane_id, &bytes, None)?;
        if key == "Enter" {
            answer.stage = Stage::Entered;
            if let Some(pane) = self.panes.get_mut(&pane_id) {
                pane.agent.note_answered(&answer.reference);
            }
            answer.deadline = Instant::now() + CLOSE_LIMIT;
        } else {
            answer.stage = Stage::Moving(at);
        }
        Ok(())
    }

    /// Take each answer a step further once its agent has drawn the last one.
    pub(super) fn pump_agent_answers(&mut self) {
        let panes: Vec<PaneId> = self.agent_answers.keys().copied().collect();
        for pane_id in panes {
            let mut answer = self.agent_answers.remove(&pane_id).expect("listed answer");
            match self.advance_answer(&mut answer) {
                None => {
                    self.agent_answers.insert(pane_id, answer);
                }
                Some(response) => self.answer_held(answer.client, &answer.reply, response),
            }
        }
    }

    fn advance_answer(&mut self, answer: &mut PendingAnswer) -> Option<ControlResponse> {
        let answered = |closed| {
            ControlResponse::ok(AgentAnswered {
                reference: answer.reference.clone(),
                option: answer.choice + 1,
                label: answer.options[answer.choice].label.clone(),
                closed,
            })
        };
        let entered = matches!(answer.stage, Stage::Entered);
        let target = AgentTarget::Ref(answer.reference.clone());
        if let Err(gone) = self.resolve_agent_wait_target(target) {
            // An agent told to exit does, and its question with it.
            return Some(if entered { answered(true) } else { gone });
        }
        let late = Instant::now() >= answer.deadline;
        let output = self.panes[&answer.reference.pane.pane_id].output_sequence;
        if output == answer.output && !late {
            return None;
        }
        answer.output = output;
        let shown = self
            .screen_question(answer.reference.pane.pane_id)
            .filter(|question| {
                // OpenCode says what `Always allow` covers in place of the command while that is
                // in focus. The arrows may pass it, but Enter only answers what was asked.
                let passing = !entered
                    && answer.axis == Axis::Across
                    && question.selected != answer.choice
                    && question.options == answer.options;
                passing || question.digest() == answer.digest
            });
        match (&answer.stage, shown) {
            (Stage::Entered, None) => Some(answered(true)),
            (Stage::Entered, Some(_)) => late.then(|| answered(false)),
            // A redraw can show half a dialog, so only one that stays away has changed.
            (Stage::Moving(_), None) => late.then(changed),
            (Stage::Moving(from), Some(question)) if question.selected == *from => {
                late.then(|| refused("the agent did not move to the chosen option"))
            }
            (Stage::Moving(_), Some(_)) if late => Some(refused(
                "the agent took too long to reach the chosen option",
            )),
            (Stage::Moving(_), Some(question)) => {
                let authority = self
                    .validate_prompt_authority(answer.client, answer.attached)
                    .and_then(|()| {
                        if answer.attached {
                            Ok(())
                        } else {
                            self.ensure_headless_input_unlocked()
                        }
                    });
                authority
                    .and_then(|()| self.press_toward(answer, question.selected))
                    .err()
            }
        }
    }

    /// Someone typed into the pane, so an answer still on its way there stops where it is.
    pub(super) fn yield_answer_to_typing(&mut self, pane_id: PaneId) {
        let moving = self
            .agent_answers
            .get(&pane_id)
            .is_some_and(|answer| matches!(answer.stage, Stage::Moving(_)));
        if moving && let Some(answer) = self.agent_answers.remove(&pane_id) {
            let response = refused("someone typed into the agent's pane; the answer was not given");
            self.answer_held(answer.client, &answer.reply, response);
        }
    }

    pub(super) fn holds_agent_answer(&self, client: ClientId) -> bool {
        self.agent_answers
            .values()
            .any(|answer| answer.client == client)
    }

    /// Forget the answers of a client whose connection is gone. No further key is sent for it.
    pub(super) fn remove_agent_answers(&mut self, client: ClientId) {
        self.agent_answers
            .retain(|_, answer| answer.client != client);
    }

    pub(super) fn agent_answer_deadline(&self) -> Option<Instant> {
        self.agent_answers
            .values()
            .map(|answer| answer.deadline)
            .min()
    }

    /// The question `reference` waits at, when it is waiting at all.
    fn asked(&mut self, reference: &protocol::AgentRef) -> Option<ScreenQuestion> {
        let pane_id = reference.pane.pane_id;
        let waiting = match self.agent_screen_block(pane_id) {
            Some(ScreenBlock::Dialog) => true,
            Some(ScreenBlock::UsageLimit(_)) => false,
            None => {
                let pane = self.panes.get(&pane_id)?;
                self.agent_runtimes_for(pane_id, pane)
                    .into_iter()
                    .find(|agent| agent.reference == *reference)
                    .is_some_and(|agent| {
                        agent.state == protocol::AgentState::Blocked
                            && agent.usage_limit().is_none()
                    })
            }
        };
        // Agents sharing a pane publish which one is on screen.
        if !waiting || self.validate_agent_input_reference(reference).is_err() {
            return None;
        }
        self.screen_question(pane_id)
    }

    fn screen_question(&mut self, pane_id: PaneId) -> Option<ScreenQuestion> {
        let snapshot = self
            .panes
            .get_mut(&pane_id)?
            .screen_without_change()
            .render_snapshot();
        ScreenQuestion::read(&snapshot)
    }

    /// Names one asking of a question. An agent that asks the same again, after working in
    /// between, asks a new one. Another conversation in its pane does not change what it asks.
    fn question_id(&self, reference: &protocol::AgentRef, digest: &[u8; 32]) -> String {
        let since = self
            .panes
            .get(&reference.pane.pane_id)
            .map_or(0, |pane| pane.agent.state_changed_at(reference));
        let mut hash = Sha256::new();
        hash.update(digest);
        hash.update(since.to_le_bytes());
        hash.finalize()[..16]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::sync::mpsc;

    use tui_lipan::{TerminalPty, TerminalPtyConfig, TerminalPtyEvent};

    use super::*;
    use crate::control::{ControlCommand, ControlRequest};

    /// An agent at a dialog, whose screen changes only when the test draws it.
    struct Lab {
        server: SessionServer,
        typed: mpsc::Receiver<TerminalPtyEvent>,
        seen: Vec<u8>,
        dialog: String,
        streams: Vec<std::os::unix::net::UnixStream>,
    }

    const FIRST: &str = "❯ 1. Yes\n";
    const THIRD: &str = "❯ 3. No";

    impl Lab {
        fn new() -> Self {
            let (events, typed) = mpsc::channel();
            let pty = TerminalPty::spawn(
                TerminalPtyConfig::new("/bin/sh")
                    .arg("-c")
                    .arg("stty raw -echo; printf ready; cat -v"),
                move |event| {
                    let _ = events.send(event);
                },
            )
            .unwrap();
            let mut pane = super::super::tests::test_pane(1);
            pane.screen_mut().resize(30, 100);
            pane.pty = Some(pty.into());
            pane.runtime.detected_agent = Some(protocol::DetectedAgent {
                blocker: None,
                agent: protocol::AgentIdentity::new("claude", "Claude Code").into(),
                state: protocol::DetectedAgentState::Blocked,
            });
            pane.agent.sync_references(&pane.runtime);
            let mut server = SessionServer::new_named("answers");
            server.panes.insert(3, pane);
            let dialog =
                crate::agent_detection::fixtures::captured_screen("claude", "blocked-on-approval");
            let mut lab = Self {
                server,
                typed,
                seen: Vec::new(),
                dialog,
                streams: Vec::new(),
            };
            lab.draw(&lab.dialog.clone());
            lab.expect_typed("ready");
            lab
        }

        fn draw(&mut self, frame: &str) {
            let pane = self.server.panes.get_mut(&3).unwrap();
            let frame = format!("\x1b[2J\x1b[H{}", frame.replace('\n', "\r\n"));
            pane.screen_mut().process_bytes(frame.as_bytes());
            pane.output_sequence += 1;
            self.server.pump_agent_answers();
        }

        fn work_and_ask_again(&mut self) {
            std::thread::sleep(Duration::from_millis(2));
            let pane = self.server.panes.get_mut(&3).unwrap();
            for state in [
                protocol::DetectedAgentState::Working,
                protocol::DetectedAgentState::Blocked,
            ] {
                let before = pane.agent.agent_states(&pane.runtime);
                pane.runtime.detected_agent.as_mut().unwrap().state = state;
                pane.agent.observe(before, &pane.runtime);
            }
        }

        fn at_option(&self, row: &str) -> String {
            let plain = |cursor: &str| cursor.replace('❯', " ");
            self.dialog
                .replace(FIRST, &plain(FIRST))
                .replace(&plain(row), row)
        }

        fn expect_typed(&mut self, want: &str) {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !self.seen.ends_with(want.as_bytes()) {
                let left = deadline.saturating_duration_since(Instant::now());
                match self.typed.recv_timeout(left) {
                    Ok(TerminalPtyEvent::Output(bytes)) => self.seen.extend_from_slice(&bytes),
                    Ok(_) => {}
                    Err(_) => panic!("typed {:?}", String::from_utf8_lossy(&self.seen)),
                }
            }
        }

        /// Everything typed so far, `^M` for Enter and `^[[B` for Down.
        fn typed(&mut self) -> String {
            while let Ok(event) = self.typed.recv_timeout(Duration::from_millis(100)) {
                if let TerminalPtyEvent::Output(bytes) = event {
                    self.seen.extend_from_slice(&bytes);
                }
            }
            String::from_utf8_lossy(&self.seen)
                .trim_start_matches("ready")
                .to_owned()
        }

        fn ask(&mut self, command: ControlCommand) -> (ClientId, Option<ControlResponse>) {
            let (client, stream) = super::super::tests::add_client(&mut self.server);
            self.streams.push(stream);
            let session = self.server.session_name.clone();
            let request = ControlRequest {
                command,
                source_pane: None,
                source_session: None,
                extension: None,
                caller_context: None,
                credential: None,
            };
            let replies = self.server.handle_session_control(
                client,
                session,
                PROTOCOL_VERSION,
                PROTOCOL_VERSION,
                Some(protocol::Capabilities::current()),
                request,
            );
            (client, replies.into_iter().find_map(|(_, m)| response(m)))
        }

        fn question(&mut self) -> AgentQuestion {
            let target = AgentTarget::Pane(3);
            let (_, reply) = self.ask(ControlCommand::AgentQuestion { target });
            let data = reply.unwrap().data.unwrap();
            serde_json::from_value(data).expect("a question")
        }

        fn answer(&mut self, question: &str, option: usize) -> (ClientId, Option<ControlResponse>) {
            self.ask(ControlCommand::AgentAnswer {
                target: AgentTarget::Pane(3),
                question: question.to_owned(),
                option,
            })
        }

        fn held_reply(&self, client: ClientId) -> Option<ControlResponse> {
            super::super::tests::queued_controls(&self.server, client)
                .into_iter()
                .find_map(response)
        }

        fn run_out_of_time(&mut self) {
            self.server.agent_answers.get_mut(&3).unwrap().deadline = Instant::now();
            self.server.pump_agent_answers();
        }
    }

    fn response(message: ServerMessage) -> Option<ControlResponse> {
        match message {
            ServerMessage::SessionControlResult { response, .. } => Some(response),
            _ => None,
        }
    }

    #[test]
    fn an_answer_moves_the_agents_cursor_and_presses_enter_only_once_it_is_there() {
        let mut lab = Lab::new();
        let question = lab.question();
        assert!(question.text.ends_with("Do you want to proceed?"));
        let (client, reply) = lab.answer(&question.id, 3);
        assert_eq!(reply, None);
        assert_eq!(lab.typed(), "^[[B");

        // A redraw that left the cursor in place is not a reason to press again.
        lab.draw(&lab.dialog.clone());
        assert_eq!(lab.typed(), "^[[B");
        lab.draw(&lab.at_option("❯ 2. Yes, allow"));
        lab.draw(&lab.at_option(THIRD));
        assert_eq!(lab.typed(), "^[[B^[[B^M");
        assert_eq!(lab.held_reply(client), None);

        lab.draw("● Reading AGENTS.md");
        let reply = lab.held_reply(client).expect("the question closed");
        let answered: AgentAnswered = serde_json::from_value(reply.data.unwrap()).unwrap();
        assert_eq!((answered.option, answered.label.as_str()), (3, "No"));
        assert!(answered.closed);
        assert!(lab.server.agent_answers.is_empty());

        // The agent asked the same again before it was seen working. A repeated answer is refused.
        lab.draw(&lab.dialog.clone());
        let (_, reply) = lab.answer(&question.id, 3);
        assert_eq!(reply.unwrap().code, Some(ControlErrorCode::Conflict));
    }

    #[test]
    fn a_row_of_buttons_is_answered_with_the_arrows_across() {
        let mut lab = Lab::new();
        let at = |label: &str| {
            "┃  △ Permission required\n┃\n┃  $ make\n┃\n┃   Allow once   Allow always   Reject   ⇆ select  enter confirm"
                .replace(&format!(" {label} "), &format!("\x1b[43m {label} \x1b[0m"))
        };
        lab.draw(&at("Allow once"));
        let question = lab.question();
        let (_, reply) = lab.answer(&question.id, 3);
        assert_eq!(reply, None);
        lab.draw(&at("Allow always"));
        lab.draw(&at("Reject"));
        assert_eq!(lab.typed(), "^[[C^[[C^M");
    }

    /// OpenCode 2 swaps the command for what `Always allow` covers while that is in focus.
    #[test]
    fn a_button_that_changes_the_question_is_passed_but_not_pressed() {
        let at = |label: &str, about: &str| {
            format!("┃  △ Permission required\n┃\n┃  {about}\n┃\n┃   Allow once   Always allow   Reject   ⇆ select  enter confirm")
                .replace(&format!(" {label} "), &format!("\x1b[43m {label} \x1b[0m"))
        };
        for (option, typed) in [(3, "^[[C^[[C^M"), (2, "^[[C")] {
            let mut lab = Lab::new();
            lab.draw(&at("Allow once", "$ rm notes.txt"));
            let question = lab.question();
            assert_eq!(lab.answer(&question.id, option).1, None);
            lab.draw(&at("Always allow", "- rm *"));
            lab.draw(&at("Reject", "$ rm notes.txt"));
            if option == 2 {
                lab.draw(&at("Always allow", "- rm *"));
            }
            assert!(lab.typed().starts_with(typed));
            assert_eq!(lab.typed().contains("^M"), option == 3);
        }
    }

    #[test]
    fn a_question_that_changed_is_never_answered() {
        let mut lab = Lab::new();
        let question = lab.question();
        let other = lab.dialog.replace("rozi/AGENTS.md)", "rozi/.env)");

        // Before the first key.
        lab.draw(&other);
        let (_, reply) = lab.answer(&question.id, 1);
        assert_eq!(reply.unwrap().code, Some(ControlErrorCode::Conflict));
        // The same words asked again later are another question.
        lab.draw(&lab.dialog.clone());
        lab.work_and_ask_again();
        let (_, reply) = lab.answer(&question.id, 1);
        assert_eq!(reply.unwrap().code, Some(ControlErrorCode::Conflict));
        assert_eq!(lab.typed(), "");

        // On the way to the option, with the cursor of the new one where it was headed.
        let question = lab.question();
        let (client, _) = lab.answer(&question.id, 3);
        lab.draw(
            &lab.at_option(THIRD)
                .replace("rozi/AGENTS.md)", "rozi/.env)"),
        );
        lab.run_out_of_time();
        let reply = lab.held_reply(client).unwrap();
        assert_eq!(reply.code, Some(ControlErrorCode::Conflict));
        assert_eq!(lab.typed(), "^[[B");
    }

    /// A client can run several conversations in one pane, and the others go on meanwhile.
    #[test]
    fn another_conversation_in_the_pane_leaves_the_question_its_id() {
        let row = |id: &str, status: &str, active| protocol::PublishedRow {
            publisher: "7/sessions".into(),
            kind: protocol::PublisherKind::Agent,
            live_session: None,
            reported: false,
            id: id.into(),
            title: id.into(),
            status: status.into(),
            reason: None,
            active,
            work_started_at: None,
            cwd: None,
            project: None,
            native_session: None,
        };
        let mut lab = Lab::new();
        let publish = |lab: &mut Lab, background: &str| {
            std::thread::sleep(Duration::from_millis(2));
            let pane = lab.server.panes.get_mut(&3).unwrap();
            let before = pane.agent.agent_states(&pane.runtime);
            pane.runtime.rows = vec![
                row("shown", "blocked", true),
                row("background", background, false),
            ];
            pane.agent.observe(before, &pane.runtime);
        };
        publish(&mut lab, "working");
        let question = lab.question();
        publish(&mut lab, "done");
        assert_eq!(lab.question().id, question.id);
        let (_, reply) = lab.answer(&question.id, 1);
        assert_eq!(reply, None);
        assert_eq!(lab.typed(), "^M");
    }

    #[test]
    fn typing_into_the_pane_takes_over_from_an_answer() {
        let mut lab = Lab::new();
        let question = lab.question();
        let (_, reply) = lab.answer(&question.id, 4);
        assert_eq!(reply.unwrap().code, Some(ControlErrorCode::InvalidArgument));

        let (client, _) = lab.answer(&question.id, 3);
        let (watcher, stream) = super::super::tests::attach_client(&mut lab.server);
        lab.streams.push(stream);
        // A window losing focus, or a pointer passing over the pane, is nobody typing.
        for (bytes, stopped) in [("\x1b[O\x1b[<35;4;2M", false), ("x", true)] {
            lab.server
                .accept_pane_input(watcher, 3, false, 1, bytes.as_bytes(), false);
            assert_eq!(lab.server.agent_answers.is_empty(), stopped, "{bytes:?}");
        }
        let reply = lab.held_reply(client).unwrap();
        assert_eq!(reply.code, Some(ControlErrorCode::Conflict));
        lab.draw(&lab.at_option(THIRD));
        assert_eq!(lab.typed().matches("^[[B").count(), 1);

        // So does a script that types.
        lab.draw(&lab.dialog.clone());
        assert_eq!(lab.answer(&question.id, 3).1, None);
        lab.server.session_write_input(3, b"x".to_vec()).unwrap();
        assert!(lab.server.agent_answers.is_empty());
    }

    #[test]
    fn an_agent_that_keeps_the_question_open_is_reported() {
        let mut lab = Lab::new();
        let question = lab.question();
        let (client, _) = lab.answer(&question.id, 1);
        lab.expect_typed("^M");
        lab.run_out_of_time();
        let reply = lab.held_reply(client).unwrap();
        let answered: AgentAnswered = serde_json::from_value(reply.data.unwrap()).unwrap();
        assert!(!answered.closed);
    }
}
