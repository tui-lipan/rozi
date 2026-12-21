//! Layout writes a session server hands to this UI because it holds layout control.
//!
//! An agent in a pane runs `rozi split`; on the session's host the CLI finds no window to ask,
//! because the window arranging the session runs on another machine. The session server passes the
//! request down this UI's attachment instead (see `src/session/server/controller_relay.rs`), and
//! this UI runs it as it runs a request on its own control socket, then sends back the answer.
//!
//! The server already limits what travels this way. This side checks it again, because the request
//! comes from a process on the server's host rather than from this machine: only the session's own
//! layout writes are run, only for the session on screen, never on a pane that belongs to this UI
//! alone, and a split never opens a scratch pane, which would run its command here.

use std::time::Duration;

use tui_lipan::prelude::*;

use crate::AppRoot;
use crate::control::{
    ControlCommand, ControlEnvelope, ControlErrorCode, ControlRequest, ControlResponse,
};

/// How long this UI waits for its own answer before giving up on the relay. A split answers once
/// its PTY is ready or after five seconds; the server stops waiting at ten.
const ANSWER_DEADLINE: Duration = Duration::from_secs(9);

/// Run a relayed request, or refuse it at once.
pub(crate) fn run(
    ctx: &mut Context<AppRoot>,
    epoch: u64,
    relay_id: u64,
    request: ControlRequest,
) -> Update {
    if let Err(response) = admit(&ctx.state, epoch, &request) {
        answer(ctx, epoch, relay_id, response);
        return Update::none();
    }
    let Some(link) = ctx.state.command_link.clone() else {
        answer(
            ctx,
            epoch,
            relay_id,
            ControlResponse::error_with(
                ControlErrorCode::Unavailable,
                "the controlling client is still starting",
            ),
        );
        return Update::none();
    };
    let (reply, answered) = std::sync::mpsc::channel();
    let request = ControlRequest {
        extension: None,
        credential: None,
        ..request
    };
    let update =
        crate::ops::control::handle_relayed_request(ctx, ControlEnvelope::local(request, reply));
    // A split answers only once its PTY is ready, from a later update, so the answer is awaited off
    // the UI thread and comes back as a message.
    std::thread::spawn(move || {
        let response = answered.recv_timeout(ANSWER_DEADLINE).unwrap_or_else(|_| {
            ControlResponse::error_with(
                ControlErrorCode::Timeout,
                "the controlling client did not finish the request in time",
            )
        });
        link.send(crate::Msg::RelayedControlAnswered {
            epoch,
            relay_id,
            response,
        });
    });
    update
}

/// Send this UI's answer to the server that relayed the request.
pub(crate) fn answer(
    ctx: &mut Context<AppRoot>,
    epoch: u64,
    relay_id: u64,
    response: ControlResponse,
) {
    if let Some(client) = ctx
        .state
        .attachment_for_epoch(epoch)
        .and_then(|attachment| attachment.session_client.as_ref())
    {
        client.relayed_control_result(relay_id, response);
    }
}

/// The checks this side makes before running a relayed request.
fn admit(
    state: &crate::state::State,
    epoch: u64,
    request: &ControlRequest,
) -> std::result::Result<(), ControlResponse> {
    if !request.command.relays_to_controller() {
        return Err(ControlResponse::error_with(
            ControlErrorCode::Unsupported,
            "the controlling client runs only layout changes for its session",
        ));
    }
    if epoch != state.runtime_epoch || !state.current().session_attached {
        return Err(ControlResponse::error_with(
            ControlErrorCode::NotController,
            "the controlling client no longer shows this session",
        ));
    }
    // A pane id names a pane of the session, never one this UI runs alone, such as a scratch pane
    // with the same number.
    let source = request
        .caller_context
        .as_ref()
        .map(|caller| caller.pane_id)
        .or(request.source_pane);
    if request
        .command
        .relayed_targets(source)
        .into_iter()
        .any(|id| crate::pane::lifecycle::pane_is_local(state, id))
    {
        return Err(ControlResponse::error_with(
            ControlErrorCode::OutOfScope,
            "the request names a pane that belongs to the controlling client, not to the session",
        ));
    }
    if matches!(
        request.command,
        ControlCommand::NewPane {
            local_cwd: Some(_),
            ..
        }
    ) {
        return Err(ControlResponse::error_with(
            ControlErrorCode::InvalidArgument,
            "a relayed split names its directory on the session's host as `cwd`",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::client::{ClientOutbound, SessionClient};
    use crate::session::protocol::ClientMessage;
    use std::sync::mpsc;
    use tui_lipan::TestBackend;

    fn controller() -> (TestBackend<AppRoot>, mpsc::Receiver<ClientOutbound>) {
        crate::test_support::isolate_user_dirs();
        let mut backend = TestBackend::new(AppRoot::default());
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while backend.state().command_link.is_none() {
            assert!(std::time::Instant::now() < deadline);
            backend.pump().unwrap();
            std::thread::yield_now();
        }
        let (client, outbound) = SessionClient::test_channel();
        let attachment = backend.state_mut().current_mut();
        attachment.session_attached = true;
        attachment.session_client = Some(client);
        let mut shared = crate::state::SharedSessionState::new(1);
        shared.controller = Some(1);
        attachment.shared = Some(shared);
        (backend, outbound)
    }

    fn split() -> ControlCommand {
        ControlCommand::NewPane {
            command: None,
            argv: Some(vec!["cargo".into(), "test".into()]),
            local_cwd: None,
            cwd: Some("/srv/api".into()),
            title: None,
            keep_open: false,
            focus: false,
            workspace: None,
            size: None,
            target: None,
            split_ratio: None,
            direction: None,
        }
    }

    fn relay(backend: &mut TestBackend<AppRoot>, command: ControlCommand, epoch: Option<u64>) {
        let epoch = epoch.unwrap_or(backend.state().runtime_epoch);
        backend
            .dispatch(crate::Msg::SessionRelayedControl {
                epoch,
                relay_id: 7,
                request: ControlRequest {
                    command,
                    source_pane: None,
                    source_session: None,
                    extension: None,
                    caller_context: None,
                    credential: None,
                },
            })
            .unwrap();
    }

    /// The answer this UI sent the server for relay 7, pumping until it arrives.
    fn answer_sent(
        backend: &mut TestBackend<AppRoot>,
        outbound: &mpsc::Receiver<ClientOutbound>,
    ) -> ControlResponse {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            for message in outbound.try_iter() {
                if let ClientOutbound::Control(ClientMessage::RelayedControlResult {
                    relay_id: 7,
                    response,
                }) = message
                {
                    return response;
                }
            }
            assert!(
                std::time::Instant::now() < deadline,
                "no answer for the relay"
            );
            backend.pump().unwrap();
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn a_relayed_split_opens_a_shared_pane_in_the_named_directory() {
        crate::test_support::on_large_stack(|| {
            let (mut backend, outbound) = controller();
            relay(&mut backend, split(), None);
            let spawned = outbound.try_iter().find_map(|message| match message {
                ClientOutbound::Control(ClientMessage::SpawnPane { local, cwd, .. }) => {
                    Some((local, cwd))
                }
                _ => None,
            });
            let (local, cwd) = spawned.expect("the split goes to the session server");
            assert!(!local, "a relayed pane belongs to the session");
            assert_eq!(cwd.as_deref(), Some("/srv/api"));
        });
    }

    #[test]
    fn a_relayed_split_never_opens_a_scratch_pane() {
        crate::test_support::on_large_stack(|| {
            let (mut backend, outbound) = controller();
            backend.state_mut().scratch_visible = true;
            relay(&mut backend, split(), None);
            let response = answer_sent(&mut backend, &outbound);
            assert!(!response.ok);
            assert!(
                response.error.as_deref().unwrap().contains("scratchpad"),
                "{response:?}"
            );
            assert!(backend.state().scratch.panes.is_empty());
        });
    }

    #[test]
    fn only_the_sessions_layout_writes_run_and_only_for_the_session_on_screen() {
        crate::test_support::on_large_stack(|| {
            let (mut backend, outbound) = controller();
            relay(
                &mut backend,
                ControlCommand::RunAction {
                    action: "quit".into(),
                },
                None,
            );
            let response = answer_sent(&mut backend, &outbound);
            assert_eq!(response.code, Some(ControlErrorCode::Unsupported));

            let background = backend.state().runtime_epoch + 1;
            relay(&mut backend, split(), Some(background));
            assert!(
                outbound.try_iter().all(|message| !matches!(
                    message,
                    ClientOutbound::Control(ClientMessage::SpawnPane { .. })
                )),
                "nothing opens for a session this UI does not show"
            );

            let mut command = split();
            if let ControlCommand::NewPane { local_cwd, .. } = &mut command {
                *local_cwd = Some("/home/me".into());
            }
            relay(&mut backend, command, None);
            let response = answer_sent(&mut backend, &outbound);
            assert_eq!(response.code, Some(ControlErrorCode::InvalidArgument));
        });
    }
}
