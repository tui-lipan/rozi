//! Layout writes handed to the client holding layout control.
//!
//! A split or other layout write that reaches the server headlessly - from an agent in a pane, or
//! a script on the server's host - cannot be committed while a client holds the lease: a revision
//! from here would reflow that client's screen and race its next commit. On the controller's own
//! host the CLI finds the controlling window's socket and asks it directly. When the controller is
//! on another machine, as it is for a session attached over SSH, there is no socket to find, so
//! the server passes the request down the controller's attachment as
//! [`ServerMessage::RelayedControl`] and answers the caller with what the controller replies.
//!
//! The controller makes the change itself, so the lease rule holds and nothing races. Only the
//! layout writes in [`ControlCommand::relays_to_controller`] travel, only from the owner's side, and
//! only to an owner's writable controller: a guest's window is never asked to act for a process
//! it cannot see, and a guest's script is never let through to the owner's window.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use super::headless::ReplyTo;
use super::{ClientId, SessionServer, Target};
use crate::control::{ControlCommand, ControlErrorCode, ControlRequest, ControlResponse};
use crate::session::protocol::{self, ServerMessage};

/// How long a relayed request waits for the controller's answer. The controller holds a split's
/// answer until the new pane's PTY is ready, up to five seconds, so this leaves room for that and
/// for the round trip over a slow link.
pub(super) const RELAY_DEADLINE: Duration = Duration::from_secs(10);

pub(super) struct PendingRelay {
    requester: ClientId,
    reply: ReplyTo,
    controller: ClientId,
    deadline: Instant,
}

#[derive(Default)]
pub(super) struct ControllerRelays {
    pending: HashMap<u64, PendingRelay>,
    next_id: u64,
}

impl ControllerRelays {
    pub(super) fn holds(&self, requester: ClientId) -> bool {
        self.pending
            .values()
            .any(|relay| relay.requester == requester)
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        self.pending.values().map(|relay| relay.deadline).min()
    }

    /// Forget the relays `requester` is waiting on; it has gone, so nobody hears their answer.
    pub(super) fn forget_requester(&mut self, requester: ClientId) {
        self.pending.retain(|_, relay| relay.requester != requester);
    }
}

impl SessionServer {
    /// Hand `request` to the controller, if a client holds the lease and the request may go there.
    ///
    /// `None` leaves the request to the ordinary headless path: no client holds the lease, or the
    /// request is not a relayed layout write. `Some` is the answer for now: empty while the
    /// controller works on it, or a refusal naming why this controller cannot be asked.
    pub(super) fn relay_to_controller(
        &mut self,
        requester: ClientId,
        reply: &ReplyTo,
        request: &ControlRequest,
    ) -> Option<Vec<(Target, ServerMessage)>> {
        if !request.command.relays_to_controller() || !matches!(reply, ReplyTo::Headless { .. }) {
            return None;
        }
        let controller = self.controller?;
        if self
            .client(requester)
            .is_some_and(|client| client.guest.is_some())
        {
            return None;
        }
        let refusal = |message: String| {
            Some(vec![(
                Target::Sender,
                reply.message(ControlResponse::error_with(
                    ControlErrorCode::NotController,
                    message,
                )),
            )])
        };
        let session = &self.session_name;
        let client = self.client(controller).filter(|client| client.attached)?;
        if client.guest.is_some() {
            return refusal(format!(
                "a guest's window holds layout control of session `{session}`; the owner can take control back, or the guest can change the layout there"
            ));
        }
        if !client
            .capabilities
            .supports(protocol::Capability::ControllerRelay)
        {
            return refusal(format!(
                "client {controller} holds layout control of session `{session}` and runs a rozi older than {} that cannot take this request from the session; update it, change the layout there, or detach it first",
                protocol::Capability::ControllerRelay.introduced_in()
            ));
        }
        if let Some(capability) = request.command.required_session_capability()
            && !client.capabilities.supports(capability)
        {
            return refusal(format!(
                "this request needs the controlling client on rozi ≥ {}",
                capability.introduced_in()
            ));
        }
        if !client.access.allows(protocol::Permission::Layout) {
            return refusal(format!(
                "client {controller} holds layout control of session `{session}` read-only and cannot change the layout"
            ));
        }
        let relays = &mut self.controller_relays;
        relays.next_id = relays.next_id.wrapping_add(1);
        let relay_id = relays.next_id;
        relays.pending.insert(
            relay_id,
            PendingRelay {
                requester,
                reply: reply.clone(),
                controller,
                deadline: Instant::now() + RELAY_DEADLINE,
            },
        );
        // An extension's provenance was refused before this point, and a credential belongs to an
        // action call, which is not on the relayed list. The caller's verified pane travels, so the
        // controller can check it against the panes it draws.
        let mut request = ControlRequest {
            extension: None,
            credential: None,
            ..request.clone()
        };
        // The pane opens on this host, where the CLI resolved its directory. A controller on
        // another machine would read `local_cwd` as one of its own paths, so it travels as `cwd`.
        if let ControlCommand::NewPane { local_cwd, cwd, .. } = &mut request.command
            && let Some(resolved) = local_cwd.take()
        {
            *cwd = Some(resolved);
        }
        Some(vec![(
            Target::Client(controller),
            ServerMessage::RelayedControl { relay_id, request },
        )])
    }

    /// The controller answered a relayed request: pass the answer to whoever asked.
    ///
    /// An answer from any other client, or for a relay already answered, is dropped: only the
    /// client the request went to may answer it.
    pub(super) fn finish_controller_relay(
        &mut self,
        from: ClientId,
        relay_id: u64,
        response: ControlResponse,
    ) {
        let Some(relay) = self.controller_relays.pending.get(&relay_id) else {
            return;
        };
        if relay.controller != from {
            return;
        }
        let Some(relay) = self.controller_relays.pending.remove(&relay_id) else {
            return;
        };
        self.answer_held(relay.requester, &relay.reply, response);
    }

    /// Answer the relays whose controller can no longer answer: the lease moved, or the deadline
    /// passed.
    pub(super) fn expire_controller_relays(&mut self) {
        if self.controller_relays.pending.is_empty() {
            return;
        }
        let now = Instant::now();
        let controller = self.controller;
        let ended: Vec<(u64, ControlResponse)> = self
            .controller_relays
            .pending
            .iter()
            .filter_map(|(&id, relay)| {
                if controller != Some(relay.controller) {
                    Some((
                        id,
                        ControlResponse::error_with(
                            ControlErrorCode::NotController,
                            "layout control changed hands before the controlling client answered; retry the request",
                        ),
                    ))
                } else if now >= relay.deadline {
                    Some((
                        id,
                        ControlResponse::error_with(
                            ControlErrorCode::Timeout,
                            format!(
                                "the client holding layout control did not answer within {}s",
                                RELAY_DEADLINE.as_secs()
                            ),
                        ),
                    ))
                } else {
                    None
                }
            })
            .collect();
        for (id, response) in ended {
            if let Some(relay) = self.controller_relays.pending.remove(&id) {
                self.answer_held(relay.requester, &relay.reply, response);
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::session::protocol::{
        Capabilities, ClientMessage, MIN_SUPPORTED_PROTOCOL, PROTOCOL_VERSION,
    };
    use crate::session::server::tests::{
        add_client, attach_client, clear_outboxes, decode_outbox_controls,
    };

    fn split(local_cwd: Option<&str>) -> ControlRequest {
        ControlRequest {
            command: ControlCommand::NewPane {
                command: None,
                argv: Some(vec!["cargo".into(), "test".into()]),
                local_cwd: local_cwd.map(str::to_string),
                cwd: None,
                title: None,
                keep_open: false,
                focus: false,
                workspace: None,
                size: None,
                target: None,
                split_ratio: None,
                direction: None,
            },
            source_pane: None,
            source_session: None,
            extension: None,
            caller_context: None,
            credential: None,
        }
    }

    /// A session whose layout is held by an attached client, and an owner's headless connection.
    fn leased(capabilities: Capabilities) -> (SessionServer, ClientId, ClientId) {
        let mut server = SessionServer::new_named("dev");
        let (controller, _) = attach_client(&mut server);
        server.client_mut(controller).unwrap().capabilities = capabilities;
        assert_eq!(server.controller, Some(controller));
        let (requester, _) = add_client(&mut server);
        (server, controller, requester)
    }

    fn ask(
        server: &mut SessionServer,
        requester: ClientId,
        request: ControlRequest,
    ) -> Vec<(Target, ServerMessage)> {
        server.handle_session_control(
            requester,
            "dev".into(),
            PROTOCOL_VERSION,
            MIN_SUPPORTED_PROTOCOL,
            Some(Capabilities::current()),
            request,
        )
    }

    fn relayed(
        messages: Vec<(Target, ServerMessage)>,
        controller: ClientId,
    ) -> (u64, ControlRequest) {
        match messages.as_slice() {
            [(Target::Client(to), ServerMessage::RelayedControl { relay_id, request })]
                if *to == controller =>
            {
                (*relay_id, request.clone())
            }
            other => panic!("expected one relay to the controller, got {other:?}"),
        }
    }

    fn answered(server: &SessionServer, requester: ClientId) -> Vec<ControlResponse> {
        decode_outbox_controls(server.client(requester).unwrap())
            .into_iter()
            .filter_map(|message| match message {
                ServerMessage::SessionControlResult { response, .. } => Some(response),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_split_goes_to_the_controller_and_its_answer_to_the_caller() {
        let (mut server, controller, requester) = leased(Capabilities::current());
        let (relay_id, request) = relayed(
            ask(&mut server, requester, split(Some("/srv/api"))),
            controller,
        );
        let ControlCommand::NewPane { local_cwd, cwd, .. } = &request.command else {
            panic!("the split itself travels");
        };
        assert_eq!(
            local_cwd, &None,
            "a path on this host is not the controller's own"
        );
        assert_eq!(cwd.as_deref(), Some("/srv/api"));
        assert!(
            server.controller_relays.holds(requester),
            "the caller's connection stays open"
        );
        assert!(server.panes.is_empty(), "the server opens nothing itself");

        // Only the client the request went to may answer it.
        let (stranger, _) = attach_client(&mut server);
        server.handle_message(
            stranger,
            ClientMessage::RelayedControlResult {
                relay_id,
                response: ControlResponse::error("forged"),
            },
        );
        assert!(answered(&server, requester).is_empty());

        let accepted = ControlResponse::ok(serde_json::json!({"id": 4, "accepted": true}));
        server.handle_message(
            controller,
            ClientMessage::RelayedControlResult {
                relay_id,
                response: accepted.clone(),
            },
        );
        assert_eq!(answered(&server, requester), vec![accepted]);
        assert!(!server.controller_relays.holds(requester));
        assert!(server.client(requester).unwrap().close_after_flush);
    }

    #[test]
    fn a_relay_ends_when_the_lease_moves_or_the_controller_stays_silent() {
        let (mut server, controller, requester) = leased(Capabilities::current());
        relayed(ask(&mut server, requester, split(None)), controller);
        server.controller = None;
        server.expire_controller_relays();
        let ended = answered(&server, requester);
        assert_eq!(ended.len(), 1);
        assert_eq!(ended[0].code, Some(ControlErrorCode::NotController));

        let (mut server, controller, requester) = leased(Capabilities::current());
        relayed(ask(&mut server, requester, split(None)), controller);
        for relay in server.controller_relays.pending.values_mut() {
            relay.deadline = Instant::now();
        }
        assert!(server.controller_relays.deadline().is_some());
        server.expire_controller_relays();
        let ended = answered(&server, requester);
        assert_eq!(ended.len(), 1);
        assert_eq!(ended[0].code, Some(ControlErrorCode::Timeout));
        assert!(server.controller_relays.deadline().is_none());
    }

    #[test]
    fn a_controller_that_cannot_take_a_relay_is_named_rather_than_asked() {
        let (mut server, controller, requester) =
            leased(Capabilities::current().without(protocol::Capability::ControllerRelay));
        let messages = ask(&mut server, requester, split(None));
        let [(Target::Sender, ServerMessage::SessionControlResult { response, .. })] =
            messages.as_slice()
        else {
            panic!("expected a refusal, got {messages:?}");
        };
        assert_eq!(response.code, Some(ControlErrorCode::NotController));
        assert!(
            response.error.as_deref().unwrap().contains("older than"),
            "{response:?}"
        );
        clear_outboxes(&mut server, &[controller]);
        assert!(decode_outbox_controls(server.client(controller).unwrap()).is_empty());
    }

    #[test]
    fn an_older_controller_never_receives_an_unknown_layout() {
        let (mut server, _, requester) =
            leased(Capabilities::current().without(protocol::Capability::SpatialLayout));
        let mut request = split(None);
        request.command = ControlCommand::LayoutSet {
            workspace: 1,
            layout: Some(crate::control::ControlLayoutKind::Spatial),
            master_ratio: None,
            tidy: false,
            if_revision: None,
        };
        let messages = ask(&mut server, requester, request);
        let [(Target::Sender, ServerMessage::SessionControlResult { response, .. })] =
            messages.as_slice()
        else {
            panic!("expected a refusal, got {messages:?}");
        };
        assert_eq!(response.code, Some(ControlErrorCode::NotController));
        assert!(
            response
                .error
                .as_deref()
                .unwrap()
                .contains(protocol::Capability::SpatialLayout.introduced_in())
        );
        assert!(!server.controller_relays.holds(requester));
    }

    #[test]
    fn only_layout_writes_travel() {
        let (mut server, controller, requester) = leased(Capabilities::current());
        let mut request = split(None);
        request.command = ControlCommand::ListPanes;
        let messages = ask(&mut server, requester, request);
        assert!(
            messages
                .iter()
                .all(|(target, _)| !matches!(target, Target::Client(id) if *id == controller)),
            "{messages:?}"
        );
        assert!(!server.controller_relays.holds(requester));
    }

    #[test]
    fn a_departed_caller_takes_its_relay_with_it() {
        let (mut server, controller, requester) = leased(Capabilities::current());
        relayed(ask(&mut server, requester, split(None)), controller);
        server.remove_client(requester);
        assert!(server.controller_relays.pending.is_empty());
    }
}
